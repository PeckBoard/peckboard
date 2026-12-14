//! Registry filler for unit/integration tests. Not a product provider —
//! never registered at boot. Product `mock:*` turns run in the mock WASM
//! plugin. This double exists so tests that only need a catalog + a
//! completing (or `mock:block` parking) turn don't have to load wasm.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{Mutex, oneshot, watch};

use crate::provider::agent::{AgentProvider, ProcessCompletion, SendMessageContext, emit_event};
use crate::provider::registry::{ProviderInfo, ProviderRegistry, standard_effort_levels};
use crate::provider::stream::{CrashKind, ModelInfo, ProviderEvent};

struct BlockedRun {
    stop: Option<oneshot::Sender<()>>,
    terminated: watch::Receiver<()>,
}

pub struct NoopProvider {
    blocked: Arc<Mutex<HashMap<String, BlockedRun>>>,
    /// How long `dynamic_models()` takes, to stand in for slow discovery.
    discovery_delay: Option<std::time::Duration>,
}

impl NoopProvider {
    pub fn new() -> Self {
        Self {
            blocked: Arc::new(Mutex::new(HashMap::new())),
            discovery_delay: None,
        }
    }

    /// A provider whose model discovery takes `delay` (then reports nothing
    /// new, so the registered static list stands).
    pub fn with_slow_discovery(delay: std::time::Duration) -> Self {
        Self {
            blocked: Arc::new(Mutex::new(HashMap::new())),
            discovery_delay: Some(delay),
        }
    }
}

fn scenario(model: &str) -> &str {
    let raw = model.strip_prefix("mock:").unwrap_or(model);
    raw.split('@').next().unwrap_or(raw)
}

#[async_trait]
impl AgentProvider for NoopProvider {
    fn id(&self) -> &str {
        "mock"
    }
    async fn dynamic_models(&self) -> Option<Vec<ModelInfo>> {
        if let Some(delay) = self.discovery_delay {
            tokio::time::sleep(delay).await;
        }
        None
    }
    fn model_price(&self, model_id: &str) -> Option<(f64, f64)> {
        match model_id {
            "echo" => Some((0.1, 0.5)),
            "tool-use" => Some((0.5, 2.5)),
            "happy-path" => Some((1.0, 5.0)),
            _ => None,
        }
    }
    async fn send_message(&self, ctx: SendMessageContext) -> anyhow::Result<()> {
        let conv = format!("mock-{}-1", ctx.session_id);
        let scenario = scenario(&ctx.config.model);
        // Same metadata shape as the mock plugin's `Started`, so tests can
        // assert the dispatched working dir (`tests/worktree_dispatch.rs`)
        // and the per-spawn prompt suffix (`tests/session_memory_dispatch.rs`).
        emit_event(
            &ctx.db,
            &ctx.broadcaster,
            &ctx.session_id,
            ProviderEvent::Started {
                model: ctx.config.model.clone(),
                conversation_id: Some(conv.clone()),
                metadata: serde_json::json!({
                    "scenario": scenario,
                    "working_dir": ctx.config.working_dir,
                    "system_prompt_suffix": ctx.config.system_prompt_suffix,
                }),
            },
        )
        .await;

        if matches!(scenario, "block" | "ask") {
            let (stop, cancelled) = oneshot::channel();
            let (terminated, termination) = watch::channel(());
            self.blocked.lock().await.insert(
                ctx.session_id.clone(),
                BlockedRun {
                    stop: Some(stop),
                    terminated: termination,
                },
            );
            let blocked = self.blocked.clone();
            tokio::spawn(async move {
                let _ = cancelled.await;
                emit_event(
                    &ctx.db,
                    &ctx.broadcaster,
                    &ctx.session_id,
                    ProviderEvent::Crashed {
                        reason: "interrupted".into(),
                        error_kind: CrashKind::Interrupted,
                        exit_code: None,
                        stderr: None,
                    },
                )
                .await;
                {
                    let mut runs = blocked.lock().await;
                    runs.remove(&ctx.session_id);
                    drop(terminated);
                }
                let _ = ctx
                    .completion_tx
                    .send(ProcessCompletion {
                        session_id: ctx.session_id,
                        completed: false,
                        error: Some("interrupted".into()),
                        error_kind: Some(CrashKind::Interrupted),
                        run_id: ctx.run_id,
                        turn_end_only: false,
                    })
                    .await;
            });
            return Ok(());
        }

        emit_event(
            &ctx.db,
            &ctx.broadcaster,
            &ctx.session_id,
            ProviderEvent::Text {
                text: ctx.message.text.clone(),
                parent_tool_use_id: None,
            },
        )
        .await;
        emit_event(
            &ctx.db,
            &ctx.broadcaster,
            &ctx.session_id,
            ProviderEvent::Completed {
                conversation_id: Some(conv),
                result_meta: serde_json::Value::Null,
            },
        )
        .await;
        let _ = ctx
            .completion_tx
            .send(ProcessCompletion {
                session_id: ctx.session_id,
                completed: true,
                error: None,
                error_kind: None,
                run_id: ctx.run_id,
                turn_end_only: false,
            })
            .await;
        Ok(())
    }
    async fn cancel(&self, session_id: &str) {
        if let Some(stop) = self
            .blocked
            .lock()
            .await
            .get_mut(session_id)
            .and_then(|run| run.stop.take())
        {
            let _ = stop.send(());
        }
    }
    async fn interrupt(&self, session_id: &str) {
        self.cancel(session_id).await;
    }
    async fn write_stdin(&self, _session_id: &str, _text: &str) -> bool {
        false
    }
    async fn is_running(&self, session_id: &str) -> bool {
        self.blocked.lock().await.contains_key(session_id)
    }
    /// Cancellation is settled after the terminal event reaches the transcript and gate.
    async fn wait_for_termination(&self, session_id: &str) {
        let termination = self
            .blocked
            .lock()
            .await
            .get(session_id)
            .map(|run| run.terminated.clone());
        if let Some(mut termination) = termination {
            tokio::time::timeout(Duration::from_secs(5), termination.changed())
                .await
                .expect("mock run never settled after cancellation")
                .expect_err("termination signal must close");
        }
    }
    async fn cleanup(&self) {}
    async fn shutdown(&self) {}
}

pub fn mock_model_infos() -> Vec<ModelInfo> {
    vec![
        ModelInfo {
            id: "block".into(),
            display_name: "Mock: block".into(),
            capabilities: vec!["mock".into()],
            tier: 1,
        },
        ModelInfo {
            id: "ask".into(),
            display_name: "Mock: ask".into(),
            capabilities: vec!["mock".into()],
            tier: 1,
        },
        ModelInfo {
            id: "echo".into(),
            display_name: "Mock: echo".into(),
            capabilities: vec!["mock".into()],
            tier: 1,
        },
        ModelInfo {
            id: "tool-use".into(),
            display_name: "Mock: tool use".into(),
            capabilities: vec!["mock".into(), "tools".into()],
            tier: 2,
        },
        ModelInfo {
            id: "happy-path".into(),
            display_name: "Mock: happy path".into(),
            capabilities: vec!["mock".into(), "tools".into()],
            tier: 3,
        },
        ModelInfo {
            id: "plan-review".into(),
            display_name: "Mock: plan review (thinking)".into(),
            capabilities: vec!["mock".into(), "reasoning".into()],
            tier: 3,
        },
    ]
}

pub async fn register_mock_provider(registry: &ProviderRegistry) {
    registry
        .register(
            Arc::new(NoopProvider::new()),
            ProviderInfo {
                id: "mock".into(),
                display_name: "Mock".into(),
                models: mock_model_infos(),
                effort_levels: standard_effort_levels(),
                capabilities: Default::default(),
            },
        )
        .await;
}

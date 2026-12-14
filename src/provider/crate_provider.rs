//! AgentProvider shared by first-party bundled and separately released providers.
//!
//! The provider hooks run either in a trusted crate or in a signed native runner.
//! Peckboard handles persistence, approval and supervised CLI processes for both.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use async_trait::async_trait;

use crate::db::Db;
use crate::plugin::api::http::http_request_impl;
use crate::plugin::api::settings::get_plugin_setting_impl;
use crate::plugin::api::store::{
    store_delete_impl, store_get_impl, store_list_impl, store_put_impl,
};
use crate::plugin::manager::PluginManager;
use crate::plugin::provider_packages::StagedProvider;
use crate::plugin::settings::SettingsSchema;
use crate::provider::agent::{AgentProvider, ProcessCompletion, SendMessageContext, emit_event};
use crate::provider::packaged_provider::PackagedProvider;
use crate::provider::plugin_provider::{
    LingerSignal, PluginProviderRuntime, ProviderRegistration, SessionSnapshot, Terminal,
    TurnState, effective_capabilities, list_accounts_json, message_payload, probe_cli_json,
    validate_refresh_models, validate_registration,
};
use crate::provider::registry::{ProviderInfo, ProviderRegistry};
use crate::provider::stream::{CrashKind, ModelInfo, ProviderEvent};
use crate::provider::turn::compose_system_prompt;

/// Function pointers into one first-party provider crate.
#[derive(Clone, Copy)]
pub struct CrateHooks {
    pub send: fn(&serde_json::Value) -> Result<(), String>,
    pub refresh_models: fn() -> Option<serde_json::Value>,
    pub registration: fn() -> serde_json::Value,
    pub manifest_json: fn() -> String,
    /// Stdin frame that asks the CLI to stop the CURRENT turn in-band and
    /// settle it with a real `result` (claude's `control_request
    /// {subtype:"interrupt"}`). `None` = no in-band stop; interrupt is a
    /// hard kill.
    pub interrupt_frame: Option<fn() -> String>,
    /// Provider-specific default base-prompt text the crate prepends ahead
    /// of the host's shared working-style rules (Claude's `ask_user` /
    /// directory rules). `None` = the shared rules alone. Surfaced so the
    /// host can show and replace the full default (`provider::base_prompt`).
    pub base_prompt: Option<fn() -> &'static str>,
}

/// Settings schema declared in the crate's plugin manifest, or empty when
/// the manifest has no `settings` array.
pub fn settings_schema(hooks: CrateHooks) -> SettingsSchema {
    let manifest = serde_json::from_str(&(hooks.manifest_json)()).unwrap_or_default();
    manifest_settings_schema(&manifest)
}

pub(crate) fn manifest_settings_schema(manifest: &serde_json::Value) -> SettingsSchema {
    let fields = manifest
        .get("settings")
        .cloned()
        .unwrap_or(serde_json::json!([]));
    serde_json::from_value(fields)
        .map(SettingsSchema::new)
        .unwrap_or_default()
}

/// Register `hooks` as a native [`AgentProvider`]. No-op (with a warning)
/// when the crate's registration JSON fails validation.
pub async fn register_crate_provider(
    provider_registry: &ProviderRegistry,
    plugins: Arc<PluginManager>,
    db: &Db,
    hooks: CrateHooks,
) {
    register_bundled(provider_registry, plugins, db, hooks, false).await;
}

/// Register the Mock crate in demo-only mode, for installs where the Mock
/// plugin is off: it lists no models, is left out of every catalog
/// ([`ProviderRegistry::register_mock`]), and runs only
/// [`DEMO_MODEL_ID`](crate::provider::registry::DEMO_MODEL_ID) turns in a
/// demo project. Installing Mock replaces it with the full provider.
pub async fn register_demo_only_provider(
    provider_registry: &ProviderRegistry,
    plugins: Arc<PluginManager>,
    db: &Db,
    hooks: CrateHooks,
) {
    register_bundled(provider_registry, plugins, db, hooks, true).await;
}

#[derive(Clone)]
enum ProviderHooks {
    Bundled(CrateHooks),
    Installed(Arc<PackagedProvider>),
}

impl ProviderHooks {
    fn refresh_models(&self, host: peck_plugin_native_host::HostFn) -> Option<serde_json::Value> {
        match self {
            Self::Bundled(hooks) => peck_plugin_native_host::with_host(host, hooks.refresh_models),
            Self::Installed(package) => package.models(host),
        }
    }

    fn send(
        &self,
        payload: serde_json::Value,
        host: peck_plugin_native_host::HostFn,
    ) -> Result<(), String> {
        match self {
            Self::Bundled(hooks) => {
                peck_plugin_native_host::with_host(host, || (hooks.send)(&payload))
            }
            Self::Installed(package) => {
                let stop_input =
                    serde_json::json!({"session_id": payload["session_id"]}).to_string();
                let control = host.clone();
                package.send(payload, host, || {
                    let response = control("peckboard_provider_should_stop", &stop_input);
                    serde_json::from_str::<serde_json::Value>(&response)
                        .ok()
                        .and_then(|value| value["stop"].as_bool())
                        .unwrap_or(true)
                })
            }
        }
    }

    fn interrupt_frame(&self) -> Option<String> {
        match self {
            Self::Bundled(hooks) => hooks.interrupt_frame.map(|frame| frame()),
            Self::Installed(package) => package.description.interrupt_frame.clone(),
        }
    }
}

/// A verified package that successfully started and returned a valid registration.
pub(crate) struct PreparedProvider {
    registration: ProviderRegistration,
    package: Arc<PackagedProvider>,
}

impl PreparedProvider {
    pub(crate) async fn probe(staged: StagedProvider) -> anyhow::Result<Self> {
        let id = staged.id.clone();
        let package = PackagedProvider::probe(staged).await?;
        let registration: ProviderRegistration =
            serde_json::from_value(package.description.registration.clone())?;
        anyhow::ensure!(
            registration.id == id,
            "provider package registration ID does not match {id}"
        );
        validate_registration(&registration).map_err(anyhow::Error::msg)?;
        Ok(Self {
            registration,
            package: Arc::new(package),
        })
    }

    pub(crate) async fn register(
        self,
        registry: &ProviderRegistry,
        plugins: Arc<PluginManager>,
        db: &Db,
        demo_only: bool,
    ) {
        register(
            registry,
            plugins,
            db,
            ProviderHooks::Installed(self.package),
            self.registration,
            demo_only,
        )
        .await;
    }
}

async fn register_bundled(
    provider_registry: &ProviderRegistry,
    plugins: Arc<PluginManager>,
    db: &Db,
    hooks: CrateHooks,
    demo_only: bool,
) {
    let body = (hooks.registration)();
    let reg: ProviderRegistration = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("crate provider registration JSON invalid: {e}");
            return;
        }
    };
    if let Err(e) = validate_registration(&reg) {
        tracing::error!(provider = %reg.id, "crate provider registration invalid: {e}");
        return;
    }
    register(
        provider_registry,
        plugins,
        db,
        ProviderHooks::Bundled(hooks),
        reg,
        demo_only,
    )
    .await;
}

async fn register(
    provider_registry: &ProviderRegistry,
    plugins: Arc<PluginManager>,
    db: &Db,
    hooks: ProviderHooks,
    reg: ProviderRegistration,
    demo_only: bool,
) {
    let adapter = Arc::new(CrateAgentProvider::new(
        &reg,
        plugins,
        db.clone(),
        hooks,
        demo_only,
    ));
    let info = ProviderInfo {
        id: reg.id.clone(),
        display_name: reg.display_name.clone(),
        models: if demo_only {
            Vec::new()
        } else {
            reg.models.clone()
        },
        effort_levels: reg.effort_levels.clone(),
        capabilities: effective_capabilities(&reg),
    };
    if reg.id == "mock" {
        provider_registry
            .register_mock(adapter, info, demo_only)
            .await;
    } else {
        provider_registry.register(adapter, info).await;
    }
}

struct CrateAgentProvider {
    provider_id: String,
    plugin_id: String,
    runtime: Arc<PluginProviderRuntime>,
    plugins: Arc<PluginManager>,
    db: Db,
    hooks: ProviderHooks,
    pricing: HashMap<String, (f64, f64)>,
    mid_stream: bool,
    /// Demo-only mode (see [`register_demo_only_provider`]): every turn
    /// but [`DEMO_MODEL_ID`](crate::provider::registry::DEMO_MODEL_ID) in a
    /// demo project is refused.
    demo_only: bool,
}

impl CrateAgentProvider {
    fn new(
        registration: &ProviderRegistration,
        plugins: Arc<PluginManager>,
        db: Db,
        hooks: ProviderHooks,
        demo_only: bool,
    ) -> Self {
        Self {
            provider_id: registration.id.clone(),
            plugin_id: registration.id.clone(),
            runtime: plugins.provider_runtime(),
            plugins,
            db,
            hooks,
            mid_stream: registration.supports_mid_stream_injection,
            pricing: registration
                .pricing
                .iter()
                .map(|(m, p)| (m.clone(), (p.input_usd_per_mtok, p.output_usd_per_mtok)))
                .collect(),
            demo_only,
        }
    }

    fn host_fn(&self) -> peck_plugin_native_host::HostFn {
        let runtime = self.runtime.clone();
        let plugin_id = self.plugin_id.clone();
        let db = self.db.clone();
        let plugins = self.plugins.clone();
        Arc::new(move |name: &str, input: &str| {
            dispatch_crate_host(&runtime, &plugin_id, &db, &plugins, name, input)
        })
    }
}

#[async_trait]
impl AgentProvider for CrateAgentProvider {
    fn id(&self) -> &str {
        &self.provider_id
    }

    fn provider_release(&self) -> Option<(&str, &peck_provider_protocol::Description)> {
        match &self.hooks {
            ProviderHooks::Bundled(_) => None,
            ProviderHooks::Installed(package) => Some((package.version(), &package.description)),
        }
    }
    fn model_price(&self, model_id: &str) -> Option<(f64, f64)> {
        self.pricing.get(model_id).copied()
    }
    /// The crate's `refresh_models` merges settings (`additional_models`,
    /// per-account variants) FRESH on every call so a settings or account
    /// change shows up without a restart; only the CLI discovery probe
    /// inside it is cached (host-side, in `probe_cli_json`).
    async fn dynamic_models(&self) -> Option<Vec<ModelInfo>> {
        let host = self.host_fn();
        let hooks = self.hooks.clone();
        let raw = tokio::task::spawn_blocking(move || hooks.refresh_models(host))
            .await
            .ok()??;
        let models: Vec<ModelInfo> = serde_json::from_value(raw).ok()?;
        if let Err(e) = validate_refresh_models(&models) {
            tracing::warn!(
                plugin = %self.plugin_id,
                "crate provider returned an invalid models catalog: {e}"
            );
            return None;
        }
        Some(models)
    }

    async fn send_message(&self, ctx: SendMessageContext) -> anyhow::Result<()> {
        if self.mid_stream
            && self.runtime.queue_injection(
                &self.plugin_id,
                &ctx.session_id,
                message_payload(&ctx.message),
            )
        {
            return Ok(());
        }

        let session = ctx
            .db
            .get_session(&ctx.session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("session not found: {}", ctx.session_id))?;
        if self.demo_only {
            // Demo-only mode (Mock plugin off): the demo helper in a demo
            // project, nothing else — no backdoor to the other scenarios.
            let scenario = ctx.config.model.strip_prefix("mock:");
            let in_demo = match session.project_id.as_deref() {
                Some(pid) => ctx
                    .db
                    .get_project(pid)
                    .await?
                    .is_some_and(|p| crate::routes::demo_project::is_demo_project(&p)),
                None => false,
            };
            if scenario != Some("demo") || !in_demo {
                anyhow::bail!(
                    "the Mock plugin is off: only the demo project's helper ({}) can run \
                     — install Mock from Settings → Plugins to use other mock models",
                    crate::provider::registry::DEMO_MODEL_ID
                );
            }
        }
        let snapshot = SessionSnapshot {
            folder_path: ctx.config.working_dir.clone(),
            folder_id: session.folder_id.clone(),
            card_id: session.card_id,
            project_id: session.project_id,
            is_worker: ctx.config.is_worker,
            mcp_config_path: ctx.config.mcp_config_path.clone(),
        };
        self.runtime
            .begin_turn(
                &ctx.session_id,
                TurnState {
                    plugin_id: self.plugin_id.clone(),
                    interrupt_frame: self.hooks.interrupt_frame(),
                    stop: AtomicBool::new(false),
                    tool_permissions: Default::default(),
                    retire: AtomicBool::new(false),
                    end_linger: AtomicBool::new(false),
                    lingering: AtomicBool::new(false),
                    linger_signal: Some(LingerSignal {
                        tx: ctx.completion_tx.clone(),
                        run_id: ctx.run_id,
                    }),
                    terminal: std::sync::Mutex::new(None),
                    db: ctx.db.clone(),
                    broadcaster: ctx.broadcaster.clone(),
                    rt: tokio::runtime::Handle::current(),
                    snapshot,
                    injected: std::sync::Mutex::new(std::collections::VecDeque::new()),
                    stdin_q: Default::default(),
                    plugins: Some(self.plugins.clone()),
                },
            )
            .map_err(|e| anyhow::anyhow!(e))?;

        // A user override of this provider's base prompt replaces BOTH the
        // shared working-style rules and the crate's own prompt text; the
        // flag tells the crate (Claude) not to prepend its default too.
        let base_override =
            crate::provider::base_prompt::override_for(&ctx.db, &self.provider_id).await;
        let payload = serde_json::json!({
            "session_id": ctx.session_id,
            "provider_id": self.provider_id,
            "spawn_config": ctx.config,
            "message": message_payload(&ctx.message),
            "conversation_id": ctx.conversation_id.as_ref().map(|h| h.id()),
            "system_prompt": compose_system_prompt(&ctx.config, base_override.as_deref()),
            "base_prompt_overridden": base_override.is_some(),
        });

        let host = self.host_fn();
        let hooks = self.hooks.clone();
        let runtime = self.runtime.clone();
        let session_id = ctx.session_id.clone();
        let db = ctx.db.clone();
        let broadcaster = ctx.broadcaster.clone();
        let completion_tx = ctx.completion_tx.clone();
        let run_id = ctx.run_id;
        tokio::spawn(async move {
            // A dedicated thread, not `spawn_blocking`: a turn is a
            // long-lived cooperative loop (a parked `mock:ask`, a CLI
            // firehose), and tokio's runtime shutdown WAITS on blocking-pool
            // tasks — a still-parked turn would hang every runtime drop
            // (test binaries especially). A detached thread ends at the
            // next stop poll or process exit instead.
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            let spawned = std::thread::Builder::new()
                .name("crate-provider-turn".into())
                .spawn(move || {
                    let _ = done_tx.send(hooks.send(payload, host));
                });
            let result = match spawned {
                Ok(_) => done_rx
                    .await
                    .map_err(|_| "crate provider turn thread panicked".to_string())
                    .and_then(|r| r),
                Err(e) => Err(format!("failed to spawn crate provider turn thread: {e}")),
            };
            runtime.close_tool_permissions(&session_id).await;
            let ended = runtime.end_turn_full(&session_id);
            requeue_untaken(&db, &broadcaster, &session_id, ended.untaken).await;
            let terminal = ended.terminal;
            let (completed, error, error_kind) = match terminal {
                Some(Terminal::Completed) => (true, None, None),
                Some(Terminal::Crashed { reason, kind }) => {
                    // A user-requested interrupt is not a failure: keep the
                    // completion's `error` empty so downstream flows (e.g.
                    // handover) report "cancelled", not "failed".
                    let err = if matches!(kind, CrashKind::Interrupted) {
                        None
                    } else {
                        Some(reason)
                    };
                    (false, err, Some(kind))
                }
                None => {
                    let reason = match result {
                        Err(e) => e,
                        Ok(()) => "crate provider returned without emitting Completed or Crashed"
                            .to_string(),
                    };
                    let error_kind = CrashKind::classify(&reason);
                    emit_event(
                        &db,
                        &broadcaster,
                        &session_id,
                        ProviderEvent::Crashed {
                            reason: reason.clone(),
                            error_kind,
                            exit_code: None,
                            stderr: None,
                        },
                    )
                    .await;
                    let error = (!matches!(error_kind, CrashKind::Interrupted)).then_some(reason);
                    (false, error, Some(error_kind))
                }
            };
            let _ = completion_tx
                .send(ProcessCompletion {
                    session_id,
                    completed,
                    error,
                    run_id,
                    error_kind,
                    turn_end_only: false,
                })
                .await;
        });
        Ok(())
    }

    async fn cancel(&self, session_id: &str) {
        self.runtime.request_stop(session_id);
    }

    async fn interrupt(&self, session_id: &str) {
        self.runtime.interrupt_owned(&self.plugin_id, session_id);
    }

    async fn shutdown_after_turn(&self, session_id: &str) {
        // Let the in-flight turn settle naturally and return at its
        // `result` (one provider.send = one turn); only stop feeding it
        // injected follow-ups. Deliberately NO wall-clock bound: a
        // handover/compaction doc turn legitimately runs past any fixed
        // grace — a 30 s bound here killed every large compaction at
        // 29–30 s — and the trait contract forbids a `Crashed { reason:
        // "interrupted" }` on the way out. Double-start protection lives in
        // the orchestrator's is_running sibling check
        // (`spawn_worker_for_card`), not here.
        self.runtime.retire_turn(session_id);
    }

    async fn finish_after_turn(&self, session_id: &str) {
        // As `shutdown_after_turn`, but the settled run must not linger for
        // background work: the worker is done, and a lingering run would
        // keep `is_running` true and hold back the card's reviewer.
        self.runtime.retire_turn_ending_linger(session_id);
    }

    async fn write_stdin(&self, session_id: &str, text: &str) -> bool {
        self.runtime.write_child_stdin(session_id, text)
    }

    fn supports_mid_stream_injection(&self) -> bool {
        self.mid_stream
    }

    async fn is_lingering(&self, session_id: &str) -> bool {
        self.runtime.is_lingering(session_id)
    }

    async fn is_running(&self, session_id: &str) -> bool {
        // Owner-scoped: the runtime is shared by every provider, so a bare
        // `is_active` would make all of them claim this session's run.
        self.runtime.is_active_for(&self.plugin_id, session_id)
    }

    async fn wait_for_termination(&self, session_id: &str) {
        let wait = async {
            while self.runtime.is_active(session_id) {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        if tokio::time::timeout(std::time::Duration::from_secs(15), wait)
            .await
            .is_err()
        {
            tracing::warn!(session_id, "crate provider wait_for_termination timed out");
            self.runtime.request_stop(session_id);
        }
    }

    async fn cleanup(&self) {}

    async fn shutdown(&self) {
        self.runtime.request_stop_for_plugin(&self.plugin_id);
    }
}

/// Put injected messages the turn never took back on the durable queue, so
/// the completion that follows delivers them as a fresh run instead of
/// dropping them with the turn. Their `user` event was already appended
/// (by the route or the drain that injected them). The injection payload
/// carries attachment bytes but not their ids, so a re-queued message keeps
/// only its text.
async fn requeue_untaken(
    db: &Db,
    broadcaster: &Arc<crate::ws::broadcaster::Broadcaster>,
    session_id: &str,
    untaken: Vec<serde_json::Value>,
) {
    for message in untaken {
        let text = message
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string();
        if message
            .get("attachments")
            .and_then(|a| a.as_array())
            .is_some_and(|a| !a.is_empty())
        {
            tracing::warn!(
                session_id,
                "Re-queuing an untaken injected message without its attachments"
            );
        }
        match db
            .enqueue_message(crate::db::models::NewQueuedMessage {
                session_id: session_id.to_string(),
                text,
                queued_at: chrono::Utc::now().to_rfc3339(),
                user_event_appended: true,
                ..Default::default()
            })
            .await
        {
            Ok(queued) => broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
                event_type: "queue".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({ "action": "set", "id": queued.id }),
            }),
            Err(e) => tracing::error!(
                session_id,
                "Failed to re-queue an untaken injected message: {e}"
            ),
        }
    }
}

// ── Per-provider host-call allow table ─────────────────────────────────────────────
//
// The provider crates (and the signed runners built from them) are trusted
// native code, outside the plugin capability model. This table is defence in
// depth for the host-call surface only: each provider may make exactly the
// host calls its crate uses (`design/plugin-runtime/inventory.md` §5.1
// "Provider group", checked against every `HostFn::*` / `call_json` call
// site in `peck-plugins/<id>/src`). Anything else — and every call from an
// id not listed here — is refused before it reaches a host operation.

/// Calls every provider crate makes: registration, event stream, stop
/// polling, MCP schemas, its own settings and its catalog cache.
const BASE_HOST_CALLS: &[&str] = &[
    "peckboard_register_provider",
    "peckboard_emit_provider_event",
    "peckboard_provider_should_stop",
    "peckboard_provider_get_mcp_config",
    "peckboard_get_plugin_setting",
    "peckboard_store_put",
    "peckboard_store_get",
];

/// Extra calls of one provider, on top of [`BASE_HOST_CALLS`].
fn extra_host_calls(provider_id: &str) -> Option<&'static [&'static str]> {
    Some(match provider_id {
        "claude" => &[
            "peckboard_provider_spawn",
            "peckboard_provider_read_line",
            "peckboard_provider_kill",
            "peckboard_provider_write_stdin",
            "peckboard_provider_take_message",
            "peckboard_provider_write_file",
            "peckboard_provider_account_env",
            "peckboard_provider_list_accounts",
            "peckboard_provider_probe",
        ],
        "codex" => &[
            "peckboard_provider_spawn",
            "peckboard_provider_read_line",
            "peckboard_provider_kill",
            "peckboard_provider_write_file",
            "peckboard_provider_account_env",
            "peckboard_provider_list_accounts",
            "peckboard_provider_probe",
        ],
        "cursor" | "grok" | "kimi" => &[
            "peckboard_provider_spawn",
            "peckboard_provider_read_line",
            "peckboard_provider_kill",
            "peckboard_provider_write_file",
            "peckboard_provider_read_file",
            "peckboard_provider_account_env",
            "peckboard_provider_list_accounts",
            "peckboard_provider_probe",
        ],
        "gemini" => &[
            "peckboard_provider_spawn",
            "peckboard_provider_read_line",
            "peckboard_provider_kill",
            "peckboard_provider_write_file",
            "peckboard_provider_read_file",
            "peckboard_provider_probe",
        ],
        "antigravity" => &[
            "peckboard_provider_spawn",
            "peckboard_provider_read_line",
            "peckboard_provider_kill",
            "peckboard_provider_write_stdin",
            // ACP tool approvals (`protocol.rs`), native host only.
            "peckboard_provider_request_permission",
            "peckboard_provider_permission_status",
            "peckboard_provider_cancel_permission",
            // Model-probe cache: a signed runner's call is answered by the
            // runner bridge (`packaged_provider.rs`) before it gets here;
            // the bundled crate's call falls through to "unknown host
            // function", which it ignores.
            "peckboard_provider_antigravity_probe_cache_get",
            "peckboard_provider_antigravity_probe_cache_put",
        ],
        "ollama" => &[
            "peckboard_http_request",
            "peckboard_provider_invoke_mcp",
            "peckboard_provider_list_accounts",
            "peckboard_provider_probe",
        ],
        "openai-compat" => &["peckboard_http_request", "peckboard_provider_invoke_mcp"],
        "mock" => &[
            "peckboard_provider_spawn",
            "peckboard_provider_read_line",
            "peckboard_provider_kill",
            "peckboard_provider_read_stdin",
            "peckboard_provider_invoke_mcp",
        ],
        _ => return None,
    })
}

/// Whether `provider_id` may make host call `name` (see the table above).
fn host_call_allowed(provider_id: &str, name: &str) -> bool {
    extra_host_calls(provider_id)
        .is_some_and(|extra| BASE_HOST_CALLS.contains(&name) || extra.contains(&name))
}

fn dispatch_crate_host(
    runtime: &PluginProviderRuntime,
    plugin_id: &str,
    db: &Db,
    plugins: &PluginManager,
    name: &str,
    input: &str,
) -> String {
    if !host_call_allowed(plugin_id, name) {
        tracing::warn!(
            provider = plugin_id,
            host_call = name,
            "provider host call refused: not in the provider's allow table"
        );
        return serde_json::json!({
            "error": format!("host function {name} is not allowed for provider {plugin_id}")
        })
        .to_string();
    }
    match name {
        "peckboard_register_provider" => serde_json::json!({ "ok": true }).to_string(),
        "peckboard_emit_provider_event" => runtime.emit_from_plugin(plugin_id, input),
        "peckboard_provider_should_stop" => runtime.should_stop_json(plugin_id, input),
        "peckboard_provider_request_permission" => {
            runtime.request_permission_json(plugin_id, input)
        }
        "peckboard_provider_permission_status" => runtime.permission_status_json(plugin_id, input),
        "peckboard_provider_cancel_permission" => runtime.cancel_permission_json(plugin_id, input),
        "peckboard_provider_take_message" => runtime.take_message_json(plugin_id, input),
        "peckboard_provider_get_mcp_config" => runtime.get_mcp_config_json(plugin_id, input),
        "peckboard_provider_account_env" => runtime.account_env_json(plugin_id, input),
        "peckboard_provider_write_file" => runtime.write_file_json(plugin_id, input),
        "peckboard_provider_read_file" => runtime.read_file_json(plugin_id, input),
        "peckboard_provider_spawn" => runtime.spawn_json(plugin_id, input),
        "peckboard_provider_read_line" => runtime.read_line_json(plugin_id, input),
        "peckboard_provider_write_stdin" => runtime.write_stdin_json(plugin_id, input),
        "peckboard_provider_read_stdin" => runtime.take_stdin_json(plugin_id, input),
        "peckboard_provider_kill" => runtime.kill_json(plugin_id, input),
        "peckboard_provider_probe" => probe_cli_json(input),
        "peckboard_provider_list_accounts" => list_accounts_json(db, plugin_id),
        "peckboard_provider_invoke_mcp" => runtime.invoke_mcp_json(plugin_id, input),
        "peckboard_get_plugin_setting" => get_plugin_setting_impl(db, plugin_id, input),
        // Trusted first-party crates get the full ollama-on-CPU window
        // (an in-flight chat completion can legitimately run for an hour).
        // Component plugins never reach this path: their requests go
        // through the runtime's guarded `http` import, bounded by the call.
        "peckboard_http_request" => http_request_impl(input, 3600),
        "peckboard_store_put" => {
            store_put_impl(db, plugin_id, input, plugins.live_host().as_deref())
        }
        "peckboard_store_get" => store_get_impl(db, plugin_id, input),
        "peckboard_store_list" => store_list_impl(db, plugin_id, input),
        "peckboard_store_delete" => {
            store_delete_impl(db, plugin_id, input, plugins.live_host().as_deref())
        }
        other => {
            serde_json::json!({ "error": format!("unknown host function {other}") }).to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dispatch `name` for `provider` with an empty request. Every listed
    /// operation rejects `{}` (no `session_id`) or answers it without side
    /// effects, so a reply that is not the refusal proves the call got past
    /// the allow table to its host operation.
    fn call(provider: &str, name: &str) -> serde_json::Value {
        let runtime = PluginProviderRuntime::new();
        // One migrated in-memory database per test thread, not per call.
        thread_local!(static DB: Db = Db::in_memory().unwrap());
        let db = DB.with(Db::clone);
        let plugins = PluginManager::empty();
        let out = dispatch_crate_host(&runtime, provider, &db, &plugins, name, "{}");
        serde_json::from_str(&out).expect("host reply is JSON")
    }

    fn refused(reply: &serde_json::Value) -> bool {
        reply["error"]
            .as_str()
            .is_some_and(|e| e.contains("is not allowed for provider"))
    }

    fn assert_table(provider: &str, listed: &str, unlisted: &str) {
        assert!(host_call_allowed(provider, listed), "{provider}: {listed}");
        let reply = call(provider, listed);
        assert!(
            !refused(&reply),
            "{provider}: listed {listed} was refused: {reply}"
        );
        assert!(
            !host_call_allowed(provider, unlisted),
            "{provider}: {unlisted}"
        );
        let reply = call(provider, unlisted);
        assert!(
            refused(&reply),
            "{provider}: unlisted {unlisted} was not refused: {reply}"
        );
    }

    #[test]
    fn claude_host_call_table() {
        assert_table(
            "claude",
            "peckboard_provider_take_message",
            "peckboard_http_request",
        );
    }

    #[test]
    fn codex_host_call_table() {
        assert_table(
            "codex",
            "peckboard_provider_account_env",
            "peckboard_provider_take_message",
        );
    }

    #[test]
    fn cursor_host_call_table() {
        assert_table(
            "cursor",
            "peckboard_provider_read_file",
            "peckboard_provider_write_stdin",
        );
    }

    #[test]
    fn gemini_host_call_table() {
        assert_table(
            "gemini",
            "peckboard_provider_read_file",
            "peckboard_provider_account_env",
        );
    }

    #[test]
    fn grok_host_call_table() {
        assert_table(
            "grok",
            "peckboard_provider_account_env",
            "peckboard_provider_invoke_mcp",
        );
    }

    #[test]
    fn kimi_host_call_table() {
        assert_table(
            "kimi",
            "peckboard_provider_write_file",
            "peckboard_provider_read_stdin",
        );
    }

    #[test]
    fn antigravity_host_call_table() {
        assert_table(
            "antigravity",
            "peckboard_provider_permission_status",
            "peckboard_provider_probe",
        );
    }

    #[test]
    fn ollama_host_call_table() {
        assert_table(
            "ollama",
            "peckboard_provider_invoke_mcp",
            "peckboard_provider_spawn",
        );
    }

    #[test]
    fn openai_compat_host_call_table() {
        assert_table(
            "openai-compat",
            "peckboard_provider_invoke_mcp",
            "peckboard_provider_probe",
        );
    }

    #[test]
    fn mock_host_call_table() {
        assert_table(
            "mock",
            "peckboard_provider_read_stdin",
            "peckboard_provider_account_env",
        );
    }

    /// Every host call name the dispatcher knows, plus the removed
    /// `peckboard_provider_get_session`.
    const KNOWN_HOST_CALLS: &[&str] = &[
        "peckboard_register_provider",
        "peckboard_emit_provider_event",
        "peckboard_provider_should_stop",
        "peckboard_provider_request_permission",
        "peckboard_provider_permission_status",
        "peckboard_provider_cancel_permission",
        "peckboard_provider_take_message",
        "peckboard_provider_get_session",
        "peckboard_provider_get_mcp_config",
        "peckboard_provider_account_env",
        "peckboard_provider_write_file",
        "peckboard_provider_read_file",
        "peckboard_provider_spawn",
        "peckboard_provider_read_line",
        "peckboard_provider_write_stdin",
        "peckboard_provider_read_stdin",
        "peckboard_provider_kill",
        "peckboard_provider_probe",
        "peckboard_provider_list_accounts",
        "peckboard_provider_invoke_mcp",
        "peckboard_provider_antigravity_probe_cache_get",
        "peckboard_provider_antigravity_probe_cache_put",
        "peckboard_get_plugin_setting",
        "peckboard_http_request",
        "peckboard_store_put",
        "peckboard_store_get",
        "peckboard_store_list",
        "peckboard_store_delete",
        "peckboard_exec",
    ];

    /// Pin `provider`'s whole row: exactly `used` (the host calls its crate
    /// makes, from its `HostFn` / `call_json` call sites) is allowed, every
    /// other known call is refused.
    fn assert_row(provider: &str, used: &[&str]) {
        for name in KNOWN_HOST_CALLS {
            assert_eq!(
                host_call_allowed(provider, name),
                used.contains(name),
                "{provider}: {name}"
            );
        }
        for name in used {
            assert!(KNOWN_HOST_CALLS.contains(name), "{provider}: {name}");
        }
    }

    /// `peck-plugins/claude/src` (`send.rs`, `settings.rs`,
    /// `catalog_cache.rs`): no `read_file`, `read_stdin`, `invoke_mcp`,
    /// `http_request` or `store_list` / `store_delete`.
    #[test]
    fn claude_row_matches_the_crate() {
        assert_row(
            "claude",
            &[
                "peckboard_register_provider",
                "peckboard_emit_provider_event",
                "peckboard_provider_should_stop",
                "peckboard_provider_get_mcp_config",
                "peckboard_get_plugin_setting",
                "peckboard_store_put",
                "peckboard_store_get",
                "peckboard_provider_spawn",
                "peckboard_provider_read_line",
                "peckboard_provider_kill",
                "peckboard_provider_write_stdin",
                "peckboard_provider_take_message",
                "peckboard_provider_write_file",
                "peckboard_provider_account_env",
                "peckboard_provider_list_accounts",
                "peckboard_provider_probe",
            ],
        );
    }

    /// `peck-plugins/codex/src` (`send.rs`, `settings.rs`,
    /// `catalog_cache.rs`): like Claude without `write_stdin` and
    /// `take_message` (one `codex exec` per turn).
    #[test]
    fn codex_row_matches_the_crate() {
        assert_row(
            "codex",
            &[
                "peckboard_register_provider",
                "peckboard_emit_provider_event",
                "peckboard_provider_should_stop",
                "peckboard_provider_get_mcp_config",
                "peckboard_get_plugin_setting",
                "peckboard_store_put",
                "peckboard_store_get",
                "peckboard_provider_spawn",
                "peckboard_provider_read_line",
                "peckboard_provider_kill",
                "peckboard_provider_write_file",
                "peckboard_provider_account_env",
                "peckboard_provider_list_accounts",
                "peckboard_provider_probe",
            ],
        );
    }

    /// `peck-plugins/antigravity/src` (`host.rs` macro, `protocol.rs`
    /// permission calls, `lib.rs` probe cache): no accounts, probe or files.
    #[test]
    fn antigravity_row_matches_the_crate() {
        assert_row(
            "antigravity",
            &[
                "peckboard_register_provider",
                "peckboard_emit_provider_event",
                "peckboard_provider_should_stop",
                "peckboard_provider_get_mcp_config",
                "peckboard_get_plugin_setting",
                "peckboard_store_put",
                "peckboard_store_get",
                "peckboard_provider_spawn",
                "peckboard_provider_read_line",
                "peckboard_provider_kill",
                "peckboard_provider_write_stdin",
                "peckboard_provider_request_permission",
                "peckboard_provider_permission_status",
                "peckboard_provider_cancel_permission",
                "peckboard_provider_antigravity_probe_cache_get",
                "peckboard_provider_antigravity_probe_cache_put",
            ],
        );
    }

    /// Ids outside the table get nothing, not even the base calls, and the
    /// calls no provider crate makes stay closed for every provider.
    #[test]
    fn unknown_providers_and_unused_calls_are_refused() {
        assert!(refused(&call("third-party", "peckboard_register_provider")));
        for provider in crate::plugin::crates::CRATE_PLUGIN_IDS
            .iter()
            .filter(|id| crate::plugin::crates::is_crate_provider_id(id))
        {
            assert!(
                extra_host_calls(provider).is_some(),
                "{provider} has no allow-table row"
            );
            for unused in [
                "peckboard_store_list",
                "peckboard_store_delete",
                "peckboard_provider_get_session",
                "peckboard_exec",
            ] {
                assert!(
                    refused(&call(provider, unused)),
                    "{provider}: {unused} must be refused"
                );
            }
        }
    }
}

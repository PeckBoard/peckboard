use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

use super::{PluginProviderRuntime, TurnState, error_json};
use crate::db::{events::insert_event_next_seq, models::Event};
use crate::ws::broadcaster::WsEvent;

const TTL: Duration = Duration::from_secs(120);
const MAX_DETAILS_BYTES: usize = 8_192;
const MAX_PENDING: usize = 16;
pub(crate) const REQUESTED: &str = "tool-permission-requested";
pub(crate) const RESOLVED: &str = "tool-permission-resolved";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ToolPermissionDecision {
    Approve,
    Deny,
}

impl ToolPermissionDecision {
    fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
        }
    }
}

#[derive(Default)]
pub(crate) struct ToolPermissions {
    closed: bool,
    requests: HashMap<String, PendingPermission>,
}

struct PendingPermission {
    expires_at: Instant,
    choice: Option<PermissionChoice>,
}

struct PermissionChoice {
    decision: ToolPermissionDecision,
    user_id: String,
}

#[derive(Deserialize)]
struct Request {
    session_id: String,
    title: String,
    details: String,
}

#[derive(Deserialize)]
struct RequestKey {
    session_id: String,
    request_id: String,
}

impl PluginProviderRuntime {
    fn permission_turn(&self, plugin_id: &str, session_id: &str) -> Result<Arc<TurnState>, String> {
        if plugin_id != "antigravity" {
            return Err("tool approvals are unavailable for this provider".into());
        }
        self.owned_turn(plugin_id, session_id)
    }

    pub(crate) fn request_permission_json(&self, plugin_id: &str, input: &str) -> String {
        respond((|| {
            let request: Request = serde_json::from_str(input).map_err(|e| e.to_string())?;
            if request.title.trim().is_empty()
                || request.title.len() > 512
                || request.details.len() > MAX_DETAILS_BYTES
            {
                return Err("tool permission request exceeds display limits".into());
            }
            let turn = self.permission_turn(plugin_id, &request.session_id)?;
            turn.rt.block_on(async {
                let mut permissions = turn.tool_permissions.lock().await;
                if permissions.closed
                    || turn.stop.load(Ordering::SeqCst)
                    || permissions.requests.len() >= MAX_PENDING
                {
                    return Err("tool approval is unavailable for this turn".into());
                }
                let request_id = Uuid::new_v4().to_string();
                let expires_at = Instant::now() + TTL;
                let expires_at_utc =
                    chrono::Utc::now() + chrono::Duration::seconds(TTL.as_secs() as i64);
                append(
                    &turn,
                    &request.session_id,
                    REQUESTED,
                    json!({
                        "request_id": request_id,
                        "title": request.title,
                        "details": request.details,
                        "expires_at": expires_at_utc.to_rfc3339(),
                    }),
                )
                .await?;
                permissions.requests.insert(
                    request_id.clone(),
                    PendingPermission {
                        expires_at,
                        choice: None,
                    },
                );
                Ok(json!({ "request_id": request_id }))
            })
        })())
    }

    pub(crate) fn permission_status_json(&self, plugin_id: &str, input: &str) -> String {
        respond((|| {
            let key: RequestKey = serde_json::from_str(input).map_err(|e| e.to_string())?;
            let turn = self.permission_turn(plugin_id, &key.session_id)?;
            turn.rt.block_on(async {
                let mut permissions = turn.tool_permissions.lock().await;
                let Some(request) = permissions.requests.get(&key.request_id) else {
                    return Ok(json!({ "status": "expired" }));
                };
                let status =
                    if turn.stop.load(Ordering::SeqCst) || Instant::now() >= request.expires_at {
                        expire(&turn, &key.session_id, &key.request_id).await;
                        "expired"
                    } else if let Some(choice) = &request.choice {
                        record_choice(&turn, &key, request.expires_at, choice).await?
                    } else {
                        return Ok(json!({ "status": "pending" }));
                    };
                permissions.requests.remove(&key.request_id);
                Ok(json!({ "status": status }))
            })
        })())
    }

    pub(crate) fn cancel_permission_json(&self, plugin_id: &str, input: &str) -> String {
        respond((|| {
            let key: RequestKey = serde_json::from_str(input).map_err(|e| e.to_string())?;
            let turn = self.permission_turn(plugin_id, &key.session_id)?;
            turn.rt.block_on(async {
                let mut permissions = turn.tool_permissions.lock().await;
                if permissions.requests.remove(&key.request_id).is_some() {
                    expire(&turn, &key.session_id, &key.request_id).await;
                }
                Ok(json!({ "ok": true }))
            })
        })())
    }

    /// Called only from the authenticated session action, which checks the actor's ownership.
    pub(crate) async fn decide_tool_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: ToolPermissionDecision,
        user_id: &str,
    ) -> bool {
        let Ok(turn) = self.permission_turn("antigravity", session_id) else {
            return false;
        };
        let mut permissions = turn.tool_permissions.lock().await;
        if permissions.closed || turn.stop.load(Ordering::SeqCst) {
            return false;
        }
        let Some(request) = permissions.requests.get_mut(request_id) else {
            return false;
        };
        if request.choice.is_some() || Instant::now() >= request.expires_at {
            return false;
        }
        // Commit the transcript resolution only when the provider consumes
        // the choice. Stop or expiry can win before that happens.
        request.choice = Some(PermissionChoice {
            decision,
            user_id: user_id.to_owned(),
        });
        true
    }

    pub(crate) async fn close_tool_permissions(&self, session_id: &str) {
        let Ok(turn) = self.permission_turn("antigravity", session_id) else {
            return;
        };
        let mut permissions = turn.tool_permissions.lock().await;
        permissions.closed = true;
        for (request_id, _) in permissions.requests.drain() {
            expire(&turn, session_id, &request_id).await;
        }
    }
}

fn respond(result: Result<Value, String>) -> String {
    match result {
        Ok(value) => value.to_string(),
        Err(error) => error_json(error),
    }
}

async fn record_choice(
    turn: &Arc<TurnState>,
    key: &RequestKey,
    expires_at: Instant,
    choice: &PermissionChoice,
) -> Result<&'static str, String> {
    let session_id = key.session_id.clone();
    let request_id = key.request_id.clone();
    let user_id = choice.user_id.clone();
    let decision = choice.decision.as_str();
    let active_turn = Arc::clone(turn);
    let (status, event, data) = turn
        .db
        .with_conn(move |conn| {
            // The writer can be busy when the provider polls. Settle the
            // request only after acquiring it, while the choice is still valid.
            let status = if active_turn.stop.load(Ordering::SeqCst) || Instant::now() >= expires_at
            {
                "expired"
            } else {
                decision
            };
            let mut data = json!({ "request_id": request_id, "decision": status });
            if status != "expired" {
                data["resolved_by"] = json!(user_id);
            }
            let event = insert_event_next_seq(conn, &session_id, RESOLVED, &data.to_string())?;
            Ok((status, event, data))
        })
        .await
        .map_err(|error| error.to_string())?;
    broadcast(turn, event, data);
    Ok(status)
}
async fn expire(turn: &TurnState, session_id: &str, request_id: &str) {
    if let Err(error) = append(
        turn,
        session_id,
        RESOLVED,
        json!({ "request_id": request_id, "decision": "expired" }),
    )
    .await
    {
        tracing::warn!(session_id, %request_id, %error, "Could not save expired tool approval");
    }
}

async fn append(turn: &TurnState, session_id: &str, kind: &str, data: Value) -> Result<(), String> {
    let event = turn
        .db
        .append_event(session_id, kind, data.clone())
        .await
        .map_err(|error| error.to_string())?;
    broadcast(turn, event, data);
    Ok(())
}

fn broadcast(turn: &TurnState, event: Event, data: Value) {
    turn.broadcaster.broadcast(WsEvent {
        session_id: event.session_id,
        event_type: "event".into(),
        data: json!({ "id": event.id, "seq": event.seq, "ts": event.ts, "kind": event.kind, "data": data }),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::middleware::tests::{seed_session, test_state};
    use crate::provider::plugin_provider::SessionSnapshot;
    use std::sync::atomic::AtomicBool;

    async fn approval(
        expires_at: Instant,
    ) -> (
        tempfile::TempDir,
        std::sync::Arc<crate::state::AppState>,
        std::sync::Arc<PluginProviderRuntime>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        seed_session(&state, "s1", Some("u1"), None).await;
        let runtime = state.plugins.provider_runtime();
        let mut permissions = ToolPermissions::default();
        permissions.requests.insert(
            "request".into(),
            PendingPermission {
                expires_at,
                choice: Some(PermissionChoice {
                    decision: ToolPermissionDecision::Approve,
                    user_id: "u1".into(),
                }),
            },
        );
        runtime
            .begin_turn(
                "s1",
                TurnState {
                    plugin_id: "antigravity".into(),
                    interrupt_frame: None,
                    stop: AtomicBool::new(false),
                    tool_permissions: tokio::sync::Mutex::new(permissions),
                    retire: AtomicBool::new(false),
                    end_linger: AtomicBool::new(false),
                    lingering: AtomicBool::new(false),
                    linger_signal: None,
                    terminal: Default::default(),
                    db: state.db.clone(),
                    broadcaster: state.broadcaster.clone(),
                    rt: tokio::runtime::Handle::current(),
                    snapshot: SessionSnapshot {
                        folder_path: dir.path().to_string_lossy().into_owned(),
                        folder_id: "folder".into(),
                        card_id: None,
                        project_id: None,
                        is_worker: false,
                        mcp_config_path: None,
                    },
                    injected: Default::default(),
                    stdin_q: Default::default(),
                    plugins: None,
                },
            )
            .unwrap();
        (dir, state, runtime)
    }

    fn poll(runtime: &PluginProviderRuntime) -> Value {
        let reply = runtime.permission_status_json(
            "antigravity",
            r#"{"session_id":"s1","request_id":"request"}"#,
        );
        serde_json::from_str(&reply).unwrap()
    }

    #[tokio::test]
    async fn an_approval_cannot_be_consumed_after_its_request_expires() {
        let (_dir, state, runtime) = approval(Instant::now() - Duration::from_secs(1)).await;

        let response = tokio::task::spawn_blocking(move || poll(&runtime))
            .await
            .unwrap();
        assert_eq!(response["status"], "expired");
        let events = state.db.list_events_by_session("s1", None).await.unwrap();
        let resolution = events.iter().find(|event| event.kind == RESOLVED).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&resolution.data).unwrap()["decision"],
            "expired"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn approval_rechecks_expiry_after_waiting_for_sqlite() {
        let (_dir, state, runtime) = approval(Instant::now() + TTL).await;
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let db = state.db.clone();
        let lock = tokio::spawn(async move {
            db.with_conn(move |_| {
                let _ = ready_tx.send(());
                release_rx.recv_timeout(Duration::from_secs(20))?;
                Ok(())
            })
            .await
        });
        ready_rx.await.unwrap();

        let turn = runtime.turn("s1").unwrap();
        let key = RequestKey {
            session_id: "s1".into(),
            request_id: "request".into(),
        };
        let choice = PermissionChoice {
            decision: ToolPermissionDecision::Approve,
            user_id: "u1".into(),
        };
        let permission = record_choice(&turn, &key, Instant::now() + TTL, &choice);
        tokio::pin!(permission);
        // Start the settlement and suspend it at the held writer.
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(permission.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        tokio::time::advance(TTL).await;
        release_tx.send(()).unwrap();
        lock.await.unwrap().unwrap();

        assert_eq!(permission.await.unwrap(), "expired");
    }
}

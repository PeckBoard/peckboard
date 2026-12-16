use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::db::Db;
use crate::plugin::manager::PluginManager;
use crate::provider::message::UserMessage;
use crate::provider::resume::ResumeHandle;
use crate::provider::stream::{CrashKind, ModelInfo, ProviderEvent, SpawnConfig};
use crate::ws::broadcaster::{Broadcaster, WsEvent};

/// Monotonic counter behind [`next_run_id`] / [`current_run_id`].
static RUN_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Allocate the id of a new agent run (one dispatch through
/// `SessionManager::send_message_locked`). Globally monotonic across
/// sessions, so ids are also a total order over dispatches.
pub fn next_run_id() -> u64 {
    RUN_ID.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
}

/// The current high-water mark: every run dispatched so far has an id
/// STRICTLY LESS than this, every future run an id greater or equal.
///
/// [`crate::handover::begin_handover`] snapshots it before dispatching the
/// doc-generation turn and stores it on the session, so the completion
/// listener can tell that turn's completion (`run_id >= watermark`) from a
/// completion left over from a run that started earlier — e.g. the idle
/// reaper recycling the previous child — and only finalize on the former.
pub fn current_run_id() -> u64 {
    RUN_ID.load(std::sync::atomic::Ordering::SeqCst)
}

/// Notification sent when an agent run finishes streaming.
///
/// Delivered to the dispatcher's completion channel so the worker
/// orchestrator can react (e.g. advance a card) outside the streaming
/// task itself.
pub struct ProcessCompletion {
    pub session_id: String,
    pub completed: bool,
    /// Provider-reported error text when the run's final turn failed
    /// (e.g. "Failed to authenticate. API Error: 401 …" from an expired
    /// login). `None` for clean completions and for providers that don't
    /// surface per-turn errors. The completion listener threads it into
    /// `abort_handover` so a failed compaction/handover shows the user
    /// WHY it was rolled back.
    pub error: Option<String>,
    /// Classification of `error` — the same taxonomy the `Crashed` event
    /// carries, so a listener can tell an expired login from a rate limit
    /// without re-parsing the text. `None` whenever `error` is `None`; a
    /// provider that reports an error it cannot classify sends
    /// `Some(CrashKind::Unknown)`.
    pub error_kind: Option<CrashKind>,
    /// Id of the run this completion reports on — the [`next_run_id`] value
    /// of the LAST dispatch delivered to the finished run (for a provider
    /// that keeps one long-lived child across turns, that's the last turn
    /// written to it, not the one that spawned it).
    ///
    /// Ties a completion to a dispatch: a completion whose `run_id` predates
    /// a handover's watermark reports on an older run and must not be
    /// mistaken for the handover's doc-generation turn.
    pub run_id: u64,
    /// `true` when this completion does NOT mean the process/run ended —
    /// it's a lightweight turn-end signal a mid-stream provider (Claude)
    /// sends after an ordinary turn's `result` when the durable queue has
    /// a message waiting, specifically so the completion listener drains
    /// it without waiting for the long-lived child to exit (idle reap or
    /// recycle). The listener must treat this as drain-only: no handover
    /// finalize, no worker bookkeeping, no auto-compact, no subagent
    /// report — just `drain_queue_for_session` — since the run this
    /// `session_id` maps to is still alive and still owns its child.
    pub turn_end_only: bool,
}

/// Context handed to an `AgentProvider` when a new run is requested.
///
/// The dispatcher resolves the working directory, the (optional) resume
/// `conversation_id`, and the completion channel so individual providers
/// don't need to repeat that bookkeeping.
pub struct SendMessageContext {
    pub session_id: String,
    pub message: UserMessage,
    pub db: Db,
    pub broadcaster: Arc<Broadcaster>,
    pub config: SpawnConfig,
    /// The conversation this turn resumes, when one survives — already
    /// proven to belong to this provider+account (see [`ResumeHandle`]).
    /// `None` means start cold.
    pub conversation_id: Option<ResumeHandle>,
    /// Id allocated for this dispatch by `SessionManager` — providers copy
    /// it into the [`ProcessCompletion`] they emit for it. See
    /// [`ProcessCompletion::run_id`].
    pub run_id: u64,
    pub completion_tx: mpsc::Sender<ProcessCompletion>,
    /// Plugin host for this dispatch. Used by crate providers to run MCP
    /// tools during a turn (`peckboard_provider_invoke_mcp`). Empty unless
    /// the dispatching `SessionManager` was built with `with_plugins`.
    pub plugins: Arc<PluginManager>,
}

/// An agent provider runs agent sessions of one kind (a CLI plugin, a mock,
/// a future cloud-hosted agent, etc.) and translates their output into the
/// unified `ProviderEvent` stream that the rest of Peckboard consumes.
///
/// Providers are stored as `Arc<dyn AgentProvider>` in `ProviderRegistry`
/// and looked up by `id()` (the prefix in model strings like `claude:opus`).
///
/// All methods take `&self` — providers track per-session state internally
/// via interior mutability (e.g. `Arc<Mutex<HashMap<...>>>`).
#[async_trait]
pub trait AgentProvider: Send + Sync + 'static {
    /// Stable identifier (e.g. `"claude"`, `"mock"`). Used as the prefix in
    /// fully-qualified model IDs like `"claude:claude-opus-4-7"`.
    fn id(&self) -> &str;

    /// Signed first-party provider package version and its discovered metadata.
    fn provider_release(&self) -> Option<(&str, &peck_provider_protocol::Description)> {
        None
    }

    /// Settings-derived model catalog that overrides the static list
    /// registered with the provider in `ProviderInfo`.
    ///
    /// Default `None` ⇒ the registry serves the static list captured at
    /// init. A provider whose model set depends on runtime settings — the
    /// Ollama provider, where the user can register extra models by name —
    /// returns `Some(models)` so `/api/models` reflects a settings change
    /// without a restart. Called only on the read-only catalog path (the
    /// `/api/models` route and the MCP `list_models` tool), never on the
    /// dispatch hot path, so a DB read here is fine.
    async fn dynamic_models(&self) -> Option<Vec<ModelInfo>> {
        None
    }

    /// Whether this provider has usable auth right now, for the model
    /// picker's "not configured" hint. `Some(true)` = a stored account or
    /// detected host-level credential exists; `Some(false)` = neither was
    /// found (the UI warns, but never blocks — detection is best-effort,
    /// e.g. a macOS keychain login is invisible here); `None` = not
    /// applicable / unknown (local providers, plugins), no hint shown.
    /// Read-only catalog path only, like [`Self::dynamic_models`].
    async fn auth_configured(&self) -> Option<bool> {
        None
    }

    /// Published price of `model_id` in USD per million tokens as
    /// `(input, output)`, as defined by this provider. `None` means the
    /// provider carries no price for the model — callers must treat that as
    /// unknown, NOT free. Local providers that bill nothing return
    /// `Some((0.0, 0.0))`. Lets callers rank a provider's models by price
    /// (see `ProviderRegistry::cheapest_model`) without hardcoding model
    /// names outside the provider.
    fn model_price(&self, _model_id: &str) -> Option<(f64, f64)> {
        None
    }
    /// Begin an agent run for `ctx.session_id`. Returning Ok means the run
    /// has been scheduled; the actual streaming happens in a background
    /// task. Errors should be returned synchronously (e.g. spawn failure).
    async fn send_message(&self, ctx: SendMessageContext) -> anyhow::Result<()>;

    /// Cancel any in-flight run for `session_id`. Typically a hard kill.
    async fn cancel(&self, session_id: &str);

    /// Request a graceful exit for `session_id` once its current turn
    /// finishes. The caller does NOT block on completion.
    ///
    /// The contract: after `shutdown_after_turn` returns, the provider
    /// guarantees that any in-flight tool response can still reach the
    /// agent, the agent can emit any post-tool assistant text and a
    /// final `result` event, AND no `Crashed { reason: "interrupted" }`
    /// event will be appended on the way out. Providers whose runs are
    /// per-turn tasks that self-terminate on completion (mock, ollama)
    /// satisfy this contract trivially and can keep the default no-op.
    /// Providers that own a long-lived child (Claude CLI in stream-json
    /// mode) must arrange to close the child's stdin AFTER the current
    /// turn's `result` has been observed, so the child sees EOF and
    /// exits naturally.
    ///
    /// This is the *correct* way for the MCP terminal-step tools
    /// (`finish_card`, `complete_step`, `wont_do_card`) to stop a
    /// worker once its card has transitioned — using `cancel` there
    /// races the tool response and surfaces as a worker crash in the
    /// UI even though the transition itself succeeded.
    async fn shutdown_after_turn(&self, _session_id: &str) {}

    /// [`Self::shutdown_after_turn`] for a worker whose card the MCP
    /// terminal-step tools already transitioned: the same graceful turn end,
    /// and the run must then exit rather than linger for background work
    /// (nothing will resume it, and a lingering run still reports
    /// `is_running`, which blocks the card's next worker). Default: the
    /// plain graceful shutdown, for providers that never linger.
    async fn finish_after_turn(&self, session_id: &str) {
        self.shutdown_after_turn(session_id).await;
    }

    /// Stop the in-flight run for `session_id`. Implementations MUST actually
    /// terminate the run (kill the process / abort the task) — there is no
    /// "soft interrupt" path because the Claude CLI in stream-json mode does
    /// not respond to stdin signals. The difference from `cancel` is purely
    /// reporting: the route handler appends an `interrupt` event so the UI
    /// distinguishes a user interrupt from other cancellations.
    async fn interrupt(&self, session_id: &str);

    /// Deliver text to the run's input channel (e.g. an answer to a
    /// `ControlRequest`). Returns true if delivery was attempted.
    async fn write_stdin(&self, session_id: &str, text: &str) -> bool;

    /// Whether a run is currently in flight for this session.
    async fn is_running(&self, session_id: &str) -> bool;

    /// Whether the run for `session_id` has settled its turn and is only
    /// keeping its child alive for background work (Claude's in-process
    /// background subagents). Such a run still reports `is_running`, but
    /// dispatch treats it as idle: a new message is injected into the live
    /// child as its next turn instead of waiting in the durable queue until
    /// the background work ends. Only meaningful for providers with
    /// `supports_mid_stream_injection`. Default: `false`.
    async fn is_lingering(&self, _session_id: &str) -> bool {
        false
    }

    /// Block until any background run for `session_id` has fully wound down
    /// — including emitting any synthetic agent-end / Crashed event from the
    /// cancel path. Returns immediately if no run is tracked.
    ///
    /// Callers that wipe persistent state after cancelling (e.g. the
    /// `/clear` route) must call this between `cancel` and the wipe;
    /// otherwise the synthetic Crashed event lands AFTER the wipe and
    /// resurrects an "Agent crashed (interrupted)" line that the user
    /// just tried to delete.
    ///
    /// Default implementation: return immediately. Providers that own a
    /// background streaming task override this to poll their per-session
    /// tracking until the entry disappears.
    async fn wait_for_termination(&self, _session_id: &str) {}

    /// Whether `send_message` is safe to call again while a turn is
    /// already in flight.
    ///
    /// `true` ⇒ a second `send_message` mid-turn is consumed by the
    /// same long-lived run (e.g. the Claude CLI in stream-json mode
    /// buffers user envelopes on stdin and consumes them after the
    /// current `result`). The SessionManager dispatches such messages
    /// straight through, without a DB-level queue.
    ///
    /// `false` ⇒ the provider would spawn a parallel run, so the
    /// SessionManager falls back to persisting the message in the
    /// `queued_messages` table and draining it on completion. This
    /// is the mock provider's contract, and the contract callers
    /// expect for any future provider that can only handle one turn
    /// at a time.
    ///
    /// Default: `false` — the safe assumption is "treat this like a
    /// per-turn batch process unless the provider explicitly opts
    /// in." Override to `true` only when concurrent dispatch is the
    /// intended fast path.
    fn supports_mid_stream_injection(&self) -> bool {
        false
    }

    /// Drop any stale per-session state (e.g. exited processes).
    async fn cleanup(&self);

    /// Tear down all in-flight runs. Called on graceful shutdown.
    async fn shutdown(&self);
}

/// Stamp `ownerModel` — the session's full model id, provider prefix and
/// `@account` suffix intact — onto an event carrying a conversationId, so a
/// later reader can tell whose conversation it is. Leaves the payload
/// untouched when the session has no model set (a legacy row running the
/// app default); an unstamped event is simply not resumable from the event
/// log, which is the safe direction.
async fn stamp_owner_model(
    mut data: serde_json::Value,
    db: &Db,
    session_id: &str,
) -> serde_json::Value {
    let Ok(Some(session)) = db.get_session(session_id).await else {
        return data;
    };
    if let (Some(model), Some(obj)) = (session.model.as_deref(), data.as_object_mut()) {
        obj.insert("ownerModel".into(), serde_json::json!(model));
    }
    data
}
/// Persist a `ProviderEvent` to the database and broadcast it via WebSocket.
///
/// Shared by all providers so the event log + broadcast path is identical
/// regardless of which agent kind produced the event. Also persists
/// `conversation_id` on the session row when `Started` / `Completed` carry
/// one, so resume-by-conversation-id works across restarts.
pub async fn emit_event(
    db: &Db,
    broadcaster: &Broadcaster,
    session_id: &str,
    event: ProviderEvent,
) {
    let kind = event.event_kind().to_string();
    // Central payload budget: cap ToolEnd output/error at the shared byte
    // budget (with an explicit truncation marker + original byte count) and
    // offload inline tool images to blob storage, so no provider can push an
    // unbounded payload into the event log or the WS broadcast.
    let data = match &event {
        ProviderEvent::ToolEnd { .. } => {
            crate::service::tool_images::prepare_tool_end_payload(
                event.event_data(),
                db.data_dir(),
                session_id,
            )
            .await
        }
        _ => event.event_data(),
    };

    // Attribute a conversationId to the model that produced it. The id
    // itself is an opaque uuid usable only by the CLI whose store it lives
    // in, and nothing downstream can tell that from the id — which is how a
    // Claude session uuid once reached `codex exec resume` and wedged a
    // session for good. `model` on the event is the CLI's own reported name
    // (`claude-opus-4-7`), so the session's full model id is stamped
    // alongside it; [`crate::provider::manager::resume_conversation_id_from_tail`]
    // resumes nothing it can't attribute this way.
    let data = match &event {
        ProviderEvent::Started {
            conversation_id: Some(_),
            ..
        }
        | ProviderEvent::Completed {
            conversation_id: Some(_),
            ..
        } => stamp_owner_model(data, db, session_id).await,
        _ => data,
    };

    // The persisted stream tells every browser which replies the server owns:
    // an assistant's turn heard by a speaker answers on that speaker
    // (`audio_output_id` = its id), every other turn in the browser (null).
    // The route is the dispatched turn's (`audio_outputs::routing`), so a
    // turn queued behind another keeps its own speaker. The turn's end is
    // stamped too: a reply with no text still finishes its speaker turn.
    let mut data = data;
    let mut speaker_turn = None;
    if matches!(
        &event,
        ProviderEvent::Started { .. }
            | ProviderEvent::Text { .. }
            | ProviderEvent::Completed { .. }
            | ProviderEvent::Crashed { .. }
    ) && let Ok(Some(_)) = db.assistant_for_session(session_id).await
    {
        speaker_turn = crate::service::audio_outputs::routing::turn_output(session_id);
        data["audio_output_id"] = serde_json::json!(speaker_turn);
    }
    match db.append_event(session_id, &kind, data).await {
        Ok(db_event) => {
            let now = chrono::Utc::now().to_rfc3339();
            let _ = db
                .update_session(
                    session_id,
                    crate::db::models::UpdateSession {
                        last_activity: Some(now),
                        ..Default::default()
                    },
                )
                .await;

            // Mirror `todo` snapshots into the dedicated `todos` table —
            // the source of truth for the load-time read path. The event
            // still wins for live WS updates, but a reload reads from
            // the table.
            if let ProviderEvent::Todo { ref todos } = event {
                let snapshot = crate::todo::TodoSnapshot {
                    todos: todos.clone(),
                };
                if let Err(e) = db.replace_session_todos(session_id, snapshot).await {
                    tracing::error!(
                        session_id = session_id,
                        "Failed to persist todo snapshot: {}",
                        e
                    );
                }
            }

            // Mirror per-turn token usage into the dedicated `usage_events`
            // table — the source of truth for usage/analytics rollups. The
            // event still drives live WS updates; the table is what the
            // aggregation queries read. Same colocation as the `todo`
            // mirror above. `db_event` gives us the originating event id
            // and the server-stamped ts.
            if let ProviderEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                total_tokens,
                context_tokens,
                ref model,
                turn_seq,
            } = event
            {
                // Attribute the turn to the provider account it billed
                // against, parsed from the `@<account_id>` suffix on the
                // session's model id. `None` for the implicit Default
                // account (host credentials) or a provider whose `@` suffix
                // is not a peckboard account (ollama host, cursor, …).
                let account_id = match db.get_session(session_id).await {
                    Ok(Some(s)) => s.model.as_deref().and_then(usage_account_id),
                    _ => None,
                };
                let new_usage = crate::db::models::NewUsageEvent {
                    id: uuid::Uuid::new_v4().to_string(),
                    session_id: session_id.to_string(),
                    event_id: Some(db_event.id.clone()),
                    turn_seq,
                    ts: db_event.ts,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    total_tokens,
                    context_tokens,
                    model: model.clone(),
                    account_id,
                };
                if let Err(e) = db.record_usage_event(new_usage).await {
                    tracing::error!(
                        session_id = session_id,
                        "Failed to persist usage_event: {}",
                        e
                    );
                }
            }

            if let ProviderEvent::Completed {
                conversation_id: Some(ref cid),
                ..
            } = event
            {
                let _ = db
                    .update_session(
                        session_id,
                        crate::db::models::UpdateSession {
                            conversation_id: Some(Some(cid.clone())),
                            ..Default::default()
                        },
                    )
                    .await;
            }

            if let ProviderEvent::Started {
                conversation_id: Some(ref cid),
                ..
            } = event
            {
                let _ = db
                    .update_session(
                        session_id,
                        crate::db::models::UpdateSession {
                            conversation_id: Some(Some(cid.clone())),
                            ..Default::default()
                        },
                    )
                    .await;
            }

            // Oversized-frame guard: the tool-end budget above bounds the
            // common case, but any other kind carrying a huge string (a
            // monster text delta, a bloated question payload) gets its
            // top-level string fields truncated for the broadcast copy only
            // — the stored event stays authoritative.
            let mut ws_data =
                serde_json::from_str::<serde_json::Value>(&db_event.data).unwrap_or_default();
            if db_event.data.len() > crate::service::tool_images::MAX_WS_EVENT_DATA_BYTES {
                crate::service::tool_images::cap_ws_event_data(&mut ws_data);
            }
            broadcaster.broadcast(WsEvent {
                event_type: "event".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({
                    "id": db_event.id,
                    "seq": db_event.seq,
                    "ts": db_event.ts,
                    "kind": db_event.kind,
                    "data": ws_data,
                }),
            });

            // Lifecycle notification hooks — fire-and-forget after the event
            // is persisted and broadcast. No cancel semantics; plugin work
            // runs in a background task via `dispatch_notify`.
            match &event {
                ProviderEvent::Completed { result_meta, .. } => {
                    if let Err(error) =
                        crate::service::audio_outputs::replies::complete(db, broadcaster, &db_event)
                            .await
                    {
                        tracing::error!(session_id, %error, "speaker reply lifecycle failed");
                    }
                    crate::plugin::notify::fire_session_agent_ended(
                        db,
                        session_id,
                        "completed",
                        None,
                    )
                    .await;
                    // A usage-limit notice is stamped as an errored result
                    // (`stamp_limit_stop`): the relays that turn got wait
                    // for the reset in the relay gate.
                    if result_meta.get("errorKind").and_then(|k| k.as_str())
                        == Some(crate::provider::stream::CrashKind::RateLimit.as_str())
                    {
                        crate::service::voice_gate::note_limit_stop(session_id);
                    }
                    crate::service::voice_relay::note_turn_end(session_id, "completed", None);
                }
                ProviderEvent::Crashed {
                    reason, error_kind, ..
                } => {
                    crate::plugin::notify::fire_session_agent_ended(
                        db,
                        session_id,
                        "crashed",
                        Some(reason.as_str()),
                    )
                    .await;
                    if *error_kind == crate::provider::stream::CrashKind::RateLimit {
                        crate::service::voice_gate::note_limit_stop(session_id);
                    }
                    crate::service::voice_relay::note_turn_end(
                        session_id,
                        "crashed",
                        Some(reason.as_str()),
                    );
                    // Nothing will be said: the speaker that heard the
                    // turn stops waiting for it.
                    if let Some(output) = speaker_turn.as_deref() {
                        crate::service::audio_outputs::replies::finish_speaker_turn(
                            output, session_id, false,
                        );
                    }
                }
                ProviderEvent::ControlRequest {
                    request_type,
                    payload,
                    ..
                } if request_type == "question" => {
                    let preview: String = payload
                        .get("text")
                        .or_else(|| payload.get("question"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .chars()
                        .take(200)
                        .collect();
                    let (session_name, _) = match db.get_session(session_id).await {
                        Ok(Some(s)) => (s.name, s.is_worker),
                        _ => (session_id.to_string(), false),
                    };
                    let p = crate::plugin::notify::question_pending_payload(
                        session_id,
                        &session_name,
                        &preview,
                    );
                    crate::plugin::manager::notify(crate::plugin::hooks::QUESTION_PENDING_HOOK, p);
                }
                _ => {}
            }
        }
        Err(e) => {
            tracing::error!(
                session_id = session_id,
                kind = %kind,
                "Failed to persist event: {}",
                e
            );
        }
    }
}

/// Usage-event account attribution for a session's model id. Only providers
/// with a peckboard account table (Claude, Grok, Kimi) get the `@<account_id>`
/// suffix recorded — `ollama:qwen@gpu-box` must not have its host suffix
/// mistaken for an account id.
fn usage_account_id(model: &str) -> Option<String> {
    let (provider, account) = crate::handover::continuity_key(model);
    match provider.as_str() {
        "claude" | "grok" | "kimi" => account,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_account_id_none_for_non_claude_provider_with_at_suffix() {
        assert_eq!(usage_account_id("ollama:qwen@gpu-box"), None);
    }

    #[test]
    fn usage_account_id_some_for_scoped_claude_model() {
        assert_eq!(
            usage_account_id("claude:opus@acc_1"),
            Some("acc_1".to_string())
        );
    }

    #[test]
    fn usage_account_id_some_for_bare_legacy_claude_model() {
        assert_eq!(usage_account_id("opus@acc_1"), Some("acc_1".to_string()));
    }

    #[test]
    fn usage_account_id_none_for_unscoped_claude_model() {
        assert_eq!(usage_account_id("claude:opus"), None);
    }

    #[test]
    fn usage_account_id_some_for_scoped_grok_model() {
        assert_eq!(
            usage_account_id("grok:grok-4.5@acc_g"),
            Some("acc_g".to_string())
        );
    }

    #[test]
    fn usage_account_id_some_for_scoped_kimi_model() {
        assert_eq!(
            usage_account_id("kimi:kimi-k2.5@acc_k"),
            Some("acc_k".to_string())
        );
    }

    #[test]
    fn usage_account_id_none_for_unscoped_grok_model() {
        assert_eq!(usage_account_id("grok:grok-4.5"), None);
    }
}

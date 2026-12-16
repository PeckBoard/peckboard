use axum::{
    Extension, Json, extract::Path, extract::State, http::StatusCode, response::IntoResponse,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::auth::middleware::AuthUser;
use crate::db::models::UpdateSession;
use crate::provider::message::{UserAttachment, UserMessage};
use crate::provider::stream::SpawnConfig;
use crate::routes::attachments::load_attachment_payload;
use crate::state::AppState;

use super::resolve_references;

/// Build a compact transcript of a chat session's prior turns for the
/// pre-hatch hook payload: user messages and agent replies only, oldest-
/// first, capped so a long conversation can't blow the cheap research
/// model's context. Keeps the most RECENT turns within the char budget and
/// drops the oldest; returns an empty string when there's nothing to send.
async fn build_prehatch_history(state: &Arc<AppState>, session_id: &str) -> String {
    const MAX_EVENTS: i64 = 200;
    const MAX_CHARS: usize = 8000;
    const MAX_TURN_CHARS: usize = 2000;
    let events = match state.db.events_tail(session_id, MAX_EVENTS).await {
        Ok(e) => e,
        Err(_) => return String::new(),
    };
    let mut turns: Vec<String> = Vec::new();
    for ev in &events {
        let role = match ev.kind.as_str() {
            "user" => "User",
            "agent-text" => "Assistant",
            _ => continue,
        };
        let data: serde_json::Value = serde_json::from_str(&ev.data).unwrap_or_default();
        let text = data
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            continue;
        }
        let clipped = if text.chars().count() > MAX_TURN_CHARS {
            format!(
                "{}\u{2026}",
                text.chars().take(MAX_TURN_CHARS).collect::<String>()
            )
        } else {
            text.to_string()
        };
        turns.push(format!("{role}: {clipped}"));
    }
    let mut total = 0usize;
    let mut kept: Vec<String> = Vec::new();
    for turn in turns.iter().rev() {
        total += turn.chars().count() + 2;
        if total > MAX_CHARS {
            break;
        }
        kept.push(turn.clone());
    }
    kept.reverse();
    kept.join("\n\n")
}
/// Resolve an unpinned ("default"/"auto") model to a concrete `provider:model`
/// id, the same way `provider::manager` resolves it for an actual dispatch:
/// the app-wide default-model setting wins; with none configured, fall back
/// to effort-based auto-candidate routing. A pinned model passes through
/// unchanged. Used so the pre-hatch hook derives its cheap-model provider
/// from what will ACTUALLY run this turn, not from the literal "default".
async fn resolve_effective_model(
    state: &Arc<AppState>,
    resolved_model: &str,
    resolved_effort: Option<&str>,
) -> String {
    if !crate::provider::is_auto_model(resolved_model) {
        return resolved_model.to_string();
    }
    if let Some(configured) = crate::routes::settings::default_model_setting(state).await {
        return configured;
    }
    let candidates = state
        .provider_registry
        .auto_model_candidates_for_db(&state.db)
        .await
        .unwrap_or_default();
    match crate::provider::resolve_auto_model(&candidates, resolved_effort, false) {
        Ok(m) => m,
        Err(_) => resolved_model.to_string(),
    }
}

#[derive(Deserialize)]
pub(super) struct SendMessageRequest {
    text: String,
    #[serde(default, rename = "attachmentIds")]
    attachment_ids: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    /// Where a voice-assistant utterance came from (`voice-mic` /
    /// `voice-typed`), stored on the `user` event so a phantom utterance
    /// can be traced back to its origin. Any other value is ignored.
    source: Option<String>,
    /// The network speaker that heard this turn (`send_speaker_turn`). Set
    /// by the server only: never read from a request body.
    #[serde(skip)]
    speaker: Option<String>,
}

/// The `source` values a client may stamp on its own message. Server-side
/// origins (`voice-relay`) are never accepted from a request body.
fn client_voice_source(source: Option<&str>) -> Option<&'static str> {
    match source {
        Some("voice-mic") => Some("voice-mic"),
        Some("voice-typed") => Some("voice-typed"),
        _ => None,
    }
}

/// Send `text` to `session_id` as `user` through the exact
/// `POST /api/sessions/:id/message` path (user event, broadcast, dispatch or
/// queue) — for server-side features that speak for the user, e.g. picking a
/// topic on the Assistant page.
pub(crate) async fn send_user_text(
    state: &Arc<AppState>,
    session_id: &str,
    user: AuthUser,
    text: String,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    send_message(
        State(state.clone()),
        Path(session_id.to_string()),
        Extension(user),
        None,
        axum::http::HeaderMap::new(),
        Json(SendMessageRequest {
            text,
            attachment_ids: None,
            model: None,
            effort: None,
            source: None,
            speaker: None,
        }),
    )
    .await
}

/// Send a transcript heard by a network speaker to `session_id` (an
/// assistant's voice session) through the same path as [`send_user_text`],
/// stamping the user event with `source: "voice-speaker"` and
/// `audio_output_id`, so this turn's reply plays on that speaker. Never
/// reachable from a request body. Sent as the session's owner (else the
/// first admin), like other server-made turns. `Err` when the turn was
/// refused (no such session, sealed, handover in progress, dispatch failed).
pub(crate) async fn send_speaker_turn(
    state: &Arc<AppState>,
    session_id: &str,
    text: String,
    audio_output_id: &str,
) -> anyhow::Result<()> {
    use anyhow::Context;
    let session = state
        .db
        .get_session(session_id)
        .await?
        .context("session not found")?;
    let user = server_user(state, session.user_id.as_deref()).await?;
    // Started or queued behind a running turn: either way it is in the chat.
    let _sent = send_message(
        State(state.clone()),
        Path(session_id.to_string()),
        Extension(user),
        None,
        axum::http::HeaderMap::new(),
        Json(SendMessageRequest {
            text,
            attachment_ids: None,
            model: None,
            effort: None,
            source: None,
            speaker: Some(audio_output_id.to_string()),
        }),
    )
    .await
    .map_err(|(status, Json(body))| {
        anyhow::anyhow!(
            "speaker turn refused ({status}): {}",
            body["error"].as_str().unwrap_or("unknown error")
        )
    })?;
    // As the browser reports for a sent utterance: the assistant owes a
    // reply, so the relay gate holds relays until it has answered.
    crate::service::voice_gate::note_activity(
        session_id,
        crate::service::voice_gate::Activity::Sent,
    );
    Ok(())
}

/// Who a server-made turn is sent as: the session's owner, or without one
/// (or a deleted one) the first admin.
async fn server_user(state: &AppState, owner: Option<&str>) -> anyhow::Result<AuthUser> {
    let user = match owner {
        Some(id) => state.db.get_user(id).await?,
        None => None,
    };
    let user = match user {
        Some(u) => u,
        None => state
            .db
            .list_users()
            .await?
            .into_iter()
            .find(|u| u.role == "admin")
            .ok_or_else(|| anyhow::anyhow!("there is no admin user yet"))?,
    };
    Ok(AuthUser {
        user_id: user.id,
        role: user.role,
        session_id: String::new(),
    })
}

/// POST /api/sessions/:id/message -- send a message to spawn a Claude CLI process.
/// Appends a user event, spawns the CLI in the background (which emits its own
/// agent-start event via the stream parser), and returns 200 immediately.
pub(super) async fn send_message(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Extension(user): Extension<AuthUser>,
    connect: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    Json(body): Json<SendMessageRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    // A server-made speaker turn is stamped `voice-speaker`; a client may
    // only claim its own voice sources.
    let speaker = body.speaker.clone();
    let voice_source = if speaker.is_some() {
        Some("voice-speaker")
    } else {
        client_voice_source(body.source.as_deref())
    };
    if let Some(source) = voice_source {
        // Voice sends carry who sent them, so an utterance the user never
        // said can be tied to a client.
        let peer = connect.map(|Extension(c)| c.0.to_string());
        let agent = headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        tracing::info!(
            session_id = %id,
            source,
            peer = peer.as_deref().unwrap_or("?"),
            user_agent = agent,
            user_id = %user.user_id,
            chars = body.text.chars().count(),
            "Sending voice message"
        );
    } else {
        tracing::info!(session_id = %id, "Sending message");
    }
    crate::routes::settings::check_model_or_400(body.model.as_deref())?;
    // Verify session exists
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    let session = match session {
        Some(s) => s,
        None => {
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "session not found" })),
            ));
        }
    };
    // Sealed: the card this worker served moved on, so the session is a
    // dead end — refuse before recording a user turn that can never run.
    if session.sealed_at.is_some() {
        return Err(sealed_conflict());
    }
    // Focus mode: the user is talking to this chat, so messages other
    // sessions send it are held until they go quiet (`service::chat_focus`).
    crate::service::chat_focus::note_user_message(&id);
    // A user turn to the Assistant: cancels a pending automatic context
    // clear and re-arms its idle topic boundary. Relays never come this way.
    if session.expert_kind.as_deref() == Some(crate::service::voice_relay::VOICE_EXPERT_KIND) {
        crate::service::assistant_memory::lifecycle::note_user_utterance(&id);
    }

    // A model-switch handover or context compaction is mid-flight: the
    // outgoing model is still writing its doc. Refuse new user turns until
    // it lands so we don't contaminate the doc-generation turn or race the
    // model flip / conversation reset.
    if session.handover_to_model.is_some() {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "handover or context compaction in progress; try again in a moment",
            })),
        ));
    }

    let attachment_ids = body.attachment_ids.clone();

    // Resolve [session:id] and [report:folder/file] references early; both
    // the queued and started paths use the resolved text.
    let mut resolved_text =
        resolve_references(&body.text, &state, Some((user.is_admin(), &user.user_id))).await;

    // Build spawn config — resolve model/effort with precedence:
    //   request body > session > card > project > "default"
    let (resolved_model, resolved_effort) = {
        let mut model: Option<String> = body.model;
        let mut effort: Option<String> = body.effort;

        if model.is_none() {
            model = session.model.clone();
        }
        if effort.is_none() {
            effort = session.effort.clone();
        }

        if model.is_none() || effort.is_none() {
            if let Some(ref card_id) = session.card_id {
                if let Ok(Some(card)) = state.db.get_card(card_id).await {
                    if model.is_none() {
                        model = card.model.clone();
                    }
                    if effort.is_none() {
                        effort = card.effort.clone();
                    }

                    if model.is_none() || effort.is_none() {
                        if let Ok(Some(project)) = state.db.get_project(&card.project_id).await {
                            if model.is_none() {
                                model = project.model.clone();
                            }
                            if effort.is_none() {
                                effort = project.effort.clone();
                            }
                        }
                    }
                }
            }
        }

        (model.unwrap_or_else(|| "default".into()), effort)
    };

    // Mark any pending question events as dismissed before appending
    // the user's message. Otherwise the question card stays rendered
    // in the chat after the user has clearly chosen to type past it,
    // and the agent gets the new user input with no signal that the
    // earlier question is no longer outstanding. The dismissal mirrors
    // the explicit reject path (the question UI's "Skip" button) — but
    // we persist + broadcast directly here rather than going through
    // the `/events` route, to avoid the route's `question-resolved`
    // side effect that respawns the agent (this turn is about to do
    // exactly that with the user's actual text).
    dismiss_pending_questions(&state, &id, "superseded-by-user-message").await;

    // Pre-warm hook: let a plugin intercept an interactive chat message
    // before it reaches the agent (e.g. the pre-hatcher plugin enriches it
    // with context gathered by a cheaper model). Chats only — workers and
    // experts run orchestrated prompts — and only plain text turns
    // (attachments pass straight through). Allow-with-payload rewrites the
    // text inline; Cancel means the plugin took ownership of the turn: core
    // appends a `pre-hatch` placeholder event (the UI renders it as the
    // pending user bubble with a live feed of the research session, keyed
    // by the verdict data's `temp_session_id`) and does NOT dispatch — the
    // plugin appends the final `user` event and resumes the session when
    // its enrichment lands.
    if !session.is_worker
        && !session.is_expert
        && attachment_ids.as_deref().map_or(true, |a| a.is_empty())
        && state
            .plugins
            .has_listeners(crate::plugin::hooks::MESSAGE_BEFORE_HOOK)
            .await
    {
        let effective_model =
            resolve_effective_model(&state, &resolved_model, resolved_effort.as_deref()).await;
        let (provider_id, _) = crate::provider::registry::ProviderRegistry::parse_model_id(
            &effective_model,
            crate::provider::manager::DEFAULT_PROVIDER,
        );
        // The model the pre-hatcher researches on: the user's Settings
        // override when set, otherwise the provider's cheapest priced model
        // (on the effective model's account when the catalog is scoped).
        let (_, account) = crate::provider::registry::split_model_account(&effective_model);
        let cheap_model = match crate::routes::settings::pre_hatcher_model(&state).await {
            Some(m) => Some(m),
            None => state
                .provider_registry
                .cheapest_model(&provider_id, account)
                .await
                .map(|m| format!("{provider_id}:{m}")),
        };
        // The chat's prior turns, so the pre-hatcher researches with the
        // whole conversation in view, and the configurable research system
        // prompt (a library name, default "fable 5") resolved to its body.
        let history = build_prehatch_history(&state, &id).await;
        let sp_name = crate::routes::settings::pre_hatcher_system_prompt_name(&state).await;
        let system_prompt = state
            .db
            .resolve_system_prompt(Some(&sp_name))
            .await
            .ok()
            .flatten();
        let hook_result = state
            .plugins
            .dispatch_scoped(
                crate::plugin::hooks::MESSAGE_BEFORE_HOOK,
                &user.user_id,
                Some(session.folder_id.clone()),
                session.project_id.clone(),
                Some(id.clone()),
                serde_json::json!({
                    "session_id": id,
                    "text": resolved_text,
                    "model": effective_model,
                    "effort": resolved_effort,
                    "cheap_model": cheap_model,
                    "history": history,
                    "system_prompt": system_prompt.as_ref().map(|(_, body)| body.clone()),
                    "system_prompt_name": system_prompt.as_ref().map(|(name, _)| name.clone()),
                }),
            )
            .await;
        match hook_result {
            crate::plugin::hooks::HookResult::Cancelled {
                plugin,
                reason,
                data,
            } => {
                let ev = state
                    .db
                    .append_event(&id, "pre-hatch", {
                        let mut ev_data = serde_json::json!({
                            "text": resolved_text,
                            "plugin": plugin,
                            "reason": reason,
                        });
                        // The pre-hatcher's cancel data carries
                        // `temp_session_id` + `model` so the UI can
                        // stream the research session's actions into
                        // the parked bubble.
                        if let Some(serde_json::Value::Object(extra)) = data {
                            if let Some(obj) = ev_data.as_object_mut() {
                                for (k, v) in extra {
                                    obj.entry(k).or_insert(v);
                                }
                            }
                        }
                        ev_data
                    })
                    .await
                    .map_err(|e| {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({ "error": e.to_string() })),
                        )
                    })?;
                state
                    .broadcaster
                    .broadcast(crate::ws::broadcaster::WsEvent {
                        event_type: "event".into(),
                        session_id: id.clone(),
                        data: serde_json::json!({
                            "id": ev.id,
                            "seq": ev.seq,
                            "ts": ev.ts,
                            "kind": ev.kind,
                            "data": serde_json::from_str::<serde_json::Value>(&ev.data)
                                .unwrap_or_default(),
                        }),
                    });
                let now = chrono::Utc::now().to_rfc3339();
                let _ = state
                    .db
                    .update_session(
                        &id,
                        UpdateSession {
                            last_activity: Some(now),
                            ..Default::default()
                        },
                    )
                    .await;
                return Ok(Json(serde_json::json!({
                    "status": "pre-hatching",
                    "session_id": id,
                    "plugin": plugin,
                })));
            }
            crate::plugin::hooks::HookResult::Allowed(p) => {
                if let Some(t) = p.get("text").and_then(|v| v.as_str())
                    && t != resolved_text
                {
                    resolved_text = t.to_string();
                }
            }
        }
    }

    // Resolve attachment IDs to bytes BEFORE appending the user event:
    // the provider context owns the payload (move, not borrow), so doing
    // the disk reads here means the provider's mid-stream injection path
    // never has to reach back into the attachments dir. Doing it up front
    // also lets us record each attachment's filename + mime on the user
    // event, so the chat UI can show "image attached" on the bubble for
    // every provider — not just the ones that forward the bytes to the
    // model. Unknown/missing ids drop with a warning rather than failing
    // the send — losing a stale id should not throw away the rest of the
    // message.
    let user_attachments = load_attachments(&id, attachment_ids.as_deref(), &state).await;

    // Always append the user event up front so the chat transcript
    // reflects the order the user typed in, regardless of whether the
    // agent is mid-turn or idle. A mid-turn send lands in the durable
    // queue below with `user_event_appended = true`, so the drain
    // delivers it later without writing a duplicate event.
    let mut user_data = serde_json::json!({ "text": resolved_text });
    if let Some(source) = voice_source {
        user_data["source"] = serde_json::json!(source);
    }
    if let Some(ref output) = speaker {
        user_data["audio_output_id"] = serde_json::json!(output);
    }
    if let Some(ref ids) = attachment_ids {
        user_data["attachmentIds"] = serde_json::json!(ids);
    }
    // Lightweight metadata (filename + mime) for the FE to render an
    // attachment indicator on the bubble. Derived from the bytes we just
    // loaded, so it only lists attachments that actually resolved.
    if !user_attachments.is_empty() {
        user_data["attachments"] = serde_json::json!(
            user_attachments
                .iter()
                .map(|(aid, a)| serde_json::json!({
                    "id": aid,
                    "filename": a.filename,
                    "mime_type": a.mime_type,
                }))
                .collect::<Vec<_>>()
        );
    }

    let user_event = state
        .db
        .append_event(&id, "user", user_data)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;

    state.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
        event_type: "event".into(),
        session_id: id.clone(),
        data: serde_json::json!({
            "id": user_event.id,
            "seq": user_event.seq,
            "ts": user_event.ts,
            "kind": user_event.kind,
            "data": serde_json::from_str::<serde_json::Value>(&user_event.data).unwrap_or_default(),
        }),
    });

    let now = chrono::Utc::now().to_rfc3339();
    let _ = state
        .db
        .update_session(
            &id,
            UpdateSession {
                last_activity: Some(now),
                ..Default::default()
            },
        )
        .await;

    let mcp_token = state
        .mcp_tokens
        .issue_token(id.clone(), session.project_id.clone())
        .await;

    let mcp_config_path = crate::service::mcp_server::write_mcp_config(
        &state.config.data_dir,
        &id,
        state.config.port,
        &mcp_token,
    )
    .ok()
    .map(|p| p.to_string_lossy().to_string());

    let config = SpawnConfig {
        model: resolved_model,
        effort: resolved_effort,
        working_dir: String::new(),
        mcp_config_path,
        env: Default::default(),
        permission_mode: None, // host default: enforced unless the bypass setting is on
        timeout_ms: None,
        metadata: serde_json::Value::Null,
        system_prompt_suffix: None,
        system_prompt_override: None,
        // Populated in SessionManager::final_config from the plugin registry.
        extra_allowed_tools: Vec::new(),
        extra_disallowed_tools: Vec::new(),
        // Set from the session row in SessionManager::final_config.
        is_worker: false,
        is_pre_hatcher: false,
    };

    // Any pending handover/compaction doc is injected inside
    // `send_message_locked` (the single dispatch chokepoint), so the text
    // goes out as typed here. The user event above already recorded it.
    let dispatch_text = resolved_text;

    // `send_or_queue` acquires the per-session lock internally. Idle:
    // dispatches through the long-lived child (spawning lazily on the
    // first turn). Mid-turn: `MidTurnPolicy::Queue` persists the message
    // in the durable FIFO — the running agent is never interrupted; the
    // completion listener delivers queued messages when it finishes.
    // The user event was already appended above, so the drain won't
    // append a second one.
    let outcome = state
        .session_manager
        .send_or_queue(
            &id,
            UserMessage {
                text: dispatch_text,
                attachments: user_attachments.iter().map(|(_, a)| a.clone()).collect(),
                attachment_ids: user_attachments
                    .iter()
                    .map(|(aid, _)| aid.clone())
                    .collect(),
                audio_output_id: speaker,
            },
            &state.db,
            &state.broadcaster,
            config,
            crate::provider::manager::MidTurnPolicy::Queue,
            true,
        )
        .await;

    let outcome = match outcome {
        Ok(o) => o,
        Err(e) if crate::provider::manager::is_session_sealed(&e) => {
            return Err(sealed_conflict());
        }
        Err(e) => {
            tracing::error!(session_id = %id, "Failed to dispatch message: {}", e);
            let crash_event = state
                .db
                .append_event(
                    &id,
                    "agent-end",
                    serde_json::json!({
                        "status": "crashed",
                        "reason": format!("dispatch error: {}", e),
                    }),
                )
                .await;
            if let Ok(ev) = crash_event {
                state.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
                    event_type: "event".into(),
                    session_id: id.clone(),
                    data: serde_json::json!({
                        "id": ev.id,
                        "seq": ev.seq,
                        "ts": ev.ts,
                        "kind": ev.kind,
                        "data": serde_json::from_str::<serde_json::Value>(&ev.data).unwrap_or_default(),
                    }),
                });
            }
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": format!("Failed to dispatch message: {}", e)
                })),
            ));
        }
    };

    let status_str = match outcome {
        crate::provider::manager::SendOutcome::Started => "started",
        crate::provider::manager::SendOutcome::Queued => "queued",
    };

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
        "status": status_str,
        "session_id": id,
    })))
}

/// 409 body for a send into a sealed session.
pub(crate) fn sealed_conflict() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({
            "error": "session_sealed",
            "message": crate::provider::manager::SESSION_SEALED_MESSAGE,
        })),
    )
}

/// POST /api/sessions/:id/cancel -- kill the running process, append agent-end
/// with crashed/operator-stop and broadcast it. Returns 204.
pub(super) async fn cancel_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Cancelling session");
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    if session.is_none() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session not found" })),
        ));
    }

    // Discard any queued follow-up first: this is an explicit stop, so the
    // completion listener must not drain the queue and respawn a fresh run.
    crate::provider::manager::clear_queued_message(&state.db, &state.broadcaster, &id).await;

    // Kill the running process (if any)
    state.session_manager.cancel(&id).await;

    let event = state
        .db
        .append_event(
            &id,
            "agent-end",
            serde_json::json!({ "status": "crashed", "reason": "operator-stop" }),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;

    state
        .broadcaster
        .broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "event".into(),
            session_id: id,
            data: serde_json::json!({
                "id": event.id,
                "seq": event.seq,
                "ts": event.ts,
                "kind": event.kind,
                "data": serde_json::from_str::<serde_json::Value>(&event.data).unwrap_or_default(),
            }),
        });

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(StatusCode::NO_CONTENT)
}

/// POST /api/sessions/:id/interrupt -- interrupt the running process,
/// append an interrupt event with user-interrupt reason, and broadcast it.
/// Returns 204.
pub(super) async fn interrupt_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Interrupting session");
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    if session.is_none() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session not found" })),
        ));
    }

    // NOTE: interrupt deliberately does NOT clear the queued message. It is
    // the "release the current turn so my queued follow-up runs" affordance;
    // the completion listener drains the queue afterwards by design (see
    // `drain_queued_delivers_after_interrupted_run` and the session-lifecycle
    // e2e). A hard stop that discards the queue is `/cancel` or `/terminate`.

    // Interrupt the running process (if any)
    state.session_manager.interrupt(&id).await;

    let event = state
        .db
        .append_event(
            &id,
            "interrupt",
            serde_json::json!({ "reason": "user-interrupt" }),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;

    state
        .broadcaster
        .broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "event".into(),
            session_id: id,
            data: serde_json::json!({
                "id": event.id,
                "seq": event.seq,
                "ts": event.ts,
                "kind": event.kind,
                "data": serde_json::from_str::<serde_json::Value>(&event.data).unwrap_or_default(),
            }),
        });

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(StatusCode::NO_CONTENT)
}

/// POST /api/sessions/:id/terminate -- kill the long-lived agent process so
/// the next message spawns a fresh one (picking up new skills, MCP config,
/// etc). Distinct from /cancel and /interrupt: those exist to stop an active
/// turn and append a `agent-end{crashed}` or `interrupt` event that pairs
/// with an in-flight `agent-start`. Terminate is meant to be used between
/// turns when the child is idle but still alive, so it emits a neutral
/// `system` notice rather than a lifecycle event that would be misleading
/// without a matching `agent-start`. Returns 204.
pub(super) async fn terminate_agent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Terminating agent process");
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    if session.is_none() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session not found" })),
        ));
    }

    // Discard any queued follow-up first: terminate means "fresh start on
    // the next message", so the completion listener must not drain the queue
    // and respawn a run the moment this cancel's completion fires.
    crate::provider::manager::clear_queued_message(&state.db, &state.broadcaster, &id).await;

    // Wait for the provider's stream loop to wind down (and emit its own
    // synthetic Crashed event if a turn was active) before appending the
    // terminate notice, so the transcript order is process-end → notice.
    state.session_manager.cancel_and_wait(&id).await;

    let event = state
        .db
        .append_event(
            &id,
            "system",
            serde_json::json!({
                "text": "Agent terminated. The next message will start a fresh process.",
            }),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;

    state
        .broadcaster
        .broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "event".into(),
            session_id: id,
            data: serde_json::json!({
                "id": event.id,
                "seq": event.seq,
                "ts": event.ts,
                "kind": event.kind,
                "data": serde_json::from_str::<serde_json::Value>(&event.data).unwrap_or_default(),
            }),
        });

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(StatusCode::NO_CONTENT)
}

/// POST /api/sessions/:id/retry-auth -- replay the turn this session parked
/// when it failed to authenticate.
///
/// The park normally lifts by itself (once automatically, and again
/// whenever the account's credential changes), so this is the escape hatch
/// for a fix Peckboard can't observe: a host-level login, a proxy, a clock
/// fixed. Returns 204 on a release, 409 when nothing is parked — better
/// than a silent 204 that looks like it retried something.
pub(super) async fn retry_auth(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Manual auth retry requested");
    if crate::provider::auth_recovery::retry_now(&state, &id).await {
        Ok::<_, (StatusCode, Json<serde_json::Value>)>(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "session has no turn parked on an expired login" })),
        ))
    }
}
/// POST /api/sessions/:id/retry-limit -- replay the turn this session parked
/// when its account ran out of quota, without waiting for the reset.
///
/// Drops the hold on the session's model too, so it is the user saying "the
/// limit is over" (a plan upgrade, a reset time Peckboard misread). If it is
/// not, the turn fails again and is parked again. 204 on a release, 409
/// when nothing is parked.
pub(super) async fn retry_limit(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Manual usage-limit retry requested");
    if crate::provider::limit_recovery::retry_now(&state, &id).await {
        Ok::<_, (StatusCode, Json<serde_json::Value>)>(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "session has no turn parked on a usage limit" })),
        ))
    }
}

/// POST /api/sessions/:id/prehatch-cancel -- cancel the pre-hatch parked on
/// this chat session: kill the temp research session's agent, dismiss the
/// pending question cards, and make sure the parked original message still
/// reaches the main model. Delivery is routed through the plugin that owns
/// the pre-hatch (`session.prehatch.cancel`) so its pending records are
/// cleared with it; when no plugin handles the hook (uninstalled or disabled
/// since the pre-hatch started) core delivers the original itself —
/// cancelling must never eat the user's message.
pub(super) async fn cancel_pre_hatch(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Extension(user): Extension<AuthUser>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Cancelling pre-hatch");
    let session = state
        .db
        .get_session(&id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "session not found" })),
            )
        })?;

    // The pre-hatch in flight is the newest placeholder with no `user` event
    // after it — delivery (or the user typing past a dead pre-hatch)
    // supersedes the placeholder; same rule the chat UI renders by.
    // `pre-ignite` is the legacy kind from before the pre-hatcher rename.
    let events = state
        .db
        .list_events_by_session_before(&id, None, 200)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    let parked = events
        .iter()
        .rev()
        .find(|e| matches!(e.kind.as_str(), "user" | "pre-hatch" | "pre-ignite"))
        .filter(|e| e.kind != "user");
    let Some(parked) = parked else {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "no pre-hatch in flight" })),
        ));
    };
    let parked_seq = parked.seq;
    let parked_data: serde_json::Value = serde_json::from_str(&parked.data).unwrap_or_default();
    let text = parked_data
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let temp_session_id = parked_data
        .get("temp_session_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if text.is_empty() {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "pre-hatch event carries no text" })),
        ));
    }

    // Kill the research agent FIRST so it can't race this cancel with a
    // delivery of its own, then note the stop on its transcript.
    if let Some(temp_id) = &temp_session_id {
        crate::provider::manager::clear_queued_message(&state.db, &state.broadcaster, temp_id)
            .await;
        state.session_manager.cancel_and_wait(temp_id).await;
        append_and_broadcast(
            &state,
            temp_id,
            "system",
            serde_json::json!({
                "text": "Pre-hatch cancelled by the user; research agent terminated.",
            }),
        )
        .await;
    }

    // The temp agent may have delivered in the window before the kill; a
    // `user` event after the placeholder means there is nothing to cancel.
    let delivered = state
        .db
        .list_events_by_session(&id, Some(parked_seq))
        .await
        .map(|evs| evs.iter().any(|e| e.kind == "user"))
        .unwrap_or(false);
    if delivered {
        return Ok(Json(serde_json::json!({
            "status": "already-delivered",
            "session_id": id,
        })));
    }

    // Any question card still up (opt-in, clarifying, approval) belongs to
    // the pre-hatch being cancelled; its redirect target is now dead.
    dismiss_pending_questions(&state, &id, "superseded-by-user-message").await;

    // A `Cancelled` verdict means the plugin delivered the original (or knew
    // it was already delivered); anything else falls through to core's own
    // delivery below.
    let hook = crate::plugin::hooks::PREHATCH_CANCEL_HOOK;
    let plugin_handled = state.plugins.has_listeners(hook).await
        && state
            .plugins
            .dispatch_scoped(
                hook,
                &user.user_id,
                Some(session.folder_id.clone()),
                session.project_id.clone(),
                Some(id.clone()),
                serde_json::json!({
                    "session_id": id,
                    "temp_session_id": temp_session_id,
                    "text": text,
                }),
            )
            .await
            .is_cancelled();

    if !plugin_handled {
        let mut pre_hatch = serde_json::json!({
            "original": text,
            "enriched": false,
            "cancelled": true,
        });
        if let Some(temp_id) = &temp_session_id {
            pre_hatch["temp_session_id"] = serde_json::json!(temp_id);
        }
        append_and_broadcast(
            &state,
            &id,
            "user",
            serde_json::json!({ "text": text, "pre_hatch": pre_hatch }),
        )
        .await;
        // Resume exactly like the plugin's deliver path: run the main model
        // on the original text without appending a second user event.
        use crate::service::mcp_server::ExpertDispatcher;
        if let Err(e) = crate::service::mcp_server::AppExpertDispatcher::new(state.clone())
            .resume_session(&id, &text)
            .await
        {
            tracing::warn!(session_id = %id, "pre-hatch cancel resume failed: {e}");
        }
    }

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
        "status": "cancelled",
        "session_id": id,
        "delivered_by": if plugin_handled { "plugin" } else { "core" },
    })))
}

/// Append an event and broadcast it — the persist+push pair the cancel path
/// repeats. Failures log and drop: every caller is past the point where an
/// event write should fail the user's action.
async fn append_and_broadcast(
    state: &Arc<AppState>,
    session_id: &str,
    kind: &str,
    data: serde_json::Value,
) {
    match state.db.append_event(session_id, kind, data).await {
        Ok(ev) => {
            state
                .broadcaster
                .broadcast(crate::ws::broadcaster::WsEvent {
                    event_type: "event".into(),
                    session_id: session_id.to_string(),
                    data: serde_json::json!({
                        "id": ev.id,
                        "seq": ev.seq,
                        "ts": ev.ts,
                        "kind": ev.kind,
                        "data": serde_json::from_str::<serde_json::Value>(&ev.data)
                            .unwrap_or_default(),
                    }),
                });
        }
        Err(e) => {
            tracing::warn!(session_id = %session_id, kind = %kind, "Failed to append event: {e}");
        }
    }
}

/// Read every attachment referenced by the request into memory so the
/// provider can build a multimodal envelope without a second round-trip
/// through the data dir. A missing id drops with a warning — at
/// dispatch time we want best-effort delivery of the rest of the
/// message rather than a hard failure that the user can't recover
/// from (the id might be stale because the FE held on to a soft-
/// deleted upload, etc.).
async fn load_attachments(
    session_id: &str,
    ids: Option<&[String]>,
    state: &Arc<AppState>,
) -> Vec<(String, UserAttachment)> {
    let Some(ids) = ids else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(ids.len());
    for aid in ids {
        match load_attachment_payload(&state.config.data_dir, session_id, aid).await {
            Some(payload) => out.push((
                aid.clone(),
                UserAttachment {
                    filename: payload.filename,
                    mime_type: payload.mime_type,
                    data: payload.data,
                },
            )),
            None => tracing::warn!(
                session_id = %session_id,
                attachment_id = %aid,
                "Skipping unknown attachment in send_message"
            ),
        }
    }
    out
}

/// Resolve every outstanding `question` event for the session by appending a
/// `question-resolved {rejected: true, reason}` for each id that doesn't
/// already have one. Persists + broadcasts directly (no `/events` route), so
/// we don't trigger the route's question-resolved → agent-respawn side effect
/// — every caller is about to start (or has just stopped) a turn on its own.
pub(crate) async fn dismiss_pending_questions(
    state: &Arc<AppState>,
    session_id: &str,
    reason: &str,
) {
    crate::service::questions::dismiss_pending_questions(
        &state.db,
        &state.broadcaster,
        session_id,
        reason,
    )
    .await;
}

/// GET /api/sessions/:id/status -- derive agent status from the event tail.
pub(super) async fn get_session_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Getting session status");
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    if session.is_none() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session not found" })),
        ));
    }

    let tail = state.db.events_tail(&id, 10).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    let status = derive_status(&tail);

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({ "status": status })))
}

/// Walk the event tail to derive the current agent status.
pub(crate) fn derive_status(events: &[crate::db::models::Event]) -> &'static str {
    // Track the latest lifecycle positions
    let mut last_agent_start: Option<usize> = None;
    let mut last_agent_end: Option<usize> = None;
    let mut last_tool_start: Option<usize> = None;
    let mut last_tool_end: Option<usize> = None;
    let mut last_question: Option<usize> = None;
    let mut last_question_resolved: Option<usize> = None;

    for (i, event) in events.iter().enumerate() {
        match event.kind.as_str() {
            "agent-start" => last_agent_start = Some(i),
            "agent-end" => last_agent_end = Some(i),
            "agent-tool-start" => last_tool_start = Some(i),
            "agent-tool-end" => last_tool_end = Some(i),
            "question" => last_question = Some(i),
            "question-resolved" => last_question_resolved = Some(i),
            _ => {}
        }
    }

    // Check if latest agent-end has status "crashed"
    if let Some(end_idx) = last_agent_end {
        // Only consider it if there is no agent-start after this end
        let agent_ended = last_agent_start.map_or(true, |s| s < end_idx);
        if agent_ended {
            if let Ok(data) = serde_json::from_str::<serde_json::Value>(&events[end_idx].data) {
                if data.get("status").and_then(|v| v.as_str()) == Some("crashed") {
                    return "crashed";
                }
            }
        }
    }

    // Check if we are within an active agent run (agent-start with no agent-end after it)
    let agent_active = match (last_agent_start, last_agent_end) {
        (Some(start), Some(end)) => start > end,
        (Some(_), None) => true,
        _ => false,
    };

    if agent_active {
        // Check for unresolved question within the active run
        let has_unresolved_question = match (last_question, last_question_resolved) {
            (Some(q), Some(r)) => q > r,
            (Some(_), None) => true,
            _ => false,
        };

        if has_unresolved_question {
            return "questioning";
        }

        // Check if tool is active (agent-tool-start without agent-tool-end after it)
        let tool_active = match (last_tool_start, last_tool_end) {
            (Some(ts), Some(te)) => ts > te,
            (Some(_), None) => true,
            _ => false,
        };

        if tool_active {
            return "tool-active";
        }

        return "working";
    }

    // Check for unresolved question even outside of active agent run
    let has_unresolved_question = match (last_question, last_question_resolved) {
        (Some(q), Some(r)) => q > r,
        (Some(_), None) => true,
        _ => false,
    };

    if has_unresolved_question {
        return "questioning";
    }

    "idle"
}

#[cfg(test)]
mod resolve_effective_model_tests {
    use super::*;
    use crate::auth::middleware::tests::test_state;
    use crate::provider::registry::{ProviderCapabilities, ProviderInfo};
    use crate::provider::test_double::{NoopProvider, mock_model_infos};

    async fn register_ollama(state: &Arc<AppState>) {
        state
            .provider_registry
            .register(
                Arc::new(NoopProvider::new()),
                ProviderInfo {
                    id: "ollama".into(),
                    display_name: "Ollama".into(),
                    models: mock_model_infos(),
                    effort_levels: vec![],
                    capabilities: ProviderCapabilities::default(),
                },
            )
            .await;
    }

    async fn set_default_model(state: &Arc<AppState>, model: &str) {
        let db = state.db.clone();
        let value = serde_json::json!({ "model": model }).to_string();
        tokio::task::spawn_blocking(move || {
            db.plugin_store_put_blocking(
                crate::routes::settings::SETTINGS_NS,
                crate::routes::settings::SETTINGS_COLLECTION,
                crate::routes::settings::DEFAULT_MODEL_KEY,
                &value,
            )
        })
        .await
        .unwrap()
        .unwrap();
    }

    #[tokio::test]
    async fn unset_session_model_with_ollama_default_resolves_to_ollamas_cheapest() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        register_ollama(&state).await;
        set_default_model(&state, "ollama:llama3").await;

        let effective = resolve_effective_model(&state, "default", None).await;
        assert_eq!(effective, "ollama:llama3");

        let (provider_id, _) = crate::provider::registry::ProviderRegistry::parse_model_id(
            &effective,
            crate::provider::manager::DEFAULT_PROVIDER,
        );
        assert_eq!(provider_id, "ollama");
        let cheap = state
            .provider_registry
            .cheapest_model(&provider_id, None)
            .await;
        assert_eq!(cheap.as_deref(), Some("echo"));
    }

    #[tokio::test]
    async fn pinned_model_bypasses_default_setting() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        register_ollama(&state).await;
        set_default_model(&state, "ollama:llama3").await;

        let effective = resolve_effective_model(&state, "claude:opus", None).await;
        assert_eq!(effective, "claude:opus");
    }

    #[tokio::test]
    async fn no_configured_default_and_no_usable_candidate_passes_literal_through() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());

        let effective = resolve_effective_model(&state, "default", None).await;
        assert_eq!(effective, "default");
    }

    #[tokio::test]
    async fn auto_prehatch_target_excludes_hidden_models() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        register_ollama(&state).await;
        let hidden_models = mock_model_infos()
            .into_iter()
            .filter(|model| model.id != "echo")
            .map(|model| format!("ollama:{}", model.id))
            .collect();
        crate::provider::availability::AvailabilitySettings {
            hidden_models,
            ..Default::default()
        }
        .save(&state.db)
        .await
        .unwrap();

        assert_eq!(
            resolve_effective_model(&state, "auto", None).await,
            "ollama:echo"
        );
    }

    #[test]
    fn only_client_voice_sources_are_accepted() {
        assert_eq!(client_voice_source(Some("voice-mic")), Some("voice-mic"));
        assert_eq!(
            client_voice_source(Some("voice-typed")),
            Some("voice-typed")
        );
        // A client can't pass its text off as a server-side relay.
        assert_eq!(client_voice_source(Some("voice-relay")), None);
        assert_eq!(client_voice_source(None), None);
    }
}

#[cfg(test)]
mod speaker_turn_tests {
    use super::*;
    use crate::auth::middleware::tests::{seed_authenticated_user, test_state};
    use crate::db::models::{NewFolder, NewSession};
    use crate::service::audio_outputs::replies::test_hook;
    use serde_json::{Value, json};

    /// An admin, a folder and the default assistant's voice session (fresh
    /// id: the turn route is process-wide state) running `model`.
    async fn voice_state(dir: &std::path::Path, model: &str) -> (Arc<AppState>, String) {
        let state = test_state(dir);
        crate::provider::test_double::register_mock_provider(&state.provider_registry).await;
        seed_authenticated_user(&state, "admin").await;
        state
            .db
            .create_folder(NewFolder {
                id: "f".into(),
                name: "f".into(),
                path: dir.to_string_lossy().into_owned(),
                created_at: "now".into(),
            })
            .await
            .unwrap();
        let sid = uuid::Uuid::new_v4().to_string();
        state
            .db
            .create_session(NewSession {
                id: sid.clone(),
                name: "Assistant".into(),
                folder_id: "f".into(),
                model: Some(model.into()),
                expert_kind: Some(crate::service::voice_relay::VOICE_EXPERT_KIND.into()),
                is_expert: true,
                created_at: "now".into(),
                last_activity: "now".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let assistant = state.db.default_assistant().await.unwrap();
        state
            .db
            .set_assistant_session(&assistant.id, Some(&sid))
            .await
            .unwrap();
        (state, sid)
    }

    async fn events_of(state: &AppState, sid: &str, kind: &str) -> Vec<Value> {
        state
            .db
            .list_events_by_session(sid, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == kind)
            .map(|e| serde_json::from_str(&e.data).unwrap())
            .collect()
    }

    fn admin() -> AuthUser {
        AuthUser {
            user_id: "u1".into(),
            role: "admin".into(),
            session_id: String::new(),
        }
    }

    #[test]
    fn a_request_body_cannot_name_a_speaker() {
        let body: SendMessageRequest = serde_json::from_value(json!({
            "text": "hi", "speaker": "spk", "source": "voice-speaker",
        }))
        .unwrap();
        assert_eq!(body.speaker, None);
        assert_eq!(client_voice_source(body.source.as_deref()), None);
    }

    /// A turn a speaker heard is a `voice-speaker` user turn tagged with the
    /// speaker; its reply is stamped for that speaker and finishes its turn
    /// there. A typed turn after it answers in the browser.
    #[tokio::test]
    async fn a_speaker_turn_is_answered_on_its_speaker_and_a_typed_one_in_the_browser() {
        let dir = tempfile::tempdir().unwrap();
        let (state, sid) = voice_state(dir.path(), "mock:echo").await;

        send_speaker_turn(&state, &sid, "what time is it".into(), "spk-a")
            .await
            .unwrap();
        let users = events_of(&state, &sid, "user").await;
        assert_eq!(users[0]["text"], "what time is it");
        assert_eq!(users[0]["source"], "voice-speaker");
        assert_eq!(users[0]["audio_output_id"], "spk-a");
        let texts = events_of(&state, &sid, "agent-text").await;
        assert_eq!(texts[0]["audio_output_id"], "spk-a");
        // The speaker row does not exist here, so nothing was spoken.
        assert_eq!(
            test_hook::finished(&sid),
            vec![("spk-a".to_string(), false)]
        );

        let _ = send_user_text(&state, &sid, admin(), "typed".into())
            .await
            .unwrap();
        let users = events_of(&state, &sid, "user").await;
        assert!(users[1].get("source").is_none());
        assert!(users[1].get("audio_output_id").is_none());
        let texts = events_of(&state, &sid, "agent-text").await;
        assert_eq!(texts[1]["audio_output_id"], Value::Null);
        assert_eq!(test_hook::finished(&sid).len(), 1);
        crate::service::audio_outputs::routing::begin_turn(&sid, None);
        crate::service::voice_gate::forget(&sid);
    }

    /// Two speakers talk while the assistant is busy: each turn waits in the
    /// queue, goes out on its own (never merged) and answers on its speaker.
    #[tokio::test]
    async fn queued_turns_from_two_speakers_keep_their_own_speakers() {
        let dir = tempfile::tempdir().unwrap();
        let (state, sid) = voice_state(dir.path(), "mock:block").await;
        let _ = send_user_text(&state, &sid, admin(), "busy".into())
            .await
            .unwrap();
        assert!(state.session_manager.is_running(&sid).await);
        send_speaker_turn(&state, &sid, "kitchen".into(), "spk-a")
            .await
            .unwrap();
        send_speaker_turn(&state, &sid, "office".into(), "spk-b")
            .await
            .unwrap();
        assert_eq!(state.db.list_queued_messages(&sid).await.unwrap().len(), 2);

        state.session_manager.cancel_and_wait(&sid).await;
        let drain = || {
            let state = state.clone();
            let sid = sid.clone();
            async move {
                state
                    .session_manager
                    .drain_queued(
                        &sid,
                        &state.db,
                        &state.broadcaster,
                        SpawnConfig {
                            model: "mock:echo".into(),
                            ..Default::default()
                        },
                        &state.config.data_dir,
                    )
                    .await
                    .unwrap()
            }
        };
        assert!(drain().await);
        // The first speaker's turn went alone; the second still waits.
        let left = state.db.list_queued_messages(&sid).await.unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].text, "office");
        assert!(drain().await);
        assert!(
            state
                .db
                .list_queued_messages(&sid)
                .await
                .unwrap()
                .is_empty()
        );

        let texts: Vec<(String, Value)> = events_of(&state, &sid, "agent-text")
            .await
            .into_iter()
            .map(|t| {
                (
                    t["text"].as_str().unwrap().to_owned(),
                    t["audio_output_id"].clone(),
                )
            })
            .collect();
        assert_eq!(
            texts,
            vec![
                ("kitchen".to_string(), json!("spk-a")),
                ("office".to_string(), json!("spk-b")),
            ]
        );
        let users = events_of(&state, &sid, "user").await;
        assert_eq!(users[1]["audio_output_id"], "spk-a");
        assert_eq!(users[2]["audio_output_id"], "spk-b");
        assert_eq!(
            test_hook::finished(&sid),
            vec![("spk-a".to_string(), false), ("spk-b".to_string(), false)]
        );
        crate::service::audio_outputs::routing::begin_turn(&sid, None);
        crate::service::voice_gate::forget(&sid);
    }
}

//! Controlling another session (`interrupt`, `terminate`, `clear`,
//! `set_model`, `send_message`).

use std::sync::Arc;

use serde::Deserialize;

use super::context::{InvocationContext, LiveAttachment, LiveHost};
use super::sessions_write::caller_is_voice_blocking;
use super::{error_json, require_session};
use crate::db::Db;

// ── Session control (gated: `session_control`) ────────────────────────
//
// Control another session by id. Same-folder targets are free; cross-folder
// targets require an Always / Once grant in the plugin document store (see
// `session_control_auth`). Every action is fire-and-forget via the LiveHost.

/// Largest single attachment a session-control `send_message` accepts,
/// matching the HTTP attachment upload cap.
const SEND_ATTACHMENT_MAX_BYTES: usize = 10 * 1024 * 1024;

#[derive(serde::Deserialize)]
struct SessionControlRequest {
    session_id: String,
}

#[derive(serde::Deserialize)]
struct SendMessageRequest {
    session_id: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    attachments: Vec<SendAttachment>,
}

#[derive(serde::Deserialize)]
struct SendAttachment {
    filename: String,
    mime_type: String,
    data_base64: String,
}

fn control_session(
    db: &Db,
    plugin_id: &str,
    inv: &InvocationContext,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
    action_name: &str,
    action: impl FnOnce(Arc<dyn LiveHost>, String),
) -> String {
    let req: SessionControlRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let target = match require_session(db, &req.session_id) {
        Ok(s) => s,
        Err(e) => return error_json(e),
    };
    if let Err(e) = crate::plugin::session_control_auth::authorize(db, plugin_id, inv, &target) {
        return error_json(e);
    }
    let sid = target.id;
    let Some(live) = live else {
        return error_json("live control unavailable");
    };
    action(live, sid.clone());
    serde_json::json!({ "ok": true, "session_id": sid, "action": action_name }).to_string()
}

pub(crate) fn interrupt_session_impl(
    db: &Db,
    plugin_id: &str,
    inv: &InvocationContext,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    control_session(db, plugin_id, inv, input, live, "interrupt", |live, sid| {
        live.interrupt_session(sid)
    })
}

pub(crate) fn terminate_agent_impl(
    db: &Db,
    plugin_id: &str,
    inv: &InvocationContext,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    control_session(db, plugin_id, inv, input, live, "terminate", |live, sid| {
        live.terminate_agent(sid)
    })
}

pub(crate) fn clear_session_impl(
    db: &Db,
    plugin_id: &str,
    inv: &InvocationContext,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    control_session(db, plugin_id, inv, input, live, "clear", |live, sid| {
        live.clear_session(sid)
    })
}

#[derive(Deserialize)]
struct SetSessionModelRequest {
    session_id: String,
    model: String,
}

/// `peckboard_set_session_model` — switch an existing session to another
/// model, effective from its next turn (a running turn finishes on the old
/// one). Same authorization as the other control calls: same folder free,
/// cross-folder needs an Always / Once grant (`session_control_auth`).
///
/// Only a plain switch — same provider and account, or a session with no
/// conversation yet — where `--resume` carries the context. Crossing a
/// provider / account boundary needs the handover the session's Model menu
/// runs (`PATCH /api/sessions/:id`), so it is refused here rather than
/// silently starting the session cold.
pub(crate) fn set_session_model_impl(
    db: &Db,
    plugin_id: &str,
    inv: &InvocationContext,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    let req: SetSessionModelRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let model = req.model.trim().to_string();
    if model.is_empty() {
        return error_json("model is required");
    }
    if let Err(e) = crate::provider::registry::check_model(Some(&model)) {
        return error_json(e);
    }
    let target = match require_session(db, &req.session_id) {
        Ok(s) => s,
        Err(e) => return error_json(e),
    };
    if let Err(e) = crate::plugin::session_control_auth::authorize(db, plugin_id, inv, &target) {
        return error_json(e);
    }
    if target.sealed_at.is_some() {
        return error_json("that session is sealed and runs no agent again");
    }
    if target.handover_to_model.is_some() {
        return error_json(
            "that session is in the middle of a model handover; try again when it finishes",
        );
    }
    let app_default = db
        .plugin_store_get_blocking(
            crate::routes::settings::SETTINGS_NS,
            crate::routes::settings::SETTINGS_COLLECTION,
            crate::routes::settings::DEFAULT_MODEL_KEY,
        )
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
        .filter(|m| !crate::provider::is_auto_model(m));
    let current = target
        .model
        .clone()
        .or(app_default)
        .unwrap_or_else(|| "default".to_string());
    if target.conversation_id.is_some() && crate::handover::needs_handover(&current, &model) {
        return error_json(format!(
            "switching from {current} to {model} crosses a provider or account, which needs a \
             context handover; switch it from that session's Model menu instead"
        ));
    }
    let update = crate::db::models::UpdateSession {
        model: Some(Some(model.clone())),
        ..Default::default()
    };
    match db.update_session_blocking(&target.id, update) {
        Ok(Some(_)) => {}
        Ok(None) => return error_json("session not found"),
        Err(e) => return error_json(e),
    }
    // The live child was spawned with the old --model: recycle it once its
    // current turn ends so the next turn runs on the new one.
    if let Some(live) = live {
        live.recycle_agent_after_turn(target.id.clone());
    }
    serde_json::json!({
        "ok": true,
        "session_id": target.id,
        "from": current,
        "model": model,
        "takes_effect": "next turn",
    })
    .to_string()
}

/// `peckboard_send_message` — deliver a message (with optional base64 image /
/// file attachments) to a session and resume it (same-folder free; cross-
/// folder needs Always/Once — see `session_control_auth`).
pub(crate) fn send_message_impl(
    db: &Db,
    plugin_id: &str,
    inv: &InvocationContext,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    use base64::Engine as _;

    let req: SendMessageRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let target = match require_session(db, &req.session_id) {
        Ok(s) => s,
        Err(e) => return error_json(e),
    };
    if let Err(e) = crate::plugin::session_control_auth::authorize(db, plugin_id, inv, &target) {
        return error_json(e);
    }
    if req.text.trim().is_empty() && req.attachments.is_empty() {
        return error_json("send_message requires non-empty text or at least one attachment");
    }
    // Focus mode: the user is talking to that chat right now, so hold the
    // message instead of dropping it into their conversation. Not for the
    // user's own requests (the voice Assistant acting on what they said, or
    // an authenticated user request).
    if !inv.authority
        && !caller_is_voice_blocking(db, inv)
        && let Some(held) = crate::service::chat_focus::maybe_hold_blocking(
            db,
            &target,
            inv.session_id.as_deref(),
            &req.text,
            !req.attachments.is_empty(),
        )
    {
        return held.to_string();
    }
    let sid = target.id;

    let mut attachments = Vec::with_capacity(req.attachments.len());
    for a in req.attachments {
        let data = match base64::engine::general_purpose::STANDARD.decode(a.data_base64.as_bytes())
        {
            Ok(b) => b,
            Err(e) => return error_json(format!("invalid base64 for '{}': {e}", a.filename)),
        };
        if data.len() > SEND_ATTACHMENT_MAX_BYTES {
            return error_json(format!(
                "attachment '{}' is {} bytes (max {SEND_ATTACHMENT_MAX_BYTES})",
                a.filename,
                data.len()
            ));
        }
        attachments.push(LiveAttachment {
            filename: a.filename,
            mime_type: a.mime_type,
            data,
        });
    }

    let Some(live) = live else {
        return error_json("live control unavailable");
    };
    let count = attachments.len();
    live.send_message(sid.clone(), req.text, attachments);
    serde_json::json!({ "ok": true, "session_id": sid, "attachments": count }).to_string()
}

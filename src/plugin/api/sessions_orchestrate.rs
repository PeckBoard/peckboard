//! Unattended orchestration (`orchestrate_send`, `_create_session`,
//! `_set_prompt`, `_session_state`, `_terminate`).

use std::sync::Arc;

use serde::Deserialize;

use super::context::LiveHost;
use super::{error_json, require_session};
use crate::db::Db;

// ── Orchestrate: unattended session control (gated, context-free) ────
//
// `session_orchestrate` is a STANDING grant: approving a plugin that
// requests it authorizes these actions with no caller context at all, so
// they work from lifecycle dispatches (`timer.tick`, `session.agent.ended`)
// where the context-checked twins above refuse. Folder-blind by design — an
// orchestrating plugin acts on sessions the user configured, not on a
// caller's behalf — so there is no per-call cross-folder gate; the
// permission itself is the approval surface. Deliberately a separate,
// minimal set rather than a relaxation of the existing gates: the
// context-checked functions stay context-checked.

#[derive(Deserialize)]
struct OrchestrateSendRequest {
    session_id: String,
    text: String,
    /// Wipe the session's transcript before delivering — an orchestrator
    /// brain starts every run with fresh context; its session memory (which
    /// a clear never touches) carries what it must remember.
    #[serde(default)]
    fresh: bool,
    /// With `fresh`: the model the session must run this turn on. A brain
    /// keeps the model it was created with, so an orchestrator whose model
    /// was changed later passes it on every run. Applied only together
    /// with the wipe — no conversation is left to carry over, so crossing a
    /// provider or account needs no handover. Ignored without `fresh`.
    #[serde(default)]
    model: Option<String>,
}

pub(crate) fn orchestrate_send_impl(
    db: &Db,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    let req: OrchestrateSendRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if req.text.trim().is_empty() {
        return error_json("orchestrate_send requires non-empty text");
    }
    let target = match require_session(db, &req.session_id) {
        Ok(s) => s,
        Err(e) => return error_json(e),
    };
    let Some(live) = live else {
        return error_json("live control unavailable");
    };
    let wanted = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty());
    if let Some(model) = wanted
        && req.fresh
        && target.sealed_at.is_none()
        && target.model.as_deref() != Some(model)
    {
        if let Err(e) = crate::provider::registry::check_model(Some(model)) {
            return error_json(e);
        }
        let update = crate::db::models::UpdateSession {
            model: Some(Some(model.to_string())),
            ..Default::default()
        };
        // Written before the wipe is queued: the wipe kills any idle child,
        // so the run spawns a new one that reads this row.
        match db.update_session_blocking(&target.id, update) {
            Ok(Some(_)) => {}
            Ok(None) => return error_json("session not found"),
            Err(e) => return error_json(e),
        }
    }
    if req.fresh {
        live.clear_then_send(target.id.clone(), req.text);
    } else {
        live.send_message(target.id.clone(), req.text, Vec::new());
    }
    serde_json::json!({ "ok": true, "session_id": target.id }).to_string()
}

#[derive(Deserialize)]
struct OrchestrateCreateSessionRequest {
    folder_id: String,
    name: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    system_prompt: Option<String>,
}

pub(crate) fn orchestrate_create_session_impl(db: &Db, input: &str) -> String {
    let req: OrchestrateCreateSessionRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Err(e) = crate::provider::registry::check_model(req.model.as_deref()) {
        return error_json(e);
    }
    if req.name.trim().is_empty() {
        return error_json("name is required");
    }
    // The folder must be named explicitly (no caller scope to inherit) and
    // must exist — a typo'd id would otherwise create an unreachable session.
    match db.get_folder_blocking(req.folder_id.trim()) {
        Ok(Some(_)) => {}
        Ok(None) => return error_json(format!("folder not found: {}", req.folder_id.trim())),
        Err(e) => return error_json(e.to_string()),
    }
    // Mirror create_session_impl's cap so a runaway prompt can't bloat the row.
    if let Some(ref sp) = req.system_prompt
        && sp.len() > 100_000
    {
        return error_json(format!(
            "system_prompt too long ({} > 100000 chars)",
            sp.len()
        ));
    }
    let now = chrono::Utc::now().to_rfc3339();
    let new = crate::db::models::NewSession {
        id: uuid::Uuid::new_v4().to_string(),
        name: req.name,
        folder_id: req.folder_id.trim().to_string(),
        model: req.model,
        effort: req.effort,
        system_prompt: req.system_prompt,
        created_at: now.clone(),
        last_activity: now,
        // No caller session to inherit from: the sole user on single-user
        // installs, else NULL.
        user_id: db.resolve_spawned_session_owner_blocking(None),
        ..Default::default()
    };
    match db.create_session_blocking(new) {
        Ok(session) => serde_json::json!({ "session": session }).to_string(),
        Err(e) => error_json(e),
    }
}

#[derive(Deserialize)]
struct OrchestrateSetPromptRequest {
    session_id: String,
    #[serde(default)]
    system_prompt: Option<String>,
}

pub(crate) fn orchestrate_set_prompt_impl(db: &Db, input: &str) -> String {
    const MAX_LEN: usize = 100_000;
    let req: OrchestrateSetPromptRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Some(ref p) = req.system_prompt
        && p.len() > MAX_LEN
    {
        return error_json(format!(
            "system_prompt too long ({} > {MAX_LEN} chars)",
            p.len()
        ));
    }
    if let Err(e) = require_session(db, &req.session_id) {
        return error_json(e);
    }
    let was_set = req.system_prompt.is_some();
    match db.set_session_system_prompt_blocking(req.session_id.trim(), req.system_prompt, None) {
        Ok(Some(session)) => serde_json::json!({
            "session_id": session.id,
            "session_name": session.name,
            "system_prompt_set": was_set,
        })
        .to_string(),
        Ok(None) => error_json("session not found"),
        Err(e) => error_json(e),
    }
}

#[derive(Deserialize)]
struct OrchestrateSessionStateRequest {
    session_id: String,
}

pub(crate) fn orchestrate_session_state_impl(db: &Db, input: &str) -> String {
    let req: OrchestrateSessionStateRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let id = req.session_id.trim();
    if id.is_empty() {
        return error_json("session_id is required");
    }
    match db.get_session_blocking(id) {
        Ok(Some(s)) => serde_json::json!({
            "exists": true,
            "session": {
                "id": s.id,
                "name": s.name,
                "folder_id": s.folder_id,
                "model": s.model,
                "is_worker": s.is_worker,
                "last_activity": s.last_activity,
            },
        })
        .to_string(),
        Ok(None) => serde_json::json!({ "exists": false }).to_string(),
        Err(e) => error_json(e.to_string()),
    }
}

#[derive(Deserialize)]
struct OrchestrateTerminateRequest {
    session_id: String,
}

/// `peckboard_orchestrate_terminate` — stop a session's agent process (the
/// transcript stays), e.g. an orchestrator's brain when the orchestrator is
/// deleted. Fire-and-forget like `terminate_agent`; a session with no running
/// agent is a no-op.
pub(crate) fn orchestrate_terminate_impl(
    db: &Db,
    input: &str,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    let req: OrchestrateTerminateRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let target = match require_session(db, &req.session_id) {
        Ok(s) => s,
        Err(e) => return error_json(e),
    };
    let Some(live) = live else {
        return error_json("live control unavailable");
    };
    live.terminate_agent(target.id.clone());
    serde_json::json!({ "ok": true, "session_id": target.id }).to_string()
}

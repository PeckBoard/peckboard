//! Reading sessions (`get_session`, `list_sessions`, `list_sessions_brief`,
//! `session_events`, `read_session_events`, `list_all_sessions`,
//! `session_meta_get`).

use serde::Deserialize;

use super::context::InvocationContext;
use super::{
    decode_doc, error_json, fetch_owned_visible_session, require_session, session_visible_to,
};
use crate::db::Db;

#[derive(Deserialize)]
struct SessionMetaGetRequest {
    session_id: String,
}

#[derive(Deserialize)]
struct SessionEventsRequest {
    session_id: String,
    #[serde(default)]
    after_seq: Option<i32>,
    #[serde(default)]
    limit: Option<i64>,
}

pub(crate) fn session_meta_get_impl(db: &Db, plugin_id: &str, input: &str) -> String {
    let req: SessionMetaGetRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    match db.plugin_session_meta_get_blocking(req.session_id.trim(), plugin_id) {
        Ok(raw) => serde_json::json!({ "value": decode_doc(raw) }).to_string(),
        Err(e) => error_json(e),
    }
}

/// Read a slim tail of a session's event log for visualization: the `seq`,
/// `kind`, and (when the payload carries one) the tool `name` of each event
/// after `after_seq` (default 0 → from the beginning), oldest-first, capped at
/// `limit` (clamped to 1..=200, default 200). Deliberately omits the event
/// `data` payloads — it surfaces only low-sensitivity activity metadata (which
/// tool ran, in what order), never message text or tool arguments.
pub(crate) fn session_events_impl(db: &Db, input: &str) -> String {
    let req: SessionEventsRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let after_seq = req.after_seq.unwrap_or(0);
    let limit = req.limit.unwrap_or(200).clamp(1, 200);
    match db.events_since_blocking(req.session_id.trim(), after_seq, limit) {
        Ok(events) => {
            let latest_seq = events.last().map(|e| e.seq);
            let items: Vec<serde_json::Value> = events
                .into_iter()
                .map(|e| {
                    // Slim by design: seq + kind + the tool name only, never `data`.
                    let name = serde_json::from_str::<serde_json::Value>(&e.data)
                        .ok()
                        .and_then(|d| d.get("name").and_then(|n| n.as_str()).map(String::from));
                    serde_json::json!({ "seq": e.seq, "kind": e.kind, "name": name })
                })
                .collect();
            serde_json::json!({ "events": items, "latest_seq": latest_seq }).to_string()
        }
        Err(e) => error_json(e),
    }
}
#[derive(Deserialize)]
struct GetSessionRequest {
    session_id: String,
}

#[derive(Deserialize)]
struct ListSessionsRequest {
    /// When true, only sessions in the caller's *own* project (and globals)
    /// are returned; otherwise all sessions the caller may see (its folder,
    /// its project, or global) that this plugin manages.
    #[serde(default)]
    project_only: bool,
}

/// `peckboard_get_session` — read one session the plugin manages and the
/// caller may see.
pub(crate) fn get_session_impl(
    db: &Db,
    plugin_id: &str,
    input: &str,
    inv: &InvocationContext,
) -> String {
    let req: GetSessionRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    match fetch_owned_visible_session(db, plugin_id, req.session_id.trim(), inv) {
        Ok(session) => serde_json::json!({ "session": session }).to_string(),
        Err(e) => error_json(e),
    }
}

/// `peckboard_list_sessions` — list the sessions this plugin manages (carry
/// its `plugin_session_meta`) that the caller may see. Returns each session
/// plus its `meta` blob so the plugin needn't round-trip per id. Sorted by
/// `last_activity` desc.
pub(crate) fn list_sessions_impl(
    db: &Db,
    plugin_id: &str,
    input: &str,
    inv: &InvocationContext,
) -> String {
    let req: ListSessionsRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let metas = match db.plugin_session_meta_list_blocking(plugin_id) {
        Ok(m) => m,
        Err(e) => return error_json(e),
    };
    let mut out: Vec<serde_json::Value> = Vec::new();
    for (session_id, raw) in metas {
        let Ok(Some(session)) = db.get_session_blocking(&session_id) else {
            continue; // meta orphaned (session gone) — skip
        };
        if !session_visible_to(&session, inv) {
            continue;
        }
        // `project_only` narrows an MCP caller to its own project; it has no
        // meaning for an authenticated user (who sees every project anyway).
        if !inv.authority
            && req.project_only
            && session.project_id.is_some()
            && session.project_id != inv.project_id
        {
            continue;
        }
        out.push(serde_json::json!({
            "session": session,
            "meta": decode_doc(Some(raw)),
        }));
    }
    out.sort_by(|a, b| {
        let la = a["session"]["last_activity"].as_str().unwrap_or("");
        let lb = b["session"]["last_activity"].as_str().unwrap_or("");
        lb.cmp(la)
    });
    serde_json::json!({ "sessions": out }).to_string()
}

#[derive(serde::Deserialize)]
struct FindSessionsRequest {
    /// Optional case-insensitive substring filter over session id, name,
    /// conversation_id, model, and folder_id. Omit to list every session.
    #[serde(default)]
    query: Option<String>,
}

/// Shared body for the no-argument control actions (interrupt / terminate /
/// clear): parse `{session_id}`, confirm it exists, then fire `action`.
/// `peckboard_list_all_sessions` — folder-blind session discovery for
/// session-control. Where `peckboard_list_sessions` is ownership- and
/// visibility-scoped, this returns EVERY session in the instance so a
/// controller can resolve a target anywhere (e.g. map a `conversation_id` to
/// its `session_id`). Gated on the same `session_control` permission as the
/// action host functions, with no invocation/folder boundary. An optional
/// `query` filters (case-insensitive substring) over id, name,
/// conversation_id, model, and folder_id. Sessions come newest-first.
pub(crate) fn list_all_sessions_impl(db: &Db, input: &str) -> String {
    let req: FindSessionsRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let sessions = match db.list_sessions_blocking() {
        Ok(s) => s,
        Err(e) => return error_json(e.to_string()),
    };
    let needle = req
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let matches = |s: &crate::db::models::Session, q: &str| {
        let opt = |v: &Option<String>| v.as_deref().unwrap_or("").to_lowercase();
        s.id.to_lowercase().contains(q)
            || s.name.to_lowercase().contains(q)
            || opt(&s.conversation_id).contains(q)
            || opt(&s.model).contains(q)
            || s.folder_id.to_lowercase().contains(q)
    };
    let out: Vec<serde_json::Value> = sessions
        .into_iter()
        .filter(|s| match &needle {
            None => true,
            Some(q) => matches(s, q),
        })
        .map(|s| {
            serde_json::json!({
                "session_id": s.id,
                "name": s.name,
                "folder_id": s.folder_id,
                "project_id": s.project_id,
                "conversation_id": s.conversation_id,
                "model": s.model,
                "is_worker": s.is_worker,
                "is_expert": s.is_expert,
                "card_id": s.card_id,
                "last_activity": s.last_activity,
            })
        })
        .collect();
    serde_json::json!({ "sessions": out }).to_string()
}

/// `peckboard_list_sessions_brief` — slim, read-only enumeration of every
/// session for visualization plugins (e.g. chicken-coop's one-bird-per-
/// session roster): kind flags and lineage only. Deliberately omits
/// conversation ids, models, folder ids, and prompt content; gated on
/// `session_read` like `peckboard_session_events`.
pub(crate) fn list_sessions_brief_impl(db: &Db) -> String {
    let sessions = match db.list_sessions_blocking() {
        Ok(s) => s,
        Err(e) => return error_json(e.to_string()),
    };
    let out: Vec<serde_json::Value> = sessions
        .into_iter()
        .map(|s| {
            serde_json::json!({
                "session_id": s.id,
                "name": s.name,
                "is_worker": s.is_worker,
                "is_expert": s.is_expert,
                "expert_kind": s.expert_kind,
                "card_id": s.card_id,
                "project_id": s.project_id,
                "parent_session_id": s.parent_session_id,
                "is_temp": s.is_temp,
                "repeating_task_id": s.repeating_task_id,
                "last_activity": s.last_activity,
                "subagent_completed_at": s.subagent_completed_at,
            })
        })
        .collect();
    serde_json::json!({ "sessions": out }).to_string()
}

#[derive(serde::Deserialize)]
struct ReadSessionEventsRequest {
    session_id: String,
    /// Events to return from the tail (default 50, capped at 200).
    #[serde(default)]
    last_n: Option<i64>,
}

/// `peckboard_read_session_events` — the READ twin of the control actions
/// above: a session's recent event tail, in the same summarized shape the
/// core `read_worker_session` MCP tool returns.
///
/// Two boundaries, both required:
///
/// 1. `session_control_auth::authorize` — same folder free, cross-folder
///    needs the Always/Once grant the session-control plugin writes after
///    the user approves. Re-checked here, not just in wasm.
/// 2. `auth::access::may_access_session` — the caller's *user* must already
///    be allowed at the target (owner / admin / board-attached session).
///    A read discloses transcript content, so unlike interrupt/terminate it
///    cannot be unlocked by a cross-folder approval alone: one user's
///    approval must not hand an agent another user's private chat.
///
/// Every rejection of boundary 2 uses "not found" framing, matching
/// `read_worker_session`, so a caller can't probe for ids it may not read.
pub(crate) fn read_session_events_impl(
    db: &Db,
    plugin_id: &str,
    inv: &InvocationContext,
    input: &str,
) -> String {
    let req: ReadSessionEventsRequest = match serde_json::from_str(input) {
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
    if !caller_may_read_session(db, inv, &target) {
        return error_json(format!("session not found: {}", target.id));
    }

    let limit = req.last_n.unwrap_or(50).clamp(1, 200);
    let events = match db.events_tail_blocking(&target.id, limit) {
        Ok(e) => e,
        Err(e) => return error_json(e.to_string()),
    };
    let items: Vec<serde_json::Value> = events
        .iter()
        .map(crate::service::mcp_server::summarize_event)
        .collect();
    serde_json::json!({
        "ok": true,
        "session_id": target.id,
        "session_name": target.name,
        "is_worker": target.is_worker,
        "event_count": items.len(),
        "events": items,
    })
    .to_string()
}

/// Whether the user behind the *caller* session may read `target`, per the
/// same rule the HTTP/WS layers enforce. A caller session with no owner
/// (legacy / system row) only ever reaches board-attached sessions.
fn caller_may_read_session(
    db: &Db,
    inv: &InvocationContext,
    target: &crate::db::models::Session,
) -> bool {
    let Some(caller_id) = inv.session_id.as_deref().filter(|s| !s.is_empty()) else {
        return false;
    };
    if caller_id == target.id {
        return true;
    }
    let caller_user = match db.get_session_blocking(caller_id) {
        Ok(Some(s)) => s.user_id,
        _ => None,
    };
    let is_admin = caller_user
        .as_deref()
        .and_then(|uid| db.user_is_admin_blocking(uid).ok())
        .unwrap_or(false);
    crate::auth::access::may_access_session(
        is_admin,
        caller_user.as_deref().unwrap_or(""),
        target.user_id.as_deref(),
        target.project_id.as_deref(),
    )
}

//! Runtime-neutral host operations.
//!
//! The plugin-facing capabilities (cards, store, sessions, files, HTTP,
//! programs, questions, ...) implemented once. Every operation is
//! JSON-string-in / JSON-string-out and returns an `{"error": ...}` object
//! instead of panicking. Capability checks happen before they run (the
//! plugin runtime's guard, see [`server_host`]); the scoped operations take
//! the trusted [`InvocationContext`] / [`TrustedCaller`] they need as
//! arguments. Core code (common MCP tools, background tasks, link previews,
//! system prompts) calls the same functions directly.
//!
//! One file per capability group of the plugin manifest.

pub(crate) mod cards;
mod context;
pub(crate) mod exec;
pub(crate) mod files;
pub(crate) mod http;
pub(crate) mod models;
pub(crate) mod paths;
pub(crate) mod plugin_exec;
pub(crate) mod projects;
pub(crate) mod questions;
pub(crate) mod server_host;
pub(crate) mod sessions_control;
pub(crate) mod sessions_orchestrate;
pub(crate) mod sessions_read;
pub(crate) mod sessions_write;
pub(crate) mod settings;
pub(crate) mod ssh_keys;
pub(crate) mod store;
#[cfg(test)]
mod tests;

pub(crate) use context::{InvocationContext, TrustedCaller, UserContext};
pub use context::{LiveAttachment, LiveHost};

use crate::db::Db;

/// The JSON error envelope every host function returns on failure.
pub(in crate::plugin) fn error_json(msg: impl std::fmt::Display) -> String {
    serde_json::json!({ "error": msg.to_string() }).to_string()
}

// ── Generic plugin storage host functions (Phase A / A4) ──────────────
//
// All gated: a plugin without the matching permission gets an `{"error":..}`.
// `data` fields are arbitrary JSON the plugin owns; core stores them verbatim
// and never queries into them.

/// Max serialized size of a stored document / session-meta blob (256 KiB).
const PLUGIN_DOC_MAX_BYTES: usize = 256 * 1024;

/// Reject empty / oversized identifiers so a misbehaving plugin can't bloat
/// the key space.
pub(in crate::plugin) fn validate_id(label: &str, value: &str) -> Result<(), String> {
    let v = value.trim();
    if v.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if v.len() > 256 {
        return Err(format!("{label} exceeds 256 bytes"));
    }
    Ok(())
}

/// Serialize a plugin-supplied JSON value for storage, enforcing the size cap.
pub(in crate::plugin) fn encode_doc(data: &serde_json::Value) -> Result<String, String> {
    let s = serde_json::to_string(data).map_err(|e| format!("invalid data: {e}"))?;
    if s.len() > PLUGIN_DOC_MAX_BYTES {
        return Err(format!("data exceeds {PLUGIN_DOC_MAX_BYTES} bytes"));
    }
    Ok(s)
}

/// Parse a stored raw document back to JSON; a row whose JSON has rotted
/// surfaces as `null` rather than failing the read.
pub(in crate::plugin) fn decode_doc(raw: Option<String>) -> serde_json::Value {
    match raw {
        Some(s) => serde_json::from_str(&s).unwrap_or(serde_json::Value::Null),
        None => serde_json::Value::Null,
    }
}

/// Whether the caller (per its trusted context) may see `session`. An
/// authenticated user (`authority`) sees what that user may access in core
/// ([`user_may_access_session`]: own sessions, board-attached ones, all as
/// admin), the rule of core's own `/api/*` routes. An MCP tool call is held
/// to the hard scope floor: same folder, same project, or a global
/// (`project_id` NULL) session.
pub(in crate::plugin) fn session_visible_to(
    db: &Db,
    session: &crate::db::models::Session,
    inv: &InvocationContext,
) -> bool {
    if inv.authority {
        return user_may_access_session(db, inv.user_id.as_deref(), session);
    }
    if session.project_id.is_none() {
        return true; // global session — visible across folders/projects
    }
    if inv.folder_id.as_deref() == Some(session.folder_id.as_str()) {
        return true; // same folder
    }
    inv.project_id.is_some() && inv.project_id == session.project_id
}

/// Whether signed-in user `user_id` may access `session`, per
/// [`crate::auth::access::may_access_session`] (admin, owner, or a
/// board-attached session). No user (or an empty id) is treated as a
/// non-admin who owns nothing, so it reaches board-attached sessions only.
pub(in crate::plugin) fn user_may_access_session(
    db: &Db,
    user_id: Option<&str>,
    session: &crate::db::models::Session,
) -> bool {
    let Some(uid) = user_id.map(str::trim).filter(|u| !u.is_empty()) else {
        return session.project_id.is_some();
    };
    let is_admin = db.user_is_admin_blocking(uid).unwrap_or(false);
    crate::auth::access::may_access_session(
        is_admin,
        uid,
        session.user_id.as_deref(),
        session.project_id.as_deref(),
    )
}

/// Load a session and authorize it for this plugin + caller: it must carry the
/// plugin's `plugin_session_meta` (ownership) *and* be visible to the caller
/// (scope floor). Used by the data functions (get / update / append-event),
/// where a plugin should only reach a session it manages. Returns a uniform
/// `"session not found"` on any failure so a plugin can't probe for sessions
/// outside its reach. See the module note.
pub(in crate::plugin) fn fetch_owned_visible_session(
    db: &Db,
    plugin_id: &str,
    session_id: &str,
    inv: &InvocationContext,
) -> Result<crate::db::models::Session, String> {
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    // Ownership: the plugin must have marked this session.
    match db.plugin_session_meta_get_blocking(session_id, plugin_id) {
        Ok(Some(_)) => {}
        Ok(None) => return Err("session not found".to_string()),
        Err(e) => return Err(e.to_string()),
    }
    fetch_visible_session(db, session_id, inv)
}

/// Load a session and authorize it by *visibility only*: it must exist and lie
/// in the caller's folder, project, or be global. Used by the live-dispatch
/// functions (`dispatch_capture` / `resume_session`), which legitimately act on
/// sessions the plugin does NOT own — most importantly delivering an expert's
/// answer back to the *asking* session, exactly as core's own expert delivery
/// does within the folder/project boundary. Ownership is the wrong gate there;
/// the §7.4 boundary that matters is "no cross-folder/project escalation",
/// which `session_visible_to` enforces. Same `"session not found"` framing.
pub(in crate::plugin) fn fetch_visible_session(
    db: &Db,
    session_id: &str,
    inv: &InvocationContext,
) -> Result<crate::db::models::Session, String> {
    if session_id.is_empty() {
        return Err("session_id is required".to_string());
    }
    let session = match db.get_session_blocking(session_id) {
        Ok(Some(s)) => s,
        Ok(None) => return Err("session not found".to_string()),
        Err(e) => return Err(e.to_string()),
    };
    if !session_visible_to(db, &session, inv) {
        return Err("session not found".to_string());
    }
    Ok(session)
}

/// Look up a session by id with NO visibility boundary (discovery + grant
/// checks decide whether the caller may act). Returns a uniform "not found"
/// so a bad id is a clean error rather than a panic.
pub(in crate::plugin) fn require_session(
    db: &Db,
    session_id: &str,
) -> Result<crate::db::models::Session, String> {
    let id = session_id.trim();
    if id.is_empty() {
        return Err("session_id is required".to_string());
    }
    match db.get_session_blocking(id) {
        Ok(Some(s)) => Ok(s),
        Ok(None) => Err(format!("session not found: {id}")),
        Err(e) => Err(e.to_string()),
    }
}

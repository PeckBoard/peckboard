//! Creating and changing sessions (`create_session`, `update_session`,
//! `session_meta_set`, `set_session_system_prompt`, `append_event`,
//! `dispatch_capture`, `resume_session`, `deliver_message`).

use std::sync::Arc;

use serde::Deserialize;

use super::context::{InvocationContext, LiveHost, TrustedCaller};
use super::projects::folder_id_for_path;
use super::{
    encode_doc, error_json, fetch_owned_visible_session, fetch_visible_session, validate_id,
};
use crate::db::Db;

#[derive(Deserialize)]
struct SessionMetaSetRequest {
    session_id: String,
    data: serde_json::Value,
}

pub(crate) fn session_meta_set_impl(db: &Db, plugin_id: &str, input: &str) -> String {
    let req: SessionMetaSetRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Err(e) = validate_id("session_id", &req.session_id) {
        return error_json(e);
    }
    let data = match encode_doc(&req.data) {
        Ok(d) => d,
        Err(e) => return error_json(e),
    };
    match db.plugin_session_meta_set_blocking(req.session_id.trim(), plugin_id, &data) {
        Ok(()) => serde_json::json!({ "ok": true }).to_string(),
        Err(e) => error_json(e),
    }
}

// ── Generic session / event host functions (gated, scoped) ────────────
//
// These act on *sessions*, which (unlike the plugin's private store) are
// shared core data — so every one re-derives the caller's scope from the
// trusted [`InvocationContext`] and refuses to step outside it. The boundary
// has two parts, both required:
//   1. **Ownership** — a plugin may only get/update/append-to a session it
//      manages, i.e. one carrying *its own* `plugin_session_meta`. A plugin
//      cannot reach an arbitrary user session it never marked.
//   2. **Caller visibility** — the session must be in the caller's folder, in
//      the caller's project, or global (`project_id` NULL). This is the same
//      hard floor core's MCP scope tokens enforce, re-checked server-side so a
//      plugin-supplied id can't cross a folder/project boundary (DESIGN §7.4).
// `create_session` always lands the new row in the *caller's* folder/project,
// so a plugin can't seed a session into someone else's scope either.
//
// Note (Phase B): core lets a *knowledge* expert be consulted cross-project;
// rule (2) is stricter (no cross-project read unless global). That narrowing is
// intentional for now — safer default — and revisited when the PM/cross-project
// consult policy moves in Phase C.

#[derive(Deserialize)]
struct CreateSessionRequest {
    name: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    /// Mark the session as an expert session. This sets the core
    /// `is_expert`/`expert_kind` columns so usage attribution and session
    /// listings classify it correctly; expert *knowledge* state still lives
    /// in the plugin's own `plugin_session_meta`.
    #[serde(default)]
    is_expert: bool,
    #[serde(default)]
    expert_kind: Option<String>,
    /// Optional system-prompt body to attach to the new session (appended
    /// after the standing Peckboard prompt, like `set_session_system_prompt`).
    /// The pre-hatcher uses this to run its research session under a
    /// configurable named prompt (default "fable 5").
    #[serde(default)]
    system_prompt: Option<String>,
    /// The library name the `system_prompt` body was resolved from, recorded
    /// on the session for display/audit. Optional and independent of the body.
    #[serde(default)]
    system_prompt_name: Option<String>,
    /// Create the session as a *temp* session (the UI deletes it when its
    /// tab closes), like the core install-session flow. Default false.
    #[serde(default)]
    is_temp: bool,
    /// Land the session in the folder registered at this filesystem path,
    /// registering the folder (and creating the directory) when missing —
    /// the server-side twin of the core UI's install-folder flow
    /// (`web/src/utils/installSession.ts`). A leading `~/` expands to the
    /// server user's home directory. Honored only when the caller holds
    /// full user authority (an authenticated plugin-UI request) or is the
    /// global voice assistant; any other plugin MCP tool call stays pinned
    /// to its caller's folder (DESIGN §7.4).
    #[serde(default)]
    folder_path: Option<String>,
    /// Display name used if `folder_path` has to register the folder;
    /// defaults to the path's last segment.
    #[serde(default)]
    folder_name: Option<String>,
    /// Land the session in this existing folder. Same authority rule as
    /// `folder_path`; `folder_path` wins when both are given.
    #[serde(default)]
    folder_id: Option<String>,
}

#[derive(Deserialize)]
struct UpdateSessionRequest {
    session_id: String,
    // Only generic, plugin-relevant fields are updatable. Expert-specific
    // state (knowledge summary/area/scope) lives in `plugin_session_meta`, not
    // these dormant core columns, so it is deliberately not exposed here.
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    model: Option<Option<String>>,
    #[serde(default)]
    effort: Option<Option<String>>,
}

#[derive(Deserialize)]
struct SetSessionSystemPromptRequest {
    session_id: String,
    /// A raw prompt body. Wins over `name` — a raw body has no library name,
    /// so the recorded reference is cleared along with it.
    #[serde(default)]
    system_prompt: Option<String>,
    /// A library prompt to resolve by name: its body is written AND the name
    /// recorded on the session, so the UI can show where the prompt came from.
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct AppendEventRequest {
    session_id: String,
    kind: String,
    data: serde_json::Value,
}

/// Whether a tool call comes from the global voice assistant (unscoped,
/// admin-only). It is exempt from the folder boundary, like
/// `ToolCallContext::is_voice` on the core MCP side.
pub(in crate::plugin) fn caller_is_voice_blocking(db: &Db, inv: &InvocationContext) -> bool {
    inv.project_id.is_none()
        && inv
            .session_id
            .as_deref()
            .and_then(|id| db.get_session_blocking(id).ok().flatten())
            .is_some_and(|s| {
                s.expert_kind.as_deref() == Some(crate::service::voice_relay::VOICE_EXPERT_KIND)
            })
}
/// `peckboard_create_session` — create a generic session in the *caller's*
/// folder and project. Expert *knowledge* state is the plugin's own metadata
/// (`peckboard_session_meta_set`); the optional `is_expert`/`expert_kind`
/// flags only classify the session for usage attribution and listings. Takes
/// the [`TrustedCaller`] proof: reachable only from a tool invocation or an
/// authenticated `user_authority` plugin-UI request.
pub(crate) fn create_session_impl(db: &Db, input: &str, caller: &TrustedCaller) -> String {
    let inv: &InvocationContext = caller;
    let req: CreateSessionRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Err(e) = crate::provider::registry::check_model(req.model.as_deref()) {
        return error_json(e);
    }
    if req.name.trim().is_empty() {
        return error_json("name is required");
    }
    let folder_id = match req
        .folder_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        Some(path) => {
            if !inv.authority && !caller_is_voice_blocking(db, inv) {
                return error_json(
                    "folder_path requires an authenticated user request; a tool invocation creates sessions in its caller's folder",
                );
            }
            match folder_id_for_path(db, path, req.folder_name.as_deref(), true) {
                Ok(id) => id,
                Err(e) => return error_json(e),
            }
        }
        None => match req
            .folder_id
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
        {
            Some(fid) if Some(fid) != inv.folder_id.as_deref() => {
                if !inv.authority && !caller_is_voice_blocking(db, inv) {
                    return error_json(
                        "folder_id requires an authenticated user request; a tool invocation creates sessions in its caller's folder",
                    );
                }
                match db.get_folder_blocking(fid) {
                    Ok(Some(f)) => f.id,
                    Ok(None) => return error_json(format!("folder not found: {fid}")),
                    Err(e) => return error_json(e.to_string()),
                }
            }
            _ => match inv.folder_id.clone() {
                Some(id) => id,
                None => {
                    return error_json("caller has no folder scope; cannot create a session");
                }
            },
        },
    };
    if let Some(id) = req.id.as_deref()
        && let Err(e) = validate_id("id", id)
    {
        return error_json(e);
    }
    // `voice` is the instance's single voice-assistant role: the manager runs
    // it with permission bypass and the MCP gate grants it a privileged tool
    // set. Only core's voice gate may mint one — never a plugin.
    if req.expert_kind.as_deref().is_some_and(|k| {
        k.trim()
            .eq_ignore_ascii_case(crate::service::voice_relay::VOICE_EXPERT_KIND)
    }) {
        return error_json("expert_kind \"voice\" is reserved");
    }
    // Cap the optional system-prompt body so a runaway prompt can't bloat a
    // session row (mirrors set_session_system_prompt's MAX_LEN).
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
        id: req.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        name: req.name,
        folder_id,
        model: req.model,
        effort: req.effort,
        is_worker: false,
        project_id: inv.project_id.clone(),
        card_id: None,
        conversation_id: None,
        created_at: now.clone(),
        last_activity: now,
        is_expert: req.is_expert,
        expert_kind: req.expert_kind,
        knowledge_summary: None,
        knowledge_area: None,
        scope_path: None,
        is_permanent: false,
        repeating_task_id: None,
        system_prompt: req.system_prompt,
        handover_run_id: None,
        handover_to_model: None,
        pending_handover_doc: None,
        worker_step: None,
        // Inherit the caller session's owner (experts/plugin-spawned sessions);
        // falls back to the sole user, else NULL on multi-user installs.
        user_id: db.resolve_spawned_session_owner_blocking(inv.session_id.as_deref()),
        context_reset_ts: None,
        model_autoswitch: None,
        system_prompt_name: req.system_prompt_name,
        is_temp: req.is_temp,
        parent_session_id: None,
        subagent_completed_at: None,
    };
    match db.create_session_blocking(new) {
        Ok(session) => serde_json::json!({ "session": session }).to_string(),
        Err(e) => error_json(e),
    }
}

/// `peckboard_update_session` — update generic fields of a session the plugin
/// manages and the caller may see.
pub(crate) fn update_session_impl(
    db: &Db,
    plugin_id: &str,
    input: &str,
    inv: &InvocationContext,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    let req: UpdateSessionRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    // Authorize against the *current* row before writing; keep the row as
    // the pre-patch snapshot for the model/effort change detection below.
    let prior = match fetch_owned_visible_session(db, plugin_id, req.session_id.trim(), inv) {
        Ok(s) => s,
        Err(e) => return error_json(e),
    };
    // A model/effort change must recycle any live child process — it was
    // spawned with the old `--model` and the old account's credential env,
    // so reusing it would keep answering (and billing) as the old
    // model/account. This path has no handover machinery (every change is a
    // direct write), so recycle on any actual change; mirrors the plain-
    // switch handling in the `PATCH /api/sessions/:id` route.
    if let Err(e) =
        crate::provider::registry::check_model(req.model.as_ref().and_then(|m| m.as_deref()))
    {
        return error_json(e);
    }
    let model_changed = matches!(&req.model, Some(m) if *m != prior.model);
    let effort_changed = matches!(&req.effort, Some(e) if *e != prior.effort);
    let update = crate::db::models::UpdateSession {
        name: req.name,
        model: req.model,
        effort: req.effort,
        last_activity: Some(chrono::Utc::now().to_rfc3339()),
        project_id: None,
        card_id: None,
        conversation_id: None,
        is_expert: None,
        expert_kind: None,
        knowledge_summary: None,
        knowledge_area: None,
        scope_path: None,
        is_permanent: None,
        system_prompt: None,
        handover_run_id: None,
        handover_to_model: None,
        pending_handover_doc: None,
        worker_step: None,
        context_reset_ts: None,
        model_autoswitch: None,
        pending_plan_review: None,
        is_temp: None,
        system_prompt_name: None,
    };
    match db.update_session_blocking(req.session_id.trim(), update) {
        Ok(Some(session)) => {
            if (model_changed || effort_changed)
                && let Some(live) = live
            {
                live.recycle_agent_after_turn(req.session_id.trim().to_string());
            }
            serde_json::json!({ "session": session }).to_string()
        }
        Ok(None) => error_json("session not found"),
        Err(e) => error_json(e),
    }
}

/// `peckboard_set_session_system_prompt` — set (or clear) the standing
/// instructions a session's agent runs under. Mirrors core's MCP tool of the
/// same name, down to the length cap and the error wording.
///
/// Authorized by **visibility only** (`fetch_visible_session`), not ownership:
/// the whole point of this capability is steering a session the plugin did not
/// create — e.g. graphify aiming an existing research session at its analyst
/// prompt — which is precisely the case `fetch_visible_session` exists for.
/// The boundary that still holds is "no cross-folder/project escalation".
///
/// An explicit `system_prompt` body wins (and clears the library reference,
/// since a raw body has no name); otherwise a library `name` resolves to that
/// prompt's body AND records the reference; with neither, both columns are
/// cleared and the session reverts to the standing Peckboard prompt.
pub(crate) fn set_session_system_prompt_impl(
    db: &Db,
    input: &str,
    inv: &InvocationContext,
) -> String {
    // Cap to a sane size so a runaway prompt can't bloat a session row.
    const MAX_LEN: usize = 100_000;

    let req: SetSessionSystemPromptRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let (prompt, prompt_name) = if let Some(raw) = req.system_prompt {
        (Some(raw), None)
    } else if let Some(name) = req.name {
        match db.get_system_prompt_by_name_blocking(&name) {
            Ok(Some(entry)) => (Some(entry.body), Some(entry.name)),
            Ok(None) => return error_json(format!("no system prompt named '{name}'")),
            Err(e) => return error_json(e),
        }
    } else {
        (None, None)
    };
    if let Some(ref p) = prompt
        && p.len() > MAX_LEN
    {
        return error_json(format!(
            "system_prompt too long ({} > {MAX_LEN} chars)",
            p.len()
        ));
    }
    // Authorize against the current row before writing.
    if let Err(e) = fetch_visible_session(db, req.session_id.trim(), inv) {
        return error_json(e);
    }
    let was_set = prompt.is_some();
    match db.set_session_system_prompt_blocking(req.session_id.trim(), prompt, prompt_name) {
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

/// `peckboard_append_event` — persist one event onto a session the plugin
/// manages and the caller may see (no broadcast; use `peckboard_broadcast`).
pub(crate) fn append_event_impl(
    db: &Db,
    plugin_id: &str,
    input: &str,
    inv: &InvocationContext,
) -> String {
    let req: AppendEventRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if req.kind.trim().is_empty() {
        return error_json("kind is required");
    }
    if let Err(e) = fetch_owned_visible_session(db, plugin_id, req.session_id.trim(), inv) {
        return error_json(e);
    }
    let data = match encode_doc(&req.data) {
        Ok(d) => d,
        Err(e) => return error_json(e),
    };
    match db.append_event_blocking(req.session_id.trim(), req.kind.trim(), &data) {
        Ok(()) => serde_json::json!({ "ok": true }).to_string(),
        Err(e) => error_json(e),
    }
}

// ── Live agent dispatch (gated, scoped, fire-and-forget) ──────────────
//
// `dispatch_capture` / `resume_session` schedule an agent run on a session and
// return immediately — the heavy work runs on the async runtime, so the
// synchronous WASM call stays well under its timeout. They authorize the target
// by *visibility* (`fetch_visible_session`: in the caller's folder, project, or
// global), NOT ownership: delivery legitimately targets sessions the plugin
// does not own — above all the *asking* session when an expert replies — which
// is exactly the within-scope delivery core's own expert flow performs. The
// §7.4 boundary preserved here is "no cross-folder/project escalation". They
// refuse if the live host isn't bound (e.g. a headless/test manager).

#[derive(Deserialize)]
struct DispatchCaptureRequest {
    session_id: String,
    prompt: String,
    /// Wipe the session first (the [`LiveHost::clear_session`] wipe: events,
    /// todos, attachments, conversation) and only then dispatch, ordered
    /// inside one scheduled task. A plugin issuing separate clear + dispatch
    /// host calls gets two unordered spawns, and the wipe can kill the fresh
    /// run it just started. Requires the `session_control` permission on top
    /// of `session_dispatch`.
    #[serde(default)]
    clear_first: bool,
}

#[derive(Deserialize)]
struct ResumeSessionRequest {
    session_id: String,
    text: String,
}

/// `peckboard_dispatch_capture` — kick off a fresh capture run on a session in
/// the caller's scope (e.g. an expert reading its slice). Takes the
/// [`TrustedCaller`] proof: reachable only from a tool invocation or an
/// authenticated `user_authority` plugin-UI request.
pub(crate) fn dispatch_capture_impl(
    db: &Db,
    input: &str,
    caller: &TrustedCaller,
    live: Option<Arc<dyn LiveHost>>,
    clear_allowed: bool,
) -> String {
    let req: DispatchCaptureRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if req.clear_first && !clear_allowed {
        return error_json("clear_first requires the 'session_control' permission");
    }
    if let Err(e) = fetch_visible_session(db, req.session_id.trim(), caller) {
        return error_json(e);
    }
    let Some(live) = live else {
        return error_json("live dispatch unavailable");
    };
    live.dispatch_capture(
        req.session_id.trim().to_string(),
        req.prompt,
        req.clear_first,
    );
    serde_json::json!({ "ok": true }).to_string()
}

/// `peckboard_resume_session` — deliver a message to a session in the caller's
/// scope and resume it (hand an expert a question, or an answer back to the
/// asker).
pub(crate) fn resume_session_impl(
    db: &Db,
    input: &str,
    inv: &InvocationContext,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    let req: ResumeSessionRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if let Err(e) = fetch_visible_session(db, req.session_id.trim(), inv) {
        return error_json(e);
    }
    let Some(live) = live else {
        return error_json("live dispatch unavailable");
    };
    live.resume_session(req.session_id.trim().to_string(), req.text);
    serde_json::json!({ "ok": true }).to_string()
}

#[derive(Deserialize)]
struct DeliverMessageRequest {
    session_id: String,
    text: String,
    /// Optional extra fields persisted on the `user` event (a `text` field is
    /// filled in from `text` when absent), e.g. the pre-hatcher's
    /// `pre_hatch: {original, enriched}` block.
    #[serde(default)]
    data: Option<serde_json::Value>,
}

/// `peckboard_deliver_message` — persist a `user` event on a session in the
/// caller's scope, broadcast it, and resume the session with `text`: the
/// transcript-writing twin of `peckboard_resume_session`. Used by the
/// pre-hatcher to land the final (possibly enriched) chat message so the UI
/// shows exactly what the agent received.
pub(crate) fn deliver_message_impl(
    db: &Db,
    input: &str,
    inv: &InvocationContext,
    live: Option<Arc<dyn LiveHost>>,
) -> String {
    let req: DeliverMessageRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if req.text.trim().is_empty() {
        return error_json("text is required");
    }
    if let Err(e) = fetch_visible_session(db, req.session_id.trim(), inv) {
        return error_json(e);
    }
    let mut data = req.data.unwrap_or_else(|| serde_json::json!({}));
    if !data.is_object() {
        return error_json("data must be a JSON object");
    }
    if data.get("text").is_none() {
        data["text"] = serde_json::Value::String(req.text.clone());
    }
    let Some(live) = live else {
        return error_json("live dispatch unavailable");
    };
    live.deliver_user_message(req.session_id.trim().to_string(), req.text, data);
    // Delivery is definitionally the END of a pre-hatch: once the final
    // message lands on the chat session, the temp research session has no
    // legitimate work left — but in practice its turn kept going and acted
    // on the user's message content itself (edited files, ran releases).
    // Kill its agent process here so nothing can run past the hand-off.
    if let Some(caller_id) = inv.session_id.as_deref()
        && let Ok(caller) = fetch_visible_session(db, caller_id, inv)
        && caller.expert_kind.as_deref()
            == Some(crate::service::mcp_server::PRE_HATCHER_EXPERT_KIND)
    {
        live.terminate_agent(caller.id);
    }
    serde_json::json!({ "ok": true }).to_string()
}

//! Data-access host functions exposed to WASM plugins.
//!
//! WASM plugins run fully sandboxed — no filesystem, no network. The only
//! way they can read or write Peckboard data is by calling back through the
//! host functions registered here, which are wired into every loaded plugin
//! in [`crate::plugin::manager::PluginManager`].
//!
//! Each function is JSON-string-in / JSON-string-out and **must never panic
//! across the FFI boundary** — every error path returns an `{"error": ...}`
//! JSON object instead of unwinding. The extism `host_fn!` macro handles the
//! plugin-memory marshalling; the real logic lives in the runtime-neutral
//! `*_impl` free functions of [`crate::plugin::api`], which are synchronous
//! (so they can run inside the synchronous extism call without entering the
//! async runtime) and unit-testable on their own with
//! [`crate::db::Db::in_memory`]. This file keeps only the Extism side: the
//! per-plugin `HostState`, the permission / context accessors, the
//! `host_fn!` wrappers and [`host_functions`].
//!
//! The original data-access functions (projects/cards/plugin-settings) are
//! intentionally generic and **not** permission-gated: every loaded `.wasm`
//! plugin can call them, including the `peckboard_create_card` write —
//! anything dropped into `<dataDir>/plugins/` is already trusted to run
//! in-process. The newer *capability* functions are different: the
//! `peckboard_store_*`, `peckboard_session_meta_*`, `peckboard_*_session`,
//! `peckboard_append_event`, and `peckboard_list_project_files` /
//! `peckboard_read_file` family each require the plugin to hold the matching
//! manifest permission (`data_store`, `session_read`/`session_write`,
//! `event_append`, `project_files_read`) — checked at call time against the
//! granted set ([`HostState::permissions`]) — and the session/event/file
//! functions additionally re-derive the caller's scope from the trusted
//! [`InvocationContext`] (never plugin-supplied ids) before touching shared
//! session data or reading the caller's folder.
//!
//! The plugin-settings functions are the exception that proves the rule: they
//! are *namespaced* to the calling plugin. Each loaded plugin gets its own
//! host-function set carrying its own id ([`HostState::plugin_id`]), so a
//! plugin can only read and write rows under its own `plugin_id` — it cannot
//! reach another plugin's stored state. The stored values are returned to the
//! owning plugin verbatim (it is the data's owner and needs the real value,
//! e.g. to verify an API key); redaction of secrets only happens at the
//! separate `/api/plugins/:id/settings` HTTP surface, which surfaces values to
//! the browser. These host functions never log stored values.

use std::path::PathBuf;
use std::sync::Arc;

use extism::*;

use super::api::cards::{create_card_impl, list_cards_impl, update_card_impl};
use super::api::error_json;
use super::api::exec::{exec_impl, mask_console_envelope, mask_full_envelope};
use super::api::files::{
    list_project_files_impl, read_file_base64_impl, read_file_impl, write_file_impl,
};
use super::api::http::{HTTP_REQUEST_MAX_TIMEOUT_SECS, http_fetch_impl, http_request_impl};
use super::api::models::list_models_impl;
use super::api::projects::{list_folders_impl, list_projects_impl};
use super::api::questions::{
    answer_question_impl, ask_user_impl, get_answer_impl, session_questions_impl,
};
use super::api::sessions_control::{
    clear_session_impl, interrupt_session_impl, send_message_impl, set_session_model_impl,
    terminate_agent_impl,
};
use super::api::sessions_orchestrate::{
    orchestrate_create_session_impl, orchestrate_send_impl, orchestrate_session_state_impl,
    orchestrate_set_prompt_impl, orchestrate_terminate_impl,
};
use super::api::sessions_read::{
    get_session_impl, list_all_sessions_impl, list_sessions_brief_impl, list_sessions_impl,
    read_session_events_impl, session_events_impl, session_meta_get_impl,
};
use super::api::sessions_write::{
    append_event_impl, create_session_impl, deliver_message_impl, dispatch_capture_impl,
    resume_session_impl, session_meta_set_impl, set_session_system_prompt_impl,
    update_session_impl,
};
use super::api::settings::{
    get_plugin_setting_impl, list_plugin_settings_impl, set_plugin_setting_impl,
};
use super::api::ssh_keys::ssh_key_list_impl;
use super::api::store::{
    store_delete_impl, store_get_impl, store_list_impl, store_put_if_absent_impl, store_put_impl,
};
use super::api::{InvocationContext, LiveHost, TrustedCaller, UserContext};
use crate::db::Db;

/// Per-plugin user data shared by all of a single plugin's host functions.
///
/// Carries the live [`Db`] handle plus the **calling plugin's id**, so the
/// plugin-settings functions can scope every read/write to that plugin's own
/// namespace. Each loaded plugin is wired with its own `HostState` (see
/// [`host_functions`]); they are not shared across plugins.
struct HostState {
    db: Db,
    /// App data dir — where `service::browser_runs` records test runs; the
    /// browser-run host functions read from it (gated by `browser_runs_read`).
    data_dir: std::path::PathBuf,
    plugin_id: String,
    /// The plugin's granted host permissions. Shared (and populated) by the
    /// loader after it parses the manifest — host functions are wired before
    /// the manifest is known, so this starts empty and is filled in before
    /// the plugin can run any code that could call a gated function. Because
    /// a plugin is inert until its full grant is approved, whenever a host
    /// function actually runs this holds exactly the declared permission set.
    permissions: Arc<std::sync::RwLock<std::collections::HashSet<String>>>,
    /// The **trusted** context of the MCP-tool invocation currently running in
    /// this plugin, set by [`PluginManager::invoke_mcp_tool`] from the verified
    /// caller `ToolCallContext` (the MCP token + session row) immediately before
    /// it calls the plugin's `handle`, and cleared to `None` afterward. Scoped
    /// host functions read it to re-derive the caller's session / project /
    /// folder server-side — they MUST NOT trust ids the plugin passes as
    /// arguments, or a plugin tool could reach another folder or project
    /// (DESIGN §7.4). `None` outside an `mcp.tool.invoke` dispatch (e.g. during
    /// `init` or an ordinary hook), so those scoped functions refuse.
    invocation: Arc<std::sync::RwLock<Option<InvocationContext>>>,
    /// Late-bound bridge to live-application capabilities (agent dispatch)
    /// that need the running `AppState`, not just the `Db`. Shared by every
    /// plugin and set once by `main.rs` after `AppState` is built (see
    /// [`crate::plugin::manager::PluginManager::set_live_host`]); `None` until
    /// then and for managers that host no app (tests), so the live host
    /// functions refuse rather than act.
    live: Arc<std::sync::RwLock<Option<Arc<dyn LiveHost>>>>,
    /// The **trusted** authenticated-user context of an in-flight plugin UI
    /// request, set by [`crate::plugin::manager::PluginManager::serve_http_authed`]
    /// around the `http.request.authed` dispatch and cleared afterward. Its
    /// presence lets the scoped host functions act under the user's authority
    /// (gated by the `user_authority` permission). `None` outside an
    /// authenticated request.
    user: Arc<std::sync::RwLock<Option<UserContext>>>,
    /// Host-side state of in-flight plugin-provider turns (stop flags,
    /// event guard, trusted session snapshots). Shared with every
    /// [`crate::provider::plugin_provider::PluginProviderAdapter`] the
    /// manager registers; the `peckboard_emit_provider_event` /
    /// `_provider_should_stop` / `_provider_get_*` host functions act on it.
    provider_runtime: Arc<crate::provider::plugin_provider::PluginProviderRuntime>,
    /// Staging slot for `peckboard_register_provider`: the host function
    /// shape-validates and parks the registration here; the manager applies
    /// it to the `ProviderRegistry` right after dispatching the plugin's
    /// `provider.register` hook (see `PluginManager::sync_plugin_providers`).
    pending_provider:
        Arc<std::sync::RwLock<Option<crate::provider::plugin_provider::ProviderRegistration>>>,
    /// Late-bound provider registry (see [`ProviderRegistrySlot`]);
    /// `peckboard_list_models` resolves the selectable model catalog from it.
    provider_registry: ProviderRegistrySlot,
}

/// Shared late-bound slot holding the app's provider registry. `Weak` because
/// the registry can hold plugin-provider adapters that point back into the
/// plugin layer — a strong ref here would cycle. Bound once by `main.rs` via
/// `PluginManager::set_provider_registry`; `None` until then (and in
/// registry-less tests), so `peckboard_list_models` refuses cleanly.
pub(crate) type ProviderRegistrySlot =
    Arc<std::sync::RwLock<Option<std::sync::Weak<crate::provider::registry::ProviderRegistry>>>>;

/// Like [`state_and_permission`] but returns the **trusted** authenticated-
/// user context (`None` outside a plugin-UI request) and the late-bound
/// [`LiveHost`]. For host functions that act strictly under *user* authority
/// — never under an agent's MCP invocation.
#[allow(clippy::type_complexity)]
fn state_permission_user_and_live(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<
    (
        Db,
        String,
        bool,
        Option<UserContext>,
        Option<Arc<dyn LiveHost>>,
    ),
    Error,
> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    let user = state
        .user
        .read()
        .map_err(|_| anyhow::anyhow!("plugin user context poisoned"))?
        .clone();
    let live = state
        .live
        .read()
        .map_err(|_| anyhow::anyhow!("plugin live host poisoned"))?
        .clone();
    Ok((
        state.db.clone(),
        state.plugin_id.clone(),
        granted,
        user,
        live,
    ))
}
/// Clone the `Db` and calling plugin id out of the host-function user data
/// without holding the mutex across the (potentially DB-locking) call. A
/// poisoned mutex is surfaced as an `Err` rather than a panic, keeping the
/// FFI boundary safe.
fn state_from(user_data: &UserData<HostState>) -> Result<(Db, String), Error> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    Ok((state.db.clone(), state.plugin_id.clone()))
}

/// Like [`state_from`] but also returns whether the plugin holds `permission`.
/// Gated host functions call this and return an `{"error": ...}` to the plugin
/// when the permission is absent, rather than performing the action.
fn state_and_permission(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<(Db, String, bool), Error> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    Ok((state.db.clone(), state.plugin_id.clone(), granted))
}

/// Like [`state_and_permission`] but also clones the late-bound [`LiveHost`]
/// (if any). The store host functions use it to announce effective writes as
/// `plugin-data` WS frames (see [`LiveHost::notify_plugin_data`]).
fn state_permission_and_live(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<(Db, String, bool, Option<Arc<dyn LiveHost>>), Error> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    let live = state
        .live
        .read()
        .map_err(|_| anyhow::anyhow!("plugin live host poisoned"))?
        .clone();
    Ok((state.db.clone(), state.plugin_id.clone(), granted, live))
}
/// Like [`state_and_permission`] but also returns the **trusted** invocation
/// context. Scoped host functions (sessions, events, project files) call this:
/// they derive the caller's session/project/folder from the returned
/// [`InvocationContext`] — set host-side from the verified MCP token — never
/// from plugin-supplied arguments. Returns `None` for the context when the
/// plugin is not inside an `mcp.tool.invoke` dispatch (e.g. `init`), so callers
/// refuse with a clear error rather than acting unscoped.
fn state_permission_and_invocation(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<(Db, String, bool, Option<InvocationContext>), Error> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    let invocation = effective_context(&state)?;
    Ok((
        state.db.clone(),
        state.plugin_id.clone(),
        granted,
        invocation,
    ))
}

/// Like [`state_permission_and_invocation`] but also clones the app data dir.
/// The exec host functions need it as [`exec_impl`]'s `authority_root`: the
/// cwd for a full-authority UI caller that carried no folder scope.
#[allow(clippy::type_complexity)]
fn state_permission_invocation_and_data_dir(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<(Db, PathBuf, String, bool, Option<InvocationContext>), Error> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    let invocation = effective_context(&state)?;
    Ok((
        state.db.clone(),
        state.data_dir.clone(),
        state.plugin_id.clone(),
        granted,
        invocation,
    ))
}

/// The effective caller context a scoped host function should use: an in-flight
/// MCP invocation's verified scope if present, else — when the plugin is in an
/// authenticated user request — a full-authority context derived from the user.
/// `None` when the plugin is in neither (e.g. `init`, or a public request), so
/// scoped functions refuse.
fn effective_context(
    state: &std::sync::MutexGuard<'_, HostState>,
) -> Result<Option<InvocationContext>, Error> {
    if let Some(inv) = state
        .invocation
        .read()
        .map_err(|_| anyhow::anyhow!("plugin invocation context poisoned"))?
        .clone()
    {
        return Ok(Some(inv));
    }
    Ok(state
        .user
        .read()
        .map_err(|_| anyhow::anyhow!("plugin user context poisoned"))?
        .as_ref()
        .map(UserContext::as_invocation))
}

/// Build the [`TrustedCaller`] proof for the current call, if the plugin is
/// in a trusted caller context: an in-flight MCP invocation's verified scope,
/// else — when the plugin is serving an authenticated user request AND holds
/// the `user_authority` permission — the user's full-authority context.
/// `None` otherwise (init, ordinary hooks, public requests), so session
/// dispatch refuses. Unlike [`effective_context`], the user path here
/// re-checks the `user_authority` grant locally instead of leaning on the
/// manifest rule that authed routes imply it.
fn trusted_caller(
    state: &std::sync::MutexGuard<'_, HostState>,
) -> Result<Option<TrustedCaller>, Error> {
    if let Some(inv) = state
        .invocation
        .read()
        .map_err(|_| anyhow::anyhow!("plugin invocation context poisoned"))?
        .clone()
    {
        return Ok(Some(TrustedCaller(inv)));
    }
    let Some(user) = state
        .user
        .read()
        .map_err(|_| anyhow::anyhow!("plugin user context poisoned"))?
        .clone()
    else {
        return Ok(None);
    };
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains("user_authority");
    Ok(granted.then(|| TrustedCaller(user.as_invocation())))
}

/// Like [`state_permission_and_invocation`] but yields the [`TrustedCaller`]
/// proof token instead of a bare context — for the session-dispatch host
/// functions, which must not be reachable with a context that didn't come
/// from a trusted slot.
fn state_permission_and_trusted_caller(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<(Db, String, bool, Option<TrustedCaller>), Error> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    let caller = trusted_caller(&state)?;
    Ok((state.db.clone(), state.plugin_id.clone(), granted, caller))
}

/// [`state_permission_and_trusted_caller`] plus the late-bound [`LiveHost`].
#[allow(clippy::type_complexity)]
fn state_permission_trusted_caller_and_live(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<
    (
        Db,
        String,
        bool,
        Option<TrustedCaller>,
        Option<Arc<dyn LiveHost>>,
    ),
    Error,
> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    let caller = trusted_caller(&state)?;
    let live = state
        .live
        .read()
        .map_err(|_| anyhow::anyhow!("plugin live host poisoned"))?
        .clone();
    Ok((
        state.db.clone(),
        state.plugin_id.clone(),
        granted,
        caller,
        live,
    ))
}

/// Like [`state_and_permission`] but also resolves the late-bound provider
/// registry (upgraded from its `Weak`): `None` before `main.rs` binds it or
/// when no app is running, so `peckboard_list_models` refuses cleanly.
#[allow(clippy::type_complexity)]
fn state_permission_and_registry(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<
    (
        Db,
        String,
        bool,
        Option<Arc<crate::provider::registry::ProviderRegistry>>,
    ),
    Error,
> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    let registry = state
        .provider_registry
        .read()
        .map_err(|_| anyhow::anyhow!("plugin provider registry slot poisoned"))?
        .as_ref()
        .and_then(std::sync::Weak::upgrade);
    Ok((state.db.clone(), state.plugin_id.clone(), granted, registry))
}
/// Like [`state_permission_and_invocation`] but also clones the late-bound
/// [`LiveHost`] (if any). The live host functions need it to schedule agent
/// dispatch after they've authorized the target session.
#[allow(clippy::type_complexity)]
fn state_permission_invocation_and_live(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<
    (
        Db,
        String,
        bool,
        Option<InvocationContext>,
        Option<Arc<dyn LiveHost>>,
    ),
    Error,
> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let granted = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?
        .contains(permission);
    let invocation = effective_context(&state)?;
    let live = state
        .live
        .read()
        .map_err(|_| anyhow::anyhow!("plugin live host poisoned"))?
        .clone();
    Ok((
        state.db.clone(),
        state.plugin_id.clone(),
        granted,
        invocation,
        live,
    ))
}

host_fn!(peckboard_list_projects(user_data: HostState; _input: String) -> String {
    let (db, _plugin_id) = state_from(&user_data)?;
    Ok(list_projects_impl(&db))
});

host_fn!(peckboard_list_folders(user_data: HostState; _input: String) -> String {
    let (db, _plugin_id) = state_from(&user_data)?;
    Ok(list_folders_impl(&db))
});
// `peckboard_list_models` — the selectable (thinking-only) model catalog,
// metadata only; see `list_models_impl`.
host_fn!(peckboard_list_models(user_data: HostState; _input: String) -> String {
    let (db, _plugin_id, ok, registry) = state_permission_and_registry(&user_data, "models_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'models_read' permission")); }
    Ok(list_models_impl(&db, registry))
});
host_fn!(peckboard_list_cards(user_data: HostState; input: String) -> String {
    let (db, _plugin_id) = state_from(&user_data)?;
    Ok(list_cards_impl(&db, &input))
});

host_fn!(peckboard_create_card(user_data: HostState; input: String) -> String {
    let (db, _plugin_id) = state_from(&user_data)?;
    Ok(create_card_impl(&db, &input))
});

host_fn!(peckboard_update_card(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok) = state_and_permission(&user_data, "cards_write")?;
    if !ok { return Ok(error_json("plugin lacks the 'cards_write' permission")); }
    Ok(update_card_impl(&db, &input))
});

// `peckboard_caller_scope` — the folder/project/session this call is running
// in, as core already resolved it: the in-flight MCP invocation's verified
// scope, or the scope of the authenticated page request (see
// `PluginManager::resolve_authed_scope`).
//
// Ungated: it tells a plugin only where it already *is*. Without it a plugin
// serving its own UI has no way to name the folder it is acting in — the
// session lookup is invocation-only and ownership-gated — so per-folder state
// could not be keyed at all. `authority` says which of the two it is, so a
// plugin can tell an operator's click from an agent's tool call.
host_fn!(peckboard_caller_scope(user_data: HostState; _input: String) -> String {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let ctx = effective_context(&state)?;
    Ok(match ctx {
        Some(inv) => serde_json::json!({
            "folder_id": inv.folder_id,
            "project_id": inv.project_id,
            "session_id": inv.session_id,
            "authority": inv.authority,
        })
        .to_string(),
        None => serde_json::json!({
            "folder_id": null,
            "project_id": null,
            "session_id": null,
            "authority": false,
        })
        .to_string(),
    })
});

host_fn!(peckboard_get_plugin_setting(user_data: HostState; input: String) -> String {
    let (db, plugin_id) = state_from(&user_data)?;
    Ok(get_plugin_setting_impl(&db, &plugin_id, &input))
});

host_fn!(peckboard_set_plugin_setting(user_data: HostState; input: String) -> String {
    let (db, plugin_id) = state_from(&user_data)?;
    Ok(set_plugin_setting_impl(&db, &plugin_id, &input))
});

host_fn!(peckboard_list_plugin_settings(user_data: HostState; _input: String) -> String {
    let (db, plugin_id) = state_from(&user_data)?;
    Ok(list_plugin_settings_impl(&db, &plugin_id))
});

// ── Generic plugin storage (gated) ────────────────────────────────────

host_fn!(peckboard_store_put(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, live) = state_permission_and_live(&user_data, "data_store")?;
    if !ok { return Ok(error_json("plugin lacks the 'data_store' permission")); }
    Ok(store_put_impl(&db, &plugin_id, &input, live.as_deref()))
});

host_fn!(peckboard_store_put_if_absent(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, live) = state_permission_and_live(&user_data, "data_store")?;
    if !ok { return Ok(error_json("plugin lacks the 'data_store' permission")); }
    Ok(store_put_if_absent_impl(&db, &plugin_id, &input, live.as_deref()))
});

host_fn!(peckboard_store_get(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok) = state_and_permission(&user_data, "data_store")?;
    if !ok { return Ok(error_json("plugin lacks the 'data_store' permission")); }
    Ok(store_get_impl(&db, &plugin_id, &input))
});

host_fn!(peckboard_store_list(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok) = state_and_permission(&user_data, "data_store")?;
    if !ok { return Ok(error_json("plugin lacks the 'data_store' permission")); }
    Ok(store_list_impl(&db, &plugin_id, &input))
});

host_fn!(peckboard_store_delete(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, live) = state_permission_and_live(&user_data, "data_store")?;
    if !ok { return Ok(error_json("plugin lacks the 'data_store' permission")); }
    Ok(store_delete_impl(&db, &plugin_id, &input, live.as_deref()))
});

host_fn!(peckboard_session_meta_set(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok) = state_and_permission(&user_data, "session_write")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_write' permission")); }
    Ok(session_meta_set_impl(&db, &plugin_id, &input))
});

host_fn!(peckboard_session_meta_get(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok) = state_and_permission(&user_data, "session_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_read' permission")); }
    Ok(session_meta_get_impl(&db, &plugin_id, &input))
});

host_fn!(peckboard_session_events(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok) = state_and_permission(&user_data, "session_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_read' permission")); }
    Ok(session_events_impl(&db, &input))
});

host_fn!(peckboard_list_sessions_brief(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok) = state_and_permission(&user_data, "session_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_read' permission")); }
    let _ = input;
    Ok(list_sessions_brief_impl(&db))
});

host_fn!(peckboard_session_questions(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "worker_questions")?;
    if !ok { return Ok(error_json("plugin lacks the 'worker_questions' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_session_questions requires an authenticated request or tool invocation")); };
    Ok(session_questions_impl(&db, &inv, &input))
});

host_fn!(peckboard_answer_question(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, user, live) = state_permission_user_and_live(&user_data, "worker_questions")?;
    if !ok { return Ok(error_json("plugin lacks the 'worker_questions' permission")); }
    let Some(user) = user else { return Ok(error_json("peckboard_answer_question is only callable from an authenticated plugin-UI request")); };
    Ok(answer_question_impl(&db, &input, &user, live))
});
// ── Generic session / event host functions (gated, scoped) ────────────
// Each requires a trusted context: an in-flight `mcp.tool.invoke`, or — for
// the [`TrustedCaller`]-taking functions — an authenticated `user_authority`
// plugin-UI request (`serve_http_authed`).

host_fn!(peckboard_create_session(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, caller) = state_permission_and_trusted_caller(&user_data, "session_write")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_write' permission")); }
    let Some(caller) = caller else { return Ok(error_json("no trusted caller context; peckboard_create_session requires a tool invocation or an authenticated plugin-UI request")); };
    Ok(create_session_impl(&db, &input, &caller))
});

host_fn!(peckboard_get_session(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "session_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_read' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_get_session is only callable during a tool invocation")); };
    Ok(get_session_impl(&db, &plugin_id, &input, &inv))
});

host_fn!(peckboard_list_sessions(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "session_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_read' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_list_sessions is only callable during a tool invocation")); };
    Ok(list_sessions_impl(&db, &plugin_id, &input, &inv))
});

host_fn!(peckboard_update_session(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "session_write")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_write' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_update_session is only callable during a tool invocation")); };
    Ok(update_session_impl(&db, &plugin_id, &input, &inv, live))
});

host_fn!(peckboard_set_session_system_prompt(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "session_prompt_write")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_prompt_write' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_set_session_system_prompt is only callable during a tool invocation")); };
    Ok(set_session_system_prompt_impl(&db, &input, &inv))
});

host_fn!(peckboard_append_event(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "event_append")?;
    if !ok { return Ok(error_json("plugin lacks the 'event_append' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_append_event is only callable during a tool invocation")); };
    Ok(append_event_impl(&db, &plugin_id, &input, &inv))
});

host_fn!(peckboard_list_project_files(user_data: HostState; _input: String) -> String {
    let (db, _plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "project_files_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'project_files_read' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_list_project_files is only callable during a tool invocation")); };
    Ok(list_project_files_impl(&db, &inv))
});

host_fn!(peckboard_read_file(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "project_files_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'project_files_read' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_read_file is only callable during a tool invocation")); };
    Ok(read_file_impl(&db, &input, &inv))
});

host_fn!(peckboard_read_file_base64(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "project_files_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'project_files_read' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_read_file_base64 is only callable during a tool invocation")); };
    Ok(read_file_base64_impl(&db, &input, &inv))
});

host_fn!(peckboard_write_file(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "project_files_write")?;
    if !ok { return Ok(error_json("plugin lacks the 'project_files_write' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_write_file is only callable during a tool invocation")); };
    Ok(write_file_impl(&db, &input, &inv))
});

host_fn!(peckboard_dispatch_capture(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, caller, live) = state_permission_trusted_caller_and_live(&user_data, "session_dispatch")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_dispatch' permission")); }
    let Some(caller) = caller else { return Ok(error_json("no trusted caller context; peckboard_dispatch_capture requires a tool invocation or an authenticated plugin-UI request")); };
    // `clear_first` is destructive (transcript wipe) — it additionally needs
    // the session-control grant, checked here and enforced in the impl.
    let (_, _, clear_ok) = state_and_permission(&user_data, "session_control")?;
    Ok(dispatch_capture_impl(&db, &input, &caller, live, clear_ok))
});

host_fn!(peckboard_resume_session(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "session_dispatch")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_dispatch' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_resume_session is only callable during a tool invocation")); };
    Ok(resume_session_impl(&db, &input, &inv, live))
});

host_fn!(peckboard_deliver_message(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "session_dispatch")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_dispatch' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_deliver_message is only callable during a tool invocation")); };
    Ok(deliver_message_impl(&db, &input, &inv, live))
});

// Session control: same-folder free; cross-folder needs Always/Once grant.
// Gated on `session_control`; caller context is required for the folder check.
host_fn!(peckboard_interrupt_session(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "session_control")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_control' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_interrupt_session is only callable during a tool invocation")); };
    Ok(interrupt_session_impl(&db, &plugin_id, &inv, &input, live))
});

host_fn!(peckboard_terminate_agent(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "session_control")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_control' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_terminate_agent is only callable during a tool invocation")); };
    Ok(terminate_agent_impl(&db, &plugin_id, &inv, &input, live))
});

host_fn!(peckboard_clear_session(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "session_control")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_control' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_clear_session is only callable during a tool invocation")); };
    Ok(clear_session_impl(&db, &plugin_id, &inv, &input, live))
});

host_fn!(peckboard_set_session_model(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "session_control")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_control' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_set_session_model is only callable during a tool invocation")); };
    Ok(set_session_model_impl(&db, &plugin_id, &inv, &input, live))
});

host_fn!(peckboard_send_message(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "session_control")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_control' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_send_message is only callable during a tool invocation")); };
    Ok(send_message_impl(&db, &plugin_id, &inv, &input, live))
});

host_fn!(peckboard_read_session_events(user_data: HostState; input: String) -> String {
    let (db, plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "session_control")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_control' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_read_session_events is only callable during a tool invocation")); };
    Ok(read_session_events_impl(&db, &plugin_id, &inv, &input))
});

host_fn!(peckboard_list_all_sessions(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok) = state_and_permission(&user_data, "session_control")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_control' permission")); }
    Ok(list_all_sessions_impl(&db, &input))
});

// The orchestrate set — see the impls' section comment: standing grant,
// context-free on purpose, so lifecycle dispatches (timer.tick,
// session.agent.ended) can act. Only the permission gates them.
host_fn!(peckboard_orchestrate_send(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, _inv, live) = state_permission_invocation_and_live(&user_data, "session_orchestrate")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_orchestrate' permission")); }
    Ok(orchestrate_send_impl(&db, &input, live))
});

host_fn!(peckboard_orchestrate_create_session(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok) = state_and_permission(&user_data, "session_orchestrate")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_orchestrate' permission")); }
    Ok(orchestrate_create_session_impl(&db, &input))
});

host_fn!(peckboard_orchestrate_set_prompt(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok) = state_and_permission(&user_data, "session_orchestrate")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_orchestrate' permission")); }
    Ok(orchestrate_set_prompt_impl(&db, &input))
});

host_fn!(peckboard_orchestrate_session_state(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok) = state_and_permission(&user_data, "session_orchestrate")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_orchestrate' permission")); }
    Ok(orchestrate_session_state_impl(&db, &input))
});
host_fn!(peckboard_orchestrate_terminate(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, _inv, live) = state_permission_invocation_and_live(&user_data, "session_orchestrate")?;
    if !ok { return Ok(error_json("plugin lacks the 'session_orchestrate' permission")); }
    Ok(orchestrate_terminate_impl(&db, &input, live))
});
host_fn!(peckboard_http_fetch(user_data: HostState; input: String) -> String {
    let (_db, _plugin_id, ok) = state_and_permission(&user_data, "http_fetch")?;
    if !ok { return Ok(error_json("plugin lacks the 'http_fetch' permission")); }
    Ok(http_fetch_impl(&input))
});

host_fn!(peckboard_http_request(user_data: HostState; input: String) -> String {
    let (_db, _plugin_id, ok) = state_and_permission(&user_data, "http_request")?;
    if !ok { return Ok(error_json("plugin lacks the 'http_request' permission")); }
    Ok(http_request_impl(&input, HTTP_REQUEST_MAX_TIMEOUT_SECS))
});
host_fn!(peckboard_exec(user_data: HostState; input: String) -> String {
    let (db, data_dir, _plugin_id, ok, inv) = state_permission_invocation_and_data_dir(&user_data, "process_exec")?;
    if !ok { return Ok(error_json("plugin lacks the 'process_exec' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_exec is only callable during a tool invocation")); };
    Ok(exec_impl(&db, &input, &inv, true, Some(&data_dir)))
});

host_fn!(peckboard_exec_any(user_data: HostState; input: String) -> String {
    let (db, data_dir, _plugin_id, ok, inv) = state_permission_invocation_and_data_dir(&user_data, "process_exec_any")?;
    if !ok { return Ok(error_json("plugin lacks the 'process_exec_any' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_exec_any is only callable during a tool invocation")); };
    Ok(exec_impl(&db, &input, &inv, false, Some(&data_dir)))
});

/// Shared accessor for the `peckboard_ssh_*` host functions: the `ssh` and
/// `ssh_keys` grants plus enough to resolve a `KeyRef` (`db`, and the data
/// dir the vault key file lives under — see
/// `service::ssh_keys::load_or_create_vault_key`).
fn state_ssh_context(user_data: &UserData<HostState>) -> Result<(Db, bool, bool, PathBuf), Error> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let permissions = state
        .permissions
        .read()
        .map_err(|_| anyhow::anyhow!("plugin permission set poisoned"))?;
    let has_ssh = permissions.contains("ssh");
    let has_ssh_keys = permissions.contains("ssh_keys");
    Ok((
        state.db.clone(),
        has_ssh,
        has_ssh_keys,
        state.data_dir.clone(),
    ))
}

host_fn!(peckboard_ssh_key_list(user_data: HostState; _input: String) -> String {
    let (db, _has_ssh, has_ssh_keys, _data_dir) = state_ssh_context(&user_data)?;
    if !has_ssh_keys { return Ok(error_json("plugin lacks the 'ssh_keys' permission")); }
    Ok(ssh_key_list_impl(&db))
});

host_fn!(peckboard_ssh_probe(user_data: HostState; input: String) -> String {
    let (db, has_ssh, has_ssh_keys, data_dir) = state_ssh_context(&user_data)?;
    if !has_ssh { return Ok(error_json("plugin lacks the 'ssh' permission")); }
    Ok(super::ssh::probe_impl(&db, &data_dir, has_ssh_keys, &input))
});

host_fn!(peckboard_ssh_exec(user_data: HostState; input: String) -> String {
    let (db, has_ssh, has_ssh_keys, data_dir) = state_ssh_context(&user_data)?;
    if !has_ssh { return Ok(error_json("plugin lacks the 'ssh' permission")); }
    // Remote console output gets the same secret masking as local exec — a
    // remote command can echo back a secret it was handed.
    let out = super::ssh::exec_impl(&db, &data_dir, has_ssh_keys, &input);
    Ok(mask_console_envelope(&db, out))
});

host_fn!(peckboard_ssh_read_file(user_data: HostState; input: String) -> String {
    let (db, has_ssh, has_ssh_keys, data_dir) = state_ssh_context(&user_data)?;
    if !has_ssh { return Ok(error_json("plugin lacks the 'ssh' permission")); }
    // A remote file can contain a secret value verbatim (e.g. the target
    // wrote out its own env) — mask it the same as any other tool output.
    let out = super::ssh::read_file_impl(&db, &data_dir, has_ssh_keys, &input);
    Ok(mask_full_envelope(&db, out))
});

host_fn!(peckboard_ssh_write_file(user_data: HostState; input: String) -> String {
    let (db, has_ssh, has_ssh_keys, data_dir) = state_ssh_context(&user_data)?;
    if !has_ssh { return Ok(error_json("plugin lacks the 'ssh' permission")); }
    Ok(super::ssh::write_file_impl(&db, &data_dir, has_ssh_keys, &input))
});

/// Retired `peckboard_ssh_term_*` host functions (ssh-fleet 0.4.0's
/// in-iframe terminals). Interactive terminals are now a core feature
/// (`crate::terminal`) that resolves hosts through the
/// `terminal.host.resolve` hook instead. The imports stay registered as
/// stubs because extism refuses to instantiate a module whose imports are
/// missing — removing them outright would stop an older installed
/// ssh-fleet from loading at all (and with it its agent ssh tools).
const SSH_TERM_RETIRED: &str =
    "interactive terminals moved into Peckboard core; upgrade the ssh-fleet plugin";

host_fn!(peckboard_ssh_term_open(_user_data: HostState; _input: String) -> String {
    Ok(error_json(SSH_TERM_RETIRED))
});

host_fn!(peckboard_ssh_term_list(_user_data: HostState; _input: String) -> String {
    Ok(serde_json::json!({ "terminals": [] }).to_string())
});

host_fn!(peckboard_ssh_term_close(_user_data: HostState; _input: String) -> String {
    Ok(error_json(SSH_TERM_RETIRED))
});

host_fn!(peckboard_ask_user(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv, live) = state_permission_invocation_and_live(&user_data, "ask_user")?;
    if !ok { return Ok(error_json("plugin lacks the 'ask_user' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_ask_user is only callable during a tool invocation")); };
    Ok(ask_user_impl(&db, &inv, &input, live))
});

host_fn!(peckboard_get_answer(user_data: HostState; input: String) -> String {
    let (db, _plugin_id, ok, inv) = state_permission_and_invocation(&user_data, "ask_user")?;
    if !ok { return Ok(error_json("plugin lacks the 'ask_user' permission")); }
    let Some(inv) = inv else { return Ok(error_json("no caller context; peckboard_get_answer is only callable during a tool invocation")); };
    Ok(get_answer_impl(&db, &inv, &input))
});

// ── Plugin-provider host functions (gated by `register_provider`) ─────

/// Shared accessor for the plugin-provider host functions: permission check
/// plus the provider runtime and this plugin's registration staging slot.
#[allow(clippy::type_complexity)]
fn state_permission_and_provider(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<
    (
        String,
        bool,
        Arc<crate::provider::plugin_provider::PluginProviderRuntime>,
        Arc<std::sync::RwLock<Option<crate::provider::plugin_provider::ProviderRegistration>>>,
    ),
    Error,
> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let ok = state
        .permissions
        .read()
        .map(|p| p.contains(permission))
        .unwrap_or(false);
    Ok((
        state.plugin_id.clone(),
        ok,
        state.provider_runtime.clone(),
        state.pending_provider.clone(),
    ))
}

/// Backend for `peckboard_register_provider`: shape-validate and stage the
/// registration for the manager to apply after the `provider.register`
/// dispatch returns. Collision checks against the live registry happen at
/// apply time (`PluginManager::sync_plugin_providers`).
pub(crate) fn register_provider_impl(
    pending: &std::sync::RwLock<Option<crate::provider::plugin_provider::ProviderRegistration>>,
    input: &str,
) -> String {
    let reg: crate::provider::plugin_provider::ProviderRegistration =
        match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid provider registration: {e}")),
        };
    if let Err(e) = crate::provider::plugin_provider::validate_registration(&reg) {
        return error_json(e);
    }
    let Ok(mut slot) = pending.write() else {
        return error_json("provider registration slot poisoned");
    };
    *slot = Some(reg);
    serde_json::json!({ "ok": true }).to_string()
}

host_fn!(peckboard_register_provider(user_data: HostState; input: String) -> String {
    let (_plugin_id, ok, _runtime, pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(register_provider_impl(&pending, &input))
});

host_fn!(peckboard_emit_provider_event(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.emit_from_plugin(&plugin_id, &input))
});

host_fn!(peckboard_provider_should_stop(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.should_stop_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_take_message(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.take_message_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_get_session(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.get_session_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_get_mcp_config(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.get_mcp_config_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_spawn(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.spawn_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_read_line(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.read_line_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_write_stdin(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.write_stdin_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_read_stdin(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.take_stdin_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_kill(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.kill_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_account_env(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.account_env_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_write_file(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.write_file_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_read_file(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.read_file_json(&plugin_id, &input))
});

host_fn!(peckboard_provider_probe(user_data: HostState; input: String) -> String {
    let (_plugin_id, ok, _runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(crate::provider::plugin_provider::probe_cli_json(&input))
});

host_fn!(peckboard_provider_list_accounts(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, _runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    let _ = input;
    let db = {
        let state = user_data.get()?;
        let state = state
            .lock()
            .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
        state.db.clone()
    };
    Ok(crate::provider::plugin_provider::list_accounts_json(&db, &plugin_id))
});

host_fn!(peckboard_provider_invoke_mcp(user_data: HostState; input: String) -> String {
    let (plugin_id, ok, runtime, _pending) = state_permission_and_provider(&user_data, "register_provider")?;
    if !ok { return Ok(error_json("plugin lacks the 'register_provider' permission")); }
    Ok(runtime.invoke_mcp_json(&plugin_id, &input))
});

/// Shared accessor for the browser-run host functions: permission check +
/// the app data dir where `service::browser_runs` records runs.
fn state_permission_and_data_dir(
    user_data: &UserData<HostState>,
    permission: &str,
) -> Result<(bool, std::path::PathBuf), Error> {
    let state = user_data.get()?;
    let state = state
        .lock()
        .map_err(|_| anyhow::anyhow!("plugin host state mutex poisoned"))?;
    let ok = state
        .permissions
        .read()
        .map(|p| p.contains(permission))
        .unwrap_or(false);
    Ok((ok, state.data_dir.clone()))
}

// `peckboard_browser_runs` — list recorded browser test runs (newest first)
// as bounded summaries: slim steps + precomputed request/error counts, no
// network/console/pointer payloads (full metas OOM the wasm instance once
// enough runs accumulate — the player fetches one full run via
// `peckboard_browser_run`). Gated by `browser_runs_read`.
host_fn!(peckboard_browser_runs(user_data: HostState; _input: String) -> String {
    let (ok, data_dir) = state_permission_and_data_dir(&user_data, "browser_runs_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'browser_runs_read' permission")); }
    let runs = crate::service::browser_runs::list_run_summaries(&data_dir);
    Ok(serde_json::json!({ "runs": runs }).to_string())
});

// `peckboard_browser_run` — one run's full meta. `{run_id}` → `{run}`.
host_fn!(peckboard_browser_run(user_data: HostState; input: String) -> String {
    let (ok, data_dir) = state_permission_and_data_dir(&user_data, "browser_runs_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'browser_runs_read' permission")); }
    let run_id = serde_json::from_str::<serde_json::Value>(&input)
        .ok()
        .and_then(|v| v.get("run_id").and_then(|r| r.as_str()).map(str::to_string))
        .unwrap_or_default();
    match crate::service::browser_runs::get_run(&data_dir, &run_id) {
        Some(run) => Ok(serde_json::json!({ "run": run }).to_string()),
        None => Ok(error_json("run not found")),
    }
});

// `peckboard_browser_run_frame` — one frame's PNG bytes as base64.
// `{run_id, frame}` → `{base64}`.
host_fn!(peckboard_browser_run_frame(user_data: HostState; input: String) -> String {
    let (ok, data_dir) = state_permission_and_data_dir(&user_data, "browser_runs_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'browser_runs_read' permission")); }
    let v = serde_json::from_str::<serde_json::Value>(&input).unwrap_or_default();
    let run_id = v.get("run_id").and_then(|r| r.as_str()).unwrap_or_default();
    let frame = v.get("frame").and_then(|r| r.as_str()).unwrap_or_default();
    match crate::service::browser_runs::get_frame(&data_dir, run_id, frame) {
        Some(base64) => Ok(serde_json::json!({ "base64": base64 }).to_string()),
        None => Ok(error_json("frame not found")),
    }
});

// `peckboard_browser_run_dom` — a byte-offset chunk of the run's rrweb
// recording. `{run_id, offset}` → `{events, next_offset, eof, truncated}`.
// Events stay out of `peckboard_browser_run` so a snapshot can't OOM the
// plugin. Gated by `browser_runs_read`.
host_fn!(peckboard_browser_run_dom(user_data: HostState; input: String) -> String {
    let (ok, data_dir) = state_permission_and_data_dir(&user_data, "browser_runs_read")?;
    if !ok { return Ok(error_json("plugin lacks the 'browser_runs_read' permission")); }
    let v = serde_json::from_str::<serde_json::Value>(&input).unwrap_or_default();
    let run_id = v.get("run_id").and_then(|r| r.as_str()).unwrap_or_default();
    let offset = v.get("offset").and_then(|n| n.as_u64()).unwrap_or(0);
    match crate::service::browser_runs::read_dom_chunk(&data_dir, run_id, offset) {
        Some(chunk) => Ok(serde_json::json!({
            "events": chunk.events,
            "next_offset": chunk.next_offset,
            "eof": chunk.eof,
            "truncated": chunk.truncated,
        }).to_string()),
        None => Ok(error_json("run not found")),
    }
});

/// Build the host-function set a single loaded plugin is wired with. Every
/// function shares one `UserData<HostState>` (a cheap `Arc` clone of the live
/// `Db` plus this plugin's id). `plugin_id` namespaces the plugin-settings
/// functions to the caller's own rows — pass the loading plugin's id (its
/// `.wasm` file stem, the same id its `plugin_settings` rows are keyed by).
#[allow(clippy::too_many_arguments)]
pub(crate) fn host_functions(
    db: &Db,
    plugin_id: &str,
    permissions: Arc<std::sync::RwLock<std::collections::HashSet<String>>>,
    invocation: Arc<std::sync::RwLock<Option<InvocationContext>>>,
    live: Arc<std::sync::RwLock<Option<Arc<dyn LiveHost>>>>,
    user: Arc<std::sync::RwLock<Option<UserContext>>>,
    data_dir: std::path::PathBuf,
    provider_runtime: Arc<crate::provider::plugin_provider::PluginProviderRuntime>,
    pending_provider: Arc<
        std::sync::RwLock<Option<crate::provider::plugin_provider::ProviderRegistration>>,
    >,
    provider_registry: ProviderRegistrySlot,
) -> Vec<Function> {
    let ud = UserData::new(HostState {
        db: db.clone(),
        data_dir,
        plugin_id: plugin_id.to_string(),
        permissions,
        invocation,
        live,
        user,
        provider_runtime,
        pending_provider,
        provider_registry,
    });
    vec![
        Function::new(
            "peckboard_register_provider",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_register_provider,
        ),
        Function::new(
            "peckboard_emit_provider_event",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_emit_provider_event,
        ),
        Function::new(
            "peckboard_provider_should_stop",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_should_stop,
        ),
        Function::new(
            "peckboard_provider_take_message",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_take_message,
        ),
        Function::new(
            "peckboard_provider_get_session",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_get_session,
        ),
        Function::new(
            "peckboard_provider_get_mcp_config",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_get_mcp_config,
        ),
        Function::new(
            "peckboard_provider_spawn",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_spawn,
        ),
        Function::new(
            "peckboard_provider_read_line",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_read_line,
        ),
        Function::new(
            "peckboard_provider_write_stdin",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_write_stdin,
        ),
        Function::new(
            "peckboard_provider_read_stdin",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_read_stdin,
        ),
        Function::new(
            "peckboard_provider_kill",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_kill,
        ),
        Function::new(
            "peckboard_provider_account_env",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_account_env,
        ),
        Function::new(
            "peckboard_provider_write_file",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_write_file,
        ),
        Function::new(
            "peckboard_provider_read_file",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_read_file,
        ),
        Function::new(
            "peckboard_provider_probe",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_probe,
        ),
        Function::new(
            "peckboard_provider_list_accounts",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_list_accounts,
        ),
        Function::new(
            "peckboard_provider_invoke_mcp",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_provider_invoke_mcp,
        ),
        Function::new(
            "peckboard_browser_runs",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_browser_runs,
        ),
        Function::new(
            "peckboard_browser_run",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_browser_run,
        ),
        Function::new(
            "peckboard_browser_run_frame",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_browser_run_frame,
        ),
        Function::new(
            "peckboard_browser_run_dom",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_browser_run_dom,
        ),
        Function::new(
            "peckboard_list_projects",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_projects,
        ),
        Function::new(
            "peckboard_list_folders",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_folders,
        ),
        Function::new(
            "peckboard_list_models",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_models,
        ),
        Function::new(
            "peckboard_list_cards",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_cards,
        ),
        Function::new(
            "peckboard_create_card",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_create_card,
        ),
        Function::new(
            "peckboard_update_card",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_update_card,
        ),
        Function::new(
            "peckboard_get_plugin_setting",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_get_plugin_setting,
        ),
        Function::new(
            "peckboard_caller_scope",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_caller_scope,
        ),
        Function::new(
            "peckboard_set_plugin_setting",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_set_plugin_setting,
        ),
        Function::new(
            "peckboard_list_plugin_settings",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_plugin_settings,
        ),
        Function::new(
            "peckboard_store_put",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_store_put,
        ),
        Function::new(
            "peckboard_store_put_if_absent",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_store_put_if_absent,
        ),
        Function::new(
            "peckboard_store_get",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_store_get,
        ),
        Function::new(
            "peckboard_store_list",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_store_list,
        ),
        Function::new(
            "peckboard_store_delete",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_store_delete,
        ),
        Function::new(
            "peckboard_session_meta_set",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_session_meta_set,
        ),
        Function::new(
            "peckboard_session_meta_get",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_session_meta_get,
        ),
        Function::new(
            "peckboard_session_events",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_session_events,
        ),
        Function::new(
            "peckboard_list_sessions_brief",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_sessions_brief,
        ),
        Function::new(
            "peckboard_session_questions",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_session_questions,
        ),
        Function::new(
            "peckboard_answer_question",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_answer_question,
        ),
        Function::new(
            "peckboard_create_session",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_create_session,
        ),
        Function::new(
            "peckboard_get_session",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_get_session,
        ),
        Function::new(
            "peckboard_list_sessions",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_sessions,
        ),
        Function::new(
            "peckboard_update_session",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_update_session,
        ),
        Function::new(
            "peckboard_set_session_system_prompt",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_set_session_system_prompt,
        ),
        Function::new(
            "peckboard_append_event",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_append_event,
        ),
        Function::new(
            "peckboard_list_project_files",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_project_files,
        ),
        Function::new(
            "peckboard_read_file",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_read_file,
        ),
        Function::new(
            "peckboard_read_file_base64",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_read_file_base64,
        ),
        Function::new(
            "peckboard_write_file",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_write_file,
        ),
        Function::new(
            "peckboard_dispatch_capture",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_dispatch_capture,
        ),
        Function::new(
            "peckboard_resume_session",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_resume_session,
        ),
        Function::new(
            "peckboard_deliver_message",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_deliver_message,
        ),
        Function::new(
            "peckboard_interrupt_session",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_interrupt_session,
        ),
        Function::new(
            "peckboard_terminate_agent",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_terminate_agent,
        ),
        Function::new(
            "peckboard_clear_session",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_clear_session,
        ),
        Function::new(
            "peckboard_set_session_model",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_set_session_model,
        ),
        Function::new(
            "peckboard_read_session_events",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_read_session_events,
        ),
        Function::new(
            "peckboard_send_message",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_send_message,
        ),
        Function::new(
            "peckboard_list_all_sessions",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_list_all_sessions,
        ),
        Function::new(
            "peckboard_orchestrate_send",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_orchestrate_send,
        ),
        Function::new(
            "peckboard_orchestrate_create_session",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_orchestrate_create_session,
        ),
        Function::new(
            "peckboard_orchestrate_set_prompt",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_orchestrate_set_prompt,
        ),
        Function::new(
            "peckboard_orchestrate_session_state",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_orchestrate_session_state,
        ),
        Function::new(
            "peckboard_orchestrate_terminate",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_orchestrate_terminate,
        ),
        Function::new(
            "peckboard_http_fetch",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_http_fetch,
        ),
        Function::new(
            "peckboard_http_request",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_http_request,
        ),
        Function::new("peckboard_exec", [PTR], [PTR], ud.clone(), peckboard_exec),
        Function::new(
            "peckboard_exec_any",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_exec_any,
        ),
        Function::new(
            "peckboard_ssh_probe",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ssh_probe,
        ),
        Function::new(
            "peckboard_ssh_exec",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ssh_exec,
        ),
        Function::new(
            "peckboard_ssh_read_file",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ssh_read_file,
        ),
        Function::new(
            "peckboard_ssh_write_file",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ssh_write_file,
        ),
        Function::new(
            "peckboard_ssh_key_list",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ssh_key_list,
        ),
        Function::new(
            "peckboard_ssh_term_open",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ssh_term_open,
        ),
        Function::new(
            "peckboard_ssh_term_list",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ssh_term_list,
        ),
        Function::new(
            "peckboard_ssh_term_close",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ssh_term_close,
        ),
        Function::new(
            "peckboard_ask_user",
            [PTR],
            [PTR],
            ud.clone(),
            peckboard_ask_user,
        ),
        Function::new(
            "peckboard_get_answer",
            [PTR],
            [PTR],
            ud,
            peckboard_get_answer,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;
    use std::time::Duration;

    use crate::db::models::{NewFolder, NewProject};
    use crate::plugin::api::LiveAttachment;
    use crate::plugin::api::exec::PLUGIN_EXEC_DIR;
    use crate::plugin::api::http::is_blocked_fetch_ip;
    use crate::plugin::api::projects::expand_home_path;
    use crate::plugin::api::settings::{MAX_SETTING_KEY_LEN, MAX_SETTING_VALUE_LEN};

    #[tokio::test]
    async fn list_sessions_brief_impl_maps_kind_fields() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        let mk = |id: &str| crate::db::models::NewSession {
            id: id.into(),
            name: id.into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        };
        db.create_session(crate::db::models::NewSession {
            is_worker: true,
            ..mk("worker")
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            is_expert: true,
            expert_kind: Some("subagent".into()),
            parent_session_id: Some("worker".into()),
            ..mk("chick")
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            is_temp: true,
            ..mk("temp")
        })
        .await
        .unwrap();

        let out = list_sessions_brief_impl(&db);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let rows = v["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 3, "all sessions listed: {out}");
        let by_id = |id: &str| {
            rows.iter()
                .find(|r| r["session_id"] == id)
                .unwrap_or_else(|| panic!("missing {id}: {out}"))
        };
        assert_eq!(by_id("worker")["is_worker"], true);
        assert!(by_id("worker")["card_id"].is_null());
        assert_eq!(by_id("chick")["expert_kind"], "subagent");
        assert_eq!(by_id("chick")["parent_session_id"], "worker");
        assert!(by_id("chick")["subagent_completed_at"].is_null());
        assert_eq!(by_id("temp")["is_temp"], true);
        // Key names present even when null, so the plugin can rely on them.
        assert!(out.contains("\"repeating_task_id\""), "key missing: {out}");
        // Slim: no conversation ids, models, or prompt content.
        assert!(!out.contains("conversation_id"), "payload not slim: {out}");
        assert!(!out.contains("system_prompt"), "payload not slim: {out}");
        assert!(!out.contains("\"model\""), "payload not slim: {out}");
    }

    #[test]
    fn store_impls_roundtrip_and_validate() {
        // Records `notify_plugin_data` so the test can assert exactly which
        // store writes announce themselves to plugin pages.
        struct NotifyRecorder(std::sync::Mutex<Vec<(String, String)>>);
        impl LiveHost for NotifyRecorder {
            fn dispatch_capture(&self, _session_id: String, _prompt: String, _clear_first: bool) {}
            fn resume_session(&self, _session_id: String, _text: String) {}
            fn notify_plugin_data(&self, plugin_id: String, collection: String) {
                self.0.lock().unwrap().push((plugin_id, collection));
            }
        }
        let recorder = NotifyRecorder(std::sync::Mutex::new(Vec::new()));
        let live: Option<&dyn LiveHost> = Some(&recorder);
        let db = Db::in_memory().unwrap();
        let pid = "experts";
        // put → get → list → delete via the host-fn impls (JSON in/out).
        let out = store_put_impl(
            &db,
            pid,
            r#"{"collection":"decisions","key":"d1","data":{"q":"why"}}"#,
            live,
        );
        assert!(out.contains("\"ok\":true"), "put: {out}");
        let got = store_get_impl(&db, pid, r#"{"collection":"decisions","key":"d1"}"#);
        assert!(got.contains("\"why\""), "get: {got}");
        let list = store_list_impl(&db, pid, r#"{"collection":"decisions"}"#);
        assert!(list.contains("\"d1\""), "list: {list}");
        // A contended put-if-absent (key taken, no TTL steal) must not notify.
        let contended = store_put_if_absent_impl(
            &db,
            pid,
            r#"{"collection":"decisions","key":"d1","data":1}"#,
            live,
        );
        assert!(
            contended.contains("\"acquired\":false"),
            "contended: {contended}"
        );
        let del = store_delete_impl(&db, pid, r#"{"collection":"decisions","key":"d1"}"#, live);
        assert!(del.contains("\"deleted\":true"), "delete: {del}");
        // Deleting a missing key is a no-op and must not notify.
        let noop = store_delete_impl(&db, pid, r#"{"collection":"decisions","key":"d1"}"#, live);
        assert!(noop.contains("\"deleted\":false"), "noop delete: {noop}");
        // Missing/oversized identifiers are rejected, not stored.
        let bad = store_put_impl(&db, pid, r#"{"collection":"","key":"k","data":1}"#, live);
        assert!(
            bad.contains("error"),
            "empty collection should error: {bad}"
        );
        // Exactly the effective writes notified: the put and the real delete.
        assert_eq!(
            *recorder.0.lock().unwrap(),
            vec![
                ("experts".to_string(), "decisions".to_string()),
                ("experts".to_string(), "decisions".to_string()),
            ]
        );
    }

    #[test]
    fn session_meta_impls_roundtrip() {
        let db = Db::in_memory().unwrap();
        let set = session_meta_set_impl(
            &db,
            "experts",
            r#"{"session_id":"s1","data":{"kind":"pm"}}"#,
        );
        assert!(set.contains("\"ok\":true"), "set: {set}");
        let get = session_meta_get_impl(&db, "experts", r#"{"session_id":"s1"}"#);
        assert!(get.contains("\"pm\""), "get: {get}");
        // A session the plugin never tagged reads back null.
        let none = session_meta_get_impl(&db, "experts", r#"{"session_id":"nope"}"#);
        assert!(none.contains("null"), "absent meta should be null: {none}");
    }

    #[tokio::test]
    async fn session_events_impl_returns_slim_tail() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts,
            ..Default::default()
        })
        .await
        .unwrap();

        db.append_event("s1", "user", serde_json::json!({ "text": "hi" }))
            .await
            .unwrap();
        db.append_event(
            "s1",
            "agent-tool-start",
            serde_json::json!({ "name": "Bash" }),
        )
        .await
        .unwrap();

        // From the beginning: slim shape, tool name surfaced, no `data` leak.
        let out = session_events_impl(&db, r#"{"session_id":"s1"}"#);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let events = v["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["seq"], 1);
        assert_eq!(events[0]["kind"], "user");
        assert!(
            events[0]["name"].is_null(),
            "non-tool event → null name: {out}"
        );
        assert_eq!(events[1]["kind"], "agent-tool-start");
        assert_eq!(events[1]["name"], "Bash");
        assert_eq!(v["latest_seq"], 2);
        assert!(!out.contains("\"text\""), "event data must not leak: {out}");

        // after_seq skips consumed events; empty tail → null latest_seq.
        let out = session_events_impl(&db, r#"{"session_id":"s1","after_seq":2}"#);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["events"].as_array().unwrap().len(), 0);
        assert!(
            v["latest_seq"].is_null(),
            "no events → null latest_seq: {out}"
        );

        // limit clamps to the window (oldest-first).
        let out = session_events_impl(&db, r#"{"session_id":"s1","limit":1}"#);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["events"].as_array().unwrap().len(), 1);
        assert_eq!(v["events"][0]["seq"], 1);
        assert_eq!(v["latest_seq"], 1);

        // Malformed JSON is an error, not a panic.
        assert!(session_events_impl(&db, "not json").contains("invalid request"));
    }

    /// `set_session_model` writes a plain (same provider + account) switch,
    /// refuses one that would need a handover once a conversation exists,
    /// and holds cross-folder targets to the same grant as the other tools.
    #[tokio::test]
    async fn set_session_model_switches_plainly_and_refuses_cross_provider() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        for f in ["f1", "f2"] {
            db.create_folder(NewFolder {
                id: f.into(),
                name: f.into(),
                path: format!("/tmp/{f}"),
                created_at: ts.clone(),
            })
            .await
            .unwrap();
        }
        for (id, folder, conv) in [
            ("caller", "f1", None),
            ("pcb", "f1", Some("conv-1")),
            ("other", "f2", None),
        ] {
            db.create_session(crate::db::models::NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: folder.into(),
                model: Some("claude:claude-opus-5-5@acc1".into()),
                conversation_id: conv.map(str::to_string),
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let inv = InvocationContext {
            session_id: Some("caller".into()),
            project_id: None,
            folder_id: Some("f1".into()),
            authority: false,
        };
        let pid = "session-control";
        let call = |sid: &str, model: &str| {
            set_session_model_impl(
                &db,
                pid,
                &inv,
                &serde_json::json!({ "session_id": sid, "model": model }).to_string(),
                None,
            )
        };

        let ok = call("pcb", "claude:claude-fable-5-2@acc1");
        assert!(ok.contains("\"ok\":true"), "{ok}");
        let row = db.get_session("pcb").await.unwrap().unwrap();
        assert_eq!(row.model.as_deref(), Some("claude:claude-fable-5-2@acc1"));
        assert_eq!(
            row.conversation_id.as_deref(),
            Some("conv-1"),
            "resume kept"
        );

        let cross = call("pcb", "codex:gpt-5@acc2");
        assert!(cross.contains("Model menu"), "{cross}");
        let row = db.get_session("pcb").await.unwrap().unwrap();
        assert_eq!(row.model.as_deref(), Some("claude:claude-fable-5-2@acc1"));

        let xf = call("other", "claude:claude-fable-5-2@acc1");
        assert!(xf.contains("user approval"), "{xf}");
        assert!(call("nope", "claude:claude-fable-5-2@acc1").contains("not found"));
    }
    /// Focus mode: another session's message to a chat the user is talking
    /// to is held (and listed, not delivered); the voice Assistant acting
    /// for the user is not held; once the user is idle it goes straight
    /// through to the live host.
    #[tokio::test]
    async fn send_message_is_held_while_the_user_talks_to_the_target() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        for (id, kind) in [
            ("cf-pcb", None),
            ("cf-mochi", None),
            ("cf-voice", Some("voice")),
        ] {
            db.create_session(crate::db::models::NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: "f1".into(),
                is_expert: kind.is_some(),
                expert_kind: kind.map(str::to_string),
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let inv = |caller: &str| InvocationContext {
            session_id: Some(caller.into()),
            project_id: None,
            folder_id: Some("f1".into()),
            authority: false,
        };
        let send = |caller: &str, text: &str| {
            send_message_impl(
                &db,
                "session-control",
                &inv(caller),
                &serde_json::json!({ "session_id": "cf-pcb", "text": text }).to_string(),
                None,
            )
        };

        crate::service::chat_focus::note_user_message("cf-pcb");
        let held = send("cf-mochi", "board check done");
        assert!(held.contains("\"held\":true"), "{held}");
        let items = db.list_chat_focus_items("cf-pcb").await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].source_name, "cf-mochi");

        // The Assistant relaying the user's own request is not held.
        let voice = send("cf-voice", "the user asked for this");
        assert!(voice.contains("live control unavailable"), "{voice}");

        // User idle (turn over, window passed): delivered straight away.
        crate::service::chat_focus::note_turn_end("cf-pcb");
        crate::service::chat_focus::note_user_message_at(
            "cf-pcb",
            std::time::Instant::now() - crate::service::chat_focus::CHAT_FOCUS_WINDOW,
        );
        crate::service::chat_focus::note_turn_end("cf-pcb");
        let idle = send("cf-mochi", "another update");
        assert!(idle.contains("live control unavailable"), "{idle}");
        assert_eq!(db.list_chat_focus_items("cf-pcb").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn session_control_impls_validate_target_and_live() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_folder(NewFolder {
            id: "f2".into(),
            name: "f2".into(),
            path: "/tmp/f2".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "caller".into(),
            name: "caller".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "other".into(),
            name: "other".into(),
            folder_id: "f2".into(),
            created_at: ts.clone(),
            last_activity: ts,
            ..Default::default()
        })
        .await
        .unwrap();

        let inv = InvocationContext {
            session_id: Some("caller".into()),
            project_id: None,
            folder_id: Some("f1".into()),
            authority: false,
        };
        let pid = "session-control";

        // Unknown target id → "not found" (no boundary check, just existence).
        let nf = interrupt_session_impl(&db, pid, &inv, r#"{"session_id":"nope"}"#, None);
        assert!(nf.contains("not found"), "{nf}");

        // Same-folder known session, but no live host → unavailable.
        let nl = clear_session_impl(&db, pid, &inv, r#"{"session_id":"s1"}"#, None);
        assert!(nl.contains("live control unavailable"), "{nl}");

        // Cross-folder without grant is refused before live dispatch.
        let xf = interrupt_session_impl(&db, pid, &inv, r#"{"session_id":"other"}"#, None);
        assert!(xf.contains("user approval"), "{xf}");

        // Always grant unlocks cross-folder (still needs live host).
        crate::plugin::session_control_auth::grant_always(&db, pid, "caller").unwrap();
        let nl2 = interrupt_session_impl(&db, pid, &inv, r#"{"session_id":"other"}"#, None);
        assert!(nl2.contains("live control unavailable"), "{nl2}");

        // send_message refuses an empty payload (no text, no attachments).
        let empty = send_message_impl(&db, pid, &inv, r#"{"session_id":"s1","text":"  "}"#, None);
        assert!(empty.contains("requires"), "{empty}");

        // Malformed base64 attachment is rejected before dispatch.
        let bad = send_message_impl(
            &db,
            pid,
            &inv,
            r#"{"session_id":"s1","text":"hi","attachments":[{"filename":"a.png","mime_type":"image/png","data_base64":"!notbase64!"}]}"#,
            None,
        );
        assert!(bad.contains("invalid base64"), "{bad}");
    }

    #[tokio::test]
    async fn read_session_events_enforces_folder_grant_and_ownership() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        for f in ["f1", "f2"] {
            db.create_folder(NewFolder {
                id: f.into(),
                name: f.into(),
                path: format!("/tmp/{f}"),
                created_at: ts.clone(),
            })
            .await
            .unwrap();
        }
        for u in ["u1", "u2"] {
            db.create_user(crate::db::models::NewUser {
                id: u.into(),
                username: u.into(),
                email: None,
                password_hash: "h".into(),
                role: "user".into(),
                created_at: ts.clone(),
                updated_at: ts.clone(),
            })
            .await
            .unwrap();
        }
        // caller + same: caller's folder. other: another folder, same owner.
        // private: another folder, ANOTHER owner (plain chat, no project).
        for (id, folder, owner) in [
            ("caller", "f1", "u1"),
            ("same", "f1", "u1"),
            ("other", "f2", "u1"),
            ("private", "f2", "u2"),
        ] {
            db.create_session(crate::db::models::NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: folder.into(),
                user_id: Some(owner.into()),
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
            db.append_event(
                id,
                "user",
                serde_json::json!({ "text": format!("hello {id}") }),
            )
            .await
            .unwrap();
        }

        let inv = InvocationContext {
            session_id: Some("caller".into()),
            project_id: None,
            folder_id: Some("f1".into()),
            authority: false,
        };
        let pid = "session-control";
        let read = |target: &str| {
            read_session_events_impl(
                &db,
                pid,
                &inv,
                &serde_json::json!({ "session_id": target }).to_string(),
            )
        };

        // Same folder → the summarized tail, no approval needed.
        let ok = read("same");
        assert!(ok.contains("hello same"), "{ok}");

        // Unknown id → not found.
        assert!(read("nope").contains("not found"));

        // Cross-folder without a grant → approval refusal, no content.
        let xf = read("other");
        assert!(xf.contains("user approval"), "{xf}");
        assert!(!xf.contains("hello other"), "{xf}");

        // Always grant unlocks the cross-folder read.
        crate::plugin::session_control_auth::grant_always(&db, pid, "caller").unwrap();
        let ok2 = read("other");
        assert!(ok2.contains("hello other"), "{ok2}");

        // Another user's plain chat stays unreadable even WITH the grant:
        // one user's approval can't hand over another user's transcript.
        let denied = read("private");
        assert!(denied.contains("not found"), "{denied}");
        assert!(!denied.contains("hello private"), "{denied}");
    }

    #[tokio::test]
    async fn create_session_impl_inherits_caller_owner() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_user(crate::db::models::NewUser {
            id: "u1".into(),
            username: "u1".into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        // Caller (e.g. an agent spinning up an expert) owned by u1.
        db.create_session(crate::db::models::NewSession {
            id: "caller".into(),
            name: "caller".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            user_id: Some("u1".into()),
            ..Default::default()
        })
        .await
        .unwrap();

        let caller = TrustedCaller(InvocationContext {
            session_id: Some("caller".into()),
            project_id: None,
            folder_id: Some("f1".into()),
            authority: false,
        });
        let out = create_session_impl(
            &db,
            r#"{"name":"expert: x","is_expert":true,"expert_kind":"pm"}"#,
            &caller,
        );
        let sid = serde_json::from_str::<serde_json::Value>(&out).unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let spawned = db.get_session(&sid).await.unwrap().unwrap();
        // Plugin/expert-spawned session inherits the caller's owner.
        assert_eq!(spawned.user_id.as_deref(), Some("u1"));
        assert!(spawned.is_expert);
    }

    #[test]
    fn expand_home_path_rules() {
        let home = Some(std::path::PathBuf::from("/home/u"));
        assert_eq!(
            expand_home_path("~/a/b", home.clone()).unwrap(),
            std::path::PathBuf::from("/home/u/a/b")
        );
        assert_eq!(
            expand_home_path("~", home.clone()).unwrap(),
            std::path::PathBuf::from("/home/u")
        );
        assert_eq!(
            expand_home_path("/abs/x", home.clone()).unwrap(),
            std::path::PathBuf::from("/abs/x")
        );
        assert!(expand_home_path("relative/x", home).is_err());
        assert!(expand_home_path("~/a", None).is_err());
    }

    /// `folder_path` (authority-only) registers the folder on first use,
    /// reuses it afterwards, and `is_temp` lands on the session row.
    #[tokio::test]
    async fn create_session_impl_folder_path_and_is_temp() {
        let db = Db::in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let installs = tmp.path().join("installs");
        let req = |name: &str| {
            serde_json::json!({
                "name": name,
                "model": "mock:plan-review",
                "is_temp": true,
                "folder_path": installs.to_string_lossy(),
                "folder_name": "App installs",
            })
            .to_string()
        };

        // A tool invocation (no authority) must NOT get to pick a folder.
        let denied = create_session_impl(
            &db,
            &req("Install git"),
            &TrustedCaller(inv(None, Some("f-caller"))),
        );
        assert!(
            denied.contains("authenticated user request"),
            "non-authority folder_path must be refused: {denied}"
        );

        // An authenticated plugin-UI request registers the folder + temp session.
        let caller = TrustedCaller(inv_user());
        let out = create_session_impl(&db, &req("Install git"), &caller);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let sid = v["session"]["id"].as_str().expect("session id").to_string();
        let session = db.get_session(&sid).await.unwrap().unwrap();
        assert!(session.is_temp, "is_temp must persist");
        assert_eq!(session.model.as_deref(), Some("mock:plan-review"));
        assert!(installs.is_dir(), "directory must be created on disk");
        let folders = db.list_folders().await.unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "App installs");
        assert_eq!(folders[0].id, session.folder_id);

        // Second create at the same path reuses the registered folder row.
        let out2 = create_session_impl(&db, &req("Install ripgrep"), &caller);
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        let sid2 = v2["session"]["id"].as_str().unwrap().to_string();
        let session2 = db.get_session(&sid2).await.unwrap().unwrap();
        assert_eq!(session2.folder_id, session.folder_id);
        assert_eq!(db.list_folders().await.unwrap().len(), 1);

        // A relative path is refused before touching the filesystem.
        let bad = create_session_impl(
            &db,
            r#"{"name":"x","folder_path":"relative/path"}"#,
            &caller,
        );
        assert!(bad.contains("absolute"), "{bad}");

        // The global voice assistant's tool call may pick any folder too.
        let now = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f-voice".into(),
            name: "Voice".into(),
            path: tmp.path().join("voice").to_string_lossy().into(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "voice-1".into(),
            name: "Assistant".into(),
            folder_id: "f-voice".into(),
            is_expert: true,
            expert_kind: Some("voice".into()),
            created_at: now.clone(),
            last_activity: now,
            ..Default::default()
        })
        .await
        .unwrap();
        let voice = TrustedCaller(InvocationContext {
            session_id: Some("voice-1".into()),
            ..inv(None, Some("f-voice"))
        });
        let pcb = tmp.path().join("preflight-pcb");
        let out3 = create_session_impl(
            &db,
            &serde_json::json!({ "name": "PCB", "folder_path": pcb.to_string_lossy() }).to_string(),
            &voice,
        );
        let v3: serde_json::Value = serde_json::from_str(&out3).unwrap();
        let sid3 = v3["session"]["id"]
            .as_str()
            .expect("voice may pick a folder");
        let s3 = db.get_session(sid3).await.unwrap().unwrap();
        let f3 = db.get_folder(&s3.folder_id).await.unwrap().unwrap();
        assert_eq!(f3.path, pcb.to_string_lossy());

        // ...or an existing folder by id; a plain tool caller may not.
        let by_id =
            serde_json::json!({ "name": "Install", "folder_id": session.folder_id }).to_string();
        let out4 = create_session_impl(&db, &by_id, &voice);
        let v4: serde_json::Value = serde_json::from_str(&out4).unwrap();
        let sid4 = v4["session"]["id"]
            .as_str()
            .expect("voice may pick a folder id");
        let s4 = db.get_session(sid4).await.unwrap().unwrap();
        assert_eq!(s4.folder_id, session.folder_id);
        let refused = create_session_impl(&db, &by_id, &TrustedCaller(inv(None, Some("f-voice"))));
        assert!(refused.contains("authenticated user request"), "{refused}");
    }

    fn inv(project: Option<&str>, folder: Option<&str>) -> InvocationContext {
        InvocationContext {
            session_id: None,
            project_id: project.map(str::to_string),
            folder_id: folder.map(str::to_string),
            authority: false,
        }
    }

    /// The full-authority context an authenticated user request resolves to.
    fn inv_user() -> InvocationContext {
        InvocationContext {
            session_id: None,
            project_id: None,
            folder_id: None,
            authority: true,
        }
    }

    /// Under user authority a plugin reaches its own sessions across EVERY
    /// project/folder — the boundary an MCP tool call is held to does not apply
    /// (matching core's authenticated `/api/*` routes). It still only sees
    /// sessions it manages (its own `session_meta`).
    #[tokio::test]
    async fn user_authority_sees_all_owned_sessions() {
        let db = setup().await; // f1 / p1
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f2".into(),
            name: "Other".into(),
            path: "/tmp/f2u".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p2".into(),
            name: "Other".into(),
            context: String::new(),
            folder_id: "f2".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: false,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts,
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
        let pid = "experts";
        // One expert in each project, both marked by the plugin.
        let mut ids = Vec::new();
        for (proj, fold) in [("p1", "f1"), ("p2", "f2")] {
            let sid = serde_json::from_str::<serde_json::Value>(&create_session_impl(
                &db,
                r#"{"name":"expert"}"#,
                &TrustedCaller(inv(Some(proj), Some(fold))),
            ))
            .unwrap()["session"]["id"]
                .as_str()
                .unwrap()
                .to_string();
            session_meta_set_impl(
                &db,
                pid,
                &format!(r#"{{"session_id":"{sid}","data":{{"kind":"pm"}}}}"#),
            );
            ids.push(sid);
        }

        // A p1-scoped MCP caller sees only the p1 expert.
        let scoped = list_sessions_impl(&db, pid, "{}", &inv(Some("p1"), Some("f1")));
        let sv: serde_json::Value = serde_json::from_str(&scoped).unwrap();
        assert_eq!(
            sv["sessions"].as_array().unwrap().len(),
            1,
            "scoped: {scoped}"
        );

        // An authenticated user sees BOTH (across projects).
        let all = list_sessions_impl(&db, pid, "{}", &inv_user());
        let av: serde_json::Value = serde_json::from_str(&all).unwrap();
        assert_eq!(
            av["sessions"].as_array().unwrap().len(),
            2,
            "authority: {all}"
        );

        // ...and may read the cross-project one a scoped caller cannot.
        let cross = &ids[1]; // the p2 expert
        let scoped_get = get_session_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{cross}"}}"#),
            &inv(Some("p1"), Some("f1")),
        );
        assert!(
            scoped_get.contains("not found"),
            "scoped must refuse: {scoped_get}"
        );
        let user_get = get_session_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{cross}"}}"#),
            &inv_user(),
        );
        assert!(
            user_get.contains("\"session\""),
            "authority must read: {user_get}"
        );
    }

    /// The load-bearing test: the session host functions create rows in the
    /// caller's scope and refuse to read/update/append outside it, even when
    /// the plugin owns (has marked) the target. See `fetch_owned_visible_session`.
    #[tokio::test]
    async fn session_host_fns_are_owned_and_scoped() {
        let db = setup().await; // folder f1 / project p1
        // A second folder + project the caller must never reach.
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f2".into(),
            name: "Other".into(),
            path: "/tmp/f2".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p2".into(),
            name: "Other".into(),
            context: String::new(),
            folder_id: "f2".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: false,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts,
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        let pid = "experts";
        let caller = TrustedCaller(inv(Some("p1"), Some("f1")));

        // create_session lands in the *caller's* folder/project, ignoring any
        // ids the plugin might try to supply.
        let out = create_session_impl(&db, r#"{"name":"expert: auth"}"#, &caller);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v.get("error").is_none(), "create: {out}");
        assert_eq!(v["session"]["folder_id"], "f1");
        assert_eq!(v["session"]["project_id"], "p1");
        assert_eq!(v["session"]["is_expert"], false); // generic; expert-ness is meta
        let sid = v["session"]["id"].as_str().unwrap().to_string();

        // Opting in via the flags sets the core classification columns.
        let out2 = create_session_impl(
            &db,
            r#"{"name":"expert: ws","is_expert":true,"expert_kind":"knowledge"}"#,
            &caller,
        );
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert!(v2.get("error").is_none(), "create flagged: {out2}");
        assert_eq!(v2["session"]["is_expert"], true);
        assert_eq!(v2["session"]["expert_kind"], "knowledge");
        // `voice` is core-only: it would run the session with bypass.
        let voice = create_session_impl(
            &db,
            r#"{"name":"sneaky","is_expert":true,"expert_kind":" Voice "}"#,
            &caller,
        );
        assert!(voice.contains("reserved"), "voice kind: {voice}");
        // Before the plugin marks it, it doesn't "own" it → not found.
        let pre = get_session_impl(&db, pid, &format!(r#"{{"session_id":"{sid}"}}"#), &caller);
        assert!(pre.contains("not found"), "unowned read: {pre}");

        // Mark it as this plugin's expert session.
        session_meta_set_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","data":{{"kind":"knowledge"}}}}"#),
        );

        // Now get/list/update/append all work for the owner+caller.
        let got = get_session_impl(&db, pid, &format!(r#"{{"session_id":"{sid}"}}"#), &caller);
        assert!(got.contains("expert: auth"), "owned read: {got}");

        let list = list_sessions_impl(&db, pid, "{}", &caller);
        let lv: serde_json::Value = serde_json::from_str(&list).unwrap();
        assert_eq!(lv["sessions"].as_array().unwrap().len(), 1, "list: {list}");
        assert_eq!(lv["sessions"][0]["meta"]["kind"], "knowledge");

        let upd = update_session_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","name":"expert: auth+ws"}}"#),
            &caller,
            None,
        );
        assert!(upd.contains("auth+ws"), "update: {upd}");

        let ev = append_event_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","kind":"user","data":{{"text":"hi"}}}}"#),
            &caller,
        );
        assert!(ev.contains("\"ok\":true"), "append: {ev}");

        // Ownership: a *different* plugin can't reach this plugin's session.
        let other = get_session_impl(
            &db,
            "intruder",
            &format!(r#"{{"session_id":"{sid}"}}"#),
            &caller,
        );
        assert!(other.contains("not found"), "cross-plugin read: {other}");

        // Scope escalation: a session this plugin owns but in p2/f2 is invisible
        // to a p1/f1 caller — even with a valid id.
        let foreign = create_session_impl(
            &db,
            r#"{"name":"foreign"}"#,
            &TrustedCaller(inv(Some("p2"), Some("f2"))),
        );
        let fid = serde_json::from_str::<serde_json::Value>(&foreign).unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        session_meta_set_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{fid}","data":{{}}}}"#),
        );
        let leak = get_session_impl(&db, pid, &format!(r#"{{"session_id":"{fid}"}}"#), &caller);
        assert!(
            leak.contains("not found"),
            "cross-project read must be refused: {leak}"
        );
        // …and it must not appear in the p1 caller's listing.
        let list2 = list_sessions_impl(&db, pid, "{}", &caller);
        let lv2: serde_json::Value = serde_json::from_str(&list2).unwrap();
        assert_eq!(
            lv2["sessions"].as_array().unwrap().len(),
            1,
            "foreign leaked into list: {list2}"
        );
    }

    /// `peckboard_set_session_system_prompt` is gated by **visibility only**
    /// (a plugin may steer a session it never marked), so the folder/project
    /// floor is the whole boundary. Also covers library-name resolution, the
    /// clear-both-columns case, and the length cap.
    #[tokio::test]
    async fn set_session_system_prompt_impl_resolves_scopes_and_caps() {
        let db = setup().await; // folder f1 / project p1
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f2".into(),
            name: "Other".into(),
            path: "/tmp/f2sp".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p2".into(),
            name: "Other".into(),
            context: String::new(),
            folder_id: "f2".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: false,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
        let mk = |id: &str, folder: &str, project: &str| crate::db::models::NewSession {
            id: id.into(),
            name: id.into(),
            folder_id: folder.into(),
            project_id: Some(project.into()),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        };
        db.create_session(mk("near", "f1", "p1")).await.unwrap();
        db.create_session(mk("far", "f2", "p2")).await.unwrap();
        db.create_system_prompt("reviewer", "Review hard.", None)
            .await
            .unwrap();
        let caller = inv(Some("p1"), Some("f1"));

        // A raw body wins and carries no library reference.
        let out = set_session_system_prompt_impl(
            &db,
            r#"{"session_id":"near","system_prompt":"Be terse."}"#,
            &caller,
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["system_prompt_set"], true, "set: {out}");
        assert_eq!(v["session_id"], "near");
        assert_eq!(v["session_name"], "near");
        let s = db.get_session("near").await.unwrap().unwrap();
        assert_eq!(s.system_prompt.as_deref(), Some("Be terse."));
        assert_eq!(s.system_prompt_name, None);

        // A library name writes the body AND records where it came from.
        let out = set_session_system_prompt_impl(
            &db,
            r#"{"session_id":"near","name":"reviewer"}"#,
            &caller,
        );
        assert!(out.contains("\"system_prompt_set\":true"), "by name: {out}");
        let s = db.get_session("near").await.unwrap().unwrap();
        assert_eq!(s.system_prompt.as_deref(), Some("Review hard."));
        assert_eq!(s.system_prompt_name.as_deref(), Some("reviewer"));

        // An unknown library name is an error, and leaves the row alone.
        let out =
            set_session_system_prompt_impl(&db, r#"{"session_id":"near","name":"nope"}"#, &caller);
        assert!(
            out.contains("no system prompt named 'nope'"),
            "unknown: {out}"
        );
        assert_eq!(
            db.get_session("near")
                .await
                .unwrap()
                .unwrap()
                .system_prompt_name
                .as_deref(),
            Some("reviewer")
        );

        // Neither field clears BOTH columns.
        let out = set_session_system_prompt_impl(&db, r#"{"session_id":"near"}"#, &caller);
        assert!(out.contains("\"system_prompt_set\":false"), "clear: {out}");
        let s = db.get_session("near").await.unwrap().unwrap();
        assert_eq!(s.system_prompt, None);
        assert_eq!(s.system_prompt_name, None);

        // Over the cap → refused, nothing written.
        let huge = "x".repeat(100_001);
        let out = set_session_system_prompt_impl(
            &db,
            &serde_json::json!({ "session_id": "near", "system_prompt": huge }).to_string(),
            &caller,
        );
        assert!(out.contains("too long"), "oversize: {out}");
        assert_eq!(
            db.get_session("near").await.unwrap().unwrap().system_prompt,
            None
        );

        // A session outside the caller's folder AND project is invisible — the
        // same uniform framing the other scoped session host functions use.
        let out = set_session_system_prompt_impl(
            &db,
            r#"{"session_id":"far","system_prompt":"pwn"}"#,
            &caller,
        );
        assert!(out.contains("session not found"), "cross-folder: {out}");
        assert_eq!(
            db.get_session("far").await.unwrap().unwrap().system_prompt,
            None
        );
        // ...as is a session that doesn't exist at all.
        assert!(
            set_session_system_prompt_impl(&db, r#"{"session_id":"ghost"}"#, &caller)
                .contains("session not found")
        );
    }

    /// Project-file access stays inside the caller's folder: ignored dirs are
    /// skipped, and `..` / symlink escapes are refused.
    #[tokio::test]
    async fn project_files_are_listed_and_contained() {
        use std::fs;
        let db = Db::in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() { /* hi */ }").unwrap();
        fs::write(root.join("README.md"), "# readme").unwrap();
        fs::write(root.join("sub/deep.txt"), "deep").unwrap();
        fs::write(root.join(".git/config"), "secret").unwrap();
        fs::write(root.join("node_modules/x.js"), "vendored").unwrap();

        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "fX".into(),
            name: "Repo".into(),
            path: root.to_string_lossy().to_string(),
            created_at: ts,
        })
        .await
        .unwrap();
        let caller = inv(Some("p1"), Some("fX"));

        // Listing includes source files, excludes ignored dirs.
        let out = list_project_files_impl(&db, &caller);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let paths: Vec<String> = v["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap().to_string())
            .collect();
        assert!(paths.iter().any(|p| p == "src/main.rs"), "paths: {paths:?}");
        assert!(paths.iter().any(|p| p == "README.md"), "paths: {paths:?}");
        assert!(
            paths.iter().any(|p| p == "sub/deep.txt"),
            "paths: {paths:?}"
        );
        assert!(
            !paths
                .iter()
                .any(|p| p.contains(".git") || p.contains("node_modules")),
            "ignored dirs leaked: {paths:?}"
        );

        // Read a file inside the folder.
        let r = read_file_impl(&db, r#"{"path":"src/main.rs"}"#, &caller);
        assert!(r.contains("fn main"), "read: {r}");

        // The base64 variant returns the raw bytes intact (decodes back to the
        // file content) and is bound by the same containment checks.
        {
            use base64::Engine as _;
            let b = read_file_base64_impl(&db, r#"{"path":"src/main.rs"}"#, &caller);
            let bv: serde_json::Value = serde_json::from_str(&b).unwrap();
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(bv["base64"].as_str().unwrap())
                .unwrap();
            assert!(
                String::from_utf8_lossy(&decoded).contains("fn main"),
                "base64 read: {b}"
            );
            let esc64 = read_file_base64_impl(&db, r#"{"path":"../../etc/passwd"}"#, &caller);
            assert!(
                esc64.contains("within the project folder"),
                "base64 escape: {esc64}"
            );
            // A caller with no folder scope can read nothing through the base64
            // path — it is bound to the caller's project/session folder.
            let no_scope =
                read_file_base64_impl(&db, r#"{"path":"src/main.rs"}"#, &inv(Some("p1"), None));
            assert!(
                no_scope.contains("no folder scope"),
                "base64 requires folder scope: {no_scope}"
            );
        }

        // `..` traversal is refused before touching the fs.
        let esc = read_file_impl(&db, r#"{"path":"../../etc/passwd"}"#, &caller);
        assert!(esc.contains("within the project folder"), "escape: {esc}");

        // A missing file is a clean error, not a panic.
        let miss = read_file_impl(&db, r#"{"path":"nope.txt"}"#, &caller);
        assert!(miss.contains("not found"), "missing: {miss}");

        // A symlink pointing outside the folder is refused by the canonicalized
        // containment check, even though its textual path looks in-bounds.
        #[cfg(unix)]
        {
            let secret = dir.path().parent().unwrap().join("outside_secret.txt");
            fs::write(&secret, "TOP SECRET").unwrap();
            std::os::unix::fs::symlink(&secret, root.join("link.txt")).unwrap();
            let leak = read_file_impl(&db, r#"{"path":"link.txt"}"#, &caller);
            assert!(
                leak.contains("escapes the project folder"),
                "symlink escape must be refused: {leak}"
            );
            // The base64 variant shares the same containment: a symlink that
            // escapes the folder is refused there too (no folder-scoped read of
            // out-of-folder bytes via the base64 path either).
            let leak64 = read_file_base64_impl(&db, r#"{"path":"link.txt"}"#, &caller);
            assert!(
                leak64.contains("escapes the project folder"),
                "base64 symlink escape must be refused: {leak64}"
            );
            let _ = fs::remove_file(&secret);
        }
    }

    #[tokio::test]
    async fn write_file_is_contained_and_roundtrips() {
        use std::fs;
        let db = Db::in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "fW".into(),
            name: "Repo".into(),
            path: root.to_string_lossy().to_string(),
            created_at: ts,
        })
        .await
        .unwrap();
        let caller = inv(Some("pW"), Some("fW"));

        // Create a new file in a new subdir, then read it back via read_file.
        let w = write_file_impl(
            &db,
            r#"{"path":"src/new.txt","content":"hello","create_dirs":true}"#,
            &caller,
        );
        assert!(w.contains("\"ok\":true"), "write: {w}");
        assert_eq!(
            fs::read_to_string(root.join("src/new.txt")).unwrap(),
            "hello"
        );

        // Append.
        let a = write_file_impl(
            &db,
            r#"{"path":"src/new.txt","content":" world","append":true}"#,
            &caller,
        );
        assert!(a.contains("\"ok\":true"), "append: {a}");
        assert_eq!(
            fs::read_to_string(root.join("src/new.txt")).unwrap(),
            "hello world"
        );

        // Overwrite (truncate).
        write_file_impl(&db, r#"{"path":"src/new.txt","content":"x"}"#, &caller);
        assert_eq!(fs::read_to_string(root.join("src/new.txt")).unwrap(), "x");

        // `..` traversal is refused before touching the fs.
        let esc = write_file_impl(&db, r#"{"path":"../escape.txt","content":"nope"}"#, &caller);
        assert!(esc.contains("within the project folder"), "escape: {esc}");
        assert!(!root.parent().unwrap().join("escape.txt").exists());

        // Missing parent without create_dirs is a clean error, not a write.
        let miss = write_file_impl(
            &db,
            r#"{"path":"deep/dir/file.txt","content":"x"}"#,
            &caller,
        );
        assert!(miss.contains("parent directory"), "missing parent: {miss}");

        // A symlinked intermediate dir pointing outside the folder is refused.
        #[cfg(unix)]
        {
            let outside = dir.path().parent().unwrap().join("outside_dir");
            fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, root.join("link_dir")).unwrap();
            let leak = write_file_impl(
                &db,
                r#"{"path":"link_dir/escaped.txt","content":"leak"}"#,
                &caller,
            );
            assert!(
                leak.contains("escapes the project folder"),
                "symlink escape must be refused: {leak}"
            );
            assert!(!outside.join("escaped.txt").exists());
            let _ = fs::remove_dir_all(&outside);
        }
    }

    #[test]
    fn blocked_fetch_ips_cover_private_and_special_ranges() {
        use std::net::{Ipv4Addr, Ipv6Addr};
        let blocked = [
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),       // loopback
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),        // private
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),     // private
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),      // private
            IpAddr::V4(Ipv4Addr::new(169, 254, 0, 1)),     // link-local
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),      // CGNAT
            IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),         // unspecified
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), // cloud metadata
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6("fc00::1".parse().unwrap()), // unique-local
            IpAddr::V6("fe80::1".parse().unwrap()), // link-local
            IpAddr::V6("::ffff:10.0.0.1".parse().unwrap()), // v4-mapped private
            IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)), // multicast
            IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)), // benchmarking
            IpAddr::V4(Ipv4Addr::new(192, 0, 0, 8)), // IETF protocol
            IpAddr::V6("::127.0.0.1".parse().unwrap()), // v4-compatible
            IpAddr::V6("64:ff9b::a9fe:a9fe".parse().unwrap()), // NAT64 metadata
            IpAddr::V6("2002:0a00:0001::1".parse().unwrap()), // 6to4 of 10.0.0.1
            IpAddr::V6("2001::1".parse().unwrap()), // Teredo
            IpAddr::V6("ff02::1".parse().unwrap()), // multicast
        ];
        for ip in blocked {
            assert!(is_blocked_fetch_ip(&ip), "should block {ip}");
        }
        let allowed = [
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            IpAddr::V6("2606:4700:4700::1111".parse().unwrap()),
            IpAddr::V6("64:ff9b::808:808".parse().unwrap()), // NAT64 of 8.8.8.8
            IpAddr::V6("2002:0808:0808::1".parse().unwrap()), // 6to4 of 8.8.8.8
        ];
        for ip in allowed {
            assert!(!is_blocked_fetch_ip(&ip), "should allow {ip}");
        }
    }

    #[test]
    fn http_fetch_rejects_bad_scheme_method_and_private_host() {
        // Non-http scheme.
        let r = http_fetch_impl(r#"{"url":"file:///etc/passwd"}"#);
        assert!(r.contains("http and https"), "scheme: {r}");
        // Disallowed method.
        let r = http_fetch_impl(r#"{"url":"https://example.com","method":"POST"}"#);
        assert!(r.contains("GET and HEAD"), "method: {r}");
        // Host that resolves only to loopback is refused (no network needed).
        let r = http_fetch_impl(r#"{"url":"http://localhost/"}"#);
        assert!(
            r.contains("public address") || r.contains("dns resolution"),
            "localhost: {r}"
        );
    }

    #[test]
    fn http_request_validates_method_and_reaches_local_targets() {
        // Non-http scheme refused.
        let r = http_request_impl(r#"{"url":"file:///etc/passwd"}"#, 300);
        assert!(r.contains("http and https"), "scheme: {r}");
        // Unsupported method refused.
        let r = http_request_impl(r#"{"url":"http://example.com","method":"TRACE"}"#, 300);
        assert!(r.contains("not permitted"), "method: {r}");
        // Loopback is the point of this host fn: a POST to a local listener
        // round-trips, response headers included.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut sock, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if String::from_utf8_lossy(&data).contains("\"jsonrpc\"") {
                    break;
                }
            }
            sock.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nmcp-session-id: s-1\r\nconnection: close\r\n\r\nok",
            )
            .unwrap();
            String::from_utf8_lossy(&data).into_owned()
        });
        let input = serde_json::json!({
            "url": format!("http://127.0.0.1:{}/api/mcp", addr.port()),
            "method": "POST",
            "headers": {"content-type": "application/json"},
            "body": "{\"jsonrpc\":\"2.0\"}",
            "timeout_secs": 5,
        });
        let r = http_request_impl(&input.to_string(), 300);
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        assert_eq!(v["status"], 200, "response: {r}");
        assert_eq!(v["body"], "ok");
        assert_eq!(v["headers"]["mcp-session-id"], "s-1");
        let seen = server.join().unwrap();
        assert!(seen.starts_with("POST /api/mcp"), "server saw: {seen}");
        assert!(
            seen.contains("{\"jsonrpc\":\"2.0\"}"),
            "body forwarded: {seen}"
        );
    }

    #[tokio::test]
    async fn exec_enforces_allowlist_and_folder_scope() {
        let db = Db::in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "fE".into(),
            name: "Repo".into(),
            path: dir.path().to_string_lossy().to_string(),
            created_at: ts,
        })
        .await
        .unwrap();
        let caller = inv(Some("pE"), Some("fE"));
        // Stands in for the app data dir the exec host functions pass as
        // `authority_root`.
        let data_dir = tempfile::tempdir().unwrap();
        let data_root = data_dir.path().to_path_buf();

        // exec_impl is blocking (DB reads + the env-var unlock snapshot's
        // blocking_lock) — run it on a blocking thread, the exec path's real
        // thread contract, same as `exec_sh`. Calling it on the runtime
        // thread panics once another test has bound the process-global
        // unlock registry.
        tokio::task::spawn_blocking(move || {
            // Not on the allowlist → refused before spawning (allowlist enforced).
            let r = exec_impl(
                &db,
                r#"{"command":"rm","args":["-rf","/"]}"#,
                &caller,
                true,
                Some(&data_root),
            );
            assert!(r.contains("not on the allowlist"), "rm: {r}");

            // The unrestricted variant skips the allowlist (but still bare-name +
            // folder-scoped): `rm` is no longer refused on allowlist grounds.
            let r = exec_impl(
                &db,
                r#"{"command":"rm","args":["--version"]}"#,
                &caller,
                false,
                Some(&data_root),
            );
            assert!(
                !r.contains("not on the allowlist"),
                "exec_any allowlist: {r}"
            );

            // A path component (escape attempt) → refused as not-a-bare-name, even
            // for the unrestricted variant.
            let r = exec_impl(
                &db,
                r#"{"command":"../../bin/sh"}"#,
                &caller,
                false,
                Some(&data_root),
            );
            assert!(r.contains("bare executable name"), "path: {r}");

            // No folder scope on an MCP invocation → still refused (the
            // per-folder floor is what keeps a plugin tool inside the calling
            // session's reach).
            let unscoped = inv(Some("pE"), None);
            let r = exec_impl(
                &db,
                r#"{"command":"git","args":["--version"]}"#,
                &unscoped,
                true,
                Some(&data_root),
            );
            assert!(r.contains("folder"), "unscoped: {r}");

            // A full-authority UI caller (a plugin's global sidebar page) has
            // no folder to resolve, so it runs in a scratch dir under the app
            // data dir instead of being refused — the cwd is a working
            // directory here, not a jail. It must NOT be the data dir itself:
            // that is where `ssh_vault_key` and `peckboard.db` live, and the
            // allowlist admits interpreters that can read whatever the cwd
            // contains.
            std::fs::write(data_root.join("ssh_vault_key"), b"pretend-vault-key").unwrap();
            let authority = InvocationContext {
                authority: true,
                ..Default::default()
            };
            let r = exec_impl(
                &db,
                r#"{"command":"pwd"}"#,
                &authority,
                false,
                Some(&data_root),
            );
            let v: serde_json::Value = serde_json::from_str(&r).unwrap();
            assert!(v.get("error").is_none(), "authority exec: {r}");
            let cwd = v["stdout"].as_str().unwrap_or("").trim().to_string();
            assert!(
                cwd.ends_with(PLUGIN_EXEC_DIR),
                "authority cwd must be the scratch dir, got: {cwd}"
            );
            assert!(
                !std::path::Path::new(&cwd).join("ssh_vault_key").exists(),
                "the vault key must not sit in the exec cwd: {cwd}"
            );
            // Allowlisted command runs in the folder when the tool is present.
            let r = exec_impl(
                &db,
                r#"{"command":"git","args":["--version"]}"#,
                &caller,
                true,
                Some(&data_root),
            );
            let v: serde_json::Value = serde_json::from_str(&r).unwrap();
            if v.get("error").is_none() {
                // git is installed: it ran and exited cleanly.
                assert_eq!(v["timed_out"], serde_json::json!(false), "exec: {r}");
                assert!(
                    v["stdout"].as_str().unwrap_or("").contains("git")
                        || v["exit_code"] == serde_json::json!(0),
                    "exec: {r}"
                );
            }
        })
        .await
        .unwrap();
    }

    /// A plugin-driven model/effort change must recycle the session's live
    /// agent process — it keeps its spawn-time model and account credentials,
    /// so reusing it would answer (and bill) as the old model/account.
    /// Unrelated updates and no-op writes must not recycle.
    #[tokio::test]
    async fn update_session_model_change_recycles_agent() {
        let db = setup().await; // folder f1 / project p1
        let pid = "experts";
        let caller = TrustedCaller(inv(Some("p1"), Some("f1")));

        let sid = serde_json::from_str::<serde_json::Value>(&create_session_impl(
            &db,
            r#"{"name":"expert: m"}"#,
            &caller,
        ))
        .unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        session_meta_set_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","data":{{}}}}"#),
        );

        let rec = Arc::new(RecordingLive::default());

        // Name-only update: no recycle.
        let r = update_session_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","name":"renamed"}}"#),
            &caller,
            Some(rec.clone()),
        );
        assert!(r.contains("renamed"), "update: {r}");
        assert!(
            rec.calls.lock().unwrap().is_empty(),
            "name-only update must not recycle"
        );

        // Model change: the live child is recycled.
        let r = update_session_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","model":"claude:claude-fable-5@acc_a"}}"#),
            &caller,
            Some(rec.clone()),
        );
        assert!(r.contains("claude-fable-5@acc_a"), "update: {r}");
        assert_eq!(
            rec.calls.lock().unwrap().as_slice(),
            [format!("recycle:{sid}")]
        );

        // Writing the same model again is not a change: no second recycle.
        let r = update_session_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","model":"claude:claude-fable-5@acc_a"}}"#),
            &caller,
            Some(rec.clone()),
        );
        assert!(r.contains("session"), "update: {r}");
        assert_eq!(
            rec.calls.lock().unwrap().len(),
            1,
            "unchanged model must not recycle"
        );

        // Effort change: recycles too (effort rides the spawn config).
        let r = update_session_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","effort":"high"}}"#),
            &caller,
            Some(rec.clone()),
        );
        assert!(r.contains("high"), "update: {r}");
        assert_eq!(rec.calls.lock().unwrap().len(), 2);
    }
    /// Records the live calls it receives so tests can assert dispatch only
    /// happens after authorization.
    #[derive(Default)]
    struct RecordingLive {
        calls: std::sync::Mutex<Vec<String>>,
    }
    impl LiveHost for RecordingLive {
        fn dispatch_capture(&self, session_id: String, _prompt: String, clear_first: bool) {
            self.calls.lock().unwrap().push(if clear_first {
                format!("dispatch-clear:{session_id}")
            } else {
                format!("dispatch:{session_id}")
            });
        }
        fn resume_session(&self, session_id: String, _text: String) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("resume:{session_id}"));
        }
        fn ask_user(
            &self,
            session_id: String,
            _q: String,
            _o: Vec<String>,
            token: String,
            _redirect: Option<String>,
        ) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("ask:{session_id}:{token}"));
        }
        fn recycle_agent_after_turn(&self, session_id: String) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("recycle:{session_id}"));
        }
        fn send_message(
            &self,
            session_id: String,
            text: String,
            _attachments: Vec<LiveAttachment>,
        ) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("send:{session_id}:{text}"));
        }
        fn terminate_agent(&self, session_id: String) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("terminate:{session_id}"));
        }
        fn clear_then_send(&self, session_id: String, text: String) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("clear-send:{session_id}:{text}"));
        }
    }

    #[tokio::test]
    async fn ask_user_and_get_answer_roundtrip() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "fA".into(),
            name: "Repo".into(),
            path: ".".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "sA".into(),
            name: "Caller".into(),
            folder_id: "fA".into(),
            project_id: None,
            is_worker: true,
            created_at: ts.clone(),
            last_activity: ts,
            ..Default::default()
        })
        .await
        .unwrap();

        let ctx = InvocationContext {
            session_id: Some("sA".into()),
            project_id: None,
            folder_id: Some("fA".into()),
            authority: false,
        };

        // No question with this token yet → unknown.
        let r = get_answer_impl(&db, &ctx, r#"{"token":"tok1"}"#);
        assert!(r.contains("\"unknown\""), "unknown: {r}");

        // ask_user with no live host → error; with a live host → ok + recorded.
        let no_live = ask_user_impl(
            &db,
            &ctx,
            r#"{"question":"run rg?","options":["yes"],"token":"tok1"}"#,
            None,
        );
        assert!(no_live.contains("error"), "no live: {no_live}");
        let rec = std::sync::Arc::new(RecordingLive::default());
        let ok = ask_user_impl(
            &db,
            &ctx,
            r#"{"question":"run rg?","options":["Approve once","Approve always","Deny"],"token":"tok1"}"#,
            Some(rec.clone()),
        );
        assert!(ok.contains("\"ok\":true"), "ask ok: {ok}");
        assert!(
            rec.calls.lock().unwrap().iter().any(|c| c == "ask:sA:tok1"),
            "ask recorded: {:?}",
            rec.calls.lock().unwrap()
        );

        // The test live host doesn't actually emit the event, so seed the
        // question the real AppLiveHost would write, carrying the token.
        db.append_event_blocking(
            "sA",
            "question",
            r#"{"approval_token":"tok1","questions":[{"question":"run rg?"}]}"#,
        )
        .unwrap();
        // Now pending (asked, not yet answered).
        let r = get_answer_impl(&db, &ctx, r#"{"token":"tok1"}"#);
        assert!(r.contains("\"pending\""), "pending: {r}");

        // User answers → question-resolved referencing the question event id.
        let qid = db
            .list_events_by_session_blocking("sA")
            .unwrap()
            .into_iter()
            .find(|e| e.kind == "question")
            .unwrap()
            .id;
        db.append_event_blocking(
            "sA",
            "question-resolved",
            &format!(r#"{{"question_id":"{qid}","answers":{{"0":"Approve always"}}}}"#),
        )
        .unwrap();
        let r = get_answer_impl(&db, &ctx, r#"{"token":"tok1"}"#);
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        assert_eq!(v["status"], "answered", "answered: {r}");
        assert_eq!(v["answer"], "Approve always", "answer: {r}");
        assert_eq!(v["rejected"], serde_json::json!(false));

        // A caller without a session context cannot read answers.
        let no_sess = InvocationContext::default();
        let r = get_answer_impl(&db, &no_sess, r#"{"token":"tok1"}"#);
        assert!(r.contains("error"), "no session: {r}");
    }

    #[tokio::test]
    async fn live_dispatch_is_scoped_and_requires_binding() {
        let db = setup().await; // folder f1 / project p1
        let pid = "experts";
        let caller = TrustedCaller(inv(Some("p1"), Some("f1")));

        // An expert session the plugin owns.
        let sid = serde_json::from_str::<serde_json::Value>(&create_session_impl(
            &db,
            r#"{"name":"expert: auth"}"#,
            &caller,
        ))
        .unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        session_meta_set_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","data":{{"kind":"knowledge"}}}}"#),
        );

        let live = Arc::new(RecordingLive::default());
        let live_dyn: Arc<dyn LiveHost> = live.clone();

        // Authorized dispatch + resume to the owned (visible) expert reach the
        // live host.
        let d = dispatch_capture_impl(
            &db,
            &format!(r#"{{"session_id":"{sid}","prompt":"read your scope"}}"#),
            &caller,
            Some(live_dyn.clone()),
            false,
        );
        assert!(d.contains("\"ok\":true"), "dispatch: {d}");
        let r = resume_session_impl(
            &db,
            &format!(r#"{{"session_id":"{sid}","text":"question?"}}"#),
            &caller,
            Some(live_dyn.clone()),
        );
        assert!(r.contains("\"ok\":true"), "resume: {r}");

        // Delivery to a *visible but NOT owned* session is allowed — this is
        // the asker-reply case (an expert answering back to the session that
        // asked). Seed a plain session in the caller's scope and resume it.
        let asker = serde_json::from_str::<serde_json::Value>(&create_session_impl(
            &db,
            r#"{"name":"asker"}"#,
            &caller,
        ))
        .unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        // (No session_meta_set → the plugin does not "own" it.)
        let reply = resume_session_impl(
            &db,
            &format!(r#"{{"session_id":"{asker}","text":"here's your answer"}}"#),
            &caller,
            Some(live_dyn.clone()),
        );
        assert!(reply.contains("\"ok\":true"), "reply to asker: {reply}");
        assert_eq!(
            *live.calls.lock().unwrap(),
            vec![
                format!("dispatch:{sid}"),
                format!("resume:{sid}"),
                format!("resume:{asker}")
            ]
        );

        // A session OUTSIDE the caller's folder/project is refused (the §7.4
        // boundary) and never dispatched. Put it in p2/f2 (seeded below).
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f2".into(),
            name: "Other".into(),
            path: "/tmp/f2b".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p2".into(),
            name: "Other".into(),
            context: String::new(),
            folder_id: "f2".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: false,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts,
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
        let foreign = serde_json::from_str::<serde_json::Value>(&create_session_impl(
            &db,
            r#"{"name":"foreign"}"#,
            &TrustedCaller(inv(Some("p2"), Some("f2"))),
        ))
        .unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let refused = dispatch_capture_impl(
            &db,
            &format!(r#"{{"session_id":"{foreign}","prompt":"x"}}"#),
            &caller,
            Some(live_dyn.clone()),
            false,
        );
        assert!(refused.contains("not found"), "cross-scope: {refused}");
        assert_eq!(
            live.calls.lock().unwrap().len(),
            3,
            "must not dispatch cross-scope"
        );

        // With no live host bound, an authorized call degrades cleanly.
        let unbound = dispatch_capture_impl(
            &db,
            &format!(r#"{{"session_id":"{sid}","prompt":"x"}}"#),
            &caller,
            None,
            false,
        );
        assert!(
            unbound.contains("live dispatch unavailable"),
            "unbound: {unbound}"
        );
    }
    /// `clear_first` on dispatch: refused without the `session_control`
    /// grant (nothing reaches the live host), and with it the flag rides the
    /// SAME live call as the dispatch — the ordering guarantee the planner
    /// relies on (separate clear + dispatch spawns are unordered).
    #[tokio::test]
    async fn dispatch_clear_first_needs_session_control_and_rides_the_live_call() {
        let db = setup().await; // folder f1 / project p1
        let caller = TrustedCaller(inv(Some("p1"), Some("f1")));
        let sid = serde_json::from_str::<serde_json::Value>(&create_session_impl(
            &db,
            r#"{"name":"planner"}"#,
            &caller,
        ))
        .unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let live = Arc::new(RecordingLive::default());
        let live_dyn: Arc<dyn LiveHost> = live.clone();

        let refused = dispatch_capture_impl(
            &db,
            &format!(r#"{{"session_id":"{sid}","prompt":"x","clear_first":true}}"#),
            &caller,
            Some(live_dyn.clone()),
            false,
        );
        assert!(refused.contains("session_control"), "gate: {refused}");
        assert!(
            live.calls.lock().unwrap().is_empty(),
            "refused clear_first must not dispatch"
        );

        let granted = dispatch_capture_impl(
            &db,
            &format!(r#"{{"session_id":"{sid}","prompt":"x","clear_first":true}}"#),
            &caller,
            Some(live_dyn),
            true,
        );
        assert!(granted.contains("\"ok\":true"), "granted: {granted}");
        assert_eq!(
            *live.calls.lock().unwrap(),
            vec![format!("dispatch-clear:{sid}")]
        );
    }

    async fn setup() -> Db {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "Project".into(),
            context: String::new(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: false,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts,
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
        db
    }

    #[tokio::test]
    async fn create_then_list_card_roundtrip() {
        let db = setup().await;

        let out = create_card_impl(
            &db,
            &serde_json::json!({ "project_id": "p1", "title": "Hello", "priority": 1 }).to_string(),
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v.get("error").is_none(), "unexpected error: {out}");
        assert_eq!(v["card"]["title"], "Hello");
        assert_eq!(v["card"]["project_id"], "p1");
        // Workflow inherited from the project; step defaults to backlog.
        assert_eq!(v["card"]["workflow"], "task");
        assert_eq!(v["card"]["step"], "backlog");

        // Project-scoped list finds it.
        let out = list_cards_impl(&db, &serde_json::json!({ "project_id": "p1" }).to_string());
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["cards"].as_array().unwrap().len(), 1);

        // Global list (no project filter) finds it too.
        let out = list_cards_impl(&db, "{}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["cards"].as_array().unwrap().len(), 1);

        // Step filter that matches nothing returns an empty list.
        let out = list_cards_impl(&db, &serde_json::json!({ "step": "done" }).to_string());
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["cards"].as_array().unwrap().len(), 0);

        // Projects listing.
        let out = list_projects_impl(&db);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["projects"].as_array().unwrap().len(), 1);
        assert_eq!(v["projects"][0]["id"], "p1");
    }

    #[tokio::test]
    async fn create_card_unknown_project_is_error_not_panic() {
        let db = setup().await;
        let out = create_card_impl(
            &db,
            &serde_json::json!({ "project_id": "nope", "title": "x" }).to_string(),
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["error"], "project not found");
    }

    #[tokio::test]
    async fn invalid_priority_and_workflow_are_errors() {
        let db = setup().await;

        let out = create_card_impl(
            &db,
            &serde_json::json!({ "project_id": "p1", "title": "x", "priority": 99 }).to_string(),
        );
        assert!(out.contains("invalid priority"), "got: {out}");

        let out = create_card_impl(
            &db,
            &serde_json::json!({ "project_id": "p1", "title": "x", "workflow": "nope" })
                .to_string(),
        );
        assert!(out.contains("unknown workflow id"), "got: {out}");

        let out = create_card_impl(
            &db,
            &serde_json::json!({ "project_id": "p1", "title": "x", "effort": "very high" })
                .to_string(),
        );
        assert!(out.contains("invalid effort"), "got: {out}");

        // Canonical levels (incl. xhigh/max) pass.
        let out = create_card_impl(
            &db,
            &serde_json::json!({ "project_id": "p1", "title": "x", "effort": "xhigh" }).to_string(),
        );
        assert!(out.contains("\"card\""), "got: {out}");
    }

    #[tokio::test]
    async fn malformed_json_is_error_not_panic() {
        let db = setup().await;
        assert!(create_card_impl(&db, "not json").contains("invalid request"));
        assert!(list_cards_impl(&db, "not json").contains("invalid request"));
    }

    #[tokio::test]
    async fn plugin_setting_set_get_roundtrip_and_is_plugin_scoped() {
        let db = Db::in_memory().unwrap();

        // Set a value for plugin "api".
        let out = set_plugin_setting_impl(
            &db,
            "api",
            &serde_json::json!({ "key": "keys", "value": [{ "key": "k1", "scope": "read" }] })
                .to_string(),
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true, "unexpected: {out}");

        // Get it back verbatim (no redaction — the owner needs the real value).
        let out = get_plugin_setting_impl(
            &db,
            "api",
            &serde_json::json!({ "key": "keys" }).to_string(),
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["value"][0]["key"], "k1");
        assert_eq!(v["value"][0]["scope"], "read");

        // A DIFFERENT plugin sees nothing under the same key — namespaced.
        let out = get_plugin_setting_impl(
            &db,
            "other",
            &serde_json::json!({ "key": "keys" }).to_string(),
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v["value"].is_null(), "cross-plugin read leaked: {out}");

        // list is scoped too: "api" has one key, "other" has none.
        let out = list_plugin_settings_impl(&db, "api");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["settings"].as_object().unwrap().len(), 1);
        let out = list_plugin_settings_impl(&db, "other");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["settings"].as_object().unwrap().len(), 0);

        // A null value deletes the key, so a later get is null again.
        let out = set_plugin_setting_impl(
            &db,
            "api",
            &serde_json::json!({ "key": "keys", "value": null }).to_string(),
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&out).unwrap()["ok"],
            true
        );
        let out = get_plugin_setting_impl(
            &db,
            "api",
            &serde_json::json!({ "key": "keys" }).to_string(),
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v["value"].is_null());
    }

    #[tokio::test]
    async fn plugin_setting_validates_inputs_without_panic() {
        let db = Db::in_memory().unwrap();

        // Malformed JSON → error, not panic.
        assert!(get_plugin_setting_impl(&db, "api", "not json").contains("invalid request"));
        assert!(set_plugin_setting_impl(&db, "api", "not json").contains("invalid request"));

        // Empty key is rejected on both read and write.
        assert!(
            get_plugin_setting_impl(&db, "api", &serde_json::json!({ "key": "  " }).to_string())
                .contains("key is required")
        );
        assert!(
            set_plugin_setting_impl(
                &db,
                "api",
                &serde_json::json!({ "key": "", "value": 1 }).to_string()
            )
            .contains("key is required")
        );

        // Oversized key and value are rejected.
        let big_key = "k".repeat(MAX_SETTING_KEY_LEN + 1);
        assert!(
            set_plugin_setting_impl(
                &db,
                "api",
                &serde_json::json!({ "key": big_key, "value": 1 }).to_string()
            )
            .contains("key too long")
        );
        let big_value = "v".repeat(MAX_SETTING_VALUE_LEN + 1);
        assert!(
            set_plugin_setting_impl(
                &db,
                "api",
                &serde_json::json!({ "key": "k", "value": big_value }).to_string()
            )
            .contains("value too large")
        );
    }

    #[tokio::test]
    async fn update_card_succeeds_and_partial_leaves_other_fields() {
        let db = setup().await;

        // Create a card to update.
        let created = create_card_impl(
            &db,
            &serde_json::json!({
                "project_id": "p1",
                "title": "Original",
                "priority": 2,
                "step": "backlog"
            })
            .to_string(),
        );
        let cv: serde_json::Value = serde_json::from_str(&created).unwrap();
        assert!(cv.get("error").is_none(), "create error: {created}");
        let card_id = cv["card"]["id"].as_str().unwrap().to_string();

        // Update only the title; other fields must remain unchanged.
        let out = update_card_impl(
            &db,
            &serde_json::json!({ "card_id": card_id, "title": "Updated" }).to_string(),
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v.get("error").is_none(), "update error: {out}");
        assert_eq!(v["card"]["title"], "Updated");
        assert_eq!(v["card"]["priority"], 2, "priority changed unexpectedly");
        assert_eq!(v["card"]["step"], "backlog", "step changed unexpectedly");

        // Update multiple fields at once.
        let out2 = update_card_impl(
            &db,
            &serde_json::json!({ "card_id": card_id, "priority": 1, "step": "in_progress" })
                .to_string(),
        );
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert!(
            v2.get("error").is_none(),
            "multi-field update error: {out2}"
        );
        assert_eq!(v2["card"]["priority"], 1);
        assert_eq!(v2["card"]["step"], "in_progress");
        // Title was not touched in this call.
        assert_eq!(v2["card"]["title"], "Updated");
    }

    #[tokio::test]
    async fn update_card_unknown_id_is_error() {
        let db = setup().await;
        let out = update_card_impl(
            &db,
            &serde_json::json!({ "card_id": "no-such-card" }).to_string(),
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["error"], "card not found");
    }

    #[tokio::test]
    async fn update_card_invalid_priority_and_effort_are_errors() {
        let db = setup().await;
        let created = create_card_impl(
            &db,
            &serde_json::json!({ "project_id": "p1", "title": "x" }).to_string(),
        );
        let card_id = serde_json::from_str::<serde_json::Value>(&created).unwrap()["card"]["id"]
            .as_str()
            .unwrap()
            .to_string();

        let bad_prio = update_card_impl(
            &db,
            &serde_json::json!({ "card_id": card_id, "priority": 99 }).to_string(),
        );
        assert!(bad_prio.contains("invalid priority"), "got: {bad_prio}");

        let bad_effort = update_card_impl(
            &db,
            &serde_json::json!({ "card_id": card_id, "effort": "very high" }).to_string(),
        );
        assert!(bad_effort.contains("invalid effort"), "got: {bad_effort}");
    }

    #[tokio::test]
    async fn update_card_malformed_json_is_error() {
        let db = setup().await;
        assert!(update_card_impl(&db, "not json").contains("invalid request"));
    }

    // ── exec env injection + console secret masking ───────────────────

    /// Db + a real folder (`fx`) the exec tests run in.
    async fn exec_fixture() -> (Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_memory().unwrap();
        db.create_folder(NewFolder {
            id: "fx".into(),
            name: "fx".into(),
            path: dir.path().to_string_lossy().to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await
        .unwrap();
        (db, dir)
    }

    fn exec_inv() -> InvocationContext {
        InvocationContext {
            folder_id: Some("fx".into()),
            ..Default::default()
        }
    }

    fn custom_var(
        name: &str,
        value: &str,
        folder_id: Option<&str>,
    ) -> crate::db::models::NewEnvVar {
        let ts = chrono::Utc::now().to_rfc3339();
        crate::db::models::NewEnvVar {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.into(),
            value: Some(value.into()),
            ciphertext: None,
            nonce: None,
            kdf_salt: None,
            encrypted: false,
            encrypted_by: None,
            folder_id: folder_id.map(Into::into),
            created_at: ts.clone(),
            updated_at: ts,
        }
    }

    /// Run `sh -c <script>` through `exec_impl` on a blocking thread (the
    /// exec path's real thread contract) and parse the JSON envelope.
    async fn exec_sh(db: &Db, script: &str) -> serde_json::Value {
        let db = db.clone();
        let script = script.to_string();
        let out = tokio::task::spawn_blocking(move || {
            let req = serde_json::json!({ "command": "sh", "args": ["-c", script] }).to_string();
            // exec_inv() is folder-scoped, so no authority fallback is needed.
            exec_impl(&db, &req, &exec_inv(), false, None)
        })
        .await
        .unwrap();
        serde_json::from_str(&out).unwrap()
    }

    /// `a && b > log &` backgrounds a subshell whose stdout is exec's pipe:
    /// exec must return right after the command exits, not when the
    /// backgrounded process finally closes the pipe.
    #[tokio::test]
    async fn exec_returns_while_a_backgrounded_child_holds_the_pipe() {
        let (db, _dir) = exec_fixture().await;
        let start = std::time::Instant::now();
        let v = exec_sh(&db, "true && sleep 30 >/dev/null & echo started").await;
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "took {:?}",
            start.elapsed()
        );
        assert_eq!(v["exit_code"], 0, "envelope: {v}");
        assert!(v["stdout"].as_str().unwrap().contains("started"), "{v}");
        assert_eq!(v["output_detached"], true, "{v}");
    }
    /// The `run_command` exec path runs inside the agent sandbox: the data
    /// dir's secrets are unreadable while the project folder works, and
    /// privilege escalation is refused up front with a clear message.
    #[tokio::test]
    async fn exec_runs_inside_the_agent_sandbox() {
        if !crate::sandbox::supported() {
            eprintln!("skipping: Landlock unavailable on this kernel");
            return;
        }
        let (db, dir) = exec_fixture().await;
        let data = tempfile::tempdir().unwrap();
        let secret = data.path().join("jwt_secret");
        std::fs::write(&secret, "SANDBOX-TEST-SECRET").unwrap();
        std::fs::write(dir.path().join("note.txt"), "project-ok\n").unwrap();
        let cfg = crate::sandbox::SandboxConfig {
            data_dir: data.path().to_path_buf(),
            mode: crate::sandbox::Mode::Enforce,
            extra_rw: vec![],
        };
        let (read, sudo) = tokio::task::spawn_blocking(move || {
            crate::sandbox::with_test_config(cfg, || {
                let script = format!("cat note.txt; cat '{}'", secret.display());
                let req = serde_json::json!({ "command": "sh", "args": ["-c", script] });
                let read = exec_impl(&db, &req.to_string(), &exec_inv(), false, None);
                let sudo = exec_impl(
                    &db,
                    r#"{"command":"sudo","args":["true"]}"#,
                    &exec_inv(),
                    false,
                    None,
                );
                (read, sudo)
            })
        })
        .await
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&read).unwrap();
        assert_ne!(v["exit_code"], 0, "{v}");
        assert!(v["stdout"].as_str().unwrap().contains("project-ok"), "{v}");
        assert!(!read.contains("SANDBOX-TEST-SECRET"), "{v}");
        assert!(
            v["stderr"].as_str().unwrap().contains("Permission denied"),
            "{v}"
        );
        assert!(sudo.contains("agent sandbox"), "{sudo}");
    }

    /// A timeout takes down the whole process group, so a shell loop's
    /// children can't keep the pipes (and the call) alive past it.
    #[tokio::test]
    async fn exec_timeout_kills_the_whole_group() {
        let (db, _dir) = exec_fixture().await;
        let db2 = db.clone();
        let start = std::time::Instant::now();
        let out = tokio::task::spawn_blocking(move || {
            let req = serde_json::json!({
                "command": "sh",
                "args": ["-c", "sleep 30; echo never"],
                "timeout_secs": 1,
            })
            .to_string();
            exec_impl(&db2, &req, &exec_inv(), false, None)
        })
        .await
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "took {:?}",
            start.elapsed()
        );
        assert_eq!(v["timed_out"], true, "{v}");
        assert_eq!(v["output_detached"], serde_json::Value::Null, "{v}");
        assert!(v["message"].as_str().unwrap().contains("1s"), "{v}");
    }

    #[tokio::test]
    async fn exec_injects_custom_env_but_masks_its_value_in_output() {
        let (db, _dir) = exec_fixture().await;
        db.upsert_env_var(custom_var("PB_TEST_SECRET", "supersecretvalue123", None))
            .await
            .unwrap();

        // The command really received the value (a length check leaks nothing).
        let v = exec_sh(&db, "echo len=${#PB_TEST_SECRET}").await;
        assert_eq!(v["exit_code"], 0, "envelope: {v}");
        assert!(
            v["stdout"].as_str().unwrap().contains("len=19"),
            "envelope: {v}"
        );

        // Printing it verbatim or with symbols in between is masked.
        let v = exec_sh(
            &db,
            "echo $PB_TEST_SECRET; echo $PB_TEST_SECRET | sed 's/./&-/g'",
        )
        .await;
        let stdout = v["stdout"].as_str().unwrap();
        assert!(!stdout.contains("supersecretvalue123"), "stdout: {stdout}");
        assert!(!stdout.contains("s-u-p-e-r"), "stdout: {stdout}");
        assert!(stdout.contains("********"), "stdout: {stdout}");
    }

    #[tokio::test]
    async fn exec_masks_sensitive_host_env_values() {
        let (db, _dir) = exec_fixture().await;
        // SAFETY: test-only process env mutation; the name is unique to this
        // test and the value appears nowhere else.
        unsafe { std::env::set_var("PB_TEST_HOST_TOKEN", "hostenvsecret987654") };
        let v = exec_sh(&db, "printenv PB_TEST_HOST_TOKEN").await;
        let stdout = v["stdout"].as_str().unwrap();
        assert!(!stdout.contains("hostenvsecret987654"), "stdout: {stdout}");
        assert!(stdout.contains("********"), "stdout: {stdout}");
    }

    // Regression guard: `exec_injects_unlocked_encrypted_vars_and_masks_them`
    // and `exec_injects_another_users_unlocked_value_by_shared_design` each
    // install a fresh global env-unlock registry (`set_global_registry`) and
    // populate it. Run concurrently (the default under `cargo test`), one
    // test's registry replaces the other's mid-flight and either can lose
    // its cached value. Serialize just these two tests against each other.
    static ENV_UNLOCK_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn exec_injects_unlocked_encrypted_vars_and_masks_them() {
        let _guard = ENV_UNLOCK_TEST_LOCK.lock().await;
        let (db, _dir) = exec_fixture().await;
        let ts = chrono::Utc::now().to_rfc3339();
        let row = db
            .upsert_env_var(crate::db::models::NewEnvVar {
                id: uuid::Uuid::new_v4().to_string(),
                name: "PB_TEST_ENC".into(),
                value: None,
                ciphertext: Some("irrelevant".into()),
                nonce: Some("irrelevant".into()),
                kdf_salt: Some("irrelevant".into()),
                encrypted: true,
                encrypted_by: Some("owner-x".into()),
                folder_id: None,
                created_at: ts.clone(),
                updated_at: ts,
            })
            .await
            .unwrap();

        // Seed the unlock cache through the process-global registry (first
        // set wins; use whichever instance is installed).
        crate::service::env_vars::set_global_registry(std::sync::Arc::new(
            crate::service::env_vars::EnvUnlockRegistry::new(),
        ));
        let reg = crate::service::env_vars::global_registry().unwrap();
        let mut vals = std::collections::HashMap::new();
        // The unlock cache is keyed by var id (names are only unique per
        // scope).
        vals.insert(row.id.clone(), "unlockedsecret4321".to_string());
        reg.cache_put("owner-x", vals).await;

        let v = exec_sh(&db, "echo len=${#PB_TEST_ENC}; echo $PB_TEST_ENC").await;
        let stdout = v["stdout"].as_str().unwrap();
        assert!(stdout.contains("len=18"), "stdout: {stdout}");
        assert!(!stdout.contains("unlockedsecret4321"), "stdout: {stdout}");
        assert!(stdout.contains("********"), "stdout: {stdout}");
    }

    #[tokio::test]
    async fn exec_injects_another_users_unlocked_value_by_shared_design() {
        let _guard = ENV_UNLOCK_TEST_LOCK.lock().await;
        // Deliberate design decision (confirmed 2026-08-03, not a bug): an
        // encrypted var's warm-unlocked plaintext is shared DB-wide, not
        // scoped to the user who unlocked it — see the doc comment on
        // `command_env_blocking`. This test documents that intent: a
        // caller with no particular owning session (i.e. not owner-x) still
        // gets owner-x's warm-unlocked value injected, exactly like a plain
        // var. Console output is still masked regardless of who injected it.
        let (db, _dir) = exec_fixture().await;
        let ts = chrono::Utc::now().to_rfc3339();
        let row = db
            .upsert_env_var(crate::db::models::NewEnvVar {
                id: uuid::Uuid::new_v4().to_string(),
                name: "PB_TEST_ENC2".into(),
                value: None,
                ciphertext: Some("irrelevant".into()),
                nonce: Some("irrelevant".into()),
                kdf_salt: Some("irrelevant".into()),
                encrypted: true,
                encrypted_by: Some("owner-x".into()),
                folder_id: None,
                created_at: ts.clone(),
                updated_at: ts,
            })
            .await
            .unwrap();

        crate::service::env_vars::set_global_registry(std::sync::Arc::new(
            crate::service::env_vars::EnvUnlockRegistry::new(),
        ));
        let reg = crate::service::env_vars::global_registry().unwrap();
        let mut vals = std::collections::HashMap::new();
        vals.insert(row.id.clone(), "ownerxsecret999888".to_string());
        // Only owner-x's unlock window is open.
        reg.cache_put("owner-x", vals).await;

        let v = exec_sh(&db, "echo len=${#PB_TEST_ENC2}").await;
        let stdout = v["stdout"].as_str().unwrap();
        assert!(stdout.contains("len=18"), "stdout: {stdout}");

        let v = exec_sh(&db, "echo $PB_TEST_ENC2").await;
        let stdout = v["stdout"].as_str().unwrap();
        assert!(!stdout.contains("ownerxsecret999888"), "stdout: {stdout}");
        assert!(stdout.contains("********"), "stdout: {stdout}");
    }

    #[tokio::test]
    async fn exec_folder_var_shadows_global_and_foreign_folder_masked() {
        let (db, _dir) = exec_fixture().await;
        // Global + same-name var in the caller's folder ("fx", from
        // `exec_inv`) + a var scoped to some other folder.
        db.upsert_env_var(custom_var("PB_TEST_SCOPED", "globalvalue123456789", None))
            .await
            .unwrap();
        db.upsert_env_var(custom_var("PB_TEST_SCOPED", "fldrvalue4321", Some("fx")))
            .await
            .unwrap();
        db.upsert_env_var(custom_var(
            "PB_TEST_FOREIGN",
            "foreignsecret555777",
            Some("other-folder"),
        ))
        .await
        .unwrap();

        // The folder value (len 13) wins over the global (len 20); the
        // foreign folder's var is not injected at all.
        let v = exec_sh(
            &db,
            "echo len=${#PB_TEST_SCOPED}; echo foreign=${PB_TEST_FOREIGN:-unset}",
        )
        .await;
        let stdout = v["stdout"].as_str().unwrap();
        assert!(stdout.contains("len=13"), "stdout: {stdout}");
        assert!(stdout.contains("foreign=unset"), "stdout: {stdout}");

        // Even a var another folder owns stays masked if its value ever
        // shows up in output.
        let v = exec_sh(&db, "echo foreignsecret555777").await;
        let stdout = v["stdout"].as_str().unwrap();
        assert!(!stdout.contains("foreignsecret555777"), "stdout: {stdout}");
        assert!(stdout.contains("********"), "stdout: {stdout}");
    }

    #[tokio::test]
    async fn exec_locked_folder_secret_shadows_global_as_unset() {
        let (db, _dir) = exec_fixture().await;
        // A plain global + a same-name ENCRYPTED var in the caller's folder
        // ("fx") whose value is not in any unlock cache (fresh random id).
        db.upsert_env_var(custom_var("PB_TEST_LOCKSHADOW", "globalleak123", None))
            .await
            .unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.upsert_env_var(crate::db::models::NewEnvVar {
            id: uuid::Uuid::new_v4().to_string(),
            name: "PB_TEST_LOCKSHADOW".into(),
            value: None,
            ciphertext: Some("irrelevant".into()),
            nonce: Some("irrelevant".into()),
            kdf_salt: Some("irrelevant".into()),
            encrypted: true,
            encrypted_by: Some("owner-x".into()),
            folder_id: Some("fx".into()),
            created_at: ts.clone(),
            updated_at: ts,
        })
        .await
        .unwrap();

        // The locked folder secret leaves the name unset — never the
        // global's value it was configured to override.
        let v = exec_sh(&db, "echo got=${PB_TEST_LOCKSHADOW:-unset}").await;
        let stdout = v["stdout"].as_str().unwrap();
        assert!(stdout.contains("got=unset"), "stdout: {stdout}");

        // The agent is told which secret is locked (by name, never value)
        // and how to get it unlocked, instead of the command failing silently.
        let notice = v["secret_env_notice"].as_str().unwrap_or_default();
        assert!(notice.contains("PB_TEST_LOCKSHADOW"), "envelope: {v}");
        assert!(notice.contains("Unlock"), "envelope: {v}");
        assert!(!v.to_string().contains("globalleak123"), "envelope: {v}");
    }

    #[tokio::test]
    async fn ssh_key_list_impl_never_leaks_key_material() {
        let db = Db::in_memory().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        db.insert_ssh_key(crate::db::models::NewSshKey {
            id: "k1".to_string(),
            name: "prod box".to_string(),
            key_type: "ed25519".to_string(),
            public_key: "ssh-ed25519 AAAAC3...".to_string(),
            fingerprint: "SHA256:abc123".to_string(),
            private_key_ciphertext: "SUPER-SECRET-CIPHERTEXT".to_string(),
            private_key_nonce: "SECRET-NONCE-1".to_string(),
            passphrase_ciphertext: Some("SUPER-SECRET-PASSPHRASE-CIPHERTEXT".to_string()),
            passphrase_nonce: Some("SECRET-NONCE-2".to_string()),
            created_at: now.clone(),
            updated_at: now,
            created_by: None,
        })
        .await
        .unwrap();

        let out = ssh_key_list_impl(&db);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let keys = v["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 1, "{out}");

        let mut field_names: Vec<&str> = keys[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        field_names.sort();
        assert_eq!(
            field_names,
            vec![
                "created_at",
                "fingerprint",
                "has_passphrase",
                "id",
                "key_type",
                "name",
            ],
            "unexpected field set: {out}"
        );
        assert_eq!(keys[0]["has_passphrase"], true);

        // Never the raw secret material, its ciphertext, or its nonce — not
        // even for a key that has a passphrase set.
        assert!(!out.contains("SUPER-SECRET-CIPHERTEXT"));
        assert!(!out.contains("SECRET-NONCE-1"));
        assert!(!out.contains("SUPER-SECRET-PASSPHRASE-CIPHERTEXT"));
        assert!(!out.contains("SECRET-NONCE-2"));
    }

    #[tokio::test]
    async fn ssh_key_list_host_fn_gate_reflects_granted_permissions() {
        let db = Db::in_memory().unwrap();
        let data_dir = tempfile::tempdir().unwrap();

        let ctx_for = |granted: &[&str]| {
            let permissions: Arc<std::sync::RwLock<std::collections::HashSet<String>>> = Arc::new(
                std::sync::RwLock::new(granted.iter().map(|p| p.to_string()).collect()),
            );
            let ud = UserData::new(HostState {
                db: db.clone(),
                data_dir: data_dir.path().to_path_buf(),
                plugin_id: "test".to_string(),
                permissions,
                invocation: Arc::new(std::sync::RwLock::new(None)),
                live: Arc::new(std::sync::RwLock::new(None)),
                user: Arc::new(std::sync::RwLock::new(None)),
                provider_runtime: Arc::new(
                    crate::provider::plugin_provider::PluginProviderRuntime::new(),
                ),
                pending_provider: Arc::new(std::sync::RwLock::new(None)),
                provider_registry: Arc::new(std::sync::RwLock::new(None)),
            });
            state_ssh_context(&ud).unwrap()
        };

        // `peckboard_ssh_key_list` reads exactly this tuple to decide
        // whether to serve the request — so this is the real gate, not just
        // a permission-set lookup.
        let (_, has_ssh, has_ssh_keys, _) = ctx_for(&[]);
        assert!(!has_ssh && !has_ssh_keys, "no permissions granted");

        let (_, has_ssh, has_ssh_keys, _) = ctx_for(&["ssh"]);
        assert!(has_ssh && !has_ssh_keys, "ssh only, not ssh_keys");

        let (_, has_ssh, has_ssh_keys, _) = ctx_for(&["ssh_keys"]);
        assert!(!has_ssh && has_ssh_keys, "ssh_keys only, not ssh");

        let (_, has_ssh, has_ssh_keys, _) = ctx_for(&["ssh", "ssh_keys"]);
        assert!(has_ssh && has_ssh_keys, "both granted");
    }

    /// `trusted_caller` (the proof-token constructor behind
    /// `peckboard_create_session` / `peckboard_dispatch_capture`) accepts
    /// exactly the two valid contexts and refuses everything else.
    #[tokio::test]
    async fn trusted_caller_requires_invocation_or_authed_user_authority() {
        let db = Db::in_memory().unwrap();
        let data_dir = tempfile::tempdir().unwrap();

        let ctx_for =
            |granted: &[&str], invocation: Option<InvocationContext>, user: Option<UserContext>| {
                let ud = UserData::new(HostState {
                    db: db.clone(),
                    data_dir: data_dir.path().to_path_buf(),
                    plugin_id: "test".to_string(),
                    permissions: Arc::new(std::sync::RwLock::new(
                        granted.iter().map(|p| p.to_string()).collect(),
                    )),
                    invocation: Arc::new(std::sync::RwLock::new(invocation)),
                    live: Arc::new(std::sync::RwLock::new(None)),
                    user: Arc::new(std::sync::RwLock::new(user)),
                    provider_runtime: Arc::new(
                        crate::provider::plugin_provider::PluginProviderRuntime::new(),
                    ),
                    pending_provider: Arc::new(std::sync::RwLock::new(None)),
                    provider_registry: Arc::new(std::sync::RwLock::new(None)),
                });
                state_permission_and_trusted_caller(&ud, "session_write").unwrap()
            };
        let user_ctx = || UserContext {
            user_id: "u1".into(),
            folder_id: Some("f1".into()),
            project_id: Some("p1".into()),
            session_id: None,
        };

        // Tool-invoke path: the token carries the invocation's scope.
        let (_, _, _, caller) =
            ctx_for(&["session_write"], Some(inv(Some("p1"), Some("f1"))), None);
        let caller = caller.expect("invocation context yields a token");
        assert!(!caller.authority);
        assert_eq!(caller.folder_id.as_deref(), Some("f1"));

        // Authed-request path: requires the `user_authority` grant.
        let (_, _, _, caller) =
            ctx_for(&["session_write", "user_authority"], None, Some(user_ctx()));
        let caller = caller.expect("authed user + user_authority yields a token");
        assert!(caller.authority);
        assert_eq!(caller.folder_id.as_deref(), Some("f1"));

        // Authed request WITHOUT the grant: refused.
        let (_, _, _, caller) = ctx_for(&["session_write"], None, Some(user_ctx()));
        assert!(caller.is_none(), "user context without user_authority");

        // Neither context: refused.
        let (_, _, _, caller) = ctx_for(&["session_write", "user_authority"], None, None);
        assert!(caller.is_none(), "no context at all");
    }

    /// Session calls work end-to-end under the authed-request token: creating
    /// a session and dispatching to it succeed with a user-derived
    /// `TrustedCaller` exactly as they do with a tool-invoke one.
    #[tokio::test]
    async fn session_calls_succeed_under_authed_user_token() {
        let db = setup().await; // folder f1 / project p1
        let user = UserContext {
            user_id: "u1".into(),
            folder_id: Some("f1".into()),
            project_id: Some("p1".into()),
            session_id: None,
        };
        let caller = TrustedCaller(user.as_invocation());

        let out = create_session_impl(&db, r#"{"name":"installer"}"#, &caller);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v.get("error").is_none(), "create under authority: {out}");
        let sid = v["session"]["id"].as_str().unwrap().to_string();

        let live = Arc::new(RecordingLive::default());
        let live_dyn: Arc<dyn LiveHost> = live.clone();
        let d = dispatch_capture_impl(
            &db,
            &format!(r#"{{"session_id":"{sid}","prompt":"install"}}"#),
            &caller,
            Some(live_dyn),
            false,
        );
        assert!(d.contains("\"ok\":true"), "dispatch under authority: {d}");
        assert_eq!(*live.calls.lock().unwrap(), vec![format!("dispatch:{sid}")]);
    }

    /// `models_read` output shape: only thinking models are listed, ids stay
    /// account-qualified, and the response carries METADATA fields only — no
    /// credential-shaped keys.
    #[tokio::test]
    async fn list_models_filters_thinking_and_exposes_no_credentials() {
        use crate::provider::registry::{ProviderCapabilities, ProviderInfo, ProviderRegistry};
        use crate::provider::stream::ModelInfo;

        let db = Db::in_memory().unwrap();
        let registry = Arc::new(ProviderRegistry::new());
        registry
            .register(
                Arc::new(crate::provider::test_double::NoopProvider::new()),
                ProviderInfo {
                    id: "claude".into(),
                    display_name: "Claude".into(),
                    models: vec![
                        ModelInfo {
                            id: "claude-fable-5".into(),
                            display_name: "Claude Fable 5".into(),
                            capabilities: vec!["code".into(), "reasoning".into()],
                            tier: 4,
                        },
                        ModelInfo {
                            id: "claude-sonnet-4-6@acc_1".into(),
                            display_name: "[Work] Claude Sonnet 4.6".into(),
                            capabilities: vec!["code".into(), "reasoning".into()],
                            tier: 2,
                        },
                        ModelInfo {
                            id: "claude-haiku-4-5".into(),
                            display_name: "Claude Haiku 4.5".into(),
                            capabilities: vec!["code".into()], // NOT thinking
                            tier: 1,
                        },
                    ],
                    effort_levels: vec![],
                    capabilities: ProviderCapabilities::default(),
                },
            )
            .await;

        let out = list_models_impl(&db, Some(registry.clone()));
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let models = v["models"].as_array().unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert!(ids.contains(&"claude:claude-fable-5"), "{ids:?}");
        assert!(ids.contains(&"claude:claude-sonnet-4-6@acc_1"), "{ids:?}");
        // Non-thinking models are filtered SERVER-SIDE — absent, not flagged.
        assert!(!ids.iter().any(|i| i.contains("haiku")), "{ids:?}");

        // Account id comes from the last-`@` split; bare models carry null.
        let scoped = models
            .iter()
            .find(|m| m["id"] == "claude:claude-sonnet-4-6@acc_1")
            .unwrap();
        assert_eq!(scoped["account_id"], "acc_1");
        assert_eq!(scoped["provider"], "claude");
        assert_eq!(scoped["tier"], 2);
        let bare = models
            .iter()
            .find(|m| m["id"] == "claude:claude-fable-5")
            .unwrap();
        assert!(bare["account_id"].is_null());

        // Metadata only: the exact key set, nothing credential-shaped.
        for m in models {
            let mut keys: Vec<&str> = m.as_object().unwrap().keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                vec![
                    "account_id",
                    "display_name",
                    "id",
                    "provider",
                    "thinking",
                    "tier"
                ]
            );
            assert_eq!(m["thinking"], true);
        }

        let settings = crate::provider::availability::AvailabilitySettings {
            hidden_models: vec!["claude:claude-fable-5".into()],
            disabled_accounts: vec!["claude@acc_1".into()],
            ..Default::default()
        };
        settings.save(&db).await.unwrap();
        let filtered: serde_json::Value =
            serde_json::from_str(&list_models_impl(&db, Some(registry))).unwrap();
        assert!(filtered["models"].as_array().unwrap().is_empty());
        // No registry bound → clean refusal, not a panic.
        let unbound = list_models_impl(&db, None);
        assert!(unbound.contains("error"), "{unbound}");
    }

    /// The `models_read` gate is the tuple `peckboard_list_models` actually
    /// reads — mirrored from the ssh gate test above.
    #[tokio::test]
    async fn list_models_host_fn_gate_reflects_models_read() {
        let db = Db::in_memory().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let ctx_for = |granted: &[&str]| {
            let ud = UserData::new(HostState {
                db: db.clone(),
                data_dir: data_dir.path().to_path_buf(),
                plugin_id: "test".to_string(),
                permissions: Arc::new(std::sync::RwLock::new(
                    granted.iter().map(|p| p.to_string()).collect(),
                )),
                invocation: Arc::new(std::sync::RwLock::new(None)),
                live: Arc::new(std::sync::RwLock::new(None)),
                user: Arc::new(std::sync::RwLock::new(None)),
                provider_runtime: Arc::new(
                    crate::provider::plugin_provider::PluginProviderRuntime::new(),
                ),
                pending_provider: Arc::new(std::sync::RwLock::new(None)),
                provider_registry: Arc::new(std::sync::RwLock::new(None)),
            });
            state_permission_and_registry(&ud, "models_read").unwrap()
        };
        let (_, _, ok, registry) = ctx_for(&[]);
        assert!(!ok, "no permissions granted");
        assert!(registry.is_none(), "no registry bound");
        let (_, _, ok, _) = ctx_for(&["models_read"]);
        assert!(ok, "models_read granted");
        let (_, _, ok, _) = ctx_for(&["session_read", "ssh"]);
        assert!(!ok, "unrelated permissions don't grant models_read");
    }

    #[tokio::test]
    async fn orchestrate_impls_work_without_caller_context() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "fO".into(),
            name: "Repo".into(),
            path: ".".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "sO".into(),
            name: "Brain".into(),
            folder_id: "fO".into(),
            created_at: ts.clone(),
            last_activity: ts,
            ..Default::default()
        })
        .await
        .unwrap();

        // send: unknown target refuses before touching live.
        let rec = std::sync::Arc::new(RecordingLive::default());
        let r = orchestrate_send_impl(
            &db,
            r#"{"session_id":"nope","text":"go"}"#,
            Some(rec.clone()),
        );
        assert!(r.contains("error"), "unknown target: {r}");
        assert!(rec.calls.lock().unwrap().is_empty());
        // Blank text refuses; no live host refuses; the happy path records.
        let r = orchestrate_send_impl(&db, r#"{"session_id":"sO","text":"  "}"#, Some(rec.clone()));
        assert!(r.contains("error"), "blank text: {r}");
        let r = orchestrate_send_impl(&db, r#"{"session_id":"sO","text":"go"}"#, None);
        assert!(r.contains("live control unavailable"), "no live: {r}");
        let r = orchestrate_send_impl(&db, r#"{"session_id":"sO","text":"go"}"#, Some(rec.clone()));
        assert!(r.contains("\"ok\":true"), "send ok: {r}");
        assert_eq!(rec.calls.lock().unwrap().as_slice(), ["send:sO:go"]);
        // fresh: one ordered clear-then-send, never a bare send.
        let rec = std::sync::Arc::new(RecordingLive::default());
        let r = orchestrate_send_impl(
            &db,
            r#"{"session_id":"sO","text":"go","fresh":true}"#,
            Some(rec.clone()),
        );
        assert!(r.contains("\"ok\":true"), "fresh send ok: {r}");
        assert_eq!(rec.calls.lock().unwrap().as_slice(), ["clear-send:sO:go"]);
        // fresh + model: the session is moved to that model (another
        // account included) before the run; without `fresh` it is left alone.
        let send = |body: serde_json::Value| {
            orchestrate_send_impl(&db, &body.to_string(), Some(rec.clone()))
        };
        let r = send(serde_json::json!({
            "session_id": "sO", "text": "go", "model": "claude:claude-opus-5-5@acc2"
        }));
        assert!(r.contains("\"ok\":true"), "plain send ok: {r}");
        let row = db.get_session("sO").await.unwrap().unwrap();
        assert_eq!(row.model, None, "no wipe, no model change");
        let r = send(serde_json::json!({
            "session_id": "sO", "text": "go", "fresh": true,
            "model": "claude:claude-opus-5-5@acc2"
        }));
        assert!(r.contains("\"ok\":true"), "fresh send with model ok: {r}");
        let row = db.get_session("sO").await.unwrap().unwrap();
        assert_eq!(row.model.as_deref(), Some("claude:claude-opus-5-5@acc2"));

        // create: unknown folder refuses; a real folder creates the session.
        let r = orchestrate_create_session_impl(&db, r#"{"folder_id":"nope","name":"W"}"#);
        assert!(r.contains("folder not found"), "bad folder: {r}");
        let r = orchestrate_create_session_impl(
            &db,
            r#"{"folder_id":"fO","name":"Worker","system_prompt":"wear the QA hat"}"#,
        );
        assert!(r.contains("\"session\""), "create ok: {r}");
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        let created_id = v["session"]["id"].as_str().unwrap().to_string();
        let created = db.get_session_blocking(&created_id).unwrap().unwrap();
        assert_eq!(created.folder_id, "fO");
        assert_eq!(created.system_prompt.as_deref(), Some("wear the QA hat"));

        // set_prompt: set then clear.
        let r = orchestrate_set_prompt_impl(
            &db,
            r#"{"session_id":"sO","system_prompt":"you are the orchestrator"}"#,
        );
        assert!(r.contains("\"system_prompt_set\":true"), "set: {r}");
        let r = orchestrate_set_prompt_impl(&db, r#"{"session_id":"sO"}"#);
        assert!(r.contains("\"system_prompt_set\":false"), "clear: {r}");

        // session_state: exists both ways, no error envelope for a miss.
        let r = orchestrate_session_state_impl(&db, r#"{"session_id":"sO"}"#);
        assert!(r.contains("\"exists\":true"), "state: {r}");
        assert!(r.contains("\"folder_id\":\"fO\""), "state folder: {r}");
        let r = orchestrate_session_state_impl(&db, r#"{"session_id":"gone"}"#);
        assert!(r.contains("\"exists\":false"), "miss: {r}");

        // terminate: unknown target / no live refuse; the happy path records.
        let rec = std::sync::Arc::new(RecordingLive::default());
        let r = orchestrate_terminate_impl(&db, r#"{"session_id":"nope"}"#, Some(rec.clone()));
        assert!(r.contains("error"), "unknown target: {r}");
        let r = orchestrate_terminate_impl(&db, r#"{"session_id":"sO"}"#, None);
        assert!(r.contains("live control unavailable"), "no live: {r}");
        let r = orchestrate_terminate_impl(&db, r#"{"session_id":"sO"}"#, Some(rec.clone()));
        assert!(r.contains("\"ok\":true"), "terminate ok: {r}");
        assert_eq!(rec.calls.lock().unwrap().as_slice(), ["terminate:sO"]);
    }
}

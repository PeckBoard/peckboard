//! The server's implementation of the plugin runtime's [`HostApi`]: one
//! method per contract import, each a thin adapter over the host operation
//! of the matching capability group.
//!
//! By the time a method here runs, the runtime's capability guard has
//! already checked the import against the plugin's grant (and the settings,
//! network, SSH-host and path rules) and recorded the audit line. What stays
//! here is what the guard cannot know: the **caller context** of the call.
//! It is attached host-side by [`crate::plugin::manager::PluginManager`]
//! (never by the plugin) as [`CallScope`] JSON in
//! [`CallInfo::context`](peckboard_plugin_runtime::CallInfo), and the scoped
//! operations re-derive the caller's session / project / folder from it.
//!
//! The short host operations are synchronous (blocking DB calls), so they
//! run through `spawn_blocking`. The long ones are async and cancellable
//! from the call's token: programs (`exec`, `exec-any`, process group
//! killed), `http-request` (request aborted) and the four SSH operations
//! (channel closed).
//!
//! **Invariant: no host operation synchronously dispatches a hook into
//! plugins.** Everything that reaches back into the app goes through
//! [`LiveHost`], whose methods are fire-and-forget (they spawn on the
//! server's runtime and return). A plugin call therefore never waits on
//! another plugin call made on its behalf, so a plugin with a pool of one
//! instance cannot deadlock on itself. `PluginManager`'s tests pin this
//! (`no_host_operation_dispatches_a_hook_synchronously`).

use std::path::PathBuf;
use std::sync::{Arc, RwLock, Weak};

use peckboard_plugin_runtime::manifest::{Capability, Grant};
use peckboard_plugin_runtime::paths::PathGrant;
use peckboard_plugin_runtime::{AuditSink, CancelToken, HostApi, HostCx, HostFuture, HostResult};
use serde::{Deserialize, Serialize};

use super::cards::{create_card_impl, list_cards_impl, update_card_impl};
use super::exec::{mask_console_envelope, mask_full_envelope};
use super::files::{list_project_files_impl, read_file_base64_in, read_file_in, write_file_in};
use super::http::http_request_plugin;
use super::models::list_models_impl;
use super::paths::{list_path_impl, read_path_impl, write_path_impl};
use super::plugin_exec::ExecCall;
use super::projects::{list_folders_impl, list_projects_impl};
use super::questions::{
    answer_question_impl, ask_user_impl, get_answer_impl, session_questions_impl,
};
use super::sessions_control::{
    clear_session_impl, interrupt_session_impl, send_message_impl, set_session_model_impl,
    terminate_agent_impl,
};
use super::sessions_orchestrate::{
    orchestrate_create_session_impl, orchestrate_send_impl, orchestrate_session_state_impl,
    orchestrate_set_prompt_impl, orchestrate_terminate_impl,
};
use super::sessions_read::{
    get_session_impl, list_all_sessions_impl, list_sessions_brief_impl, list_sessions_impl,
    read_session_events_impl, session_events_impl,
};
use super::sessions_write::{
    create_session_impl, deliver_message_impl, dispatch_capture_impl, resume_session_impl,
    session_meta_set_impl, set_session_system_prompt_impl,
};
use super::settings::{get_plugin_setting_impl, set_plugin_setting_impl};
use super::ssh_keys::ssh_key_list_impl;
use super::store::{
    store_delete_impl, store_get_impl, store_list_impl, store_put_if_absent_impl, store_put_impl,
};
use super::{InvocationContext, LiveHost, TrustedCaller, UserContext, error_json};
use crate::db::Db;

/// Late-bound bridge to the running app, shared by every plugin and set
/// once by `main.rs` (`PluginManager::set_live_host`).
pub(crate) type LiveSlot = Arc<RwLock<Option<Arc<dyn LiveHost>>>>;

/// Late-bound provider registry. `Weak` because registered crate providers
/// hold an `Arc` back to the plugin manager; a strong ref would cycle.
pub(crate) type ProviderRegistrySlot =
    Arc<RwLock<Option<Weak<crate::provider::registry::ProviderRegistry>>>>;

/// The caller of one plugin call, as the manager attaches it. Serialized
/// into the runtime's per-call context; read back by [`ServerHost`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum CallScope {
    /// An `mcp.tool.invoke` call: the verified scope of the calling session
    /// (from its MCP token), the same keys `routes/mcp.rs` builds.
    Invocation {
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        folder_id: Option<String>,
    },
    /// An authenticated user request (`http.request.authed`, scoped hooks):
    /// the logged-in user plus the scope resolved from the request.
    User {
        user_id: String,
        #[serde(default)]
        folder_id: Option<String>,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        session_id: Option<String>,
    },
}

impl CallScope {
    /// The scope of an invocation.
    pub(crate) fn invocation(inv: &InvocationContext) -> CallScope {
        CallScope::Invocation {
            session_id: inv.session_id.clone(),
            project_id: inv.project_id.clone(),
            folder_id: inv.folder_id.clone(),
        }
    }

    /// As runtime call context.
    pub(crate) fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// The caller context of the current host call, split as the host
/// operations need it.
#[derive(Default)]
struct Caller {
    invocation: Option<InvocationContext>,
    user: Option<UserContext>,
}

impl Caller {
    fn from_cx(cx: &HostCx) -> Caller {
        let Some(scope) = cx
            .call
            .context
            .clone()
            .and_then(|v| serde_json::from_value::<CallScope>(v).ok())
        else {
            return Caller::default();
        };
        match scope {
            CallScope::Invocation {
                session_id,
                project_id,
                folder_id,
            } => Caller {
                invocation: Some(InvocationContext {
                    session_id,
                    project_id,
                    folder_id,
                    authority: false,
                    user_id: None,
                }),
                user: None,
            },
            CallScope::User {
                user_id,
                folder_id,
                project_id,
                session_id,
            } => Caller {
                invocation: None,
                user: Some(UserContext {
                    user_id,
                    folder_id,
                    project_id,
                    session_id,
                }),
            },
        }
    }

    /// The scope a scoped operation acts in: the invocation's verified
    /// scope, else — for a plugin granted `user-authority` (old permission
    /// `user_authority`) — a user request's full-authority scope. `None`
    /// otherwise (setup, notifications, schedules, public routes).
    fn effective(&self, grant: &Grant) -> Option<InvocationContext> {
        if let Some(inv) = &self.invocation {
            return Some(inv.clone());
        }
        let user = self.user.as_ref()?;
        grant
            .has(Capability::UserAuthority)
            .then(|| user.as_invocation())
    }

    /// The proof token for the session-dispatch operations: an invocation,
    /// or a user request of a plugin granted `user-authority` (old
    /// permission `user_authority`).
    fn trusted(&self, grant: &Grant) -> Option<TrustedCaller> {
        self.effective(grant).map(TrustedCaller)
    }
}

/// Host operations for one loaded plugin.
pub(crate) struct ServerHost {
    db: Db,
    plugin_id: String,
    data_dir: PathBuf,
    grant: Arc<Grant>,
    /// The manifest's `exec.env` names.
    exec_env: Arc<Vec<String>>,
    /// The manifest's `exec.network_programs` (empty: every program may
    /// connect under `exec-network`).
    network_programs: Arc<Vec<String>>,
    /// The capabilities the manifest requests (to name what the grant left
    /// out in program replies).
    requested: Arc<std::collections::BTreeSet<Capability>>,
    /// The granted path prefixes, resolved like the guard resolves them.
    paths: Arc<Vec<PathGrant>>,
    live: LiveSlot,
    registry: ProviderRegistrySlot,
    /// The plugin's audit sink, for refusals the host operations make
    /// themselves (a program not started).
    audit: Arc<dyn AuditSink>,
}

impl ServerHost {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        db: Db,
        plugin_id: &str,
        data_dir: PathBuf,
        grant: Grant,
        exec_env: Vec<String>,
        network_programs: Vec<String>,
        requested: std::collections::BTreeSet<Capability>,
        live: LiveSlot,
        registry: ProviderRegistrySlot,
        audit: Arc<dyn AuditSink>,
    ) -> ServerHost {
        let paths = peckboard_plugin_runtime::paths::resolve_grants(&grant.paths);
        ServerHost {
            db,
            plugin_id: plugin_id.to_string(),
            data_dir,
            grant: Arc::new(grant),
            exec_env: Arc::new(exec_env),
            network_programs: Arc::new(network_programs),
            requested: Arc::new(requested),
            paths: Arc::new(paths),
            live,
            registry,
            audit,
        }
    }

    /// Run a program under the plugin exec profile (async, cancellable).
    fn run_program<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        let call = ExecCall {
            db: self.db.clone(),
            data_dir: self.data_dir.clone(),
            plugin_id: self.plugin_id.clone(),
            call_id: cx.call.call_id,
            grant: self.grant.clone(),
            declared_env: self.exec_env.clone(),
            network_programs: self.network_programs.clone(),
            requested: self.requested.clone(),
            caller: Caller::from_cx(cx).effective(&self.grant),
            audit: self.audit.clone(),
            hook: cx.call.hook.clone(),
            import: cx.import.to_string(),
            capability: cx.import.capability().map(|c| c.as_str().to_string()),
        };
        let cancel = cx.cancel.clone();
        Box::pin(async move { Ok(super::plugin_exec::run(call, input, cancel).await) })
    }
    /// A granted-path operation, on a blocking thread. A path inside
    /// Peckboard's data directory is refused here too (the guard already
    /// refused it), and the operation checks the opened descriptors against
    /// it (a symlink swapped in after these checks).
    fn path_op<'a>(
        &'a self,
        input: String,
        f: fn(&[PathGrant], &[PathBuf], &str) -> String,
    ) -> HostFuture<'a> {
        let paths = self.paths.clone();
        let data_dir = self.data_dir.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                match super::files::granted_path_allowed(&data_dir, &input) {
                    Ok(()) => f(&paths, &super::files::protected_dirs(&data_dir), &input),
                    Err(e) => super::error_json(e),
                }
            })
            .await
            .map_err(|e| format!("host operation failed: {e}"))
        })
    }

    /// The cancellation token of an SSH operation and its fixed inputs.
    fn ssh_args(&self, cx: &HostCx) -> (Db, PathBuf, bool, Option<CancelToken>) {
        (
            self.db.clone(),
            self.data_dir.clone(),
            self.grant.has(Capability::SshKeys),
            Some(cx.cancel.clone()),
        )
    }

    /// Mask secrets in an SSH reply (blocking DB read).
    async fn masked(&self, out: String, full: bool) -> HostResult {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            if full {
                mask_full_envelope(&db, out)
            } else {
                mask_console_envelope(&db, out)
            }
        })
        .await
        .map_err(|e| format!("host operation failed: {e}"))
    }

    fn live(&self) -> Option<Arc<dyn LiveHost>> {
        self.live.read().ok().and_then(|g| g.clone())
    }

    fn registry(&self) -> Option<Arc<crate::provider::registry::ProviderRegistry>> {
        self.registry
            .read()
            .ok()
            .and_then(|g| g.as_ref().and_then(Weak::upgrade))
    }

    /// Run a blocking host operation off the plugin runtime's workers.
    fn blocking<'a, F>(&'a self, cx: &'a HostCx, f: F) -> HostFuture<'a>
    where
        F: FnOnce(Op) -> String + Send + 'static,
    {
        let op = Op {
            db: self.db.clone(),
            plugin_id: self.plugin_id.clone(),
            data_dir: self.data_dir.clone(),
            grant: self.grant.clone(),
            live: self.live(),
            caller: Caller::from_cx(cx),
        };
        Box::pin(async move {
            tokio::task::spawn_blocking(move || f(op))
                .await
                .map_err(|e| format!("host operation failed: {e}"))
        })
    }

    /// A scoped operation: refuses outside an invocation or user request.
    fn scoped<'a, F>(&'a self, cx: &'a HostCx, name: &'static str, f: F) -> HostFuture<'a>
    where
        F: FnOnce(&Op, &InvocationContext) -> String + Send + 'static,
    {
        self.blocking(cx, move |op| match op.caller.effective(&op.grant) {
            Some(inv) => f(&op, &inv),
            None => error_json(format!(
                "no caller context; {name} is only callable during a tool invocation or an authenticated request"
            )),
        })
    }

    /// A session-dispatch operation: needs the trusted-caller proof.
    fn trusted<'a, F>(&'a self, cx: &'a HostCx, name: &'static str, f: F) -> HostFuture<'a>
    where
        F: FnOnce(&Op, &TrustedCaller) -> String + Send + 'static,
    {
        self.blocking(cx, move |op| match op.caller.trusted(&op.grant) {
            Some(caller) => f(&op, &caller),
            None => error_json(format!(
                "no trusted caller context; {name} requires a tool invocation or an authenticated request of a plugin granted 'user-authority'"
            )),
        })
    }
}

/// Everything one blocking host operation needs, moved onto its thread.
struct Op {
    db: Db,
    plugin_id: String,
    data_dir: PathBuf,
    grant: Arc<Grant>,
    live: Option<Arc<dyn LiveHost>>,
    caller: Caller,
}

/// Run a files-scope operation unless its path in the caller's folder is
/// inside Peckboard's data directory; the operation also checks the opened
/// descriptors against it.
fn outside_data_dir(
    op: &Op,
    inv: &InvocationContext,
    input: &str,
    f: fn(&Db, &str, &InvocationContext, &[PathBuf]) -> String,
) -> String {
    match super::files::folder_path_allowed(&op.db, inv, input, &op.data_dir) {
        Ok(()) => f(
            &op.db,
            input,
            inv,
            &super::files::protected_dirs(&op.data_dir),
        ),
        Err(e) => super::error_json(e),
    }
}

fn ok<'a>(s: String) -> HostFuture<'a> {
    Box::pin(async move { Ok(s) })
}

impl HostApi for ServerHost {
    // ── store ──
    fn store_put<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            store_put_impl(&op.db, &op.plugin_id, &input, op.live.as_deref())
        })
    }
    fn store_get<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| store_get_impl(&op.db, &op.plugin_id, &input))
    }
    fn store_list<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| store_list_impl(&op.db, &op.plugin_id, &input))
    }
    fn store_delete<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            store_delete_impl(&op.db, &op.plugin_id, &input, op.live.as_deref())
        })
    }
    fn store_put_if_absent<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            store_put_if_absent_impl(&op.db, &op.plugin_id, &input, op.live.as_deref())
        })
    }

    // ── settings (key rules enforced by the guard) ──
    fn get_plugin_setting<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            get_plugin_setting_impl(&op.db, &op.plugin_id, &input)
        })
    }
    fn set_plugin_setting<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            set_plugin_setting_impl(&op.db, &op.plugin_id, &input)
        })
    }

    // ── http (target checked and resolved by the guard; connects only to it) ──
    fn http_request<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        Box::pin(async move {
            Ok(http_request_plugin(
                &input,
                cx.http.as_ref(),
                cx.http_permit.as_ref(),
                &cx.cancel,
            )
            .await)
        })
    }

    // ── exec (program name checked by the guard; plugin exec profile) ──
    fn exec<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.run_program(cx, input)
    }
    fn exec_any<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.run_program(cx, input)
    }

    // ── paths (resolved and checked against the grant by the guard) ──
    fn read_path<'a>(&'a self, _cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.path_op(input, read_path_impl)
    }
    fn write_path<'a>(&'a self, _cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.path_op(input, write_path_impl)
    }
    fn list_path<'a>(&'a self, _cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.path_op(input, list_path_impl)
    }

    // ── files ──
    fn list_project_files<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        self.scoped(cx, "list-project-files", move |op, inv| {
            let out = list_project_files_impl(&op.db, inv);
            super::files::list_without_data_dir(&op.db, inv, out, &op.data_dir)
        })
    }
    fn read_file<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "read-file", move |op, inv| {
            outside_data_dir(op, inv, &input, read_file_in)
        })
    }
    fn read_file_base64<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "read-file-base64", move |op, inv| {
            outside_data_dir(op, inv, &input, read_file_base64_in)
        })
    }
    fn write_file<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "write-file", move |op, inv| {
            outside_data_dir(op, inv, &input, write_file_in)
        })
    }

    // ── ssh (host patterns and vault-key use checked by the guard) ──
    // ── ssh (host patterns and vault-key use checked by the guard) ──
    fn ssh_probe<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        let (db, dir, keys, cancel) = self.ssh_args(cx);
        Box::pin(
            async move { Ok(crate::plugin::ssh::probe_op(db, dir, keys, input, cancel).await) },
        )
    }
    fn ssh_exec<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        let (db, dir, keys, cancel) = self.ssh_args(cx);
        Box::pin(async move {
            let out = crate::plugin::ssh::exec_op(db, dir, keys, input, cancel).await;
            // Remote console output gets the same secret masking as a local
            // program: a remote command can echo a secret back.
            self.masked(out, false).await
        })
    }
    fn ssh_read_file<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        let (db, dir, keys, cancel) = self.ssh_args(cx);
        Box::pin(async move {
            let out = crate::plugin::ssh::read_file_op(db, dir, keys, input, cancel).await;
            self.masked(out, true).await
        })
    }
    fn ssh_write_file<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        let (db, dir, keys, cancel) = self.ssh_args(cx);
        Box::pin(async move {
            Ok(crate::plugin::ssh::write_file_op(db, dir, keys, input, cancel).await)
        })
    }
    fn ssh_key_list<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| ssh_key_list_impl(&op.db))
    }

    // ── sessions-read ──
    fn get_session<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "get-session", move |op, inv| {
            get_session_impl(&op.db, &op.plugin_id, &input, inv)
        })
    }
    fn list_sessions<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "list-sessions", move |op, inv| {
            list_sessions_impl(&op.db, &op.plugin_id, &input, inv)
        })
    }
    fn list_sessions_brief<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| list_sessions_brief_impl(&op.db))
    }
    fn session_events<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| session_events_impl(&op.db, &input))
    }
    fn read_session_events<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "read-session-events", move |op, inv| {
            read_session_events_impl(&op.db, &op.plugin_id, inv, &input)
        })
    }
    fn list_all_sessions<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| list_all_sessions_impl(&op.db, &input))
    }

    // ── sessions-write ──
    fn create_session<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.trusted(cx, "create-session", move |op, caller| {
            create_session_impl(&op.db, &input, caller)
        })
    }
    fn session_meta_set<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            session_meta_set_impl(&op.db, &op.plugin_id, &input)
        })
    }
    fn set_session_system_prompt<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "set-session-system-prompt", move |op, inv| {
            set_session_system_prompt_impl(&op.db, &input, inv)
        })
    }
    fn dispatch_capture<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.trusted(cx, "dispatch-capture", move |op, caller| {
            // `clear_first` wipes a transcript: it also needs the
            // session-control grant (old permission `session_control`).
            let clear_ok = op.grant.has(Capability::SessionsControl);
            dispatch_capture_impl(&op.db, &input, caller, op.live.clone(), clear_ok)
        })
    }
    fn resume_session<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "resume-session", move |op, inv| {
            resume_session_impl(&op.db, &input, inv, op.live.clone())
        })
    }
    fn deliver_message<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "deliver-message", move |op, inv| {
            deliver_message_impl(&op.db, &input, inv, op.live.clone())
        })
    }

    // ── sessions-control (same folder free; cross-folder needs a grant) ──
    fn interrupt_session<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "interrupt-session", move |op, inv| {
            interrupt_session_impl(&op.db, &op.plugin_id, inv, &input, op.live.clone())
        })
    }
    fn terminate_agent<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "terminate-agent", move |op, inv| {
            terminate_agent_impl(&op.db, &op.plugin_id, inv, &input, op.live.clone())
        })
    }
    fn clear_session<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "clear-session", move |op, inv| {
            clear_session_impl(&op.db, &op.plugin_id, inv, &input, op.live.clone())
        })
    }
    fn set_session_model<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "set-session-model", move |op, inv| {
            set_session_model_impl(&op.db, &op.plugin_id, inv, &input, op.live.clone())
        })
    }
    fn send_message<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "send-message", move |op, inv| {
            send_message_impl(&op.db, &op.plugin_id, inv, &input, op.live.clone())
        })
    }

    // ── sessions-orchestrate (standing grant, no caller context needed) ──
    fn orchestrate_send<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            orchestrate_send_impl(&op.db, &input, op.live.clone())
        })
    }
    fn orchestrate_terminate<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            orchestrate_terminate_impl(&op.db, &input, op.live.clone())
        })
    }
    fn orchestrate_create_session<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            orchestrate_create_session_impl(&op.db, &input)
        })
    }
    fn orchestrate_session_state<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| orchestrate_session_state_impl(&op.db, &input))
    }
    fn orchestrate_set_prompt<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| orchestrate_set_prompt_impl(&op.db, &input))
    }

    // ── questions ──
    fn ask_user<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "ask-user", move |op, inv| {
            ask_user_impl(&op.db, inv, &input, op.live.clone())
        })
    }
    fn get_answer<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "get-answer", move |op, inv| {
            get_answer_impl(&op.db, inv, &input)
        })
    }
    fn session_questions<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.scoped(cx, "session-questions", move |op, inv| {
            session_questions_impl(&op.db, inv, &input)
        })
    }
    fn answer_question<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| match &op.caller.user {
            Some(user) => answer_question_impl(&op.db, &input, user, op.live.clone()),
            None => error_json("answer-question is only callable from an authenticated request"),
        })
    }

    // ── cards ──
    fn list_cards<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| list_cards_impl(&op.db, &input))
    }
    fn create_card<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| create_card_impl(&op.db, &input))
    }
    fn update_card<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| update_card_impl(&op.db, &input))
    }

    // ── projects ──
    fn list_projects<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| list_projects_impl(&op.db))
    }
    fn list_folders<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| list_folders_impl(&op.db))
    }

    // ── models ──
    fn list_models<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        let registry = self.registry();
        self.blocking(cx, move |op| list_models_impl(&op.db, registry))
    }

    // ── browser-runs ──
    fn browser_runs<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            let runs = crate::service::browser_runs::list_run_summaries(&op.data_dir);
            serde_json::json!({ "runs": runs }).to_string()
        })
    }
    fn browser_run<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            let v = serde_json::from_str::<serde_json::Value>(&input).unwrap_or_default();
            let run_id = v.get("run_id").and_then(|r| r.as_str()).unwrap_or_default();
            match crate::service::browser_runs::get_run(&op.data_dir, run_id) {
                Some(run) => serde_json::json!({ "run": run }).to_string(),
                None => error_json("run not found"),
            }
        })
    }
    fn browser_run_dom<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            let v = serde_json::from_str::<serde_json::Value>(&input).unwrap_or_default();
            let run_id = v.get("run_id").and_then(|r| r.as_str()).unwrap_or_default();
            let offset = v.get("offset").and_then(|n| n.as_u64()).unwrap_or(0);
            match crate::service::browser_runs::read_dom_chunk(&op.data_dir, run_id, offset) {
                Some(chunk) => serde_json::json!({
                    "events": chunk.events,
                    "next_offset": chunk.next_offset,
                    "eof": chunk.eof,
                    "truncated": chunk.truncated,
                })
                .to_string(),
                None => error_json("run not found"),
            }
        })
    }
    fn browser_run_frame<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.blocking(cx, move |op| {
            let v = serde_json::from_str::<serde_json::Value>(&input).unwrap_or_default();
            let run_id = v.get("run_id").and_then(|r| r.as_str()).unwrap_or_default();
            let frame = v.get("frame").and_then(|r| r.as_str()).unwrap_or_default();
            match crate::service::browser_runs::get_frame(&op.data_dir, run_id, frame) {
                Some(base64) => serde_json::json!({ "base64": base64 }).to_string(),
                None => error_json("frame not found"),
            }
        })
    }

    // ── always allowed ──
    fn caller_scope<'a>(&'a self, cx: &'a HostCx, _input: String) -> HostFuture<'a> {
        // Tells a plugin only where it already is; `authority` separates an
        // operator's click from an agent's tool call.
        let out = match Caller::from_cx(cx).effective(&self.grant) {
            Some(inv) => serde_json::json!({
                "folder_id": inv.folder_id,
                "project_id": inv.project_id,
                "session_id": inv.session_id,
                "authority": inv.authority,
            }),
            None => serde_json::json!({
                "folder_id": null, "project_id": null, "session_id": null, "authority": false,
            }),
        };
        ok(out.to_string())
    }
    fn log<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        let v = serde_json::from_str::<serde_json::Value>(&input).unwrap_or_default();
        let level = v.get("level").and_then(|l| l.as_str()).unwrap_or("info");
        let message = v.get("message").and_then(|m| m.as_str()).unwrap_or(&input);
        let plugin = &*cx.call.plugin_id;
        match level {
            "error" => tracing::error!(target: "peckboard::plugin", plugin, "{message}"),
            "warn" => tracing::warn!(target: "peckboard::plugin", plugin, "{message}"),
            "debug" | "trace" => tracing::debug!(target: "peckboard::plugin", plugin, "{message}"),
            _ => tracing::info!(target: "peckboard::plugin", plugin, "{message}"),
        }
        ok("{}".to_string())
    }

    fn setting_value<'a>(
        &'a self,
        plugin_id: &'a str,
        key: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
        let db = self.db.clone();
        let (plugin_id, key) = (plugin_id.to_string(), key.to_string());
        Box::pin(async move {
            let value = tokio::task::spawn_blocking(move || {
                db.get_plugin_setting_blocking(&plugin_id, &key)
                    .ok()
                    .flatten()
            })
            .await
            .ok()
            .flatten()?;
            match value {
                serde_json::Value::String(s) if !s.trim().is_empty() => Some(s),
                _ => None,
            }
        })
    }

    fn setting_list<'a>(
        &'a self,
        plugin_id: &'a str,
        key: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>> {
        let db = self.db.clone();
        let (plugin_id, key) = (plugin_id.to_string(), key.to_string());
        Box::pin(async move {
            let value = tokio::task::spawn_blocking(move || {
                db.get_plugin_setting_blocking(&plugin_id, &key)
                    .ok()
                    .flatten()
            })
            .await
            .ok()
            .flatten();
            list_setting_entries(value.as_ref())
        })
    }

    fn folder_path<'a>(
        &'a self,
        folder_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async move {
            self.db
                .get_folder(folder_id)
                .await
                .ok()
                .flatten()
                .map(|f| f.path)
        })
    }
}

/// The entries of a list setting's stored value: each string of a
/// `string_list` array, each `value` of a `key_value_list` array (an object
/// form `{"name": "url"}` is read too). Blank entries are dropped; anything
/// else yields nothing.
pub(crate) fn list_setting_entries(value: Option<&serde_json::Value>) -> Vec<String> {
    use serde_json::Value;
    let entries: Vec<String> = match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(s) => Some(s.clone()),
                Value::Object(o) => o.get("value").and_then(Value::as_str).map(str::to_string),
                _ => None,
            })
            .collect(),
        Some(Value::Object(o)) => o
            .values()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    entries
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod list_setting_tests {
    use super::list_setting_entries;
    use serde_json::json;

    #[test]
    fn list_settings_yield_their_entries() {
        assert_eq!(
            list_setting_entries(Some(&json!([" http://a:1 ", "", "http://b"]))),
            vec!["http://a:1", "http://b"]
        );
        assert_eq!(
            list_setting_entries(Some(&json!([
                { "key": "mk4", "value": "http://192.168.1.20" },
                { "key": "x", "value": 3 }
            ]))),
            vec!["http://192.168.1.20"]
        );
        assert_eq!(
            list_setting_entries(Some(&json!({ "mk4": "http://c" }))),
            vec!["http://c"]
        );
        assert!(list_setting_entries(Some(&json!("http://single"))).is_empty());
        assert!(list_setting_entries(None).is_empty());
    }
}

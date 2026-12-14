//! Caller context shared by every host operation: the trusted invocation
//! and user scopes, the [`TrustedCaller`] proof token, and the late-bound
//! [`LiveHost`] bridge to the running application.

use serde::Deserialize;

/// Live-application capabilities a plugin host function may invoke that need
/// the running `AppState` (agent dispatch), beyond what the `Db` alone offers.
/// Defined here so the plugin layer stays free of any `AppState` coupling; the
/// concrete impl (`AppLiveHost`) lives above it and is late-bound into the
/// manager once the app exists. **Every method is fire-and-forget** — it
/// schedules work on the async runtime and returns immediately, so a
/// synchronous WASM `handle` call never blocks on an agent run (respecting the
/// call timeout). Authorization/scope is enforced by the caller *before* these
/// run; the impl just performs the already-checked action.
/// An attachment delivered with [`LiveHost::send_message`] — decoded image or
/// file bytes the receiving agent gets on the user message. The plugin passes
/// these base64-encoded; the host function decodes them before constructing one.
#[derive(Clone, Debug)]
pub struct LiveAttachment {
    pub filename: String,
    pub mime_type: String,
    pub data: Vec<u8>,
}

pub trait LiveHost: Send + Sync {
    /// Force a fresh capture run on `session_id` with `prompt` (maps to
    /// `ExpertDispatcher::dispatch_capture`). With `clear_first`, wipe the
    /// session (the [`Self::clear_session`] wipe) before dispatching, ordered
    /// inside the same scheduled task — separate clear + dispatch host calls
    /// are unordered spawns, and the wipe can kill the fresh run.
    fn dispatch_capture(&self, session_id: String, prompt: String, clear_first: bool);
    /// Deliver `text` to `session_id` and resume it — spawn if idle, queue /
    /// inject if running (maps to `ExpertDispatcher::resume_session`).
    fn resume_session(&self, session_id: String, text: String);
    /// Deliver `text` plus `attachments` (images/files) to `session_id` and
    /// resume it, like [`Self::resume_session`] but with attachments on the
    /// user message. No-op default for impls that don't support attachments.
    fn send_message(&self, _session_id: String, _text: String, _attachments: Vec<LiveAttachment>) {}
    /// Persist a `user` event carrying `data` on `session_id`, broadcast it
    /// (same frame the session routes emit), then deliver `text` to the
    /// agent and resume — spawn if idle, queue/inject if running. The
    /// transcript-writing twin of [`Self::resume_session`]: the caller keeps
    /// the persisted `data` and the delivered `text` consistent (e.g. the
    /// pre-hatcher stores `{text, pre_hatch: {original}}` and delivers
    /// `text`). No-op default.
    fn deliver_user_message(&self, _session_id: String, _text: String, _data: serde_json::Value) {}
    /// Interrupt the in-flight turn on `session_id` (cancel the current run
    /// without deleting the session). Fire-and-forget; no-op default.
    fn interrupt_session(&self, _session_id: String) {}
    /// Terminate the long-lived agent process for `session_id` (kill it
    /// between turns; the next message starts fresh). No-op default.
    fn terminate_agent(&self, _session_id: String) {}
    /// Clear `session_id`: cancel any run, wipe its events / todos /
    /// attachments, and reset its conversation. Fire-and-forget; no-op default.
    fn clear_session(&self, _session_id: String) {}
    /// Clear `session_id` (the [`Self::clear_session`] wipe), then deliver
    /// `text` and resume it — ordered inside one scheduled task, since
    /// separate clear + send calls are unordered spawns and the wipe can kill
    /// the fresh run. The default just calls both (fine for test doubles).
    fn clear_then_send(&self, session_id: String, text: String) {
        self.clear_session(session_id.clone());
        self.send_message(session_id, text, Vec::new());
    }
    /// Gracefully recycle the agent process for `session_id`: wind the child
    /// down after its current turn (immediately when idle) so the next
    /// message spawns with the session's current config. Used after a
    /// plugin-driven model/effort change — a live child keeps its spawn-time
    /// model and account credentials, so reusing it would keep answering (and
    /// billing) as the old model/account. Fire-and-forget; no-op default.
    fn recycle_agent_after_turn(&self, _session_id: String) {}
    /// An agent process for `session_id` is starting with MCP bearer `token`:
    /// revoke the session's other tokens so only this process's stays live
    /// (`McpTokenRegistry::bind_process`). No-op default.
    fn mcp_token_bind(&self, _session_id: &str, _token: &str) {}
    /// The agent process for `session_id` exited: revoke its MCP token
    /// (`McpTokenRegistry::release_process`). No-op default.
    fn mcp_token_release(&self, _session_id: &str) {}
    /// Emit a single-question user prompt to `session_id` (same UI surface as
    /// the worker `ask_user` MCP tool: a "question" event + broadcast). `token`
    /// is an opaque correlation id stored on the question so the plugin can
    /// later resolve the answer (see `get_answer_impl`). When
    /// `redirect_session_id` is set, the user's answer resumes THAT session
    /// instead of the asker — the pre-hatcher's clarifying flow, where the
    /// question renders on the chat session but the answer must feed the temp
    /// research session. Fire-and-forget; a no-op in headless/test contexts.
    /// The caller has already authorized the target session(s).
    fn ask_user(
        &self,
        _session_id: String,
        _question: String,
        _options: Vec<String>,
        _token: String,
        _redirect_session_id: Option<String>,
    ) {
    }
    /// Resolve a pending user question on `session_id` as `user_id`: persist
    /// the `question-resolved` event, broadcast it, feed question-expert
    /// plugins, and resume the answered conversation — the same flow as
    /// answering from core's own UI (see [`crate::service::questions`]).
    /// The caller has already authorized the target session and verified the
    /// question is real and unresolved. Fire-and-forget; no-op default.
    fn answer_question(
        &self,
        _session_id: String,
        _question_id: String,
        _answers: serde_json::Value,
        _rejected: bool,
        _user_id: String,
    ) {
    }
    /// A row in the plugin's own data store changed (effective put / delete).
    /// The live app broadcasts this to WebSocket clients as a `plugin-data`
    /// frame so open plugin pages refresh on change instead of polling. The
    /// payload is identifiers only — never the stored value. Fire-and-forget;
    /// no-op default.
    fn notify_plugin_data(&self, _plugin_id: String, _collection: String) {}
}

/// The verified caller scope of an in-flight `mcp.tool.invoke` — the keys the
/// host checks to keep a plugin tool inside the caller's reach. Deserialized
/// from the same context slice `routes/mcp.rs` hands the plugin, but set
/// host-side (never plugin-supplied) so scope checks can trust it. Only the
/// scope keys live here; the plugin separately receives the full context
/// (incl. `sessionId`/`cardId`) in its invoke payload. `project_id` is `None`
/// for an unscoped chat caller; `folder_id` is `None` only if the caller's
/// session somehow lacks a folder (then scoped writes refuse).
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct InvocationContext {
    /// The caller's own session id (set host-side from the verified MCP token,
    /// never plugin-supplied), so a scoped host function can act on the calling
    /// session — e.g. emit a question to it — without trusting a plugin
    /// argument. `None` outside an MCP invocation (e.g. an authed UI request).
    #[serde(rename = "sessionId", default)]
    pub session_id: Option<String>,
    #[serde(rename = "projectId", default)]
    pub project_id: Option<String>,
    #[serde(rename = "folderId", default)]
    pub folder_id: Option<String>,
    /// `true` when the caller is an **authenticated user** acting through the
    /// plugin's UI (set host-side by `serve_http_authed`, never deserialized),
    /// not an MCP tool invocation. Under user authority the scope floor of an
    /// MCP tool call does not apply; session reads, lists and dispatch are
    /// held to what [`Self::user_id`] may access instead (the rule core's own
    /// authenticated `/api/*` routes use, `auth::access::may_access_session`).
    #[serde(skip, default)]
    pub authority: bool,
    /// The signed-in user an `authority` call runs for (set host-side from
    /// the `require_auth`-verified user, never deserialized). `None` for an
    /// MCP tool invocation; an `authority` context without a user reaches
    /// only sessions every signed-in user may reach (board-attached ones).
    #[serde(skip, default)]
    pub user_id: Option<String>,
}

/// The trusted context of an authenticated, user-facing plugin request — set by
/// [`crate::plugin::manager::PluginManager::serve_http_authed`] from the
/// `require_auth`-verified user for exactly the span of the plugin call, then
/// cleared. Carries the user id (session reads, lists and dispatch are held
/// to what that user may access); its mere
/// presence authorizes the scoped host functions to act under the user's
/// authority. `None` outside an authenticated request.
#[derive(Clone, Debug)]
pub(crate) struct UserContext {
    /// The `require_auth`-verified user the request runs for.
    pub user_id: String,
    /// Optional folder scope for this request, resolved by
    /// [`crate::plugin::manager::PluginManager::serve_http_authed`] from a
    /// caller-supplied project/session id (verified to exist). When set, the
    /// plugin's folder-scoped host functions (`read_file`, `exec`, …) run in
    /// this folder; `None` keeps the prior behaviour (no folder floor — global
    /// app-data calls only).
    pub folder_id: Option<String>,
    /// The project this request is scoped to, if it came from a project page.
    pub project_id: Option<String>,
    /// The session this request is scoped to, if it came from a session page.
    pub session_id: Option<String>,
}

impl UserContext {
    /// The caller context a host function sees for an authenticated user
    /// request: full authority, plus any project/session/folder scope the host
    /// resolved from the request (so folder-scoped reads land in that folder).
    pub(in crate::plugin) fn as_invocation(&self) -> InvocationContext {
        InvocationContext {
            session_id: self.session_id.clone(),
            project_id: self.project_id.clone(),
            folder_id: self.folder_id.clone(),
            authority: true,
            user_id: Some(self.user_id.clone()),
        }
    }
}

/// Proof token: the bearer's caller context came from one of the two trusted
/// slots — an in-flight `mcp.tool.invoke` (scope set host-side from the
/// verified MCP token), or an authenticated plugin-UI request
/// (`serve_http_authed`) made by a plugin granted `user-authority`. The
/// session-dispatch host functions take this instead of a bare
/// `&InvocationContext`, so no call path can hand them a plugin-derived
/// scope — only the caller resolution in [`super::server_host`] constructs
/// one (the field is private to `crate::plugin`). See CLAUDE.md "Enforce
/// Critical Invariants in the Type System"; `SessionLock` in
/// `src/provider/manager.rs` is the sibling pattern.
pub(crate) struct TrustedCaller(pub(in crate::plugin) InvocationContext);

impl std::ops::Deref for TrustedCaller {
    type Target = InvocationContext;

    /// One-way: a token yields its verified scope, but a scope never yields
    /// a token.
    fn deref(&self) -> &InvocationContext {
        &self.0
    }
}

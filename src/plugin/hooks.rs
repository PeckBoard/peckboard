use serde::{Deserialize, Serialize};

/// Verdict returned by a plugin for a hook call (the JSON `handle` returns).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    /// Allow the operation to proceed, optionally with a modified payload.
    Allow {
        #[serde(skip_serializing_if = "Option::is_none")]
        payload: Option<serde_json::Value>,
    },
    /// Cancel the operation with a reason. `data` optionally carries a
    /// structured payload for the caller — e.g. the pre-hatcher attaches
    /// `{temp_session_id, model}` so core can copy it onto the `pre-hatch`
    /// placeholder event.
    Cancel {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },
    /// This plugin has no opinion — pass through unchanged.
    Skip,
}

impl Verdict {
    pub fn allow() -> Self {
        Verdict::Allow { payload: None }
    }

    pub fn allow_modified(payload: serde_json::Value) -> Self {
        Verdict::Allow {
            payload: Some(payload),
        }
    }

    pub fn cancel(reason: impl Into<String>) -> Self {
        Verdict::Cancel {
            reason: reason.into(),
            data: None,
        }
    }

    pub fn skip() -> Self {
        Verdict::Skip
    }
}

/// Result of dispatching a hook to all registered plugins.
#[derive(Debug)]
pub enum HookResult {
    /// All plugins allowed (or skipped). Contains the final payload (possibly modified).
    Allowed(serde_json::Value),
    /// A plugin cancelled the operation. `data` is the structured payload
    /// the plugin attached to its cancel verdict, if any.
    Cancelled {
        plugin: String,
        reason: String,
        data: Option<serde_json::Value>,
    },
}

impl HookResult {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, HookResult::Cancelled { .. })
    }

    pub fn into_payload(self) -> Option<serde_json::Value> {
        match self {
            HookResult::Allowed(v) => Some(v),
            HookResult::Cancelled { .. } => None,
        }
    }
}
/// How settled a plugin is, declared in the registry index
/// (`"stability": "experimental"`). The UI shows an "Experimental" badge
/// for anything not `stable`. Absent ⇒ `stable`; an unrecognised value also
/// reads as `stable` so a newer index can add levels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginStability {
    Experimental,
    // `serde(other)` must sit on the last variant.
    #[default]
    #[serde(other)]
    Stable,
}

impl PluginStability {
    pub fn is_experimental(self) -> bool {
        self == PluginStability::Experimental
    }
}

/// A validated sidebar entry surfaced in the `/api/plugins` catalog: the
/// declaring plugin plus the entry's metadata.
#[derive(Debug, Clone, Serialize)]
pub struct SidebarItemEntry {
    pub plugin: String,
    pub id: String,
    pub label: String,
    pub icon: Option<String>,
    pub path: String,
    pub repo_scoped: bool,
    /// The plugin's manifest asks for `ui.popups`: its page iframe keeps
    /// `allow-popups` in its sandbox.
    pub popups: bool,
}

/// A validated UI panel as surfaced in the `/api/plugins` catalog: the
/// declaring plugin's name plus the panel's metadata. The frontend reads
/// the top-level `ui_panels` array of the catalog response.
#[derive(Debug, Clone, Serialize)]
pub struct UiPanelEntry {
    /// The loaded plugin that declared this panel (its `.wasm` file stem).
    pub plugin: String,
    pub id: String,
    pub title: String,
    pub path: String,
    /// The plugin's manifest asks for `ui.popups` (see
    /// [`SidebarItemEntry::popups`]).
    pub popups: bool,
}

/// A plugin-provided MCP tool merged into the worker `tools/list`, tagged
/// with the plugin that declared it (so a call can be routed back to it via
/// [`MCP_TOOL_INVOKE_HOOK`]). Surfaced by
/// [`crate::plugin::manager::PluginManager::mcp_tools`].
#[derive(Debug, Clone, Serialize)]
pub struct PluginMcpToolEntry {
    /// The loaded plugin that declared this tool (its `.wasm` file stem).
    pub plugin: String,
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    /// in [`crate::plugin::manager::PluginManager::mcp_tools`] from the
    /// capabilities the declaring plugin requests (`sessions-control`).
    /// Consulted by [`crate::service::mcp_server::ToolGate`].
    /// [`crate::service::mcp_server::ToolGate`].
    pub worker_allowed: bool,
}

/// The hook fired when a plugin is asked to fully serve a public HTTP
/// route mounted under `/plugin-api/*`. See [`crate::plugin::manager::PluginManager::serve_http`]
/// and the "HTTP Route Hooks" section of `docs/architecture/plugins.md`
/// for the full request/response contract.
///
/// This hook is *terminal*: unlike the cancel/modify hooks (which
/// observe an operation core is performing), the plugin here OWNS the
/// route end to end — it receives the request and returns the complete
/// HTTP response. Core does no auth and has no knowledge of the route.
pub const HTTP_REQUEST_HOOK: &str = "http.request.before";

/// The hook fired to serve an **authenticated** plugin route under
/// `/api/plugin-ui/*` (which core guards with `require_auth`). Same terminal
/// request→response contract as [`HTTP_REQUEST_HOOK`], but the payload carries a
/// trusted `user` block (the `require_auth`-verified user), and core sets a
/// user-authority context so the plugin's handler may call the scoped host
/// functions on the user's behalf. Gated by the `user_authority` permission;
/// see [`crate::plugin::manager::PluginManager::serve_http_authed`].
pub const HTTP_AUTHED_HOOK: &str = "http.request.authed";

/// The hook fired to dispatch an MCP tool call to the plugin that declared
/// the tool in its manifest `mcp_tools`. Like [`HTTP_REQUEST_HOOK`] this is
/// *terminal*: the plugin OWNS the call — it receives `{tool, arguments,
/// context}` and returns the tool result as the payload of a
/// [`Verdict::Allow`] (or a [`Verdict::Cancel`] mapped to a tool error). Core
/// routes the call and enforces the caller's scope; it never interprets the
/// tool's meaning. See [`crate::plugin::manager::PluginManager::invoke_mcp_tool`].
pub const MCP_TOOL_INVOKE_HOOK: &str = "mcp.tool.invoke";

/// The hook fired when a user answers a worker's `ask_user` question. It is a
/// *notification*, not a transform: the verdict is ignored, the operation has
/// already happened. It exists so a plugin (the experts plugin) can feed the
/// Q&A to its question expert without core knowing experts exist. Core fires it
/// under a **user-authority** context (the answering user), so the handler may
/// call the scoped host functions on the user's behalf — same gate as
/// [`HTTP_AUTHED_HOOK`] (`user_authority` permission). Payload:
/// `{ "asker_session_id", "project_id", "qa_text" }`. See
/// [`crate::plugin::manager::PluginManager::dispatch_authed`].
pub const USER_ANSWER_HOOK: &str = "session.user.answer";

/// Fired before an interactive chat message is dispatched to the agent
/// (`POST /api/sessions/:id/message`) — chat sessions only, never workers or
/// experts, and only for plain text turns (attachments pass straight
/// through). Payload: `{ session_id, text, model, effort, cheap_model }`,
/// where `cheap_model` is the pre-hatch model override from Settings when
/// set, otherwise the session provider's cheapest priced model
/// (`provider:model` form) — or null when neither exists.
/// Verdicts: `Allow` with a modified `text` rewrites the message inline;
/// `Cancel` means the plugin took ownership of the turn — core appends a
/// `pre-hatch` placeholder event (merged with the verdict's `data`, e.g.
/// `{temp_session_id, model}`, so the UI can follow the research session
/// live) and does NOT dispatch, and the plugin is expected to append the
/// final `user` event and resume the session when its enrichment finishes.
/// Fired under a **user-authority** context scoped to
/// the chat session (like [`HTTP_AUTHED_HOOK`]), so the handler may create
/// and dispatch helper sessions in the caller's folder — see
/// [`crate::plugin::manager::PluginManager::dispatch_scoped`].
pub const MESSAGE_BEFORE_HOOK: &str = "session.message.before";

/// Fired when the user cancels an in-flight pre-hatch (`POST
/// /api/sessions/:id/prehatch-cancel`). By the time this fires, core has
/// already terminated the temp research session's agent and dismissed the
/// chat's pending question cards — the hook exists so the plugin that owns
/// the pre-hatch can clear its pending records and deliver the parked
/// original message through its normal path. Payload: `{ session_id,
/// temp_session_id, text }` (`text` is the parked original message;
/// `temp_session_id` is null on legacy `pre-ignite` events). Verdicts:
/// `Cancel` means the plugin OWNED the cancel — it delivered the original
/// (or knows it was already delivered), so core must not deliver again;
/// `Allow`/`Skip` (or no listener at all) makes core fall back to
/// delivering the original message itself. Fired under a **user-authority**
/// context scoped to the chat session, like [`MESSAGE_BEFORE_HOOK`].
pub const PREHATCH_CANCEL_HOOK: &str = "session.prehatch.cancel";

/// Fired when the user answers a pre-hatcher question (the opt-in card or the
/// enriched-message approval card) that carries a `redirectSessionId` to the
/// temp research session. Lets the plugin resolve the outcome in CODE — deliver
/// the message, or dispatch the read-only research turn — instead of handing the
/// yes/no decision to the cheap model. Payload: `{ chat_session_id,
/// temp_session_id, token, answer, rejected }` (`answer` is the selected option
/// label, empty when `rejected`). Verdicts: `Cancel` means the plugin OWNED the
/// answer (delivered or dispatched) and core must NOT resume the temp agent with
/// the raw answer; `Allow`/`Skip` (or no listener) makes core fall back to
/// resuming the redirect target as today — e.g. a clarifying-question
/// continuation the research agent must read. Fired under a **user-authority**
/// context scoped to the chat session, like [`PREHATCH_CANCEL_HOOK`].
pub const PREHATCH_ANSWER_HOOK: &str = "session.prehatch.answer";

/// Fired after a card's step changes (complete_step, finish_card, move to
/// done/wont_do, or a user drag on the kanban). Notification only — the step
/// has already been written. Payload: `{ card_id, card_title, project_id,
/// project_name, old_step, new_step, terminal }` where `terminal` is `true`
/// when `new_step` is `"done"` or `"wont_do"`.
pub const CARD_STEP_AFTER_HOOK: &str = "card.step.after";

/// Fired after an agent run ends (normally or by crash). Notification only.
/// Payload: `{ session_id, session_name, is_worker, outcome, reason? }` where
/// `outcome` is `"completed"` or `"crashed"` and `reason` is present on
/// crashes.
pub const SESSION_AGENT_ENDED_HOOK: &str = "session.agent.ended";

/// Fired when a single card is blocked from further automatic dispatch:
/// after repeated consecutive worker crashes, or after too many
/// consecutive turns that completed without advancing it. The owning
/// project is never paused by either — pausing is user-only. Payload:
/// `{ card_id, card_title, project_id, project_name, reason }`.
pub const WORKER_BLOCKED_HOOK: &str = "worker.blocked";

/// Fired after a project is paused. Pausing is user-only (the HTTP route
/// or a chat session's `pause_project` tool), so `source` is always
/// `"manual"`; the orchestrator never pauses a project on its own (crash
/// loops block the card, an exhausted budget just stops new workers).
/// Payload: `{ project_id, project_name, reason, source }`.
pub const PROJECT_PAUSED_HOOK: &str = "project.paused";

/// Fired when a worker or chat session surfaces a pending question that needs
/// user input. Notification only. Payload:
/// `{ session_id, session_name, preview }` where `preview` is the first
/// 200 characters of the question text.
pub const QUESTION_PENDING_HOOK: &str = "question.pending";

/// Fired periodically (every ~30s, alongside the repeating-task scheduler
/// tick) so a plugin can run its own scheduled work — check due timers,
/// watchdogs, and deadlines — without core knowing about any of them.
/// Notification only. Payload: `{ now }` (RFC 3339).
pub const TIMER_TICK_HOOK: &str = "timer.tick";

/// Resolve one of the plugin's SSH hosts into connection details for an
/// interactive core terminal (`crate::terminal`). Dispatched to ONE plugin
/// — the one that owns the host — at every terminal connect and every
/// automatic reconnect, so core never stores a credential. Payload:
/// `{ host_id }`. The plugin answers `Verdict::Allow` with
/// `{ label, conn: { host, port, username, auth, known_host? } }` (the same
/// connection shape the `peckboard_ssh_*` host functions take) or
/// `Verdict::Cancel` with a reason. Only plugins holding the `ssh`
/// permission are asked.
pub const TERMINAL_HOST_RESOLVE_HOOK: &str = "terminal.host.resolve";

/// List the hosts a plugin offers for interactive terminals (the "New
/// terminal" host picker). Identity only — no credentials. Payload: `{}`.
/// Answer: `Verdict::Allow` with `{ hosts: [{ id, label, hostname,
/// username, port, tags? }] }`. Only plugins holding the `ssh` permission
/// are asked.
pub const TERMINAL_HOSTS_LIST_HOOK: &str = "terminal.hosts.list";
/// The request a plugin receives for a plugin-served HTTP route.
///
/// Serialized as the `payload` of the [`HTTP_REQUEST_HOOK`] hook call.
/// `headers` keys are lowercased (HTTP header names are case-insensitive);
/// duplicate header values are joined with `", "`. `body` is the raw
/// request body decoded as UTF-8 (lossily). `params` holds the path
/// parameters captured from the plugin's matched `http_routes` pattern —
/// e.g. a declared route `GET /plugin-api/cards/:id` matched against
/// `/plugin-api/cards/42` yields `{"id": "42"}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginHttpRequest {
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub params: std::collections::BTreeMap<String, String>,
}

/// The response a plugin returns to serve a plugin-owned HTTP route.
///
/// The plugin returns this object as the `payload` of a
/// [`Verdict::Allow`]. `status` defaults to 200. `body` may be a JSON
/// string (sent verbatim) or any other JSON value (serialized to JSON
/// text, with `content-type: application/json` defaulted unless the
/// plugin set one). A [`Verdict::Cancel`] instead maps to a 500 error
/// response carrying the reason.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginHttpResponse {
    #[serde(default = "default_http_status")]
    pub status: u16,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    pub body: serde_json::Value,
}

fn default_http_status() -> u16 {
    200
}

/// Outcome of [`crate::plugin::manager::PluginManager::serve_http`].
///
/// The route layer maps `Served` straight to an HTTP response and
/// `NoRoute` to a 404 — no loaded plugin declared a matching route.
#[derive(Debug)]
pub enum PluginHttpOutcome {
    /// A plugin produced (or errored into) a complete HTTP response.
    Served {
        status: u16,
        /// Response headers as `(name, value)` pairs.
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        /// The serving plugin's `ui.connect` origins: the route layer adds
        /// them to core's `connect-src` (`security::plugin_page_csp`).
        connect: Vec<String>,
        /// The serving plugin's manifest asks for `ui.popups`: core's
        /// `sandbox` directive keeps `allow-popups`.
        popups: bool,
    },
    /// No loaded plugin claims a route matching this request.
    NoRoute,
}

#[cfg(test)]
#[cfg(test)]
mod tests {
    use super::*;

    /// The verdict JSON the SDKs produce parses; the retired `defer` does not.
    #[test]
    fn verdicts_parse_and_defer_is_gone() {
        let v: Verdict = serde_json::from_str(r#"{"verdict":"skip"}"#).unwrap();
        assert!(matches!(v, Verdict::Skip));
        let v: Verdict = serde_json::from_str(r#"{"verdict":"allow","payload":{"a":1}}"#).unwrap();
        assert!(matches!(v, Verdict::Allow { payload: Some(_) }));
        let v: Verdict =
            serde_json::from_str(r#"{"verdict":"cancel","reason":"no","data":{"x":1}}"#).unwrap();
        assert!(matches!(v, Verdict::Cancel { data: Some(_), .. }));
        assert!(serde_json::from_str::<Verdict>(r#"{"verdict":"defer","op":{}}"#).is_err());
    }
}

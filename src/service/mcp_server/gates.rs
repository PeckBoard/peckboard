//! Role/session hard-gates for MCP tool dispatch, shared by every in-process
//! tool runner. Originally these three predicates (pre-hatcher allowlist,
//! autoswitch gate, worker role gate) lived only in the HTTP `/mcp` route
//! (`routes/mcp.rs`), which every provider except Ollama reaches — Ollama
//! runs tools in-process via `dispatch_tool_call` and consulted none of
//! them, so a worker session on an `ollama:` model could call
//! `delete_project` with no gate at all. `ToolGate` is the single place
//! `tools/list` advertisement and `tools/call` enforcement now derive from,
//! for both the HTTP route and the Ollama provider.

use crate::db::models::Session;

use super::handlers::{HUB_TOOL_NAMES, autoswitch_enabled};
use super::schemas::{
    EXTERNAL_MCP_EXPERT_KIND, PRE_HATCHER_EXPERT_KIND, chat_hidden_tool_names,
    external_blocked_tool_names, pre_hatcher_allowed_tool_names, worker_hidden_tool_names,
};

/// Built-in headless-browser tools (`browser_open`, `browser_act`, …).
fn is_browser_tool(name: &str) -> bool {
    name.starts_with("browser_")
}

/// Resolved gate state for one session. Cheap to build (a handful of bools),
/// so callers construct it fresh per turn rather than caching it.
pub struct ToolGate {
    is_worker: bool,
    pre_hatcher: bool,
    doc_review: bool,
    /// Voice assistant session (`expert_kind == "voice"`): the only role
    /// that may call `show_view`; otherwise the full chat tool surface.
    voice: bool,
    /// Backing session of an external OAuth client
    /// (`expert_kind == "external_mcp"`): no agent process behind it, so
    /// the tools that act on the caller's own agent are refused.
    external: bool,
    /// Hub administration belongs only to user-owned voice and ordinary chat sessions.
    hub_access: bool,
    autoswitch_on: bool,
    /// Names of plugin-owned tools this session's role must never dispatch
    /// — populated via [`Self::with_plugin_tools`] from each active plugin's
    /// `mcp_tools()` entries whose `worker_allowed` is `false`. Empty (and so
    /// a no-op) until a caller supplies the plugin tool list; a `ToolGate`
    /// built via `from_session`/`none` alone never blocks a plugin tool by
    /// name, only by the core `worker_hidden_tool_names` list below.
    worker_denied_plugin_tools: std::collections::HashSet<String>,
}

impl ToolGate {
    /// Derive the gate from a session row — the normal case.
    pub fn from_session(session: &Session) -> Self {
        let pre_hatcher = session.expert_kind.as_deref() == Some(PRE_HATCHER_EXPERT_KIND);
        let doc_review =
            session.expert_kind.as_deref() == Some(crate::service::doc_reviews::EXPERT_KIND);
        let voice =
            session.expert_kind.as_deref() == Some(crate::service::voice_relay::VOICE_EXPERT_KIND);
        let external = session.expert_kind.as_deref() == Some(EXTERNAL_MCP_EXPERT_KIND);
        let hub_access =
            session.user_id.is_some() && !session.is_worker && (voice || !session.is_expert);
        let autoswitch_on = autoswitch_enabled(session.model_autoswitch, session.is_worker);
        Self {
            is_worker: session.is_worker,
            pre_hatcher,
            doc_review,
            voice,
            external,
            hub_access,
            autoswitch_on,
            worker_denied_plugin_tools: std::collections::HashSet::new(),
        }
    }

    /// No session row to derive from (e.g. the row failed to load). Matches
    /// the route's prior `unwrap_or(false)` fallbacks: treat as a plain,
    /// non-worker, non-expert, autoswitch-off session — the most
    /// restrictive of the "harmless" defaults, never the most permissive.
    pub fn none() -> Self {
        Self {
            is_worker: false,
            pre_hatcher: false,
            doc_review: false,
            voice: false,
            external: false,
            hub_access: false,
            autoswitch_on: false,
            worker_denied_plugin_tools: std::collections::HashSet::new(),
        }
    }

    /// Fold in the active plugins' declared MCP tools: any entry with
    /// `worker_allowed == false` becomes name-blocked for a worker session
    /// via both [`Self::advertised`] and [`Self::blocked`]. Call once per
    /// gate, after `from_session`/`none`, with
    /// `PluginManager::mcp_tools()`'s result — a no-op for a non-worker gate.
    pub fn with_plugin_tools(
        mut self,
        plugin_tools: &[crate::plugin::hooks::PluginMcpToolEntry],
    ) -> Self {
        self.worker_denied_plugin_tools = plugin_tools
            .iter()
            .filter(|t| !t.worker_allowed)
            .map(|t| t.name.clone())
            .collect();
        self
    }

    /// Should this tool be advertised in `tools/list`? Advertisement is a
    /// context-budget trim, not enforcement — [`Self::blocked`] is the hard
    /// gate consulted at dispatch.
    pub fn advertised(&self, name: &str) -> bool {
        if self.external && (external_blocked_tool_names().contains(&name) || is_browser_tool(name))
        {
            return false;
        }
        if self.pre_hatcher {
            return pre_hatcher_allowed_tool_names().contains(&name);
        }
        if HUB_TOOL_NAMES.contains(&name) {
            return self.hub_access;
        }
        // The voice assistant asks out loud; an on-screen dialog would send
        // a user who is talking to it off to the text chat.
        if name == "ask_user" && self.voice {
            return false;
        }
        if matches!(name, "get_model_guidance" | "switch_session_model") {
            return self.autoswitch_on;
        }
        if matches!(name, "get_review_doc" | "submit_review_revision") {
            return self.doc_review;
        }
        if matches!(
            name,
            "show_view"
                | "show_media"
                | "media_control"
                | "hide_media"
                | "voice_queue"
                | "voice_pronunciation"
                | "voice_prompt"
                | "assistant_topics"
                | "assistant_memory"
                | "assistant_handoff"
                | "assistant_list"
                | "assistant_create"
                | "audio_output_list"
                | "assistant_update"
                | "assistant_delete"
        ) {
            return self.voice;
        }
        if self.is_worker && self.worker_denied_plugin_tools.contains(name) {
            return false;
        }
        let hidden: &[&str] = if self.is_worker {
            worker_hidden_tool_names()
        } else {
            chat_hidden_tool_names()
        };
        !hidden.contains(&name)
    }

    /// The `inputSchema` to advertise for `name`. Unchanged for every
    /// session: the voice session's gated tools are confirmed by the user on
    /// screen (`service::voice_actions`), never by an argument the model
    /// passes.
    pub fn input_schema(&self, _name: &str, schema: &serde_json::Value) -> serde_json::Value {
        schema.clone()
    }

    /// Hard gate: `Some(reason)` refuses the call outright, whatever the
    /// model asked for by name. Trimming the advertisement alone doesn't
    /// stop a session calling a hidden tool by name, so every in-process
    /// tool runner must consult this before dispatch.
    pub fn blocked(&self, name: &str) -> Option<String> {
        if self.external && (external_blocked_tool_names().contains(&name) || is_browser_tool(name))
        {
            return Some(format!(
                "tool '{name}' is blocked: an external OAuth client has no \
                 agent process for this tool to act on."
            ));
        }
        if self.pre_hatcher && !pre_hatcher_allowed_tool_names().contains(&name) {
            return Some(format!(
                "tool '{name}' is blocked: pre-hatcher sessions are \
                 read-only context gatherers. Use the read tools \
                 (read_file, search_files, file_outline, read_symbol, \
                 list_files) and hand off with pre_hatch_result; code \
                 changes are the main model's job."
            ));
        }

        if HUB_TOOL_NAMES.contains(&name) && !self.hub_access {
            return Some(format!(
                "tool '{name}' is blocked: hub tools require an owned voice or ordinary chat session."
            ));
        }
        if name == "ask_user" && self.voice {
            return Some("tool 'ask_user' is blocked for the voice assistant: the user is talking to you by voice. Ask the question out loud in your spoken reply and wait for the spoken answer.".to_string());
        }
        if name == "show_view" && !self.voice {
            return Some("tool 'show_view' is blocked: only the voice assistant session drives the user's screen.".to_string());
        }
        if matches!(name, "show_media" | "media_control" | "hide_media") && !self.voice {
            return Some(format!(
                "tool '{name}' is blocked: only the voice assistant session shows media on the Assistant page."
            ));
        }
        if name == "voice_queue" && !self.voice {
            return Some("tool 'voice_queue' is blocked: only the voice assistant session has a relay queue.".to_string());
        }
        if name == "voice_pronunciation" && !self.voice {
            return Some("tool 'voice_pronunciation' is blocked: only the voice assistant session edits spoken pronunciations.".to_string());
        }
        if name == "voice_prompt" && !self.voice {
            return Some("tool 'voice_prompt' is blocked: only the voice assistant session edits its own prompt.".to_string());
        }
        if name == "assistant_topics" && !self.voice {
            return Some("tool 'assistant_topics' is blocked: only the voice assistant session has a topic ring.".to_string());
        }
        if name == "assistant_memory" && !self.voice {
            return Some("tool 'assistant_memory' is blocked: only the voice assistant session has a temporary memory.".to_string());
        }
        if matches!(
            name,
            "assistant_list"
                | "assistant_create"
                | "assistant_update"
                | "assistant_delete"
                | "audio_output_list"
        ) && !self.voice
        {
            return Some(format!(
                "tool '{name}' is blocked: only a voice assistant session manages voice assistants."
            ));
        }
        if name == "assistant_handoff" && !self.voice {
            return Some("tool 'assistant_handoff' is blocked: only a voice assistant session hands tasks to another assistant.".to_string());
        }
        if matches!(name, "get_model_guidance" | "switch_session_model") && !self.autoswitch_on {
            return Some(format!(
                "tool '{name}' is unavailable: model auto-switch is off for this session."
            ));
        }

        if self.is_worker
            && worker_hidden_tool_names().contains(&name)
            && !(self.doc_review && matches!(name, "get_review_doc" | "submit_review_revision"))
        {
            return Some(format!(
                "tool '{name}' is blocked: worker sessions execute their \
                 own card and cannot administer projects, folders, workflows, \
                 schedules, plugins, or other sessions. Use the card tools \
                 (complete_step, finish_card, create_card, …); ask a human \
                 via ask_user for anything else."
            ));
        }

        if self.is_worker && self.worker_denied_plugin_tools.contains(name) {
            return Some(format!(
                "tool '{name}' is blocked: worker sessions cannot use this \
                 plugin-provided administrative tool. Use the card tools \
                 (complete_step, finish_card, create_card, …); ask a human \
                 via ask_user for anything else."
            ));
        }

        None
    }
}

/// A subagent spawned by a worker keeps the worker's project-scoped token,
/// but its own row is not a worker (see `handlers::subagents`), so
/// [`ToolGate::from_session`] alone would hand it the admin tools the
/// worker itself is denied. `Some(reason)` when `session_id` is a subagent
/// whose parent is a worker and the worker gate blocks `name`. A parent row
/// that can't be read fails closed (treated as a worker).
pub async fn inherited_worker_block(
    db: &crate::db::Db,
    session_id: &str,
    name: &str,
    plugins: &crate::plugin::manager::PluginManager,
) -> Option<String> {
    let session = db.get_session(session_id).await.ok().flatten()?;
    let parent_id = session.parent_session_id.as_deref()?;
    let parent_is_worker = match db.get_session(parent_id).await {
        Ok(Some(parent)) => parent.is_worker,
        _ => true,
    };
    if !parent_is_worker {
        return None;
    }
    let mut gate = ToolGate::from_session(&session).with_plugin_tools(&plugins.mcp_tools().await);
    gate.is_worker = true;
    gate.blocked(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(is_worker: bool, expert_kind: Option<&str>, autoswitch: Option<bool>) -> Session {
        Session {
            id: "s1".into(),
            name: "s".into(),
            folder_id: "f1".into(),
            model: None,
            effort: None,
            is_worker,
            project_id: None,
            card_id: None,
            conversation_id: None,
            created_at: "now".into(),
            last_activity: "now".into(),
            is_expert: expert_kind.is_some(),
            expert_kind: expert_kind.map(|k| k.to_string()),
            knowledge_summary: None,
            knowledge_area: None,
            scope_path: None,
            is_permanent: false,
            repeating_task_id: None,
            system_prompt: None,
            handover_to_model: None,
            handover_run_id: None,
            pending_handover_doc: None,
            worker_step: None,
            user_id: Some("u1".into()),
            context_reset_ts: None,
            model_autoswitch: autoswitch,
            system_prompt_name: None,
            pending_plan_review: false,
            pending_doc_review: None,
            is_temp: false,
            parent_session_id: None,
            subagent_completed_at: None,
            sealed_at: None,
            sealed_reason: None,
        }
    }

    fn plugin_tool(name: &str, worker_allowed: bool) -> crate::plugin::hooks::PluginMcpToolEntry {
        crate::plugin::hooks::PluginMcpToolEntry {
            plugin: "test-plugin".into(),
            name: name.into(),
            description: "d".into(),
            input_schema: serde_json::json!({}),
            worker_allowed,
        }
    }

    #[test]
    fn worker_session_is_blocked_from_delete_project() {
        let gate = ToolGate::from_session(&session(true, None, None));
        assert!(gate.blocked("delete_project").is_some());
        assert!(!gate.advertised("delete_project"));
    }

    #[test]
    fn worker_session_can_still_use_card_tools() {
        let gate = ToolGate::from_session(&session(true, None, None));
        assert!(gate.blocked("complete_step").is_none());
        assert!(gate.advertised("complete_step"));
    }

    #[test]
    fn pre_hatcher_session_is_blocked_from_write_file() {
        let gate = ToolGate::from_session(&session(false, Some(PRE_HATCHER_EXPERT_KIND), None));
        assert!(gate.blocked("write_file").is_some());
        assert!(gate.blocked("read_file").is_none());
    }

    #[test]
    fn autoswitch_tools_blocked_when_toggle_is_off() {
        let gate = ToolGate::from_session(&session(false, None, Some(false)));
        assert!(gate.blocked("switch_session_model").is_some());
    }

    #[test]
    fn autoswitch_tools_allowed_when_toggle_is_on() {
        let gate = ToolGate::from_session(&session(false, None, Some(true)));
        assert!(gate.blocked("switch_session_model").is_none());
    }

    #[test]
    fn missing_session_row_falls_back_to_the_restrictive_default() {
        let gate = ToolGate::none();
        assert!(gate.blocked("switch_session_model").is_some());
        assert!(gate.blocked("complete_step").is_none());
    }

    #[test]
    fn worker_session_is_blocked_from_a_worker_denied_plugin_tool() {
        let tools = vec![plugin_tool("clear_session", false)];
        let gate = ToolGate::from_session(&session(true, None, None)).with_plugin_tools(&tools);
        assert!(gate.blocked("clear_session").is_some());
        assert!(!gate.advertised("clear_session"));
    }

    #[test]
    fn worker_session_may_use_a_worker_allowed_plugin_tool() {
        let tools = vec![plugin_tool("read_file", true)];
        let gate = ToolGate::from_session(&session(true, None, None)).with_plugin_tools(&tools);
        assert!(gate.blocked("read_file").is_none());
        assert!(gate.advertised("read_file"));
    }

    #[test]
    fn chat_session_is_unaffected_by_worker_denied_plugin_tools() {
        let tools = vec![plugin_tool("clear_session", false)];
        let gate = ToolGate::from_session(&session(false, None, None)).with_plugin_tools(&tools);
        assert!(gate.blocked("clear_session").is_none());
        assert!(gate.advertised("clear_session"));
    }

    #[test]
    fn hub_tools_are_limited_to_owned_chat_and_voice_sessions() {
        for gate in [
            ToolGate::from_session(&session(false, None, None)),
            ToolGate::from_session(&session(false, Some("voice"), None)),
        ] {
            for tool in HUB_TOOL_NAMES {
                assert!(gate.blocked(tool).is_none(), "{tool}");
                assert!(gate.advertised(tool), "{tool}");
            }
        }

        for gate in [
            ToolGate::from_session(&session(false, Some(EXTERNAL_MCP_EXPERT_KIND), None)),
            ToolGate::from_session(&session(
                false,
                Some(crate::service::doc_reviews::EXPERT_KIND),
                None,
            )),
            ToolGate::from_session(&session(true, None, None)),
            ToolGate::none(),
        ] {
            for tool in HUB_TOOL_NAMES {
                assert!(gate.blocked(tool).is_some(), "{tool}");
                assert!(!gate.advertised(tool), "{tool}");
            }
        }
    }
    #[test]
    fn answer_question_is_for_voice_and_orchestrators_not_workers() {
        let voice = ToolGate::from_session(&session(false, Some("voice"), None));
        assert!(voice.blocked("answer_question").is_none());
        assert!(voice.advertised("answer_question"));
        // Voice gets every tool a chat session has, browser included.
        assert!(voice.advertised("list_sessions"));
        for tool in [
            "browser_open",
            "delete_project",
            "run_command",
            "read_file",
            "spawn_subagent",
            "fetch_url",
            "git",
        ] {
            assert!(voice.blocked(tool).is_none(), "{tool}");
            assert!(voice.advertised(tool), "{tool}");
        }
        let chat = ToolGate::from_session(&session(false, None, None));
        assert!(chat.blocked("browser_open").is_none());
        // An orchestrating chat may answer (the handler scopes the target).
        assert!(chat.blocked("answer_question").is_none());
        assert!(chat.advertised("answer_question"));
        assert!(chat.advertised("reattach_worker"));
        let worker = ToolGate::from_session(&session(true, None, None));
        for tool in ["answer_question", "reattach_worker"] {
            assert!(worker.blocked(tool).is_some());
            assert!(!worker.advertised(tool));
        }
    }

    #[test]
    fn voice_queue_is_voice_only() {
        let voice = ToolGate::from_session(&session(false, Some("voice"), None));
        for tool in [
            "voice_queue",
            "voice_pronunciation",
            "voice_prompt",
            "assistant_topics",
            "assistant_memory",
            "assistant_list",
            "assistant_create",
            "assistant_update",
            "assistant_delete",
        ] {
            assert!(voice.blocked(tool).is_none());
            assert!(voice.advertised(tool));
            for gate in [
                ToolGate::from_session(&session(false, None, None)),
                ToolGate::from_session(&session(true, None, None)),
                ToolGate::none(),
            ] {
                assert!(gate.blocked(tool).is_some());
                assert!(!gate.advertised(tool));
            }
        }
    }
    /// The Assistant's capability map ("What You Can Do" in
    /// `VOICE_CORE_RULES`) may only name tools that exist and that the voice
    /// session is actually allowed to call — a stale or invented name there
    /// is exactly the capability hallucination the map exists to prevent.
    /// Built-in names must be core tools; the session-control tools come
    /// from a plugin, so they may only appear on the map's "From plugins,
    /// when they are in your tool list" line, never as built-ins.
    #[test]
    fn voice_capability_map_names_only_real_voice_tools() {
        const PLUGIN_SESSION_TOOLS: &[&str] = &[
            "find_session",
            "read_session",
            "send_message",
            "create_session",
            "interrupt_session",
            "clear_session",
            "terminate_agent",
            "set_session_model",
        ];
        fn tool_names(text: &str) -> Vec<&str> {
            text.split(|c: char| !(c.is_ascii_lowercase() || c == '_'))
                .filter(|w| w.contains('_') && !w.starts_with('_') && !w.ends_with('_'))
                .collect()
        }
        let rules = crate::service::voice_relay::VOICE_CORE_RULES;
        let start = rules.find("## What You Can Do").expect("capability map");
        let body = &rules[start..];
        let map = &body[..body[3..].find("\n## ").map_or(body.len(), |i| i + 3)];
        let known: std::collections::HashSet<String> =
            crate::service::mcp_server::McpToolRegistry::new()
                .tool_definitions()
                .iter()
                .map(|t| t.name.clone())
                .collect();
        let voice = ToolGate::from_session(&session(false, Some("voice"), None));

        let (plugin_lines, core_lines): (Vec<&str>, Vec<&str>) = map
            .lines()
            .partition(|l| l.starts_with("From plugins, when they are in your tool list"));
        assert_eq!(plugin_lines.len(), 1, "one conditional plugin line");
        let core: Vec<&str> = core_lines.iter().flat_map(|l| tool_names(l)).collect();
        let plugin = tool_names(plugin_lines[0]);

        for tool in [
            "assistant_topics",
            "assistant_memory",
            "show_view",
            "voice_queue",
            "answer_question",
        ] {
            assert!(core.contains(&tool), "capability map must name {tool}");
        }
        for action in ["list", "add", "update", "close", "focus"] {
            assert!(map.contains(action), "assistant_topics action {action}");
        }
        for tool in core {
            assert!(
                known.contains(tool),
                "capability map names unknown tool {tool}"
            );
            assert!(
                voice.advertised(tool),
                "{tool} is not advertised to the voice session"
            );
            assert!(
                voice.blocked(tool).is_none(),
                "{tool} is blocked for the voice session"
            );
        }
        assert_eq!(
            plugin, PLUGIN_SESSION_TOOLS,
            "plugin line names exactly these"
        );
        for tool in plugin {
            assert!(
                !known.contains(tool),
                "{tool} is core now: move it to a built-in line"
            );
            assert!(
                voice.blocked(tool).is_none(),
                "{tool} is blocked for the voice session"
            );
        }
    }

    #[test]
    fn external_client_has_no_agent_process_tools() {
        let ext = ToolGate::from_session(&session(false, Some(EXTERNAL_MCP_EXPERT_KIND), None));
        for tool in [
            "spawn_subagent",
            "browser_open",
            "clear_session",
            "run_background",
        ] {
            assert!(ext.blocked(tool).is_some(), "{tool}");
            assert!(!ext.advertised(tool), "{tool}");
        }
        for tool in ["list_cards", "create_card", "read_file"] {
            assert!(ext.blocked(tool).is_none(), "{tool}");
            assert!(ext.advertised(tool), "{tool}");
        }
        let chat = ToolGate::from_session(&session(false, None, None));
        assert!(chat.blocked("spawn_subagent").is_none());
    }

    /// The voice assistant asks out loud: it never sees or runs the
    /// on-screen `ask_user` dialog, while chat sessions keep it.
    #[test]
    fn voice_assistant_has_no_on_screen_ask_user() {
        let voice = ToolGate::from_session(&session(false, Some("voice"), None));
        assert!(!voice.advertised("ask_user"));
        assert!(voice.blocked("ask_user").unwrap().contains("out loud"));
        let chat = ToolGate::from_session(&session(false, None, None));
        assert!(chat.advertised("ask_user"));
        assert!(chat.blocked("ask_user").is_none());
    }
}

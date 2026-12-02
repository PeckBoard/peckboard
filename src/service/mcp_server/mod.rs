//! MCP tool registry and dispatch for the per-session worker stdio
//! server. The public surface (`McpTokenRegistry`, `McpToolRegistry`,
//! `ToolCallContext`, `write_mcp_config`, `delete_mcp_config`) is
//! re-exported here so external callers keep importing from
//! `crate::service::mcp_server::…`.

mod auth;
pub mod command_check;
pub(crate) mod common_tools;
mod config;
mod context;
mod gates;
mod handlers;
pub mod oauth;
mod schemas;
mod spawn;
pub mod user_servers;

pub use auth::McpTokenRegistry;
pub use config::{
    delete_mcp_config, delete_mcp_config_if_token, read_mcp_config_token, sweep_mcp_configs,
    write_mcp_config,
};
pub use context::{ExpertDispatcher, McpToolDef, ScopedFolderId, ScopedProjectId, ToolCallContext};
pub use gates::ToolGate;
pub(crate) use handlers::apply_hub_action;
pub use handlers::autoswitch_enabled;
pub(crate) use handlers::resolve_assistant;
pub(crate) use handlers::summarize_event;
pub use schemas::{
    EXTERNAL_MCP_EXPERT_KIND, PRE_HATCHER_EXPERT_KIND, chat_hidden_tool_names,
    external_blocked_tool_names, pre_hatcher_allowed_tool_names, tool_annotations, tool_names,
    worker_hidden_tool_names,
};
pub use spawn::{AppExpertDispatcher, AppLiveHost};

use serde_json::Value;

use crate::db::models::Card;
use context::CommRateLimiter;

/// Registry of MCP tools exposed to workers via stdio MCP server.
pub struct McpToolRegistry {
    tools: Vec<McpToolDef>,
    // Handlers in submodules need this for rate-limit checks; visibility
    // is scoped to the mcp_server module so it never leaks outside.
    pub(in crate::service::mcp_server) comm_limiter: CommRateLimiter,
}

impl Default for McpToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Skill tools that only read; every other skill tool can change the
/// dashboard's skills, memory items or an assistant's skills.
const SKILL_READ_TOOLS: &[&str] = &[
    "skill_list",
    "skill_search",
    "skill_get",
    "skill_group_list",
    "session_get_skills",
    "skill_source_list",
    "team_memory_list",
    "team_memory_get",
    "skill_read",
    "skill_history",
    "skill_diff",
    "skill_merge_request_list",
    "skill_merge_request_get",
];

/// Whether a successful call of `tool` can change the website dashboard
/// (skills and memory items, an assistant's skill and note counts).
fn changes_dashboard(tool: &str) -> bool {
    matches!(
        tool,
        "memory_add" | "memory_update" | "memory_remove" | "memory_compact"
    ) || handlers::HUB_TOOL_NAMES.contains(&tool)
        || (handlers::SKILL_TOOL_NAMES.contains(&tool) && !SKILL_READ_TOOLS.contains(&tool))
}

impl McpToolRegistry {
    pub fn new() -> Self {
        McpToolRegistry {
            tools: schemas::tool_definitions(),
            // 20 inter-worker messages per project per 60 seconds
            comm_limiter: CommRateLimiter::new(20, 60),
        }
    }

    /// Return the list of tool definitions (for MCP tools/list).
    pub fn tool_definitions(&self) -> &[McpToolDef] {
        &self.tools
    }

    /// Dispatch a tool call to the appropriate handler. A successful write
    /// to what the website dashboard shows (skills, an assistant's skills or
    /// notes) marks it dirty, so the website sees it at once and not at the
    /// next recheck: these writes send no `skills-changed` event.
    pub async fn handle_tool_call(
        &self,
        tool_name: &str,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let out = self.dispatch_tool_call(tool_name, args, ctx).await;
        if out.is_ok()
            && changes_dashboard(tool_name)
            && let Some(dir) = ctx.data_dir.as_deref().or_else(|| ctx.db.data_dir())
        {
            crate::service::website::runtime(dir).mark_dirty();
        }
        out
    }

    async fn dispatch_tool_call(
        &self,
        tool_name: &str,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        match tool_name {
            "complete_step" => self.handle_complete_step(args, ctx).await,
            "finish_card" => self.handle_finish_card(args, ctx).await,
            "answer_question" => self.handle_answer_question(args, ctx).await,
            "reattach_worker" => self.handle_reattach_worker(args, ctx).await,
            "ui_open" => self.handle_ui_open(args, ctx).await,
            "ui_tabs" => self.handle_ui_tabs(ctx).await,
            "list_views" => self.handle_list_views(ctx).await,
            "get_view" => self.handle_get_view(args, ctx).await,
            "create_view" => self.handle_create_view(args, ctx).await,
            "update_view" => self.handle_update_view(args, ctx).await,
            "add_view_widget" => self.handle_add_view_widget(args, ctx).await,
            "remove_view_widget" => self.handle_remove_view_widget(args, ctx).await,
            "delete_view" => self.handle_delete_view(args, ctx).await,
            "show_view" => self.handle_show_view(args, ctx).await,
            "show_media" => self.handle_show_media(args, ctx).await,
            "media_control" => self.handle_media_control(args, ctx).await,
            "hide_media" => self.handle_hide_media(args, ctx).await,
            "voice_queue" => self.handle_voice_queue(args, ctx).await,
            "voice_pronunciation" => self.handle_voice_pronunciation(args, ctx).await,
            "assistant_memory" => self.handle_assistant_memory(args, ctx).await,
            "assistant_topics" => self.handle_assistant_topics(args, ctx).await,
            "assistant_handoff" => self.handle_assistant_handoff(args, ctx).await,
            "assistant_list" => self.handle_assistant_list(ctx).await,
            "audio_output_list" => self.handle_audio_output_list(ctx).await,
            "assistant_create" => self.handle_assistant_create(args, ctx).await,
            "assistant_update" => self.handle_assistant_update(args, ctx).await,
            "assistant_delete" => self.handle_assistant_delete(args, ctx).await,
            "voice_prompt" => self.handle_voice_prompt(args, ctx).await,
            "wont_do_card" => self.handle_wont_do_card(args, ctx).await,
            "ask_user" => self.handle_ask_user(args, ctx).await,
            "get_review_doc" => self.handle_get_review_doc(args, ctx).await,
            "submit_review_revision" => self.handle_submit_review_revision(args, ctx).await,
            "create_card" => self.handle_create_card(args, ctx).await,
            "propose_plan" => self.handle_propose_plan(args, ctx).await,
            "delete_plan" => self.handle_delete_plan(args, ctx).await,
            "memory_add" => self.handle_memory_add(args, ctx).await,
            "memory_list" => self.handle_memory_list(args, ctx).await,
            "memory_read" => self.handle_memory_read(args, ctx).await,
            "memory_update" => self.handle_memory_update(args, ctx).await,
            "memory_remove" => self.handle_memory_remove(args, ctx).await,
            "memory_compact" => self.handle_memory_compact(args, ctx).await,
            "list_cards" => self.handle_list_cards(args, ctx).await,
            "list_card_dependencies" => self.handle_list_card_dependencies(args, ctx).await,
            "get_card_dependency_tree" => self.handle_get_card_dependency_tree(args, ctx).await,
            "list_projects" => self.handle_list_projects(ctx).await,
            "list_workflows" => self.handle_list_workflows(args, ctx).await,
            "set_workflow_instructions" => self.handle_set_workflow_instructions(args, ctx).await,
            "write_report" => self.handle_write_report(args, ctx).await,
            "attach_report_file" => self.handle_attach_report_file(args, ctx).await,
            "share_file" => self.handle_share_file(args, ctx).await,
            "update_card" => self.handle_update_card(args, ctx).await,
            "update_project" => self.handle_update_project(args, ctx).await,
            "create_project" => self.handle_create_project(args, ctx).await,
            "create_folder" => self.handle_create_folder(args, ctx).await,
            "list_folders" => self.handle_list_folders(ctx).await,
            "list_variables" => self.handle_list_variables(ctx).await,
            "set_variable" => self.handle_set_variable(args, ctx).await,
            "delete_variable" => self.handle_delete_variable(args, ctx).await,
            "pause_project" => self.handle_pause_project(args, ctx).await,
            "resume_project" => self.handle_resume_project(args, ctx).await,
            "delete_project" => self.handle_delete_project(args, ctx).await,
            "delete_card" => self.handle_delete_card(args, ctx).await,
            "move_card_to_done" => self.handle_move_card_to_done(args, ctx).await,
            "move_card_to_wont_do" => self.handle_move_card_to_wont_do(args, ctx).await,
            "notify_workers" => self.handle_notify_workers(args, ctx).await,
            "fetch_url" => self.handle_fetch_url(args, ctx).await,
            "list_models" => self.handle_list_models(ctx).await,
            "list_project_reports" => self.handle_list_project_reports(ctx).await,
            "read_report" => self.handle_read_report(args, ctx).await,
            "read_worker_session" => self.handle_read_worker_session(args, ctx).await,
            "spawn_subagent" => self.handle_spawn_subagent(args, ctx).await,
            "search_sessions" => self.handle_search_sessions(args, ctx).await,
            "list_sessions" => self.handle_list_sessions(ctx).await,
            "set_session_system_prompt" => self.handle_set_session_system_prompt(args, ctx).await,
            "list_system_prompts" => self.handle_list_system_prompts(ctx).await,
            "get_model_guidance" => self.handle_get_model_guidance(ctx).await,
            "switch_session_model" => self.handle_switch_session_model(args, ctx).await,
            "list_worker_sessions" => self.handle_list_worker_sessions(ctx).await,
            "share_finding" => self.handle_share_finding(args, ctx).await,
            "get_finding_details" => self.handle_get_finding_details(args, ctx).await,
            "send_worker_message" => self.handle_send_worker_message(args, ctx).await,
            "list_repeating_tasks" => self.handle_list_repeating_tasks(ctx).await,
            "create_repeating_task" => self.handle_create_repeating_task(args, ctx).await,
            "update_repeating_task" => self.handle_update_repeating_task(args, ctx).await,
            "delete_repeating_task" => self.handle_delete_repeating_task(args, ctx).await,
            "math" | "search_web" | "fetch_web" | "web_get_part" | "parse_web" | "search_files"
            | "list_files" | "read_file" | "write_file" | "edit_file" | "file_outline"
            | "read_symbol" | "git" | "run_tests" => {
                self.handle_common_tool(tool_name, args, ctx).await
            }
            "browser_open" | "browser_outline" | "browser_find" | "browser_act"
            | "browser_screenshot" | "browser_close" | "browser_pages" => {
                self.handle_browser_tool(tool_name, args, ctx).await
            }
            "run_command" => self.handle_run_command(args, ctx).await,
            "run_background" => self.handle_run_background(args, ctx).await,
            "background_status" => self.handle_background_status(args, ctx).await,
            "list_background" => self.handle_list_background(ctx).await,
            "stop_background" => self.handle_stop_background(args, ctx).await,
            name if name.starts_with("remote_agent_") => {
                self.handle_remote_agent_tool(name, args, ctx).await
            }
            name if handlers::HUB_TOOL_NAMES.contains(&name) => {
                self.handle_hub_tool(name, args, ctx).await
            }
            name if handlers::SKILL_TOOL_NAMES.contains(&name) => {
                self.handle_skill_tool(name, args, ctx).await
            }
            _ => anyhow::bail!("unknown tool: {tool_name}"),
        }
    }

    // ── Shared helpers used by handlers across submodules ───────────────────

    /// Returns true if the worker session is associated with a card in a
    /// terminal state (`done` or `wont_do`). Used to filter inter-worker
    /// communication so finished cards don't get woken up.
    pub(super) async fn is_session_terminal(
        &self,
        ctx: &ToolCallContext,
        session: &crate::db::models::Session,
    ) -> bool {
        let Some(card_id) = session.card_id.as_deref() else {
            return false;
        };
        match ctx.db.get_card(card_id).await {
            Ok(Some(card)) => card.step == "done" || card.step == "wont_do",
            _ => false,
        }
    }

    /// Deliver a message to a worker session immediately: append a user
    /// event (so the agent sees it on resume) and broadcast for in-flight
    /// stdin delivery to any running agent.
    pub(super) async fn deliver_to_worker(
        &self,
        ctx: &ToolCallContext,
        target_session_id: &str,
        message: &str,
    ) {
        // Append as user event for persistence (agent sees it on resume)
        let _ = ctx
            .db
            .append_event(
                target_session_id,
                "user",
                serde_json::json!({
                    "text": message,
                    "source": "worker-communication",
                }),
            )
            .await;

        // Broadcast for immediate stdin delivery to running agent
        // (agent sees it in context, and handle_worker_done will force
        // a follow-up turn if the agent didn't respond)
        ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "worker-stdin-deliver".into(),
            session_id: target_session_id.to_string(),
            data: serde_json::json!({ "text": message }),
        });
    }

    /// Resolve project_id from context or session lookup.
    pub(super) async fn resolve_project_id(&self, ctx: &ToolCallContext) -> Option<String> {
        if ctx.project_id.is_some() {
            return ctx.project_id.clone();
        }
        ctx.db
            .get_session(&ctx.session_id)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.project_id)
    }

    /// Resolve card title from context or session lookup.
    pub(super) async fn resolve_card_title(&self, ctx: &ToolCallContext) -> Option<String> {
        let card_id = if ctx.card_id.is_some() {
            ctx.card_id.clone()
        } else {
            ctx.db
                .get_session(&ctx.session_id)
                .await
                .ok()
                .flatten()
                .and_then(|s| s.card_id)
        };
        if let Some(ref cid) = card_id {
            ctx.db.get_card(cid).await.ok().flatten().map(|c| c.title)
        } else {
            None
        }
    }
}

// ── Free helpers ────────────────────────────────────────────────────

/// Build a nested dependency tree rooted at `card_id`. `path` tracks the
/// nodes on the current branch so a cycle (which the `would_create_cycle`
/// guard normally prevents, but we stay defensive) is reported as a leaf
/// with `"cycle": true` instead of recursing forever.
pub(super) fn build_dependency_tree(
    card_id: &str,
    deps_by_card: &std::collections::HashMap<&str, Vec<&str>>,
    info_by_id: &std::collections::HashMap<&str, &Card>,
    path: &mut std::collections::HashSet<String>,
) -> Value {
    let (title, step) = match info_by_id.get(card_id) {
        Some(c) => (c.title.as_str(), c.step.as_str()),
        None => ("<unknown>", "<unknown>"),
    };

    if !path.insert(card_id.to_string()) {
        return serde_json::json!({
            "id": card_id,
            "title": title,
            "step": step,
            "cycle": true,
        });
    }

    let depends_on: Vec<Value> = deps_by_card
        .get(card_id)
        .map(|deps| {
            deps.iter()
                .map(|d| build_dependency_tree(d, deps_by_card, info_by_id, path))
                .collect()
        })
        .unwrap_or_default();

    path.remove(card_id);

    serde_json::json!({
        "id": card_id,
        "title": title,
        "step": step,
        "depends_on": depends_on,
    })
}

/// Run one MCP tool call end to end, exactly as the `/mcp` JSON-RPC route
/// does, so the route and any other dispatcher (e.g. the Ollama provider's
/// tool-calling loop) can't drift: dispatch to the active plugin that
/// declared the tool, falling back to core's own
/// [`McpToolRegistry::handle_tool_call`] when no plugin claims the name
/// (mirrors [`crate::plugin::manager::PluginManager::invoke_mcp_tool`]).
///
/// Returns the tool result, or an error (an invalid plugin verdict or the
/// handler's own failure). The caller maps it onto its own
/// transport — a JSON-RPC error for the route, a `role: "tool"` error body
/// for Ollama.
pub async fn dispatch_tool_call(
    plugins: &crate::plugin::manager::PluginManager,
    registry: &McpToolRegistry,
    tool_name: &str,
    arguments: Value,
    ctx: &ToolCallContext,
) -> anyhow::Result<Value> {
    dispatch_inner(plugins, registry, tool_name, arguments, ctx, None).await
}

/// Run a pending action the user confirmed: exactly the STORED call, on the
/// session that parked it, past the voice gate. The [`ConfirmedAction`]
/// proof token is consumed, so one confirmation runs once; the result is
/// recorded on the action row (audit).
///
/// [`ConfirmedAction`]: crate::service::voice_actions::ConfirmedAction
pub async fn run_confirmed_action(
    plugins: &crate::plugin::manager::PluginManager,
    registry: &McpToolRegistry,
    action: crate::service::voice_actions::ConfirmedAction,
    ctx: &ToolCallContext,
) -> anyhow::Result<Value> {
    if action.session_id() != ctx.session_id {
        anyhow::bail!("confirmed action belongs to another session");
    }
    let result = dispatch_inner(
        plugins,
        registry,
        action.tool(),
        action.args().clone(),
        ctx,
        Some(&action),
    )
    .await;
    let audit = result.as_ref().cloned().map_err(|e| e.to_string());
    crate::service::voice_actions::record_result(&ctx.db, action.id(), &audit).await;
    result
}

async fn dispatch_inner(
    plugins: &crate::plugin::manager::PluginManager,
    registry: &McpToolRegistry,
    tool_name: &str,
    arguments: Value,
    ctx: &ToolCallContext,
    confirmed: Option<&crate::service::voice_actions::ConfirmedAction>,
) -> anyhow::Result<Value> {
    // A worker's subagent inherits the worker's tool gate. The callers'
    // `ToolGate::from_session` sees only the child's own (non-worker) row.
    if let Some(reason) =
        gates::inherited_worker_block(&ctx.db, &ctx.session_id, tool_name, plugins).await
    {
        anyhow::bail!(reason);
    }
    let mut final_args = arguments;

    // The voice session's tool gate: an allowlist, and gated tools are
    // parked as a pending action for a human confirmation instead of run.
    // Enforced here so both the `/mcp` route and in-process tool runners
    // share it. Only a `ConfirmedAction` (a human press on the confirm
    // route) gets past it, for its own call.
    match confirmed {
        Some(action) => {
            if action.tool() != tool_name || action.session_id() != ctx.session_id {
                anyhow::bail!("confirmed action does not match this call");
            }
        }
        None => {
            if let crate::service::voice_actions::Gate::Parked(out) =
                crate::service::voice_actions::gate_call(
                    &ctx.db,
                    &ctx.broadcaster,
                    &ctx.session_id,
                    tool_name,
                    &mut final_args,
                )
                .await?
            {
                return Ok(out);
            }
        }
    }

    // Read before dispatch consumes the args: the voice-relay link below
    // needs the target of a session tool.
    let target_session_arg = final_args
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    // A CORE tool name always dispatches to core — the same rule
    // `tools/list` applies to name collisions — so a plugin manifest that
    // declares e.g. `remote_agent_run` cannot silently divert those calls
    // (and their command lines / device ids) into plugin code. Only
    // non-core names route to `invoke_mcp_tool`. The scoped `ctx` carries
    // session/project/card/folder so plugin and core dispatch enforce the
    // same folder boundary.
    let tool_result = if is_core_tool(tool_name) {
        if tool_name == "upgrade_plugin" {
            // Core tool that needs the PluginManager, which
            // `McpToolRegistry::handle_tool_call` doesn't receive.
            handle_upgrade_plugin(plugins, ctx, final_args).await
        } else {
            registry.handle_tool_call(tool_name, final_args, ctx).await
        }
    } else {
        // `sessionName` is display-only (e.g. ssh-fleet's activity log shows
        // which session ran a command); scope checks key on the ids.
        let session_name = ctx
            .db
            .get_session(&ctx.session_id)
            .await
            .ok()
            .flatten()
            .map(|s| s.name);
        let plugin_ctx = serde_json::json!({
            "sessionId": &ctx.session_id,
            "sessionName": session_name,
            "projectId": &ctx.project_id,
            "cardId": &ctx.card_id,
            "folderId": &ctx.folder_id,
        });
        match plugins
            .invoke_mcp_tool(tool_name, final_args.clone(), plugin_ctx)
            .await
        {
            Some(r) => r,
            None => registry.handle_tool_call(tool_name, final_args, ctx).await,
        }
    };

    if let Ok(result) = &tool_result {
        // A voice session handing another session work: relay that
        // session's questions and turn ends back to it.
        crate::service::voice_relay::link_from_tool_call(
            &ctx.db,
            &ctx.session_id,
            tool_name,
            target_session_arg.as_deref(),
            result,
        )
        .await;
    }
    tool_result
}

/// Whether `name` is a core tool ([`schemas::tool_definitions`]) — the
/// dispatch counterpart of the `tools/list` collision rule that a core
/// name always wins over a same-named plugin tool.
fn is_core_tool(name: &str) -> bool {
    static CORE: std::sync::OnceLock<std::collections::HashSet<String>> =
        std::sync::OnceLock::new();
    CORE.get_or_init(|| schemas::tool_names().into_iter().collect())
        .contains(name)
}

/// `upgrade_plugin` MCP tool: install/upgrade a plugin from the configured
/// registry. Lives here (not in `McpToolRegistry::handle_tool_call`) because
/// it needs the `PluginManager`, which that handler doesn't receive.
async fn handle_upgrade_plugin(
    plugins: &crate::plugin::manager::PluginManager,
    ctx: &ToolCallContext,
    args: Value,
) -> anyhow::Result<Value> {
    let id = args
        .get("plugin_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("upgrade_plugin requires 'plugin_id'"))?;
    let repository = args.get("repository").and_then(|v| v.as_str());

    tracing::info!(session_id = %ctx.session_id, plugin_id = %id, "MCP tool: upgrade_plugin");

    // Same bar as the HTTP `registry/install` route (admin-only router):
    // installing code is host-wide, so only a session owned by an admin may
    // do it. An unowned (legacy) session fails closed.
    let owner = ctx
        .db
        .get_session(&ctx.session_id)
        .await?
        .and_then(|s| s.user_id);
    let is_admin = match owner {
        Some(uid) => ctx
            .db
            .get_user(&uid)
            .await?
            .is_some_and(|u| u.role == "admin"),
        None => false,
    };
    if !is_admin {
        anyhow::bail!("upgrade_plugin is admin only: this session's owner is not an admin");
    }

    let info = plugins.install_from_registry(id, repository).await?;

    // Refresh the plugin's card / approval state in the UI in real time,
    // mirroring the HTTP install route.
    ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
        event_type: "plugin-approval".into(),
        session_id: String::new(),
        data: serde_json::json!({ "plugin": info.name.clone(), "status": info.status }),
    });

    Ok(serde_json::json!({
        "status": "ok",
        "plugin": info,
        "note": "Installed/upgraded. If the plugin's hook set changed, it stays pending until an operator re-approves it.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn test_tool_registry_has_all_tools() {
        let registry = McpToolRegistry::new();
        let names: Vec<&str> = registry
            .tool_definitions()
            .iter()
            .map(|t| t.name.as_str())
            .collect();

        assert!(names.contains(&"complete_step"));
        assert!(names.contains(&"finish_card"));
        assert!(names.contains(&"wont_do_card"));
        assert!(names.contains(&"ask_user"));
        assert!(names.contains(&"create_card"));
        assert!(names.contains(&"list_cards"));
        assert!(names.contains(&"list_card_dependencies"));
        assert!(names.contains(&"get_card_dependency_tree"));
        assert!(names.contains(&"list_projects"));
        assert!(names.contains(&"list_workflows"));
        assert!(names.contains(&"set_workflow_instructions"));
        assert!(names.contains(&"write_report"));
        assert!(names.contains(&"attach_report_file"));
        assert!(names.contains(&"update_card"));
        assert!(names.contains(&"update_project"));
        assert!(names.contains(&"create_project"));
        assert!(names.contains(&"pause_project"));
        assert!(names.contains(&"resume_project"));
        assert!(names.contains(&"delete_card"));
        assert!(names.contains(&"delete_project"));
        assert!(names.contains(&"move_card_to_done"));
        assert!(names.contains(&"move_card_to_wont_do"));
        assert!(names.contains(&"create_folder"));
        assert!(names.contains(&"list_folders"));
        assert!(names.contains(&"list_repeating_tasks"));
        assert!(names.contains(&"create_repeating_task"));
        assert!(names.contains(&"update_repeating_task"));
        assert!(names.contains(&"delete_repeating_task"));
        assert!(names.contains(&"search_sessions"));
        assert!(names.contains(&"list_sessions"));
        assert!(names.contains(&"set_session_system_prompt"));
        assert!(names.contains(&"upgrade_plugin"));
        // Native common tools (moved out of the common-tools WASM plugin).
        assert!(names.contains(&"math"));
        assert!(names.contains(&"read_file"));
        assert!(names.contains(&"write_file"));
        assert!(names.contains(&"edit_file"));
        assert!(names.contains(&"run_command"));
        assert!(names.contains(&"git"));
        // Headless-browser testing tools (managed better-playwright-mcp3).
        assert!(names.contains(&"browser_open"));
        assert!(names.contains(&"browser_outline"));
        assert!(names.contains(&"browser_find"));
        assert!(names.contains(&"browser_act"));
        assert!(names.contains(&"browser_screenshot"));
        assert!(names.contains(&"browser_close"));
        assert!(names.contains(&"browser_pages"));
        // Cost-aware model auto-switch + system-prompt library.
        assert!(names.contains(&"list_system_prompts"));
        assert!(names.contains(&"get_model_guidance"));
        assert!(names.contains(&"switch_session_model"));
        assert!(names.contains(&"propose_plan"));
        assert!(names.contains(&"delete_plan"));
        // Per-session durable memory pool.
        assert!(names.contains(&"memory_add"));
        assert!(names.contains(&"memory_list"));
        assert!(names.contains(&"memory_read"));
        assert!(names.contains(&"memory_update"));
        assert!(names.contains(&"memory_remove"));
        assert!(names.contains(&"memory_compact"));
        assert!(names.contains(&"spawn_subagent"));
        // Agent variables (shared, folder- or global-scoped state).
        assert!(names.contains(&"list_variables"));
        assert!(names.contains(&"delete_variable"));
        // Document review (only advertised on a review session).
        assert!(names.contains(&"get_review_doc"));
        assert!(names.contains(&"submit_review_revision"));
        // Remote-control device bridge (echo-first; executors land later).
        assert!(names.contains(&"remote_agent_list"));
        assert!(names.contains(&"remote_agent_echo"));
        assert!(names.contains(&"remote_agent_run"));
        assert!(names.contains(&"remote_agent_screenshot"));
        assert!(names.contains(&"remote_agent_lock"));
        assert!(names.contains(&"remote_agent_unlock"));
        // Peckboard-managed background processes.
        assert!(names.contains(&"run_background"));
        assert!(names.contains(&"background_status"));
        assert!(names.contains(&"list_background"));
        assert!(names.contains(&"stop_background"));
        // Voice assistant (only advertised on a voice session).
        assert!(names.contains(&"answer_question"));
        assert!(names.contains(&"show_view"));
        assert!(names.contains(&"voice_queue"));
        assert!(names.contains(&"voice_pronunciation"));
        assert!(names.contains(&"assistant_topics"));
        assert!(names.contains(&"voice_prompt"));
        // Orchestrator repair of a detached worker.
        assert!(names.contains(&"reattach_worker"));
        // Hand the user a downloadable file in the chat.
        assert!(names.contains(&"share_file"));
        // Drive the user's open browser tab(s) and edit their saved views.
        for t in [
            "ui_open",
            "ui_tabs",
            "list_views",
            "get_view",
            "create_view",
            "update_view",
            "add_view_widget",
            "remove_view_widget",
            "delete_view",
            "assistant_topics",
        ] {
            assert!(names.contains(&t), "{t}");
        }
        assert!(names.contains(&"assistant_memory"));
        for t in ["show_media", "media_control", "hide_media"] {
            assert!(names.contains(&t), "{t}");
        }
        // Skills (service::skills).
        for t in handlers::SKILL_TOOL_NAMES {
            assert!(names.contains(t), "{t}");
        }
        for t in handlers::HUB_TOOL_NAMES {
            assert!(names.contains(t), "{t}");
        }
        assert_eq!(names.len(), 159);
    }

    #[test]
    fn test_tool_definitions_have_valid_schemas() {
        let registry = McpToolRegistry::new();
        for tool in registry.tool_definitions() {
            assert!(!tool.name.is_empty());
            assert!(!tool.description.is_empty());
            assert_eq!(tool.input_schema["type"], "object");
        }
    }

    #[tokio::test]
    async fn test_unknown_tool_returns_error() {
        let registry = McpToolRegistry::new();
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
        let ctx = ToolCallContext {
            session_id: "s1".into(),
            project_id: None,
            card_id: None,
            db,
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: None,
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };

        let result = registry
            .handle_tool_call("nonexistent", serde_json::json!({}), &ctx)
            .await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("unknown tool"));
    }

    #[tokio::test]
    async fn test_variable_tools_roundtrip() {
        let registry = McpToolRegistry::new();
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
        let ctx = ToolCallContext {
            session_id: "s1".into(),
            project_id: None,
            card_id: None,
            db,
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: None,
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };

        // Global GREETING, folder GREETING (default scope), global TARGET.
        registry
            .handle_tool_call(
                "set_variable",
                serde_json::json!({"name": "GREETING", "value": "hello", "scope": "global"}),
                &ctx,
            )
            .await
            .unwrap();
        registry
            .handle_tool_call(
                "set_variable",
                serde_json::json!({"name": "GREETING", "value": "bonjour"}),
                &ctx,
            )
            .await
            .unwrap();
        registry
            .handle_tool_call(
                "set_variable",
                serde_json::json!({"name": "TARGET", "value": "prod", "scope": "global"}),
                &ctx,
            )
            .await
            .unwrap();

        // Effective list: folder GREETING shadows the global one.
        let out = registry
            .handle_tool_call("list_variables", serde_json::json!({}), &ctx)
            .await
            .unwrap();
        assert_eq!(out["count"], 2);
        let vars = out["variables"].as_array().unwrap().clone();
        let greeting = vars.iter().find(|v| v["name"] == "GREETING").unwrap();
        assert_eq!(greeting["value"], "bonjour");
        assert_eq!(greeting["scope"], "folder");

        // Invalid names and scopes are rejected.
        assert!(
            registry
                .handle_tool_call(
                    "set_variable",
                    serde_json::json!({"name": "bad name", "value": "x"}),
                    &ctx,
                )
                .await
                .is_err()
        );
        assert!(
            registry
                .handle_tool_call(
                    "set_variable",
                    serde_json::json!({"name": "OK", "value": "x", "scope": "galaxy"}),
                    &ctx,
                )
                .await
                .is_err()
        );

        // Deleting the folder copy unshadows the global.
        let del = registry
            .handle_tool_call(
                "delete_variable",
                serde_json::json!({"name": "GREETING"}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(del["status"], "ok");
        let out = registry
            .handle_tool_call("list_variables", serde_json::json!({}), &ctx)
            .await
            .unwrap();
        let vars = out["variables"].as_array().unwrap().clone();
        let greeting = vars.iter().find(|v| v["name"] == "GREETING").unwrap();
        assert_eq!(greeting["value"], "hello");
        assert_eq!(greeting["scope"], "global");

        // Idempotent delete reports not_found.
        let del = registry
            .handle_tool_call(
                "delete_variable",
                serde_json::json!({"name": "GREETING"}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(del["status"], "not_found");
    }

    /// `upgrade_plugin` is intercepted by `dispatch_tool_call` (not the core
    /// registry) because it needs the PluginManager. This pins that wiring:
    /// the call reaches `handle_upgrade_plugin`, which validates args before
    /// any registry/network work.
    #[tokio::test]
    async fn upgrade_plugin_requires_plugin_id() {
        let registry = McpToolRegistry::new();
        let db = crate::db::Db::in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let plugins = crate::plugin::manager::PluginManager::new(tmp.path(), db.clone());
        let ctx = ToolCallContext {
            session_id: "s1".into(),
            project_id: None,
            card_id: None,
            db: Arc::new(db),
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: None,
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };

        let err = dispatch_tool_call(
            &plugins,
            &registry,
            "upgrade_plugin",
            serde_json::json!({}),
            &ctx,
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("plugin_id"), "got: {err}");
    }

    fn test_ctx(db: &crate::db::Db, session_id: &str) -> ToolCallContext {
        ToolCallContext {
            session_id: session_id.into(),
            project_id: None,
            card_id: None,
            db: Arc::new(db.clone()),
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: None,
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        }
    }

    async fn seed_folder_session(
        db: &crate::db::Db,
        id: &str,
        user: Option<&str>,
        is_worker: bool,
        parent: Option<&str>,
    ) {
        let now = chrono::Utc::now().to_rfc3339();
        if db.get_folder("f1").await.unwrap().is_none() {
            db.create_folder(crate::db::models::NewFolder {
                id: "f1".into(),
                name: "f".into(),
                path: "/tmp/f1".into(),
                created_at: now.clone(),
            })
            .await
            .unwrap();
        }
        db.create_session(crate::db::models::NewSession {
            id: id.into(),
            name: id.into(),
            folder_id: "f1".into(),
            created_at: now.clone(),
            last_activity: now,
            is_worker,
            user_id: user.map(str::to_string),
            parent_session_id: parent.map(str::to_string),
            ..Default::default()
        })
        .await
        .unwrap();
    }

    /// `upgrade_plugin` matches the HTTP install route: admin-owned
    /// sessions only, and never a bundled first-party id.
    #[tokio::test]
    async fn upgrade_plugin_requires_admin_and_refuses_first_party() {
        let registry = McpToolRegistry::new();
        let db = crate::db::Db::in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let plugins = crate::plugin::manager::PluginManager::new(tmp.path(), db.clone());
        for (id, role) in [("admin", "admin"), ("bob", "user")] {
            db.create_user(crate::db::models::NewUser {
                id: id.into(),
                username: id.into(),
                email: None,
                password_hash: "x".into(),
                role: role.into(),
                created_at: "now".into(),
                updated_at: "now".into(),
            })
            .await
            .unwrap();
        }
        seed_folder_session(&db, "s-admin", Some("admin"), false, None).await;
        seed_folder_session(&db, "s-bob", Some("bob"), false, None).await;

        let call = |sid: &'static str, id: &'static str| {
            let (plugins, registry, ctx) = (&plugins, &registry, test_ctx(&db, sid));
            async move {
                dispatch_tool_call(
                    plugins,
                    registry,
                    "upgrade_plugin",
                    serde_json::json!({ "plugin_id": id }),
                    &ctx,
                )
                .await
                .unwrap_err()
                .to_string()
            }
        };
        let err = call("s-bob", "some-plugin").await;
        assert!(err.contains("admin only"), "got: {err}");
        let err = call("s-admin", "session-control").await;
        assert!(err.contains("bundled first-party"), "got: {err}");
    }

    /// A worker's subagent row is not a worker, but it must not escape the
    /// worker gate; a chat session's subagent is unaffected.
    #[tokio::test]
    async fn worker_subagent_inherits_worker_gate() {
        let registry = McpToolRegistry::new();
        let db = crate::db::Db::in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let plugins = crate::plugin::manager::PluginManager::new(tmp.path(), db.clone());
        seed_folder_session(&db, "worker", None, true, None).await;
        seed_folder_session(&db, "wkid", None, false, Some("worker")).await;
        seed_folder_session(&db, "chat", None, false, None).await;
        seed_folder_session(&db, "ckid", None, false, Some("chat")).await;

        for tool in [
            "delete_project",
            "update_project",
            "answer_question",
            "upgrade_plugin",
        ] {
            let err = dispatch_tool_call(
                &plugins,
                &registry,
                tool,
                serde_json::json!({}),
                &test_ctx(&db, "wkid"),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("worker sessions"), "{tool}: {err}");
        }
        let err = dispatch_tool_call(
            &plugins,
            &registry,
            "delete_project",
            serde_json::json!({}),
            &test_ctx(&db, "ckid"),
        )
        .await
        .unwrap_err();
        assert!(!err.to_string().contains("worker sessions"), "{err}");
    }

    /// write_report / read_report must use the configured data dir from
    /// the tool-call context — not `~/.peckboard`. A report written via
    /// MCP with `--data-dir X` has to be readable by the HTTP reports API
    /// (which serves from X) and by read_report itself.
    #[tokio::test]
    async fn test_write_report_uses_ctx_data_dir() {
        use crate::db::models::{NewFolder, NewSession};

        let registry = McpToolRegistry::new();
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
        let ts = chrono::Utc::now().to_rfc3339();
        let tmp = tempfile::tempdir().unwrap();

        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s1".into(),
            name: "worker".into(),
            folder_id: "f1".into(),
            is_worker: true,
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        let ctx = ToolCallContext {
            session_id: "s1".into(),
            project_id: None,
            card_id: None,
            db,
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: Some(tmp.path().to_path_buf()),
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };

        let written = registry
            .handle_tool_call(
                "write_report",
                serde_json::json!({ "title": "My Findings", "body": "hello" }),
                &ctx,
            )
            .await
            .unwrap();
        let folder = written["folder"].as_str().unwrap().to_string();
        let file = written["file"].as_str().unwrap().to_string();

        // The file landed under the configured data dir, not ~/.peckboard.
        let on_disk = tmp.path().join("reports").join(&folder).join(&file);
        assert!(on_disk.exists(), "report not at {}", on_disk.display());

        // read_report resolves from the same root.
        let read = registry
            .handle_tool_call(
                "read_report",
                serde_json::json!({ "folder": folder, "file": file }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(read["content"].as_str(), Some("hello"));
    }

    /// An agent's write through MCP (no `skills-changed` event, no HTTP
    /// route) still marks the website dashboard dirty; a read or a failed
    /// call does not.
    #[tokio::test]
    async fn an_mcp_write_marks_the_website_dashboard_dirty() {
        use crate::db::models::{NewFolder, NewSession};

        let registry = McpToolRegistry::new();
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
        let ts = chrono::Utc::now().to_rfc3339();
        let tmp = tempfile::tempdir().unwrap();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "Folder".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s1".into(),
            name: "voice".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let ctx = ToolCallContext {
            session_id: "s1".into(),
            project_id: None,
            card_id: None,
            db,
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: Some(tmp.path().to_path_buf()),
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };
        let mut seen = crate::service::website::runtime(tmp.path()).changes();
        seen.mark_unchanged();

        registry
            .handle_tool_call("memory_list", serde_json::json!({}), &ctx)
            .await
            .unwrap();
        assert!(!seen.has_changed().unwrap(), "a read marked it");
        let _ = registry
            .handle_tool_call("memory_add", serde_json::json!({}), &ctx)
            .await
            .unwrap_err();
        assert!(!seen.has_changed().unwrap(), "a failed write marked it");
        registry
            .handle_tool_call("memory_add", serde_json::json!({ "content": "n" }), &ctx)
            .await
            .unwrap();
        assert!(seen.has_changed().unwrap(), "a note write did not mark it");

        // Skill tools: writes count, reads do not.
        seen.mark_unchanged();
        registry
            .handle_tool_call("skill_list", serde_json::json!({}), &ctx)
            .await
            .unwrap();
        assert!(!seen.has_changed().unwrap(), "a skill read marked it");
        registry
            .handle_tool_call(
                "skill_create",
                serde_json::json!({ "name": "dashboard-scratch", "body": "Write a summary." }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(seen.has_changed().unwrap(), "a skill write did not mark it");
        assert!(changes_dashboard("skill_create"));
        assert!(changes_dashboard("session_set_skills"));
        assert!(changes_dashboard("team_memory_add"));
        assert!(!changes_dashboard("skill_list"));
        assert!(!changes_dashboard("skill_read"));
        assert!(!changes_dashboard("write_report"));
        for t in SKILL_READ_TOOLS {
            assert!(
                handlers::SKILL_TOOL_NAMES.contains(t),
                "{t} is not a skill tool"
            );
        }
    }

    #[tokio::test]
    async fn test_card_dependency_tools() {
        use crate::db::models::{NewFolder, NewProject};

        let registry = McpToolRegistry::new();
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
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
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        let ctx = ToolCallContext {
            session_id: "s1".into(),
            project_id: Some("p1".into()),
            card_id: None,
            db: db.clone(),
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: None,
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };

        // Two prerequisites via create_card (no deps yet).
        let a = registry
            .handle_tool_call(
                "create_card",
                serde_json::json!({ "title": "A", "description": "root prereq" }),
                &ctx,
            )
            .await
            .unwrap();
        let a_id = a["card"]["id"].as_str().unwrap().to_string();

        let b = registry
            .handle_tool_call(
                "create_card",
                serde_json::json!({ "title": "B", "description": "mid", "depends_on": [a_id] }),
                &ctx,
            )
            .await
            .unwrap();
        let b_id = b["card"]["id"].as_str().unwrap().to_string();
        // create_card persists and echoes the dependency.
        assert_eq!(b["card"]["depends_on"], serde_json::json!([a_id]));

        // C depends on B (so transitively on A). Bogus + self ids are dropped.
        let c = registry
            .handle_tool_call(
                "create_card",
                serde_json::json!({
                    "title": "C",
                    "description": "leaf",
                    "depends_on": [b_id, "does-not-exist"],
                }),
                &ctx,
            )
            .await
            .unwrap();
        let c_id = c["card"]["id"].as_str().unwrap().to_string();
        assert_eq!(c["card"]["depends_on"], serde_json::json!([b_id]));

        // list_card_dependencies: direct deps only, none met yet.
        let direct = registry
            .handle_tool_call(
                "list_card_dependencies",
                serde_json::json!({ "card_id": c_id }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(direct["count"], 1);
        assert_eq!(direct["dependencies"][0]["id"], serde_json::json!(b_id));
        assert_eq!(direct["all_met"], serde_json::json!(false));

        // get_card_dependency_tree: C -> B -> A, two transitive deps, unmet.
        let tree = registry
            .handle_tool_call(
                "get_card_dependency_tree",
                serde_json::json!({ "card_id": c_id }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(tree["dependency_count"], 2);
        assert_eq!(tree["all_dependencies_met"], serde_json::json!(false));
        assert_eq!(tree["tree"]["id"], serde_json::json!(c_id));
        assert_eq!(tree["tree"]["depends_on"][0]["id"], serde_json::json!(b_id));
        assert_eq!(
            tree["tree"]["depends_on"][0]["depends_on"][0]["id"],
            serde_json::json!(a_id)
        );

        // Mark both prerequisites done; the tree now reports satisfied.
        registry
            .handle_tool_call(
                "move_card_to_done",
                serde_json::json!({ "card_id": a_id }),
                &ctx,
            )
            .await
            .unwrap();
        registry
            .handle_tool_call(
                "move_card_to_done",
                serde_json::json!({ "card_id": b_id }),
                &ctx,
            )
            .await
            .unwrap();
        let tree2 = registry
            .handle_tool_call(
                "get_card_dependency_tree",
                serde_json::json!({ "card_id": c_id }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(tree2["all_dependencies_met"], serde_json::json!(true));

        // Unknown card id is an error, not a panic.
        let err = registry
            .handle_tool_call(
                "list_card_dependencies",
                serde_json::json!({ "card_id": "nope" }),
                &ctx,
            )
            .await;
        assert!(err.is_err());
    }

    /// update_card can now edit the fields create_card sets but the tool
    /// previously couldn't reach: workflow, model, effort, and the dependency
    /// set — including validation (unknown workflow, cross-project / cycle
    /// dependencies) and clearing a nullable override.
    #[tokio::test]
    async fn test_update_card_edits_extended_fields() {
        use crate::db::models::{NewFolder, NewProject};

        let registry = McpToolRegistry::new();
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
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
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "task".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        let ctx = ToolCallContext {
            session_id: "s1".into(),
            project_id: Some("p1".into()),
            card_id: None,
            db: db.clone(),
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: None,
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };

        let a = registry
            .handle_tool_call(
                "create_card",
                serde_json::json!({ "title": "A", "description": "prereq" }),
                &ctx,
            )
            .await
            .unwrap();
        let a_id = a["card"]["id"].as_str().unwrap().to_string();
        let b = registry
            .handle_tool_call(
                "create_card",
                serde_json::json!({ "title": "B", "description": "editable" }),
                &ctx,
            )
            .await
            .unwrap();
        let b_id = b["card"]["id"].as_str().unwrap().to_string();

        // Edit workflow + model + effort + dependencies in one call.
        let edited = registry
            .handle_tool_call(
                "update_card",
                serde_json::json!({
                    "card_id": b_id,
                    "workflow": "research",
                    "model": "claude-opus-4-8@acc_a",
                    "effort": "high",
                    "depends_on": [a_id, b_id],
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(edited["card"]["workflow"], serde_json::json!("research"));
        assert_eq!(
            edited["card"]["model"],
            serde_json::json!("claude-opus-4-8@acc_a")
        );
        assert_eq!(edited["card"]["effort"], serde_json::json!("high"));
        // The self-reference is silently dropped; only the real prereq remains.
        assert_eq!(edited["card"]["depends_on"], serde_json::json!([a_id]));

        // Unlike create_card, editing rejects a dependency on a non-existent
        // card outright rather than silently dropping it, and leaves the set
        // untouched.
        let bad_dep = registry
            .handle_tool_call(
                "update_card",
                serde_json::json!({ "card_id": b_id, "depends_on": ["does-not-exist"] }),
                &ctx,
            )
            .await;
        assert!(
            bad_dep.is_err(),
            "an unknown dependency id should be rejected"
        );
        assert_eq!(
            db.list_card_dependencies(&b_id).await.unwrap(),
            vec![a_id.clone()],
            "a rejected dependency edit must not change the set"
        );

        // The change persisted to the row, not just the response.
        let stored = db.get_card(&b_id).await.unwrap().unwrap();
        assert_eq!(stored.workflow, "research");
        assert_eq!(stored.model.as_deref(), Some("claude-opus-4-8@acc_a"));

        // An explicit null clears a nullable override; omitted fields are left
        // untouched (workflow stays "research").
        let cleared = registry
            .handle_tool_call(
                "update_card",
                serde_json::json!({ "card_id": b_id, "model": null }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(cleared["card"]["model"], serde_json::Value::Null);
        assert_eq!(cleared["card"]["workflow"], serde_json::json!("research"));
        assert_eq!(cleared["card"]["depends_on"], serde_json::json!([a_id]));

        // Passing an empty array clears the dependency set.
        let no_deps = registry
            .handle_tool_call(
                "update_card",
                serde_json::json!({ "card_id": b_id, "depends_on": [] }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(no_deps["card"]["depends_on"], serde_json::json!([]));

        // Re-establish B -> A, then a cycle (A -> B) must be rejected and no
        // dependency written for A.
        registry
            .handle_tool_call(
                "update_card",
                serde_json::json!({ "card_id": b_id, "depends_on": [a_id] }),
                &ctx,
            )
            .await
            .unwrap();
        let cycle = registry
            .handle_tool_call(
                "update_card",
                serde_json::json!({ "card_id": a_id, "depends_on": [b_id] }),
                &ctx,
            )
            .await;
        assert!(cycle.is_err(), "a dependency cycle should be rejected");
        assert!(
            db.list_card_dependencies(&a_id).await.unwrap().is_empty(),
            "the rejected cycle must not have been persisted"
        );

        // An unknown workflow id is rejected.
        let bad_wf = registry
            .handle_tool_call(
                "update_card",
                serde_json::json!({ "card_id": b_id, "workflow": "no-such-workflow" }),
                &ctx,
            )
            .await;
        assert!(bad_wf.is_err(), "an unknown workflow id should be rejected");
    }

    #[tokio::test]
    async fn test_list_workflows() {
        let registry = McpToolRegistry::new();
        let db = Arc::new(crate::db::Db::in_memory().unwrap());
        let ctx = ToolCallContext {
            session_id: "s1".into(),
            project_id: None,
            card_id: None,
            db,
            broadcaster: crate::ws::broadcaster::Broadcaster::new(),
            provider_registry: None,
            data_dir: None,
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };

        let result = registry
            .handle_tool_call("list_workflows", serde_json::json!({}), &ctx)
            .await
            .unwrap();
        assert!(result["workflows"].is_array());
    }
}

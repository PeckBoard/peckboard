//! Static MCP tool definitions — names, descriptions, and JSON Schemas
//! returned to clients via `tools/list`. Kept separate from the registry
//! and handlers because the schema list dominates the file by line count
//! and is otherwise read-only configuration.

use super::context::McpToolDef;

/// The canonical names of every MCP tool the Peckboard server exposes, in
/// definition order. Single source of truth: the MCP `tools/list` response and
/// each provider's `--allowedTools` allow-list both derive from this, so adding
/// a tool to [`tool_definitions`] offers it to every session without a
/// per-provider edit.
pub fn tool_names() -> Vec<String> {
    tool_definitions().into_iter().map(|t| t.name).collect()
}
/// Core tools a worker session may NOT use. Workers never legitimately
/// administer projects, folders, schedules, plugins, or other chat sessions.
/// This list is BOTH trimmed from a worker's `tools/list` (every schema
/// dropped here is context every worker API call stops paying for) AND
/// hard-enforced at dispatch in `routes/mcp.rs` — advertisement alone is not
/// a gate: the per-handler checks (`scope_project` / `scope_card`) enforce the
/// folder/project BOUNDARY, never the ROLE, so a project-scoped worker token
/// resolved `delete_project` with no args to its OWN project and cascaded it.
///
/// The document-review tools (`get_review_doc`, `submit_review_revision`)
/// sit in BOTH this list and the chat one: they mean nothing without a
/// review bound to the session, so only sessions with
/// `expert_kind == "doc-review"` see them — `routes/mcp.rs` re-admits them
/// there (in both `tools/list` and the dispatch gate), and their handlers
/// reject any other session. `show_view` works the same way for
/// `expert_kind == "voice"` sessions (see `ToolGate`).
pub fn worker_hidden_tool_names() -> &'static [&'static str] {
    &[
        "list_projects",
        "create_project",
        "update_project",
        "pause_project",
        "resume_project",
        "delete_project",
        "list_workflows",
        "set_workflow_instructions",
        "list_folders",
        "create_folder",
        "list_repeating_tasks",
        "create_repeating_task",
        "update_repeating_task",
        "delete_repeating_task",
        "upgrade_plugin",
        "set_session_system_prompt",
        "list_models",
        "list_sessions",
        "get_review_doc",
        "submit_review_revision",
        "answer_question",
        "reattach_worker",
        "show_view",
        "show_media",
        "media_control",
        "hide_media",
        "voice_queue",
        "voice_pronunciation",
        "assistant_topics",
        "assistant_memory",
        "assistant_handoff",
        // The user's own screen and dashboards are not a card's business.
        "ui_open",
        "ui_tabs",
        "list_views",
        "get_view",
        "create_view",
        "update_view",
        "add_view_widget",
        "remove_view_widget",
        "delete_view",
        "voice_prompt",
        // Skill administration is not a card's business; workers keep the
        // read side (skill_read / list / get / search) and team memory.
        "skill_create",
        "skill_update",
        "skill_delete",
        "skill_group_create",
        "skill_group_update",
        "skill_group_delete",
        "skill_subscribe",
        "skill_unsubscribe",
        "skill_set_version",
        "session_set_skills",
        "skill_publish",
        "skills_hub",
        "assistant_hub",
        "memory_hub",
        "team_hub",
        "skill_source_sync",
        "skill_fork",
        "skill_sync_fork",
        "skill_merge_request_create",
        "skill_merge_request_comment",
        "skill_merge_request_merge",
        "skill_merge_request_close",
    ]
}

/// Core tools NOT advertised to non-worker (chat/expert) sessions: the
/// card-lifecycle and worker-coordination tools only make sense with a
/// card/worker scope, so their schemas are dead weight in every chat API
/// call. Chats keep the read-side worker tools (list/read worker sessions,
/// search_sessions, reports) for supervising projects.
///
/// Advertisement-only, DELIBERATELY — unlike the worker list above this one
/// is not hard-gated at dispatch. It trims context, not privilege: a chat is
/// the human-driven, higher-privilege surface, so refusing it
/// `send_worker_message` or `notify_workers` would take away a legitimate way
/// to nudge a stuck worker while buying no security (a chat token already
/// outranks a worker token). The card-lifecycle entries fail closed on their
/// own anyway — `scope_card(None)` errors when no card is bound.
pub fn chat_hidden_tool_names() -> &'static [&'static str] {
    &[
        "complete_step",
        "finish_card",
        "wont_do_card",
        "share_finding",
        "send_worker_message",
        "notify_workers",
        "get_finding_details",
        "get_review_doc",
        "submit_review_revision",
        "show_view",
        "show_media",
        "media_control",
        "hide_media",
        "voice_queue",
        "voice_pronunciation",
        "assistant_topics",
        "assistant_memory",
        "assistant_handoff",
        "voice_prompt",
    ]
}

/// The `expert_kind` the pre-hatcher plugin stamps on its temp research
/// sessions (`createSession({expert_kind: "pre-hatcher"})` in
/// `peck-plugins/pre-hatcher/src/hatch.ts`).
pub const PRE_HATCHER_EXPERT_KIND: &str = "pre-hatcher";
/// The `expert_kind` of the backing session of an OAuth `client_credentials`
/// client (`routes::oauth_server`): an external system calling `/mcp` with no
/// agent process behind it. The session is created sealed, so nothing ever
/// dispatches an agent into it; [`external_blocked_tool_names`] is the tool
/// surface that only makes sense with a live agent process of the caller.
pub const EXTERNAL_MCP_EXPERT_KIND: &str = "external_mcp";

/// Core and plugin tools an external OAuth client may NOT call — each one
/// drives, re-dispatches, or reports back into the CALLING session's own
/// agent process, which an external client does not have:
/// subagent/background results resume the caller, model/prompt/clear/
/// interrupt/terminate act on the caller's running agent, `browser_*` keep a
/// per-agent browser, `watch_session` wakes the caller, `propose_plan`
/// resumes it on approval, and `reattach_worker` hands a card to a running
/// agent. Hidden from `tools/list` AND refused at dispatch (`ToolGate`).
pub fn external_blocked_tool_names() -> &'static [&'static str] {
    &[
        "spawn_subagent",
        "switch_session_model",
        "get_model_guidance",
        "set_session_system_prompt",
        "run_background",
        "stop_background",
        // The answer comes back as a new agent turn, and a sealed external
        // session never runs one — the caller would wait forever.
        "ask_user",
        "propose_plan",
        "reattach_worker",
        // Plugin-provided session-control tools (session-control plugin).
        "clear_session",
        "interrupt_session",
        "terminate_agent",
        "watch_session",
        "unwatch_session",
    ]
}

/// The ONLY tools a pre-hatcher research session may call. Unlike the
/// hidden-name lists above this is ENFORCED at dispatch — `routes/mcp.rs`
/// rejects anything else — not just trimmed from advertisement: the
/// pre-hatcher exists purely to gather read-only context for the main
/// model, and a prompt-level "never edit files" rule alone has been
/// ignored in practice. An allowlist rather than a denylist so any
/// future mutating tool is blocked by default. `pre_hatch_result` is the
/// plugin's own hand-off tool, not a core tool.
pub fn pre_hatcher_allowed_tool_names() -> &'static [&'static str] {
    &[
        "search_files",
        "list_files",
        "read_file",
        "file_outline",
        "read_symbol",
        "math",
        "fetch_url",
        "fetch_web",
        "web_get_part",
        "parse_web",
        "search_web",
        "pre_hatch_result",
        "list_variables",
    ]
}

/// Tools that only READ state: no writes, no spawns, no external side
/// effects beyond fetching the thing asked for. Drives
/// `annotations.readOnlyHint` in [`tool_annotations`].
///
/// Advisory metadata, NOT a gate — the enforcement points stay
/// [`pre_hatcher_allowed_tool_names`] and the per-handler scope checks. A
/// tool missing from this list is only advertised as "may write".
fn read_only_tool_names() -> &'static [&'static str] {
    &[
        "get_review_doc",
        "list_cards",
        "list_card_dependencies",
        "get_card_dependency_tree",
        "list_projects",
        "list_workflows",
        "list_folders",
        "list_models",
        "list_system_prompts",
        "get_model_guidance",
        "list_sessions",
        "assistant_list",
        "audio_output_list",
        "search_sessions",
        "list_worker_sessions",
        "read_worker_session",
        "list_project_reports",
        "read_report",
        "get_finding_details",
        "list_repeating_tasks",
        "list_variables",
        "math",
        "fetch_url",
        "fetch_web",
        "web_get_part",
        "parse_web",
        "search_web",
        "memory_list",
        "memory_read",
        "search_files",
        "list_files",
        "read_file",
        "file_outline",
        "read_symbol",
        "browser_outline",
        "browser_find",
        "browser_pages",
        "browser_screenshot",
        "remote_agent_list",
        "remote_agent_screenshot",
        "background_status",
        "ui_tabs",
        "list_views",
        "get_view",
        "list_background",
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
    ]
}

/// Tools whose effects a client should treat as destructive — data a user
/// can't get back, or an arbitrary command. Drives
/// `annotations.destructiveHint`. State transitions that stay recoverable
/// (`move_card_to_wont_do`, `pause_project`, …) are deliberately absent.
fn destructive_tool_names() -> &'static [&'static str] {
    &[
        "delete_plan",
        "memory_remove",
        "memory_compact",
        "delete_view",
        "delete_card",
        "delete_project",
        "assistant_delete",
        "delete_repeating_task",
        "delete_variable",
        "write_file",
        "edit_file",
        "run_command",
        "run_background",
        "stop_background",
        "git",
        "upgrade_plugin",
        "browser_act",
        "remote_agent_run",
        "remote_agent_server",
        "remote_agent_mouse",
        "skills_hub",
        "assistant_hub",
        "memory_hub",
        "team_hub",
        "remote_agent_keyboard",
        "skill_delete",
        "skill_group_delete",
        "skill_unsubscribe",
        "team_memory_remove",
    ]
}

/// Tools that reach outside Peckboard — the network, a live browser, or an
/// arbitrary subprocess. Drives `annotations.openWorldHint`.
fn open_world_tool_names() -> &'static [&'static str] {
    &[
        "fetch_url",
        "fetch_web",
        "web_get_part",
        "parse_web",
        "search_web",
        "run_command",
        "run_background",
        "run_tests",
        "git",
        "browser_open",
        "browser_outline",
        "browser_find",
        "browser_act",
        "browser_screenshot",
        "browser_pages",
        "browser_close",
        "remote_agent_echo",
        "remote_agent_run",
        "remote_agent_server",
        "remote_agent_screenshot",
        "remote_agent_mouse",
        "remote_agent_keyboard",
        // Skills: catalogs and team repos live off-host.
        "skill_search",
        "skill_subscribe",
        "skill_set_version",
        "skill_publish",
        "skill_source_sync",
        "team_memory_list",
        "team_memory_get",
        "team_memory_add",
        "team_memory_update",
        "skill_fork",
        "skill_sync_fork",
        "skill_history",
        "skill_diff",
        "skill_merge_request_create",
        "skill_merge_request_list",
        "skill_merge_request_get",
        "skill_merge_request_comment",
        "skills_hub",
        "assistant_hub",
        "memory_hub",
        "team_hub",
        "skill_merge_request_merge",
        "skill_merge_request_close",
        "team_memory_remove",
    ]
}

/// The MCP `annotations` object advertised for `name` in `tools/list`.
///
/// Not decoration: a client may decide whether a call needs human approval
/// from these hints, and a tool that ships none reads as "unknown, assume
/// the worst". Every core tool gets all three so a read-only call is
/// recognisable as one.
pub fn tool_annotations(name: &str) -> serde_json::Value {
    let read_only = read_only_tool_names().contains(&name);
    serde_json::json!({
        "readOnlyHint": read_only,
        // A read-only tool can't be destructive; saying otherwise would be
        // contradictory metadata.
        "destructiveHint": !read_only && destructive_tool_names().contains(&name),
        "openWorldHint": open_world_tool_names().contains(&name),
    })
}

/// Widget rules shared by the view tools' descriptions.
const VIEW_WIDGETS_HELP: &str = "Widget kinds and the fields each uses: session (sessionId), terminal (terminalId), project (projectId), note (body: markdown), report (reportRef \"<folder>/<file>\", omit for the latest), dependencies (projectId, optional cardId), todos / attention / review_queue / review_quality / workers / worktrees / prs (projectId; omit for all projects), ssh_activity (hostRef, optional), background / repeating / ssh_hosts / orchestrators (none). Grid: 12 columns; x 0-11, w 1-12, x+w <= 12, y >= 0, h 2-40, no overlaps, at most 24 widgets. Omit x/y to auto-place in the first free slot, w/h for the kind's default size, id to generate one. A session must be one the user may open; terminals must be the user's.";

/// JSON Schema of one view widget as the view tools accept it.
fn view_widget_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "kind": {
                "type": "string",
                "enum": ["session", "terminal", "project", "note", "report", "background", "repeating", "todos", "attention", "review_queue", "review_quality", "workers", "worktrees", "dependencies", "ssh_activity", "ssh_hosts", "prs", "orchestrators"]
            },
            "id": { "type": "string", "description": "Widget id (generated when omitted)." },
            "x": { "type": "integer" },
            "y": { "type": "integer" },
            "w": { "type": "integer" },
            "h": { "type": "integer" },
            "sessionId": { "type": "string" },
            "terminalId": { "type": "string" },
            "projectId": { "type": "string" },
            "cardId": { "type": "string" },
            "reportRef": { "type": "string" },
            "body": { "type": "string" },
            "hostRef": { "type": "string" },
            "filters": { "type": "object", "description": "Widget UI filter state (kinds other than session, terminal, project, note, review_quality)." }
        },
        "required": ["kind"]
    })
}
pub(super) fn tool_definitions() -> Vec<McpToolDef> {
    let mut defs = vec![
            McpToolDef {
                name: "share_file".into(),
                description: "Share a file from the project folder into the chat so the user can preview and download it. Use this to hand the user any artifact you produced for them — zips, tarballs, builds/binaries, images, videos, PDFs, reports, logs, CSV/JSON exports. The file is snapshotted at call time (later edits don't change the shared copy); images and videos show an inline preview, text files open in a viewer, .html files open as a live interactive preview in a side pane (use this for UI mockups; the file must be self-contained, because relative links to sibling files won't load), and every card has a download button. Max 2 GB. Path is relative to the project folder (an absolute path inside the folder also works).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "File to share, relative to the project folder"
                        },
                        "caption": {
                            "type": "string",
                            "description": "Optional one-line note shown on the card (what the file is)"
                        }
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "complete_step".into(),
                description: "Finish the CURRENT workflow step and hand off to the next step's worker. Advances the card EXACTLY ONE step — does NOT finish the card. Use ONLY when real work remains for a later step. If ALL the card's work is done, call `finish_card` instead; `complete_step` then would strand the card in an early step and block every dependent card.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "handoff_context": {
                            "type": "string",
                            "description": "Context for the next step's worker"
                        }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "finish_card".into(),
                description: "Mark the ENTIRE card's work complete. From a working step (even `backlog`/`in_progress`) the card moves to the shared `review` step, where a DIFFERENT session independently verifies it before `done` (projects with review turned off, and the reviewer itself, land straight on `done`, unblocking dependent cards). Use whenever all the card's work is complete. Do NOT use `complete_step` to finish a card. A reviewer's summary is kept as the card's review summary, with its `verdict`.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "summary": {
                            "type": "string",
                            "description": "Final summary: what was done, where (files, branch, commits), and how it was verified — the reviewer starts from this"
                        },
                        "verdict": {
                            "type": "string",
                            "enum": ["pass", "changes_requested"],
                            "description": "Review step only: `pass` when every requirement checks out, `changes_requested` when you filed gap cards. Omitted: `changes_requested` if you filed gap cards for this card during the review, else `pass`."
                        }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "wont_do_card".into(),
                description: "Mark the card won't-do. Stops all work on it.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "reason": {
                            "type": "string",
                            "description": "Why the card can't or shouldn't be done"
                        }
                    },
                    "required": ["reason"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "ask_user".into(),
                description: "Ask the user questions (multiple choice or fill-in-the-blank). UI renders interactive controls; returns when the user submits.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "questions": {
                            "type": "array",
                            "description": "Questions to ask",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "question": { "type": "string", "description": "The question text" },
                                    "header": { "type": "string", "description": "Category label (e.g. Setup, Input, Configuration)" },
                                    "multiSelect": { "type": "boolean", "description": "true = checkboxes (multi), false = radio (single). Default false." },
                                    "options": {
                                        "type": "array",
                                        "description": "Provide for multiple choice; omit for free-form text.",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "label": { "type": "string", "description": "Option text" },
                                                "description": { "type": "string", "description": "Help text below the label" }
                                            },
                                            "required": ["label", "description"]
                                        }
                                    }
                                },
                                "required": ["question", "header"]
                            }
                        }
                    },
                    "required": ["questions"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "propose_plan".into(),
                description: "Save (or revise) your plan for the current work as Markdown (may include ```mermaid diagrams and other visuals). A self-contained ```html fenced block becomes an interactive mockup the user can open in a side pane, with scripts running in a sandbox; use one when a proposal is easier to judge by clicking through it. The plan persists across model switches, termination, and session clears, and is viewable from the 3-dots menu. Call again to revise it (bumps the version).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "title": {
                            "type": "string",
                            "description": "Short plan title (optional; defaults to 'Plan')."
                        },
                        "markdown": {
                            "type": "string",
                            "description": "The plan body in Markdown. Include diagrams as ```mermaid fenced blocks and other visuals for human review."
                        }
                    },
                    "required": ["markdown"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "delete_plan".into(),
                description: "Delete the calling session's plan. Use ONLY once the plan has served its purpose — you verified the implementation covers every plan item — or the user asks to discard it. Errors if the session has no plan.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "memory_add".into(),
                description: "Save one note to memory. Two kinds. term=\"short\" (default): a note for THIS session about what is happening now — the current task and where it stands, open commitments, context you need to carry on after a clear, resume or compaction. It is deleted a set time after it was last written (24 hours unless configured); memory_update restarts its clock. term=\"long\": a note for the FOLDER, shared by every session working in it, never expires — architecture, design decisions and their reasons, code structure, how the project is laid out, working conventions and user preferences that hold beyond this session; needs a title and a category. Both kinds are injected into your system prompt (the 'Memory' section, each entry with its id) whenever a session starts fresh. Do NOT store tool output, credentials, or anything the repo's own docs already say. Keep each note short and self-contained; one fact per note.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "content": {
                            "type": "string",
                            "description": "The note to remember (short, self-contained, one fact)."
                        },
                        "term": {
                            "type": "string",
                            "enum": ["short", "long"],
                            "description": "short (default) = this session, expires; long = this folder, shared, permanent."
                        },
                        "title": {
                            "type": "string",
                            "description": "Long-term notes only (required): a one-line title."
                        },
                        "category": {
                            "type": "string",
                            "enum": ["architecture", "decision", "structure", "layout", "convention"],
                            "description": "Long-term notes only (required): architecture; decision (a design decision and why); structure (how the code is organised); layout (where things live in the project); convention (working rules and user preferences)."
                        }
                    },
                    "required": ["content"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "memory_list".into(),
                description: "List memory in full: this session's notes (short-term ones with their expiry, and whether they are fading) and, under long_term, the folder's long-term notes. Use it to find ids for memory_update / memory_remove, to read a fading note in full, or to re-read memory when the injected 'Memory' section may be stale.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "memory_read".into(),
                description: "Read one memory note in full by id. Use it when the 'Memory' section lists long-term notes by title only, or shows a short-term note as a one-line mention.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Id of the note to read." }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "memory_update".into(),
                description: "Rewrite one memory note in place (same id). For a short-term note this also restarts its clock — rewrite a note you still need before it expires. For a long-term note you may change the content, title or category; use it when a remembered fact changed instead of adding a contradicting note. Ids come from the injected 'Memory' section or memory_list; only this session's notes and this folder's long-term notes are accepted.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Id of the note to rewrite." },
                        "content": { "type": "string", "description": "The replacement note (required for a session note)." },
                        "title": { "type": "string", "description": "Long-term notes only: new title." },
                        "category": {
                            "type": "string",
                            "enum": ["architecture", "decision", "structure", "layout", "convention"],
                            "description": "Long-term notes only: new category."
                        }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "memory_remove".into(),
                description: "Delete memory notes by id — session notes or the folder's long-term notes. Use for notes that are no longer true or no longer needed. Removing a long-term note removes it for every session in the folder. All-or-nothing: an unknown id fails the call and nothing is removed.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "ids": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Ids of the notes to delete."
                        }
                    },
                    "required": ["ids"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "memory_compact".into(),
                description: "Replace ALL of this session's short-term notes with a condensed set, atomically (one transaction: either every new note is saved and every old short-term note is gone, or nothing changes). Use when the notes have grown large, repeat themselves, or are stale: read them (memory_list), merge related facts, drop obsolete ones, and pass the result. Every short-term note not restated here is lost, so carry forward everything still needed. The new notes start a fresh clock. Long-term notes and older notes without an expiry are not touched. Pass an empty array to drop every short-term note.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "entries": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "The complete new set of short-term notes, one per string, in the order they should be listed."
                        }
                    },
                    "required": ["entries"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "get_review_doc".into(),
                description: "Re-read the document under review: its current version, the FULL markdown, and every annotation still open. Only review sessions have this tool. The same content is injected ahead of each pass, so call this when you need it again — after your own revision, or when the injected copy may be stale.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "submit_review_revision".into(),
                description: "Revise the document under review. `markdown` is the COMPLETE replacement document — never a patch or a fragment; anything omitted is deleted. Keep every line the annotations did not ask you to change byte-identical. This is the ONLY way to change the document: never edit the source file directly. Saves a new version (the user sees a diff) and resolves the annotations you report.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "markdown": {
                            "type": "string",
                            "description": "The COMPLETE revised document in Markdown. Full replacement text, not a diff or excerpt."
                        },
                        "note": {
                            "type": "string",
                            "description": "One short line naming what changed, shown in the version history (e.g. 'tightened the intro, fixed the port number')."
                        },
                        "resolutions": {
                            "type": "array",
                            "description": "How you handled each open annotation. Report every one you addressed; anything left out stays open for the next pass.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "comment_id": {
                                        "type": "string",
                                        "description": "Id of the annotation, as given in the injected list or by get_review_doc."
                                    },
                                    "action": {
                                        "type": "string",
                                        "enum": ["fixed", "declined", "answered"],
                                        "description": "fixed = the document now satisfies it; declined = you deliberately did not change it; answered = it was a question, answered in the note."
                                    },
                                    "note": {
                                        "type": "string",
                                        "description": "Why you declined, or the answer to the question. Optional for 'fixed'."
                                    }
                                },
                                "required": ["comment_id", "action"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["markdown", "note"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "create_card".into(),
                description: "Create a card. Uses current project context, or pass project_id explicitly.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_id": {
                            "type": "string",
                            "description": "Project ID (optional if session has project context)"
                        },
                        "title": {
                            "type": "string",
                            "description": "Card title"
                        },
                        "description": {
                            "type": "string",
                            "description": "Card description / instructions"
                        },
                        "priority": {
                            "type": "integer",
                            "description": "Priority (lower = higher)"
                        },
                        "workflow": {
                            "type": "string",
                            "description": "Optional workflow override"
                        },
                        "model": {
                            "type": "string",
                            "description": "Optional model override (e.g. claude-opus-4-8)"
                        },
                        "effort": {
                            "type": "string",
                            "description": "Effort level: low, medium, high, xhigh, max"
                        },
                        "depends_on": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Card ids this card depends on. Work starts only once every dependency is 'done'. Must be existing same-project cards."
                        },
                        "blocked": {
                            "type": "boolean",
                            "description": "Create the card already blocked; no worker picks it up until a human unblocks. Defaults true when `block_reason` is given."
                        },
                        "block_reason": {
                            "type": "string",
                            "description": "Reason blocked at creation (e.g. 'needs human triage'). Implies blocked=true unless `blocked` is set explicitly."
                        },
                        "model_autoswitch": {
                            "type": "boolean",
                            "description": "Cost-aware model auto-switch opt-in for workers on this card. Omit for the default (OFF: workers keep the card's model). Pass true only when the owner wants cheaper models chosen automatically."
                        },
                        "system_prompt_name": {
                            "type": "string",
                            "description": "Name of a library system prompt to attach (empty string clears)."
                        }
                    },
                    "required": ["title", "description"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_cards".into(),
                description: "List cards in a project. Requires project_id (or worker-session project context) — without it returns NO cards, not every card in PeckBoard. Optional status filter. Cards include a description summary, not full text.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_id": { "type": "string", "description": "Project ID. Required unless the session has project context; without it, no cards returned." },
                        "status": { "type": "string", "description": "Workflow step filter (e.g. backlog, in_progress, done, wont_do)." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_card_dependencies".into(),
                description: "List a card's direct dependencies — cards it must wait on before pickup. Each entry reports whether it is 'done'.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card_id": { "type": "string", "description": "Card whose dependencies to list" }
                    },
                    "required": ["card_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "get_card_dependency_tree".into(),
                description: "Resolve a card's full transitive dependency tree (nested), plus whether every transitive prerequisite is 'done'.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card_id": { "type": "string", "description": "Card to resolve the tree for" }
                    },
                    "required": ["card_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_projects".into(),
                description: "List all projects.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_workflows".into(),
                description: "List workflow definitions. Each step includes built-in `instructions`. With `project_id`, steps with project overrides also include `project_instructions` — text the project appends to the built-in prompt.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_id": {
                            "type": "string",
                            "description": "Optional project id; merges in that project's per-step `project_instructions` overrides."
                        }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "set_workflow_instructions".into(),
                description: "Set (or clear) the project-specific instructions appended below a workflow step's built-in prompt (both apply). Empty `instructions` clears the override.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_id": {
                            "type": "string",
                            "description": "Project to edit (optional if session has project context)."
                        },
                        "workflow_id": {
                            "type": "string",
                            "description": "Workflow id (must exist in `list_workflows`)."
                        },
                        "step": {
                            "type": "string",
                            "description": "Step name (e.g. `in_progress`). Must run a worker — terminal steps (`done`/`backlog`) rejected."
                        },
                        "instructions": {
                            "type": "string",
                            "description": "Text appended to the built-in step prompt. Empty string clears."
                        }
                    },
                    "required": ["workflow_id", "step", "instructions"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "write_report".into(),
                description: "Write a report or note to the event log for human review.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "title": {
                            "type": "string",
                            "description": "Report title"
                        },
                        "body": {
                            "type": "string",
                            "description": "Report body (markdown)"
                        }
                    },
                    "required": ["title", "body"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "attach_report_file".into(),
                description: "Attach a file to a report folder. Base64 data, allowlisted extensions, 10MB cap.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "folder": {
                            "type": "string",
                            "description": "Report folder name (e.g. date string)"
                        },
                        "file": {
                            "type": "string",
                            "description": "File base name (without extension)"
                        },
                        "data": {
                            "type": "string",
                            "description": "Base64-encoded file content"
                        },
                        "extension": {
                            "type": "string",
                            "description": "File extension (e.g. png, pdf, csv, json, txt, md, html, svg, jpg, jpeg, gif, webp)"
                        }
                    },
                    "required": ["folder", "file", "data", "extension"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "update_card".into(),
                description: "Update card fields. Only passed fields change; omit to leave as-is.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card_id": {
                            "type": "string",
                            "description": "Card ID"
                        },
                        "title": {
                            "type": "string",
                            "description": "New card title"
                        },
                        "description": {
                            "type": "string",
                            "description": "New card description"
                        },
                        "priority": {
                            "type": "integer",
                            "description": "New priority value"
                        },
                        "step": {
                            "type": "string",
                            "description": "New workflow step"
                        },
                        "workflow": {
                            "type": "string",
                            "description": "New workflow id (must be known). Pass `step` too if the current step isn't in the new workflow."
                        },
                        "model": {
                            "type": ["string", "null"],
                            "description": "Model override (e.g. claude-opus-4-8), or null to clear (falls back to project/host default)."
                        },
                        "effort": {
                            "type": ["string", "null"],
                            "description": "Effort (low, medium, high, xhigh, max), or null to clear."
                        },
                        "depends_on": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "REPLACES the dependency set (same-project cards, no cycles). Empty array clears all; omit to leave unchanged."
                        },
                        "blocked": {
                            "type": "boolean",
                            "description": "Whether the card is blocked"
                        },
                        "block_reason": {
                            "type": "string",
                            "description": "Reason the card is blocked"
                        },
                        "model_autoswitch": {
                            "type": ["boolean", "null"],
                            "description": "Cost-aware model auto-switch opt-in: true/false to force, null to reset to the default (OFF)."
                        },
                        "system_prompt_name": {
                            "type": "string",
                            "description": "Name of a library system prompt to attach (empty string clears)."
                        }
                    },
                    "required": ["card_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "update_project".into(),
                description: "Update fields on an existing project.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_id": {
                            "type": "string",
                            "description": "Project ID"
                        },
                        "name": {
                            "type": "string",
                            "description": "New project name"
                        },
                        "context": {
                            "type": "string",
                            "description": "New project context"
                        },
                        "worker_count": {
                            "type": "integer",
                            "description": "New worker count"
                        },
                        "status": {
                            "type": "string",
                            "description": "New project status"
                        }
                    },
                    "required": ["project_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_folders".into(),
                description: "List folders (working directories) available for projects: every folder for the voice assistant, your own folder otherwise.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "create_folder".into(),
                description: "Register a folder (working directory) for projects. The voice assistant may register any path; other sessions only get their own folder back. create_if_missing=true also creates the directory on disk.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "Display name for the folder"
                        },
                        "path": {
                            "type": "string",
                            "description": "Absolute filesystem path to the folder"
                        },
                        "create_if_missing": {
                            "type": "boolean",
                            "description": "Create the directory on disk if missing (default false)"
                        }
                    },
                    "required": ["name", "path"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "create_project".into(),
                description: "Create a project in a folder. Give folder_id (existing) OR folder_path (looked up by path; registers a new folder if none matches).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {
                            "type": "string",
                            "description": "Project name"
                        },
                        "folder_id": {
                            "type": "string",
                            "description": "Folder ID (use this OR folder_path)"
                        },
                        "folder_path": {
                            "type": "string",
                            "description": "Looked up by path; if none matches, registers a new folder (creates dir on disk if create_folder_if_missing=true)"
                        },
                        "folder_name": {
                            "type": "string",
                            "description": "Display name for a newly registered folder (default: basename of folder_path)"
                        },
                        "create_folder_if_missing": {
                            "type": "boolean",
                            "description": "When folder_path is given: create directory on disk if missing (default false)"
                        },
                        "context": {
                            "type": "string",
                            "description": "Project context / instructions"
                        },
                        "worker_count": {
                            "type": "integer",
                            "description": "Concurrent workers (default 1)"
                        }
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "pause_project".into(),
                description: "Pause a project; no new work is scheduled.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_id": {
                            "type": "string",
                            "description": "Project ID"
                        }
                    },
                    "required": ["project_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "resume_project".into(),
                description: "Resume a paused project; scheduling restarts.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_id": {
                            "type": "string",
                            "description": "Project ID"
                        }
                    },
                    "required": ["project_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "delete_project".into(),
                description: "Delete a project PERMANENTLY. Cascades: removes all cards, worker sessions, and their events.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "project_id": {
                            "type": "string",
                            "description": "Project ID"
                        }
                    },
                    "required": ["project_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "delete_card".into(),
                description: "Delete a card permanently.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card_id": {
                            "type": "string",
                            "description": "Card ID"
                        }
                    },
                    "required": ["card_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "move_card_to_done".into(),
                description: "Move a card to the done step.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card_id": {
                            "type": "string",
                            "description": "Card ID"
                        }
                    },
                    "required": ["card_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "move_card_to_wont_do".into(),
                description: "Move a card to won't-do, optionally with a reason.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card_id": {
                            "type": "string",
                            "description": "Card ID"
                        },
                        "reason": {
                            "type": "string",
                            "description": "Reason the card won't be done"
                        }
                    },
                    "required": ["card_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "notify_workers".into(),
                description: "Broadcast to all other running workers in the project (file changes, shared state, coordination). Delivered before their next action.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "message": {
                            "type": "string",
                            "description": "Message to broadcast (e.g. 'Modified src/auth/mod.rs — added JWT middleware')"
                        },
                        "files_changed": {
                            "type": "array",
                            "description": "File paths modified/created/deleted",
                            "items": { "type": "string" }
                        }
                    },
                    "required": ["message"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "fetch_url".into(),
                description: "Fetch a URL via peckboard's server — bypasses bot protection; use when WebFetch is 403/blocked. Returns page text.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "url": {
                            "type": "string",
                            "description": "URL to fetch"
                        },
                        "max_length": {
                            "type": "integer",
                            "description": "Max response length in chars (default 10000)"
                        }
                    },
                    "required": ["url"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_models".into(),
                description: "List AI models across all providers (incl. plugins) — the valid model IDs for card/project config.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "share_finding".into(),
                description: "Share a finding with all running workers — anything valuable: research, data patterns, bugs, decisions, constraints. Broadcasts the summary; workers can fetch full detail and ask follow-ups.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "summary": { "type": "string", "description": "Brief summary (broadcast to all workers)" },
                        "detail": { "type": "string", "description": "Full detail (available on request via get_finding_details)" },
                        "tags": { "type": "array", "items": { "type": "string" }, "description": "Optional tags for categorization" }
                    },
                    "required": ["summary", "detail"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "get_finding_details".into(),
                description: "Get the full detail of a finding shared by another worker.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "finding_id": { "type": "string", "description": "Finding event ID" }
                    },
                    "required": ["finding_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "send_worker_message".into(),
                description: "Direct-message another worker session; queued, delivered on their next turn. Good for finding follow-ups.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "target_session_id": { "type": "string", "description": "Target worker's session ID" },
                        "message": { "type": "string", "description": "Message text" }
                    },
                    "required": ["target_session_id", "message"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_project_reports".into(),
                description: "List reports written by workers in this project (titles, dates, paths).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "read_report".into(),
                description: "Read a report's full content by folder and file.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "folder": { "type": "string", "description": "Report folder (e.g. 2026-06-07)" },
                        "file": { "type": "string", "description": "Report filename (e.g. my-report.md)" }
                    },
                    "required": ["folder", "file"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "read_worker_session".into(),
                description: "Read the recent event tail of another same-scope session — see what a worker did and its tool calls. For specific events (errors, a keyword) without the whole transcript, use search_sessions. A session outside your scope reads as not found; reach those with the session-control tool read_session, which asks the user for approval.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string", "description": "Session ID to read" },
                        "last_n": { "type": "integer", "description": "Recent events to return (default 50, max 200)" }
                    },
                    "required": ["session_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "spawn_subagent".into(),
                description: "Spawn a subagent: a child session (works on every provider) that runs the given task in the background and posts its final message back into THIS session automatically when it finishes. Use it to split large tasks and run independent parts in parallel (max 25 in flight). Pick the child's model deliberately (model routing rules apply) and a task-matched system_prompt_name. Subagents cannot spawn subagents. Results arrive on their own — do not poll; peek with read_worker_session if needed.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Short label for the subagent (its session shows as \"sub: <name>\")." },
                        "prompt": { "type": "string", "description": "The task. Make it self-contained: the child shares your project folder but not your conversation." },
                        "model": { "type": "string", "description": "Model id for the child (see list_models). Default: your model." },
                        "effort": { "type": "string", "description": "Effort level for the child. Default: your effort." },
                        "system_prompt_name": { "type": "string", "description": "Library prompt matching the work (see list_system_prompts: research / implement / review / debug / docs …)." }
                    },
                    "required": ["name", "prompt"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "upgrade_plugin".into(),
                description: "Install/upgrade a Peckboard plugin from the registry by id (e.g. \"common-tools\"): downloads the registry version, verifies checksum, swaps it in. If the hook set changed, stays pending until an operator re-approves.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "plugin_id": { "type": "string", "description": "Registry plugin id (e.g. \"common-tools\")." },
                        "repository": { "type": "string", "description": "Optional registry.json URL to limit to one repository." }
                    },
                    "required": ["plugin_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "set_session_system_prompt".into(),
                description: "Set (or clear) another session's system prompt. FULLY REPLACES the standing prompt; takes effect on its next agent run. Omit / pass null to clear to the default. Works on any reachable session (same folder, or same project for worker tokens).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string", "description": "Session whose prompt to edit." },
                        "system_prompt": { "type": "string", "description": "Full prompt text. Omit or pass null to clear to the default." },
                        "name": { "type": "string", "description": "Name of a saved prompt from the system-prompt library to apply instead of raw text (use list_system_prompts to see options). Ignored when system_prompt is given." }
                    },
                    "required": ["session_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_system_prompts".into(),
                description: "List the named system prompts in the library (name + a one-line summary of each). Use a name with set_session_system_prompt or switch_session_model to steer a session toward a kind of work (implement / research / debug / review / docs / …).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "get_model_guidance".into(),
                description: "Cost-aware auto-switch guidance for THIS session: your current model + tier, the cheaper same-provider+account candidates you may downgrade to, the account's plan-usage snapshot with a recommendation, the named system prompts, and how many switches you've used. Call it after writing your implementation plan to decide whether a cheaper model can handle the work.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "switch_session_model".into(),
                description: "Switch THIS session to another model of the SAME provider+account (from get_model_guidance's candidates). Downgrade when the plan is simple enough for the cheaper model to implement without problems; you may also switch UP if the cheap model hits a wall. Requires a `rationale`. Optionally apply a focusing `system_prompt_name` from the library. Set `compact: true` when switching UP after finishing the work: instead of a plain resume, the outgoing model writes a summary and the incoming model resumes on a compacted context (use it with a `review` system_prompt_name so the stronger model reviews the work). Takes effect when the session resumes on the new model — wrap up your turn after calling it. Capped per session.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "model": { "type": "string", "description": "Target model id (provider:model[@account]), same provider+account as now." },
                        "rationale": { "type": "string", "description": "Why this switch is safe/needed (recorded in the event log and the report)." },
                        "system_prompt_name": { "type": "string", "description": "Optional: a named library prompt matching the work type (implement/research/debug/review/docs)." },
                        "compact": { "type": "boolean", "description": "Optional (default false). If true, compact before switching: the outgoing model writes a summary and the new model resumes on that compacted context instead of the full transcript. Use when upgrading back for a review after the work is done." }
                    },
                    "required": ["model", "rationale"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_sessions".into(),
                description: "List every readable session (chat/worker/expert) — folder-wide for chat sessions, project-wide inside a project. Entries: session_id, name, kind, last activity.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "search_sessions".into(),
                description: "Search session event history WITHOUT reading whole transcripts — keyword grep, errors-only, or event-kind filter. Any session kind; omit session_id to search all readable sessions at once. Returns matching events tagged with session_id/session_name. At least one of query, errors_only, kinds required. list_sessions finds ids; read_worker_session gives a full tail.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string", "description": "Session to search. Omit to search all readable sessions." },
                        "query": { "type": "string", "description": "Case-insensitive substring over event text, tool names, inputs, error messages." },
                        "errors_only": { "type": "boolean", "description": "Only error/failure events: 'error' events, failed tool calls, crashed runs (default false)." },
                        "kinds": { "type": "array", "items": { "type": "string" }, "description": "Restrict to these event kinds, e.g. [\"agent-tool-end\", \"agent-text\"]." },
                        "limit": { "type": "integer", "description": "Max matches (default 50, max 200)." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_worker_sessions".into(),
                description: "List project worker sessions with card titles and status — find sessions to read or message.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_repeating_tasks".into(),
                description: "List repeating tasks in this session's folder (non-project sessions only). Each has a schedule + prompt that fires a fresh session per tick.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "create_repeating_task".into(),
                description: "Create a repeating task in this session's folder (non-project sessions only). Schedule: interval ({\"minutes\": N}), daily ({\"hour\": H, \"minute\": M}), weekly ({\"weekday\": 0-6 Mon=0, \"hour\": H, \"minute\": M}), monthly ({\"day\": 1-31, \"hour\": H, \"minute\": M}), once ({\"at\": \"YYYY-MM-DDTHH:MM\"} local wall-clock; fires once, then disables itself). Times are in `timezone` (default: the server's local zone).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Display name" },
                        "description": { "type": "string", "description": "Informational description (optional)" },
                        "prompt": { "type": "string", "description": "Prompt sent on each run (to the new session, or to the Assistant for target assistant)" },
                        "schedule_kind": { "type": "string", "enum": ["interval", "daily", "weekly", "monthly", "once"] },
                        "schedule_value": { "type": "object", "description": "Schedule parameters per kind" },
                        "model": { "type": "string", "description": "Override model id (optional)" },
                        "effort": { "type": "string", "description": "Override effort level (optional)" },
                        "enabled": { "type": "boolean", "description": "Whether the schedule fires (default true)" },
                        "timezone": { "type": "string", "description": "IANA zone name, e.g. Europe/Berlin (default: the server's local zone)" },
                        "target": { "type": "string", "enum": ["session", "assistant"], "description": "Where each run happens: a fresh session (default), or the Assistant, which performs the prompt itself and speaks the result (default when the caller is the Assistant; only the Assistant may set it)" }
                    },
                    "required": ["name", "prompt", "schedule_kind", "schedule_value"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "update_repeating_task".into(),
                description: "Edit a repeating task (non-project sessions only). Pass only fields to change.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" },
                        "name": { "type": "string" },
                        "description": { "type": "string" },
                        "prompt": { "type": "string" },
                        "schedule_kind": { "type": "string", "enum": ["interval", "daily", "weekly", "monthly", "once"] },
                        "schedule_value": { "type": "object" },
                        "model": { "type": ["string", "null"] },
                        "effort": { "type": ["string", "null"] },
                        "enabled": { "type": "boolean" },
                        "timezone": { "type": ["string", "null"], "description": "IANA zone name for the schedule's wall-clock times; null = UTC" },
                        "target": { "type": "string", "enum": ["session", "assistant"], "description": "Where each run happens: a fresh session, or the Assistant (only the Assistant itself may set or edit assistant tasks)" }
                    },
                    "required": ["task_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "delete_repeating_task".into(),
                description: "Delete a repeating task (non-project sessions only). Spawned sessions are preserved but detached.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string" }
                    },
                    "required": ["task_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "math".into(),
                description: "Evaluate an arithmetic expression; returns the number. Supports + - * / %, ^/** (power), parentheses, unary minus, pi/e/tau, and abs, sqrt, sin, cos, tan, asin, acos, atan, ln, log/log10, log2, exp, floor, ceil, round, sign, min, max, pow.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "expression": {
                                                    "type": "string",
                                                    "description": "Expression, e.g. \"sqrt(2) * (3 + 4)^2\"."
                                    }
                    },
                    "required": [
                                    "expression"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "search_web".into(),
                description: "Search the public web (DuckDuckGo); returns top results as {title, url, snippet}. Use when you lack a URL, then fetch_web/parse_web a result url. Ranked results only — does NOT fetch pages.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "query": {
                                                    "type": "string",
                                                    "description": "Search query."
                                    },
                                    "max_results": {
                                                    "type": "integer",
                                                    "description": "Result count (default 10, max 25)."
                                    }
                    },
                    "required": [
                                    "query"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "fetch_web".into(),
                description: "Fetch a public http(s) URL (GET/HEAD) and STORE the body — returns a compact reference + short preview, not the whole page. Private/loopback hosts blocked; redirects not followed (Location surfaced as redirect_location). Read parts via web_get_part with the reference.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "url": {
                                                    "type": "string",
                                                    "description": "Absolute http(s) URL to fetch."
                                    },
                                    "method": {
                                                    "type": "string",
                                                    "enum": [
                                                                    "GET",
                                                                    "HEAD"
                                                    ],
                                                    "description": "HTTP method (default GET)."
                                    },
                                    "headers": {
                                                    "type": "object",
                                                    "description": "Optional extra request headers (string→string).",
                                                    "additionalProperties": {
                                                                    "type": "string"
                                                    }
                                    }
                    },
                    "required": [
                                    "url"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "web_get_part".into(),
                description: "Read part of a page stored by fetch_web/parse_web, by reference. Modes: 'info' (url, status, content_type, title, length, line_count), 'lines' (start_line + line_count), 'slice' (offset + length chars), 'search' (query → matching line numbers + snippets).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "reference": {
                                                    "type": "string",
                                                    "description": "Reference id returned by fetch_web/parse_web."
                                    },
                                    "mode": {
                                                    "type": "string",
                                                    "enum": [
                                                                    "info",
                                                                    "lines",
                                                                    "slice",
                                                                    "search"
                                                    ],
                                                    "description": "What to return (default info)."
                                    },
                                    "start_line": {
                                                    "type": "integer",
                                                    "description": "lines mode: 1-based first line."
                                    },
                                    "line_count": {
                                                    "type": "integer",
                                                    "description": "lines mode: how many lines (default 100)."
                                    },
                                    "offset": {
                                                    "type": "integer",
                                                    "description": "slice mode: 0-based character offset."
                                    },
                                    "length": {
                                                    "type": "integer",
                                                    "description": "slice mode: number of characters (default 4000)."
                                    },
                                    "query": {
                                                    "type": "string",
                                                    "description": "search mode: substring to find."
                                    },
                                    "case_insensitive": {
                                                    "type": "boolean",
                                                    "description": "search mode: case-insensitive (default true)."
                                    },
                                    "max_matches": {
                                                    "type": "integer",
                                                    "description": "search mode: cap on matches (default 30)."
                                    }
                    },
                    "required": [
                                    "reference"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "parse_web".into(),
                description: "Convert HTML to readable text; extract title, headings, links. Pass `url` (fetched now) or `reference` from a prior fetch_web. Returns structure inline + a text_reference readable via web_get_part.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "url": {
                                                    "type": "string",
                                                    "description": "Absolute http(s) URL to fetch and parse."
                                    },
                                    "reference": {
                                                    "type": "string",
                                                    "description": "Reference of an already-fetched page to parse instead of fetching."
                                    }
                    },
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "search_files".into(),
                description: "Search project-folder file contents for a literal string or regex; returns matching paths, line numbers, line text. Build/vendor/hidden dirs skipped.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "query": {
                                                    "type": "string",
                                                    "description": "Text or regex to search for."
                                    },
                                    "regex": {
                                                    "type": "boolean",
                                                    "description": "Treat query as regex (default false = literal)."
                                    },
                                    "case_insensitive": {
                                                    "type": "boolean",
                                                    "description": "Case-insensitive match (default false)."
                                    },
                                    "path_contains": {
                                                    "type": "string",
                                                    "description": "Only search files whose path contains this substring."
                                    },
                                    "max_results": {
                                                    "type": "integer",
                                                    "description": "Cap on returned matches (default 200)."
                                    }
                    },
                    "required": [
                                    "query"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "list_files".into(),
                description: "List project-folder files (relative path + byte size); optional path-substring filter.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "path_contains": {
                                                    "type": "string",
                                                    "description": "Only list files whose path contains this substring."
                                    },
                                    "max": {
                                                    "type": "integer",
                                                    "description": "Cap on returned files (default 1000)."
                                    }
                    },
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "read_file".into(),
                description: "Read a UTF-8 file in the project folder. Targeted reads ENFORCED: whole-file only ≤400 lines, windows (start_line + line_count) ≤600 lines — larger reads are rejected; locate the range first with file_outline / read_symbol / search_files. Returns the content `hash` — keep it for edit_file's original_hash. Path project-relative, inside the folder.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "path": {
                                                    "type": "string",
                                                    "description": "Project-relative file path."
                                    },
                                    "start_line": {
                                                    "type": "integer",
                                                    "description": "1-based first line of an optional window."
                                    },
                                    "line_count": {
                                                    "type": "integer",
                                                    "description": "Number of lines to return from start_line (default 200, max 600)."
                                    }
                    },
                    "required": [
                                    "path"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "write_file".into(),
                description: "Write (or append) a UTF-8 file in the project folder. For CREATING files or full rewrites — to modify existing, prefer edit_file (targeted, hash-guarded). Overwrites by default; append=true appends. Parent dirs created unless create_dirs=false. Returns `hash` for edit_file. Path project-relative, inside the folder.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "path": {
                                                    "type": "string",
                                                    "description": "Project-relative file path to write."
                                    },
                                    "content": {
                                                    "type": "string",
                                                    "description": "The full text to write (or to append when append=true)."
                                    },
                                    "append": {
                                                    "type": "boolean",
                                                    "description": "Append to the file instead of overwriting (default false)."
                                    },
                                    "create_dirs": {
                                                    "type": "boolean",
                                                    "description": "Create missing parent directories (default true)."
                                    }
                    },
                    "required": [
                                    "path",
                                    "content"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "edit_file".into(),
                description: "Modify an existing UTF-8 file with targeted insert/update/delete ops instead of rewriting. Hash-guarded: pass the `hash` from read_file/file_outline/read_symbol/write_file/a prior edit_file as original_hash — on mismatch the edit is rejected and the current hash reported (re-read and retry). Line/column numbers are 1-based and address the file BEFORE this call's edits (ranges must not overlap). Omit columns for whole-line ops; give columns for within-line edits (chars; end_column exclusive). Returns the new `hash` for your next edit.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "path": {
                                                    "type": "string",
                                                    "description": "Project-relative path of an existing file."
                                    },
                                    "original_hash": {
                                                    "type": "string",
                                                    "description": "Content hash as last read; proves you're editing the expected version."
                                    },
                                    "edits": {
                                                    "type": "array",
                                                    "description": "Ops to apply, each addressed against the original file.",
                                                    "items": {
                                                                    "type": "object",
                                                                    "properties": {
                                                                                    "op": {
                                                                                                    "type": "string",
                                                                                                    "enum": [
                                                                                                                    "insert",
                                                                                                                    "update",
                                                                                                                    "delete"
                                                                                                    ],
                                                                                                    "description": "What to do."
                                                                                    },
                                                                                    "line": {
                                                                                                    "type": "integer",
                                                                                                    "description": "insert: target line. Without `column`, `text` becomes new line(s) BEFORE this line (total_lines+1 appends at EOF). With `column`, inserted inside the line at that character position."
                                                                                    },
                                                                                    "column": {
                                                                                                    "type": "integer",
                                                                                                    "description": "insert only: 1-based character position within `line`."
                                                                                    },
                                                                                    "start_line": {
                                                                                                    "type": "integer",
                                                                                                    "description": "update/delete: first line of the range."
                                                                                    },
                                                                                    "start_column": {
                                                                                                    "type": "integer",
                                                                                                    "description": "update/delete: optional 1-based start character (inclusive). Provide both columns or neither."
                                                                                    },
                                                                                    "end_line": {
                                                                                                    "type": "integer",
                                                                                                    "description": "update/delete: last line of the range (inclusive in whole-line mode)."
                                                                                    },
                                                                                    "end_column": {
                                                                                                    "type": "integer",
                                                                                                    "description": "update/delete: optional 1-based end character (exclusive)."
                                                                                    },
                                                                                    "text": {
                                                                                                    "type": "string",
                                                                                                    "description": "insert/update: the new text. Whole-line mode replaces whole lines; multi-line ok."
                                                                                    }
                                                                    },
                                                                    "required": [
                                                                                    "op"
                                                                    ],
                                                                    "additionalProperties": false
                                                    }
                                    }
                    },
                    "required": [
                                    "path",
                                    "original_hash",
                                    "edits"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "file_outline".into(),
                description: "Deterministically parse a source file (no AI) and list its symbols — functions, classes, methods, types — with kind, enclosing parent, 1-based start/end lines, signature, plus the file's `hash`. Supports Rust, TS/JS, Python, Go, Java/Kotlin, C/C++ (by extension). Use FIRST to locate what you need, then read_symbol or a read_file window — don't read whole files.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "path": {
                                                    "type": "string",
                                                    "description": "Project-relative path of the source file."
                                    },
                                    "name_contains": {
                                                    "type": "string",
                                                    "description": "Only list symbols whose name contains this substring (case-insensitive)."
                                    },
                                    "max": {
                                                    "type": "integer",
                                                    "description": "Cap on returned symbols (default 200, max 1000)."
                                    }
                    },
                    "required": [
                                    "path"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "read_symbol".into(),
                description: "Read one named function/class/method from a file (languages as in file_outline); returns content, start/end lines, and the file's `hash` — ready for edit_file. Exact-name match; disambiguate duplicates with `kind` and/or `parent` (enclosing class/impl, or Go receiver type).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "path": {
                                                    "type": "string",
                                                    "description": "Project-relative path of the source file."
                                    },
                                    "name": {
                                                    "type": "string",
                                                    "description": "Exact symbol name, e.g. \"handle_invoke\" or \"Repo\"."
                                    },
                                    "kind": {
                                                    "type": "string",
                                                    "description": "Optional filter, e.g. fn/function/method/class/struct/impl/trait."
                                    },
                                    "parent": {
                                                    "type": "string",
                                                    "description": "Optional filter: name of the enclosing container (class, impl, module) or a Go receiver type."
                                    }
                    },
                    "required": [
                                    "path",
                                    "name"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "git".into(),
                description: "Run a READ-ONLY git subcommand in the project folder; returns exit_code, stdout, stderr. Allowed: status, log, diff, show, branch, blame, ls-files, ls-tree, rev-parse, rev-list, describe, shortlog, tag, remote, for-each-ref, cat-file, name-rev, symbolic-ref, whatchanged, reflog. Mutating commands rejected. Args must stay inside the project folder: absolute/`..` paths and jail-escaping flags (--no-index, --output, --git-dir, --work-tree, …) are rejected.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "subcommand": {
                                                    "type": "string",
                                                    "description": "Subcommand, e.g. \"log\" or \"diff\"."
                                    },
                                    "args": {
                                                    "type": "array",
                                                    "items": {
                                                                    "type": "string"
                                                    },
                                                    "description": "argv after the subcommand, e.g. [\"--oneline\", \"-n\", \"10\"]."
                                    },
                                    "reason": {
                                                    "type": "string",
                                                    "description": "One short sentence, shown to the user in the chat: why you are running this git command."
                                    },
                                    "timeout_secs": {
                                                    "type": "integer",
                                                    "description": "Optional timeout (default 120, max 600)."
                                    }
                    },
                    "required": [
                                    "subcommand",
                                    "reason"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "run_command".into(),
                description: "Run an arbitrary command in the project folder. Worker sessions run commands immediately, no approval needed (exec is always scoped to the project folder). Chat sessions are gated by USER APPROVAL: allowlisted or 'always'-approved programs run immediately; otherwise returns status 'awaiting_approval' while the user picks Approve once / Approve always / Deny \u{2014} their answer resumes the session, then re-call run_command with the SAME command. Args are argv (no shell); cwd = project folder; output capped. A call returns within ~50s: a command still running then is handed off as a background task (status 'running' + task_id; its exit is reported to you automatically \u{2014} never sleep-poll it). For anything long (builds, test suites, waiting on CI) prefer run_background directly. A process you background inside a shell (`x &`) keeps running but its output is dropped \u{2014} redirect it to a file. Commands receive the configured environment variables, but secret values are masked as ******** in the returned output \u{2014} work with secrets by passing them along to programs, not by reading them. ALWAYS pass `reason` \u{2014} one short sentence, shown to the user in the chat, explaining why you are running this command.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "command": {
                                                    "type": "string",
                                                    "description": "Bare executable name (no path, no shell), e.g. \"rg\"."
                                    },
                                    "args": {
                                                    "type": "array",
                                                    "items": {
                                                                    "type": "string"
                                                    },
                                                    "description": "argv after the command, e.g. [\"-n\", \"TODO\", \"src\"]."
                                    },
                                    "reason": {
                                                    "type": "string",
                                                    "description": "One short sentence, shown to the user in the chat: why you are running this command."
                                    },
                                    "timeout_secs": {
                                                    "type": "integer",
                                                    "description": "Optional timeout (default 120, max 600). A call blocks at most 50s: a command still running then continues as a background task (result has status 'running' + task_id) and you are notified automatically when it exits."
                                    }
                    },
                    "required": [
                                    "command",
                                    "reason"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "run_background".into(),
                description: "Start a long-running command (build, test suite, dev server, watcher) as a peckboard-managed background task and return IMMEDIATELY with {task_id, pid, log_path}. PREFER THIS over Bash run_in_background, `nohup`, `&`, or sleep-polling for anything that takes more than a minute or two. When the process exits (success, nonzero exit, timeout, or stop) you are notified AUTOMATICALLY in this session with its status and last output lines \u{2014} even if you are idle, a new turn starts \u{2014} so do NOT poll or wait for it: continue with other work or end your turn. Approval works exactly like run_command (workers and bypass run immediately; chats may get 'awaiting_approval' \u{2014} re-call with the SAME command after the user answers). Args are argv (no shell); cwd = project folder; configured env vars are injected and secrets are masked in captured output. Use background_status to peek at output, stop_background to stop it, list_background to see this session's tasks. ALWAYS pass `reason`.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "Bare executable name (no path, no shell), e.g. \"cargo\"."
                        },
                        "args": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "argv after the command, e.g. [\"test\", \"--release\"]."
                        },
                        "label": {
                            "type": "string",
                            "description": "Short human-readable name shown in the UI and in the completion report (defaults to the command line)."
                        },
                        "reason": {
                            "type": "string",
                            "description": "One short sentence, shown to the user in the chat: why you are running this command."
                        },
                        "timeout_secs": {
                            "type": "integer",
                            "description": "Kill the task (reported as TIMED OUT) after this many seconds. Default and max 86400 (24h)."
                        }
                    },
                    "required": ["command", "reason"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "background_status".into(),
                description: "Status and recent output of one of this session's background tasks (started with run_background). You do NOT need this to learn when a task finishes \u{2014} that report arrives automatically; use it to peek at progress or read more output after the report.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string", "description": "The task_id returned by run_background." },
                        "lines": { "type": "integer", "description": "How many trailing output lines to return (default 40, max 2000)." }
                    },
                    "required": ["task_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_background".into(),
                description: "List this session's background tasks (running and recently finished) with their status, exit code, and log path.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "stop_background".into(),
                description: "Stop one of this session's running background tasks: SIGTERM to its whole process group, SIGKILL after 5s. The STOPPED report still arrives automatically.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "task_id": { "type": "string", "description": "The task_id returned by run_background." }
                    },
                    "required": ["task_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "run_tests".into(),
                description: "Run the project's test suite; returns exit_code, passed, stdout, stderr. runner=auto (default) detects from markers: Cargo.toml→cargo, package.json→npm, go.mod→go, pyproject/pytest→pytest, pom.xml→maven, build.gradle→gradle, Gemfile→rspec, composer.json→phpunit. Pass `args` for extras (e.g. a test filter).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                                    "runner": {
                                                    "type": "string",
                                                    "enum": [
                                                                    "auto",
                                                                    "cargo",
                                                                    "npm",
                                                                    "pnpm",
                                                                    "yarn",
                                                                    "pytest",
                                                                    "go",
                                                                    "gradle",
                                                                    "maven",
                                                                    "rspec",
                                                                    "phpunit",
                                                                    "dotnet"
                                                    ],
                                                    "description": "Which runner to use (default auto)."
                                    },
                                    "args": {
                                                    "type": "array",
                                                    "items": {
                                                                    "type": "string"
                                                    },
                                                    "description": "Extra arguments forwarded to the runner."
                                    },
                                    "reason": {
                                                    "type": "string",
                                                    "description": "One short sentence, shown to the user in the chat: why you are running the tests."
                                    },
                                    "timeout_secs": {
                                                    "type": "integer",
                                                    "description": "Optional timeout (default 300, max 600)."
                                    }
                    },
                    "required": [
                                    "reason"
                    ],
                    "additionalProperties": false
    }),
            },
            McpToolDef {
                name: "browser_open".into(),
                description: "Open URL in the managed headless browser for web testing. Returns page_id + compressed page outline (~91% smaller than DOM; elements carry ref=eN handles for browser_act). Viewport defaults to 1280x720; pass width/height to load at another size — e.g. width=375, height=812 for a phone-width check (CSS @media queries apply). First call may take a minute (server + browser spin-up).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "URL to open." },
                        "name": { "type": "string", "description": "Short page label." },
                        "width": { "type": "integer", "minimum": 240, "maximum": 3840, "description": "Viewport width in CSS px (default 1280; 375 for a phone)." },
                        "height": { "type": "integer", "minimum": 240, "maximum": 2160, "description": "Viewport height in CSS px (default 720; 812 for a phone)." }
                    },
                    "required": ["url"]
                }),
            },
            McpToolDef {
                name: "browser_outline".into(),
                description: "Compressed structure of an open page (list-folded, ref=eN handles). Call after actions that change the page. Prefer browser_find for locating specific content.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "page_id": { "type": "string", "description": "From browser_open." }
                    },
                    "required": ["page_id"]
                }),
            },
            McpToolDef {
                name: "browser_find".into(),
                description: "Regex-search the page snapshot (ripgrep) instead of reading the whole outline — returns matching lines with their ref=eN handles.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "page_id": { "type": "string", "description": "From browser_open." },
                        "pattern": { "type": "string", "description": "Regex (alternatives OK: `login|sign in`)." },
                        "ignore_case": { "type": "boolean", "description": "Default true." },
                        "line_limit": { "type": "integer", "description": "Max result lines (default 50, max 100)." }
                    },
                    "required": ["page_id", "pattern"]
                }),
            },
            McpToolDef {
                name: "browser_act".into(),
                description: "Interact with an open page. action: click|type|fill|select|hover|press_key|upload|navigate|back|forward|scroll_top|scroll_bottom|wait_selector|wait_ms|dialog|viewport. Element actions take `ref` (eN from outline/find); type/fill/select/press_key/navigate/wait_selector put their argument in `text`; multi-select uses `values`, upload uses `files`; viewport resizes the page to `width`/`height` (CSS px). Set outline=true to get the fresh page structure in the same call.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "page_id": { "type": "string", "description": "From browser_open." },
                        "action": { "type": "string", "description": "One of the actions above." },
                        "ref": { "type": "string", "description": "Element handle, e.g. e12." },
                        "text": { "type": "string", "description": "Text/value/key/url/selector for the action." },
                        "values": { "type": "array", "items": { "type": "string" }, "description": "select: multiple option values." },
                        "files": { "type": "array", "items": { "type": "string" }, "description": "upload: file paths." },
                        "timeout_ms": { "type": "integer", "description": "wait_ms duration (max 30000)." },
                        "accept": { "type": "boolean", "description": "dialog: accept or dismiss (default true)." },
                        "width": { "type": "integer", "minimum": 240, "maximum": 3840, "description": "viewport: width in CSS px." },
                        "height": { "type": "integer", "minimum": 240, "maximum": 2160, "description": "viewport: height in CSS px." },
                        "outline": { "type": "boolean", "description": "Also return the post-action outline (default false; costs ~2k tokens)." }
                    },
                    "required": ["page_id", "action"]
                }),
            },
            McpToolDef {
                name: "browser_screenshot".into(),
                description: "Screenshot an open page (PNG, returned as image). Viewport by default; full_page=true for the whole page.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "page_id": { "type": "string", "description": "From browser_open." },
                        "full_page": { "type": "boolean", "description": "Default false." }
                    },
                    "required": ["page_id"]
                }),
            },
            McpToolDef {
                name: "browser_pages".into(),
                description: "List open browser pages (id, name, url, title).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {}
                }),
            },
            McpToolDef {
                name: "browser_close".into(),
                description: "Close an open browser page when done testing.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "page_id": { "type": "string", "description": "From browser_open." }
                    },
                    "required": ["page_id"]
                }),
            },
            McpToolDef {
                name: "list_variables".into(),
                description: "List agent variables visible to this session: globals plus this folder's, a folder variable shadowing a global one with the same name. Full values included — agent variables are shared, non-secret state managed by agents (set_variable / delete_variable) and users (Settings → Agent Variables).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "set_variable".into(),
                description: "Create or update an agent variable (upsert by name within a scope). scope 'folder' (default) = this session's folder; 'global' = shared across all folders. A folder variable shadows a global one with the same name. Values are plain text visible to users and other agents — NEVER store secrets here (Settings → Environment Variables is for secrets).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Variable name, ^[A-Za-z_][A-Za-z0-9_]*$, max 128 chars." },
                        "value": { "type": "string", "description": "Value to store (max 32 KB)." },
                        "scope": { "type": "string", "enum": ["folder", "global"], "description": "Where to write: 'folder' (default) = this session's folder, 'global' = all folders." }
                    },
                    "required": ["name", "value"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "delete_variable".into(),
                description: "Delete an agent variable by name from a scope: 'folder' (default) = this session's folder, 'global' = the shared global scope.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "Variable name to delete." },
                        "scope": { "type": "string", "enum": ["folder", "global"], "description": "Scope to delete from (default 'folder')." }
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_list".into(),
                description: "List YOUR enrolled remote-control devices (peckboard-agent daemons) with live state: online, in-flight request count, platform, status, last seen, and lock state (locked, locked_by_you, lock_expires_in_secs). Use the returned device_id with the other remote_agent_* tools — take remote_agent_lock on it first.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_lock".into(),
                description: "Take exclusive control of a remote device for THIS session. Required before any other remote_agent_* call on that device (echo/run/server/screenshot/mouse/keyboard) — calls without the lock are rejected. Only one session can hold a device's lock; others are refused until it expires or is released. A lock lasts 30s, and every call you make on the device tops it up to at least 15s remaining; calling remote_agent_lock again while holding it does the same. Release it with remote_agent_unlock when done.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Device to lock (see remote_agent_list)." }
                    },
                    "required": ["device_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_unlock".into(),
                description: "Release this session's lock on a remote device so another session can take control. Fails if this session doesn't hold the lock.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Device to unlock." }
                    },
                    "required": ["device_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_echo".into(),
                description: "Connectivity probe: send a message to a remote device's daemon and get it echoed back. Proves the full session→server→device→result loop without touching the machine. Start here when a device misbehaves.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Target device (see remote_agent_list). This session must hold its lock (remote_agent_lock)." },
                        "message": { "type": "string", "description": "Text for the daemon to echo back." }
                    },
                    "required": ["device_id", "message"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_run".into(),
                description: "Run a shell command on a remote device via its peckboard-agent daemon. The daemon enforces its own per-capability allow/deny config and kill-switch; a refusal comes back as a tool error. Returns stdout/stderr/exit code.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Target device (see remote_agent_list). This session must hold its lock (remote_agent_lock)." },
                        "command": { "type": "string", "description": "Command line to execute." },
                        "cwd": { "type": "string", "description": "Working directory (daemon default if omitted)." },
                        "timeout_secs": { "type": "integer", "description": "Deadline in seconds, 1–600 (default 120)." }
                    },
                    "required": ["device_id", "command"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_server".into(),
                description: "Manage a long-running server process on a remote device: start / stop / restart / logs / health. The daemon maps 'server' names to its locally configured process definitions.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Target device (see remote_agent_list). This session must hold its lock (remote_agent_lock)." },
                        "action": { "type": "string", "enum": ["start", "stop", "restart", "logs", "health"], "description": "What to do." },
                        "server": { "type": "string", "description": "Which configured server to act on." },
                        "lines": { "type": "integer", "description": "logs: how many trailing lines (daemon default if omitted)." }
                    },
                    "required": ["device_id", "action"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_screenshot".into(),
                description: "Capture the remote device's screen or a single app window (returned as an image). Multi-monitor: call once with list=true to get the monitor table (with each monitor's x/y offset), then pass 'monitor'. One app: call with list_windows=true to get every window's app_name, title, window_id and absolute screen bounds, then pass window_id (or app / title substrings) to capture just that window. A window capture's result carries window.x/y/scale: image pixel (px, py) is at screen (x + px/scale, y + py/scale) — or pass the same window_id to remote_agent_mouse and use image pixels directly. The daemon shows a visible 'being controlled' indicator while serving these.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Target device (see remote_agent_list). This session must hold its lock (remote_agent_lock)." },
                        "monitor": { "type": "integer", "description": "Monitor index from list mode (default: the primary display). Not combinable with a window target." },
                        "list": { "type": "boolean", "description": "true = return the monitor table (index, name, size, x, y, scale_factor, is_primary) instead of capturing." },
                        "list_windows": { "type": "boolean", "description": "true = return the window table (window_id, app_name, title, x, y, width, height, is_focused, is_minimized) instead of capturing." },
                        "window_id": { "type": "integer", "description": "Capture exactly this window (from list_windows)." },
                        "app": { "type": "string", "description": "Capture the window whose app name contains this (case-insensitive); the focused match wins." },
                        "title": { "type": "string", "description": "Capture the window whose title contains this (case-insensitive); combinable with app." }
                    },
                    "required": ["device_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_mouse".into(),
                description: "Control the remote device's mouse: move, click, drag, scroll. Coordinates are absolute screen pixels — or, when window_id / app / title is given, pixels within that window's screenshot (from remote_agent_screenshot with the same target); the agent maps them onto the window's current on-screen position and refuses points outside it. The daemon may refuse if the user disabled the mouse capability locally.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Target device (see remote_agent_list). This session must hold its lock (remote_agent_lock)." },
                        "action": { "type": "string", "enum": ["move", "click", "drag", "scroll"], "description": "What to do." },
                        "x": { "type": "integer", "description": "Target X (move/click/drag end)." },
                        "y": { "type": "integer", "description": "Target Y (move/click/drag end)." },
                        "from_x": { "type": "integer", "description": "drag: start X." },
                        "from_y": { "type": "integer", "description": "drag: start Y." },
                        "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "click/drag button (default left)." },
                        "delta_x": { "type": "integer", "description": "scroll: horizontal amount." },
                        "delta_y": { "type": "integer", "description": "scroll: vertical amount." },
                        "window_id": { "type": "integer", "description": "Make x/y (and from_x/from_y) relative to this window (from remote_agent_screenshot list_windows). Not valid for scroll." },
                        "app": { "type": "string", "description": "Like window_id, but pick the window whose app name contains this (case-insensitive)." },
                        "title": { "type": "string", "description": "Like window_id, but pick the window whose title contains this; combinable with app." }
                    },
                    "required": ["device_id", "action"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remote_agent_keyboard".into(),
                description: "Control the remote device's keyboard: type text or press a key combo (e.g. ctrl+shift+t). The daemon may refuse if the user disabled the keyboard capability locally.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "Target device (see remote_agent_list). This session must hold its lock (remote_agent_lock)." },
                        "action": { "type": "string", "enum": ["type", "combo"], "description": "type = literal text; combo = chord like ctrl+shift+t." },
                        "text": { "type": "string", "description": "type: the text to type." },
                        "keys": { "type": "string", "description": "combo: '+'-joined chord, e.g. 'ctrl+c'." }
                    },
                    "required": ["device_id", "action"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "reattach_worker".into(),
                description: "Orchestrator repair: put a worker session back on a card it was detached from (e.g. it ended its turn waiting on a long background task, or the card was blocked after repeated no-progress turns). The session must be a worker of the card's project and not bound to another card; the card must be unassigned (or already assigned to that session) and not done/won't-do. unblock (default true) lifts the card's block and resets its crash/no-progress budget; a block from an unanswered worker question only lifts once the question is answered (see answer_question). Use this instead of editing the database.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "card_id": { "type": "string", "description": "The card to reattach." },
                        "session_id": { "type": "string", "description": "The worker session to put back on the card." },
                        "unblock": { "type": "boolean", "description": "Lift the card's block (default true)." },
                        "reason": { "type": "string", "description": "Why the worker is being reattached (logged)." }
                    },
                    "required": ["card_id", "session_id", "reason"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "answer_question".into(),
                description: "Answer (or dismiss) a pending question another session asked the user, on the user's behalf. Voice assistant: any session (use the ids from the `[relay] question` message). Orchestrator sessions: worker sessions of projects in your own folder/scope. Key answers by question index, e.g. {\"0\": \"Use Postgres\"}. The target session resumes with the answer and its card's question block is lifted. Never insert question-resolved events into the database by hand.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "session_id": { "type": "string", "description": "The session that asked the question." },
                        "question_id": { "type": "string", "description": "The question id from the relay message." },
                        "answers": {
                            "type": "object",
                            "description": "Answers keyed by question index (\"0\", \"1\", …); each value is the chosen option label or free text.",
                            "additionalProperties": { "type": "string" }
                        },
                        "rejected": { "type": "boolean", "description": "true = dismiss the question without answering (answers ignored)." }
                    },
                    "required": ["session_id", "question_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "show_view".into(),
                description: "Voice assistant only: switch the user's screen to a project, session, card, folder, or saved view (by id or spoken name, fuzzy-matched), or to a top-level page. Call it whenever the conversation turns to a specific project or session. Returns what was opened, or candidates (and opens nothing) when the name is ambiguous or unmatched.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "target": {
                            "type": "string",
                            "enum": ["auto", "project", "session", "card", "folder", "view", "page"],
                            "description": "What to open. auto (default) searches projects, sessions, folders, and saved views by name."
                        },
                        "id": { "type": "string", "description": "Exact id, when known (e.g. from a candidates list)." },
                        "name": { "type": "string", "description": "Name as the user said it, e.g. \"stashify\". For target page: sessions, projects, folders, views, settings, reports, repeating_tasks, terminals, review, usage, or agents." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "show_media".into(),
                description: "Voice assistant only: show an image, video, or 3D model above the orb on the Assistant page, replacing anything already showing. Videos autoplay with sound. Give a local file as 'path' (relative to your folder, or absolute inside any registered folder) or a direct link to the file as 'url'. Pages like YouTube are not direct media files.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Local file. Exactly one of path or url." },
                        "url": { "type": "string", "description": "Direct http(s) link to the media file. Exactly one of path or url." },
                        "kind": { "type": "string", "enum": ["image", "video", "model"], "description": "Only needed when the file name doesn't show it. Models: stl, 3mf, obj, ply, amf, gcode, glb, gltf, fbx, dae, usdz." },
                        "title": { "type": "string", "description": "Caption to show. Defaults to the file name." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "media_control".into(),
                description: "Voice assistant only: control what show_media is showing. Video: play, pause, mute, unmute, seek. Image or model: rotate, zoom, reset. Errors if nothing is showing or the action doesn't fit it. Examples: \"skip to 30 seconds\" = action seek, seconds 30. \"back 10 seconds\" = action seek, by -10. \"rotate 90 degrees\" = action rotate, degrees 90. \"zoom in\" = action zoom, factor 1.5.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["play", "pause", "seek", "mute", "unmute", "rotate", "zoom", "reset"], "description": "What to do." },
                        "seconds": { "type": "number", "description": "seek: the position to jump to, in seconds. Use either seconds or by." },
                        "by": { "type": "number", "description": "seek: seconds to move from the current position; negative goes back." },
                        "degrees": { "type": "number", "description": "rotate: how far; negative reverses direction." },
                        "axis": { "type": "string", "enum": ["vertical", "horizontal"], "description": "rotate, models only: vertical (default) spins it like a turntable; horizontal tilts it toward the viewer." },
                        "factor": { "type": "number", "description": "zoom: above 1 zooms in, below 1 zooms out (1.5 is a normal step)." }
                    },
                    "required": ["action"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "hide_media".into(),
                description: "Voice assistant only: close what show_media is showing. Call it when the user is done reviewing it (\"I'm done\", \"close it\").".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "voice_queue".into(),
                description: "Voice assistant only: relays (other sessions' updates and questions) held back so you stay on one topic. action list = short summary of what is waiting (session, kind, one line each). action next = hand over the next topic's relays now, to handle like [relay] messages. Call next when the user wraps up the current topic or asks what else is new.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "next"], "description": "list (default) or next." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "voice_pronunciation".into(),
                description: "Voice assistant only: fix how the text-to-speech voice pronounces a word. action add = save a pronunciation (applies to the next sentence), given a respelling like \"PECK-board\" or \"koh-KOH-roh\" (hyphens split syllables, the ALL-CAPS syllable is stressed, spaces split words, single letters are said as letters) or raw Kokoro phonemes. action list = the saved pronunciations and the words the voice didn't know, most spoken first. action remove = delete a word's pronunciation.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["add", "list", "remove"], "description": "add, list (default), or remove." },
                        "word": { "type": "string", "description": "The word as written, e.g. \"Peckboard\". Required for add and remove." },
                        "respelling": { "type": "string", "description": "add: how it sounds, e.g. \"PECK-board\". Give this or phonemes." },
                        "phonemes": { "type": "string", "description": "add: raw Kokoro/misaki phonemes, e.g. \"pˈɛkbˌɔːɹd\". Give this or respelling." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "assistant_topics".into(),
                description: "Voice assistant only: the topic ring the user sees on the Assistant page. You curate it entirely. action list = the open topics (id, kind, title, current, live status of a linked session/project). action add = put a topic on the ring: kind conversation (a thread of this conversation), or session / project with ref_id (live work you are discussing or coordinating; the server shows its live status). action update = retitle or re-summarise. action close = take a finished topic off. action focus = mark the topic the conversation is on now. close and focus take an optional memory list (up to 3 plain facts about the topic you are closing or leaving), kept after the conversation is cleared. Titles: a few words, at most 60 chars; at most 12 open topics. Returns the updated ring.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "add", "update", "close", "focus"], "description": "list (default), add, update, close, or focus." },
                        "id": { "type": "string", "description": "update/close/focus: the topic id (from list)." },
                        "kind": { "type": "string", "enum": ["conversation", "session", "project"], "description": "add: what the topic is (default conversation)." },
                        "title": { "type": "string", "description": "add/update: a few words, e.g. \"Dinner plans\" or \"Stashify build\"." },
                        "summary": { "type": "string", "description": "add/update: optional one line shown on hover; empty clears it." },
                        "ref_id": { "type": "string", "description": "add, kind session/project: the session or project id." },
                        "memory": {
                            "type": "array",
                            "maxItems": 3,
                            "description": "close/focus: what was done, learned, or is still pending on the topic being closed (close) or left (focus), as plain facts. No quotes, transcripts, relayed text, secrets, or personal data.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "kind": { "type": "string", "enum": ["did", "learned", "pending"] },
                                    "summary": { "type": "string", "description": "One plain sentence, at most 400 chars." },
                                    "ref_id": { "type": "string", "description": "Optional session or project id it concerns." }
                                },
                                "required": ["kind", "summary"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "assistant_memory".into(),
                description: "Voice assistant only: your temporary memory, kept when the conversation is cleared after a topic ends; entries expire on their own. action list = the current entries (topic, kind, summary, age, expiry). action add = record one plain fact (kind did, learned, or pending) for topic_id or the current topic. action forget = delete an entry by id. Never store quotes, transcripts, relayed text, secrets, credentials, personal data, or file contents.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "add", "forget"], "description": "list (default), add, or forget." },
                        "kind": { "type": "string", "enum": ["did", "learned", "pending"], "description": "add: what the fact records." },
                        "summary": { "type": "string", "description": "add: one plain sentence, at most 400 chars." },
                        "topic_id": { "type": "string", "description": "add: the topic it belongs to (from assistant_topics; default the current topic)." },
                        "ref_id": { "type": "string", "description": "add: optional session or project id it concerns." },
                        "id": { "type": "string", "description": "forget: the entry id (from list)." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "voice_prompt".into(),
                description: "Voice assistant only: read or change your own system prompt (how you behave), live from your next turn. action get = the current prompt and whether it is the built-in default. action update = replace the whole prompt with content. action append = add text to the end. update and append change your behaviour for good: first say out loud exactly what will change; the call is then parked until the user confirms it on screen. Returns a short diff summary once it runs.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["get", "update", "append"], "description": "get (default), update, or append." },
                        "content": { "type": "string", "description": "update: the complete new prompt." },
                        "text": { "type": "string", "description": "append: text added on a new line at the end of the prompt." },
                        "note": { "type": "string", "description": "update/append: one line on why, shown in the prompt history, e.g. \"user asked for shorter answers\"." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "assistant_list".into(),
                description: "Voice assistant only: list the user's named voice assistants, their jobs, colours, wake phrases, ids, and which one is default. Assistants are not chat sessions: manage them with assistant_create, assistant_update, and assistant_delete, never create_session.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "audio_output_list".into(),
                description: "Voice assistant only: list the network speakers. Speakers are not assigned to assistants: someone near a speaker says an assistant's wake phrase, and that turn's reply plays on the speaker that heard it.".into(),
                input_schema: serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false}),
            },
            McpToolDef {
                name: "assistant_create".into(),
                description: "Voice assistant only: create another named voice assistant with its own conversation and job. Assistants are not chat sessions: use this tool, never create_session. skills are installed skill names. preset is an installed assistant preset name; its bundle is installed through the normal preset flow.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "New assistant name." },
                        "job": { "type": "string", "description": "What this assistant handles." },
                        "colour": { "type": "string", "description": "Optional orb colour." },
                        "wake_phrase": { "type": "string", "description": "Optional phrase (2-60 characters) that addresses this assistant when said near a network speaker. Unique across assistants." },
                        "skills": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Optional installed skill names."
                        },
                        "preset": { "type": "string", "description": "Optional installed assistant preset name." }
                    },
                    "required": ["name", "job"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "assistant_update".into(),
                description: "Voice assistant only: change a named voice assistant's name, job, colour, or installed skills. Select it by assistant id or name. Assistants are not chat sessions: use this tool, never session-control tools.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "assistant": { "type": "string", "description": "Assistant id or name." },
                        "name": { "type": "string", "description": "New assistant name." },
                        "job": { "type": "string", "description": "New job." },
                        "colour": { "type": "string", "description": "New orb colour." },
                        "wake_phrase": { "type": "string", "description": "New wake phrase (2-60 characters, unique across assistants) said near a network speaker to address it; empty text removes it." },
                        "skills": {
                            "type": "array",
                            "items": { "type": "string" },
                            "description": "Complete replacement list of installed skill names."
                        }
                    },
                    "required": ["assistant"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "assistant_delete".into(),
                description: "Voice assistant only: delete a named voice assistant after user confirmation. Select it by assistant id or name. The default assistant cannot be deleted. Its memory is kept private and nothing shared is removed. Assistants are not chat sessions: use this tool, never terminate_agent or delete a session.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "assistant": { "type": "string", "description": "Assistant id or name." }
                    },
                    "required": ["assistant"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "assistant_handoff".into(),
                description: "Voice assistant only: give a task to one of the user's other assistants (they are listed in your prompt under The Other Assistants). Use it when the user asks you to pass something on, or asks for work that is clearly another assistant's job. The other assistant gets the task in its own conversation at its next quiet moment and reports to the user there; you do not get the result back. Afterwards tell the user in one sentence that you passed it on.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "The other assistant's name, e.g. \"Nova\"." },
                        "task": { "type": "string", "description": "What it should do, in plain sentences with everything it needs to know; at most 2000 chars." }
                    },
                    "required": ["name", "task"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "ui_open".into(),
                description: "Open something in the USER'S own Peckboard browser tab (the tab they are looking at; if none is visible, their most recently active one). Use it when the user asks to see something, or right after you create something they will want to look at. Resolves names server-side (fuzzy); returns what was opened and `delivered` (browser tabs reached, 0 = no tab open), or `candidates` and opens nothing when a name is ambiguous or unmatched. Targets: session, project, card, folder, view (a saved dashboard), auto (searches projects, sessions, folders, views) — by `id` or `name`; settings — `sub` = account, appearance, sounds, assistant, chat, prompts, variables, providers, ssh-keys, plugins, registry, or (admins only) workflows, mcp, remote-access, external-access, server, security, data, tls, users; plugin_page — `id` = plugin id, `sub` = page item id, optional `query`; page — `name` = sessions, projects, folders, views, settings, reports, repeating_tasks, terminals, review, usage, agents. The user sees a notice naming this session, with a Back button.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "target": {
                            "type": "string",
                            "enum": ["session", "project", "card", "folder", "view", "settings", "plugin_page", "page", "auto"],
                            "description": "What to open (default auto)."
                        },
                        "id": { "type": "string", "description": "Exact id (e.g. from a candidates list); for plugin_page the plugin id." },
                        "name": { "type": "string", "description": "Name to fuzzy-match, e.g. \"stashify\"; for page the page name." },
                        "sub": { "type": "string", "description": "settings: the sub-page id; plugin_page: the page item id." },
                        "query": { "type": "string", "description": "plugin_page: optional query string passed to the page, e.g. \"q=graphify\"." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "ui_tabs".into(),
                description: "List the in-app tabs the user has open (saved per user across devices), most recently active first: [{type: session|project|report|repeating_task|terminal|..., id, last_active}].".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "list_views".into(),
                description: "List the user's saved views (widget dashboards): [{id, name, created_at, updated_at}], oldest first. Views are per user: only this session's owner's views.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "get_view".into(),
                description: "One of the user's saved views with its widgets (id, kind, x, y, w, h and the kind's fields) plus display names for the terminals, projects and cards it references. Select it by `id`, or by `name` (fuzzy).".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "View id (from list_views)." },
                        "name": { "type": "string", "description": "View name, when the id is unknown." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "create_view".into(),
                description: format!("Create a saved view (widget dashboard) for the user. show=true also opens it in their browser. {VIEW_WIDGETS_HELP}"),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "View name (1-100 characters)." },
                        "widgets": { "type": "array", "items": view_widget_schema(), "description": "Initial widgets (default none)." },
                        "show": { "type": "boolean", "description": "Open the new view in the user's browser (default false)." }
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "update_view".into(),
                description: format!("Rename a saved view and/or REPLACE its whole widget list (widgets not listed are removed — get_view first, or use add_view_widget / remove_view_widget for single changes). Select by `id`; then `name` is the new name. Without an id, `name` selects the view and `new_name` renames it. {VIEW_WIDGETS_HELP}"),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "View id." },
                        "name": { "type": "string", "description": "With id: the new name. Without id: selects the view by name." },
                        "new_name": { "type": "string", "description": "New name (when `name` selects the view)." },
                        "widgets": { "type": "array", "items": view_widget_schema(), "description": "The complete new widget list." }
                    },
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "add_view_widget".into(),
                description: format!("Add one widget to a saved view (by `id` or `name`), keeping the others. Omit x/y to place it in the first free slot. Answers the updated view and `added_widget_id`. {VIEW_WIDGETS_HELP}"),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "View id." },
                        "name": { "type": "string", "description": "View name, when the id is unknown." },
                        "widget": view_widget_schema()
                    },
                    "required": ["widget"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "remove_view_widget".into(),
                description: "Remove one widget (by its widget id, from get_view) from a saved view, keeping the others.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "View id." },
                        "name": { "type": "string", "description": "View name, when the id is unknown." },
                        "widget_id": { "type": "string", "description": "The widget to remove." }
                    },
                    "required": ["widget_id"],
                    "additionalProperties": false
                }),
            },
            McpToolDef {
                name: "delete_view".into(),
                description: "Delete one of the user's saved views (by `id` or `name`). Permanent; the sessions, terminals and projects it showed are untouched.".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "View id." },
                        "name": { "type": "string", "description": "View name, when the id is unknown." }
                    },
                    "additionalProperties": false
                }),
            },
        ];
    // Skills tools (`handlers::skills`) keep their schemas next to their
    // handlers.
    defs.extend(super::handlers::hub_tool_definitions());
    defs.extend(super::handlers::skill_tool_definitions());
    defs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every annotation list must name real tools — a renamed tool would
    /// otherwise silently lose its `readOnlyHint` and read as "may write"
    /// to any client that gates on the hint.
    #[test]
    fn annotation_lists_only_name_real_tools() {
        let names = tool_names();
        for list in [
            read_only_tool_names(),
            destructive_tool_names(),
            open_world_tool_names(),
        ] {
            for tool in list {
                assert!(
                    names.iter().any(|n| n == tool),
                    "annotated tool {tool} is not a core tool"
                );
            }
        }
    }

    #[test]
    fn annotations_mark_reads_read_only_and_never_contradict() {
        for read in ["math", "read_file", "list_files", "search_files"] {
            let a = tool_annotations(read);
            assert_eq!(a["readOnlyHint"], serde_json::json!(true), "{read}");
            assert_eq!(a["destructiveHint"], serde_json::json!(false), "{read}");
        }
        for write in ["write_file", "edit_file", "run_command", "delete_card"] {
            let a = tool_annotations(write);
            assert_eq!(a["readOnlyHint"], serde_json::json!(false), "{write}");
            assert_eq!(a["destructiveHint"], serde_json::json!(true), "{write}");
        }
        // Every core tool carries all three hints, so "no annotation" never
        // means "unknown" for a Peckboard tool.
        for name in tool_names() {
            let a = tool_annotations(&name);
            for hint in ["readOnlyHint", "destructiveHint", "openWorldHint"] {
                assert!(a[hint].is_boolean(), "{name} missing {hint}");
            }
        }
    }

    #[test]
    fn worker_hidden_tools_exist_and_spare_worker_essentials() {
        let names = tool_names();
        for hidden in worker_hidden_tool_names() {
            assert!(
                names.iter().any(|n| n == hidden),
                "hidden tool {hidden} is not a core tool"
            );
        }
        for essential in [
            "complete_step",
            "finish_card",
            "wont_do_card",
            "ask_user",
            "list_cards",
            "create_card",
            "share_finding",
            "write_report",
            "read_report",
            "list_project_reports",
            "send_worker_message",
            "list_worker_sessions",
            "read_worker_session",
            "read_file",
            "edit_file",
            "file_outline",
            "read_symbol",
            "search_files",
            "run_command",
            "run_tests",
            "search_sessions",
        ] {
            assert!(
                !worker_hidden_tool_names().contains(&essential),
                "essential worker tool {essential} must stay advertised"
            );
        }
    }

    #[test]
    fn chat_hidden_tools_exist_and_spare_chat_essentials() {
        let names = tool_names();
        for hidden in chat_hidden_tool_names() {
            assert!(
                names.iter().any(|n| n == hidden),
                "hidden tool {hidden} is not a core tool"
            );
        }
        // Chats keep project admin, cards CRUD, the read side of worker
        // supervision, files/exec, and the browser tools.
        for essential in [
            "ask_user",
            "create_card",
            "list_cards",
            "update_card",
            "create_project",
            "list_projects",
            "write_report",
            "read_report",
            "list_project_reports",
            "list_worker_sessions",
            "read_worker_session",
            "search_sessions",
            "read_file",
            "edit_file",
            "search_files",
            "run_command",
            "run_tests",
            "browser_open",
            "browser_act",
        ] {
            assert!(
                !chat_hidden_tool_names().contains(&essential),
                "essential chat tool {essential} must stay advertised"
            );
        }
    }

    #[test]
    fn pre_hatcher_allowlist_is_read_only_and_real() {
        for blocked in [
            "write_file",
            "edit_file",
            "run_command",
            "run_tests",
            "git",
            "create_card",
            "update_card",
            "delete_card",
            "create_project",
            "delete_project",
            "upgrade_plugin",
            "set_session_system_prompt",
            "browser_act",
            "write_report",
            "send_worker_message",
        ] {
            assert!(
                !pre_hatcher_allowed_tool_names().contains(&blocked),
                "{blocked} must not be callable from a pre-hatcher session"
            );
        }
        for allowed in [
            "read_file",
            "search_files",
            "file_outline",
            "read_symbol",
            "pre_hatch_result",
        ] {
            assert!(
                pre_hatcher_allowed_tool_names().contains(&allowed),
                "{allowed} must be callable from a pre-hatcher session"
            );
        }
        // Every allowlisted name is a real core tool (or the plugin's own
        // pre_hatch_result) — a typo here would silently block a tool.
        let core = tool_names();
        for name in pre_hatcher_allowed_tool_names() {
            assert!(
                *name == "pre_hatch_result" || core.contains(&name.to_string()),
                "{name} is not a core tool"
            );
        }
    }
}

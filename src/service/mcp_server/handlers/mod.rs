//! MCP tool handlers, grouped by topic. Every handler is an inherent
//! `async fn` on `McpToolRegistry` — they land on the same struct
//! regardless of which submodule defines them, and the dispatcher in the
//! parent `mod.rs` routes tool names to the right method.

mod assistant_handoff;
mod assistant_memory;
mod assistant_topics;
mod assistants;
mod background;
mod browser;
mod cards;
mod common_tools;
mod doc_reviews;
mod folders;
mod hub_parity;
mod hub_schemas;
mod misc;
mod model_control;
mod plans;
mod projects;
mod reattach;
mod remote_agent;
mod repeating_tasks;
mod reports;
mod session_memory;
mod shared_files;
mod skills;
mod subagents;
mod ui_control;
mod ui_match;
mod variables;
mod views;
mod voice;
mod voice_media;
mod voice_nav;
mod voice_prompt;
mod voice_pronunciation;
mod voice_queue;
pub(crate) use hub_parity::{
    HUB_TOOL_NAMES, apply_hub_action, tool_definitions as hub_tool_definitions,
};
mod workers;
pub(crate) use assistants::resolve_assistant;

pub use model_control::autoswitch_enabled;
pub(crate) use skills::{SKILL_TOOL_NAMES, tool_definitions as skill_tool_definitions};
// The one event summarizer: `read_worker_session` and the plugin host's
// `peckboard_read_session_events` return the same event shape.
pub(crate) use workers::summarize_event;

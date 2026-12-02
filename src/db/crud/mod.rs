//! Inherent `impl Db` blocks for each entity, grouped one module per entity.
//! All methods land on `Db` regardless of which submodule defines them.

mod account_refs;
mod agent_vars;
mod announcements;
mod assistant_memories;
pub mod assistant_versions;
pub mod assistants;
mod audio_outputs;
mod auth_sessions;
mod card_sessions;
mod cards;
mod cascades;
mod chat_focus_queue;
mod claude_accounts;
mod codex_accounts;
mod custom_workflows;
pub mod dashboard_cards;
mod dependencies;
mod devices;
mod doc_review_anchors;
mod doc_reviews;
mod env_vars;
mod events;
mod folder_memories;
mod folders;
mod grok_accounts;
mod kimi_accounts;
mod mfa;
mod oauth_clients;
mod pending_actions;
mod plans;
mod plugin_audit;
mod plugin_data;
mod plugin_grants;
mod plugin_repositories;
pub(crate) mod plugin_session_consents;
mod plugin_settings;
mod project_status_log;
mod projects;
mod push;
mod queued;
mod remote_device_enrollments;
mod remote_devices;
mod repeating_tasks;
mod session_memories;
mod session_views;
mod sessions;
mod skills;
mod ssh_keys;
mod system_prompts;
mod tabs;
mod teams;
mod terminals;
mod tls_certificates;
mod todos;
mod tts_lexicon;
mod usage;
mod users;
mod voice_prompt_versions;
mod voice_relay_queue;
mod voice_topics;
mod website;
mod workflow_instructions;

pub use account_refs::AccountModelRefs;
pub use assistant_memories::{NewAssistantMemory, memory_ts};
pub use card_sessions::{
    CardRunStart, CardSessionEntry, MOVED_TO_BACKLOG, MOVED_TO_TODO, SealOutcome, intake_outcome,
};
pub use cards::CardOverview;
pub use claude_accounts::AccountModelUsage;
pub use custom_workflows::{CustomWorkflowWithSteps, WorkflowReference};
pub use doc_reviews::RESOLUTION_ACTIONS;
pub use folder_memories::{
    FOLDER_MEMORY_CATEGORIES, MAX_FOLDER_MEMORY_CHARS, MAX_FOLDER_MEMORY_ENTRIES,
    MAX_FOLDER_MEMORY_TITLE_CHARS,
};
pub use folders::{MoveFolderOutcome, ProjectMoveReport, RepeatingTaskMoveReport};
pub use oauth_clients::{EXTERNAL_MCP_SEAL_REASON, OAuthClientView, oauth_ts};
pub use plugin_audit::{
    CountedAudit, DENIAL_COALESCE_WINDOW_MS, PLUGIN_AUDIT_MAX_PAGE,
    PLUGIN_AUDIT_MAX_ROWS_PER_PLUGIN, PLUGIN_AUDIT_OPERATOR_HOOK, RecentDenials,
};
pub use plugin_grants::{GRANT_DENIED, GRANT_GRANTED};
pub use project_status_log::ProjectStatusEntry;
pub use remote_device_enrollments::{
    ActivateAttempt, EnrollAttempt, EnrollOutcome, EnrollRefusal, rfc3339_after,
};
pub use session_memories::{
    DEFAULT_SHORT_TERM_HOURS, MAX_MEMORY_ENTRIES, MAX_MEMORY_ENTRY_CHARS, MAX_MEMORY_TOTAL_CHARS,
    MAX_SHORT_TERM_HOURS, MIN_SHORT_TERM_HOURS, memory_is_faded, render_memory_prompt,
};
#[cfg(test)]
pub(crate) use session_views::insert_layout as session_views_insert_layout;
pub use session_views::{
    MAX_VIEW_DEPTH, MAX_VIEW_LEAVES, MAX_VIEW_NAME_CHARS, MAX_VIEW_WIDGETS, SplitDir, ViewLayout,
    ViewWidget, WidgetField, WidgetKind, validate_view_name, validate_widgets, widget_refs,
};
pub use todos::ProjectCardTodos;
pub use usage::{UsageRollupRow, UsageWindow};
pub use voice_topics::{
    MAX_OPEN_VOICE_TOPICS, MAX_VOICE_TOPIC_SUMMARY_CHARS, MAX_VOICE_TOPIC_TITLE_CHARS,
};
pub use website::{WebsiteActionRow, WebsiteApproval};

/// Outcome of `Db::delete_folder_if_empty`. Avoids the older check-then-
/// act pattern (`list_sessions_by_folder().await` + `delete_folder().await`)
/// where a concurrent session creation could slip in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderEmptyDelete {
    Deleted,
    HasSessions(usize),
    NotFound,
}

/// Summary of what a cascade-delete operation actually removed. Used so
/// the caller can log / surface "deleted N cards, M sessions, K events"
/// without re-querying.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CascadeReport {
    pub sessions_deleted: usize,
    pub events_deleted: usize,
    pub cards_deleted: usize,
}

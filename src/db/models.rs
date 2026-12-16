use diesel::prelude::*;
use serde::{Deserialize, Serialize};

use super::schema::*;

// ── Folders ──────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = folders)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub path: String,
    pub created_at: String,
}

#[derive(Insertable, Deserialize, Debug)]
#[diesel(table_name = folders)]
pub struct NewFolder {
    pub id: String,
    pub name: String,
    pub path: String,
    pub created_at: String,
}

// ── Sessions ─────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = sessions)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub folder_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub is_worker: bool,
    pub project_id: Option<String>,
    pub card_id: Option<String>,
    pub conversation_id: Option<String>,
    pub created_at: String,
    pub last_activity: String,
    pub is_expert: bool,
    pub expert_kind: Option<String>,
    pub knowledge_summary: Option<String>,
    pub knowledge_area: Option<String>,
    pub scope_path: Option<String>,
    pub is_permanent: bool,
    pub repeating_task_id: Option<String>,
    /// Custom system prompt. When non-empty, it extends the standing
    /// Peckboard system prompt for this session's agent runs (appended after
    /// it, not replacing it). Editable across sessions via the
    /// `set_session_system_prompt` MCP tool.
    pub system_prompt: Option<String>,
    /// Target model id while a model-switch handover is mid-flight. Set when
    /// the user switches to a model whose (provider, account) differs from
    /// the current one; the outgoing model is generating the handover doc.
    /// `Some` means "a switch is pending, don't accept new user turns yet".
    /// Cleared to `None` once the switch finalizes. See [`crate::handover`].
    pub handover_to_model: Option<String>,
    /// Run-id watermark taken when the doc-generation turn for the pending
    /// handover was dispatched. A `ProcessCompletion` counts as that turn's
    /// only when its `run_id` is at or above this; anything lower reports on
    /// a run that started before the handover began (e.g. the idle reaper
    /// recycling the old child) and is handled as an ordinary completion.
    /// `None` = no stamp (legacy row / handover parked by an older build):
    /// any completion finalizes, as before. See [`crate::handover`].
    pub handover_run_id: Option<i64>,
    /// Handover document produced by the outgoing model, waiting to be read
    /// by the incoming model on its first turn. Set the moment a switch
    /// finalizes; cleared (consumed) when the next user message under the
    /// new model prepends it. See [`crate::handover`].
    pub pending_handover_doc: Option<String>,
    /// Workflow step this worker session is working on. `None` for
    /// non-worker sessions, and for worker sessions whose card has since
    /// advanced to a different step — at which point the session can no
    /// longer be resumed for the card (the resume link is severed by the
    /// card-update path in `db::crud::cards`).
    pub worker_step: Option<String>,
    /// Owning PeckBoard user. `None` for legacy rows and internally-spawned
    /// sessions that resolve to no single user. Set on every creation path;
    /// the session-control send_message gate treats two sessions as same-user
    /// only when both `user_id`s are `Some` and equal (NULL = non-matching).
    pub user_id: Option<String>,
    /// When (ms epoch) this session's context occupancy was last reset —
    /// stamped on session clear and on handover/compaction finalize.
    /// `latest_context_tokens` ignores usage rows at or before it, so the
    /// context badge and the auto-compaction check don't keep reporting the
    /// pre-reset conversation's occupancy (usage rows are billing history
    /// and are never deleted). `None` = never reset.
    pub context_reset_ts: Option<i64>,
    /// Cost-aware auto-switch opt-in for this session. `None` inherits the
    /// default (ON for worker sessions, OFF for chats); `Some(true/false)`
    /// forces it. Gates the model-control MCP tools. See the frugal-mode
    /// plan and `crate::service::mcp_server::handlers::model_control`.
    pub model_autoswitch: Option<bool>,
    /// Name of the library system prompt (`system_prompts.name`) selected
    /// for this session, if any. Reference/display only; the resolved body
    /// lives in `system_prompt`. `None` = no named prompt selected.
    pub system_prompt_name: Option<String>,
    /// One-shot flag: when true, the session's next turn injects the saved
    /// plan ahead of the user message so the (thinking) model reviews the
    /// completed work against it. Set by the review model-switch, cleared
    /// after a single injection. See [`crate::handover`].
    pub pending_plan_review: bool,
    /// One-shot flag: when set to a `doc_reviews.id`, the session's next
    /// turn injects that review's document + open comments ahead of the
    /// user message. Cleared after a single injection — see
    /// [`crate::handover`] and `Db::take_pending_doc_review`.
    pub pending_doc_review: Option<String>,
    /// Temporary session: deleted automatically (full delete-session
    /// cleanup) when the last `user_tabs` row pointing at it is closed —
    /// see `routes::me::delete_tab` and the startup sweep in
    /// `routes::sessions`. Cleared by the "Keep session" action.
    pub is_temp: bool,
    /// Parent session that spawned this one via the `spawn_subagent` MCP
    /// tool. `Some` marks the session as a subagent (paired with
    /// `expert_kind = "subagent"`): the completion listener reports its
    /// final message back to this parent. `None` for every other session.
    pub parent_session_id: Option<String>,
    /// When (RFC3339) this subagent's completion was reported to its
    /// parent. `None` while running — such rows count toward the parent's
    /// concurrent-subagent cap. Always `None` for non-subagent sessions.
    pub subagent_completed_at: Option<String>,
    /// When (RFC3339) this session was sealed: its card moved on, so the
    /// transcript stays readable but no agent may ever run in it again —
    /// `SessionManager::send_message_locked` refuses it with
    /// [`crate::provider::manager::SessionSealed`]. `None` = live.
    pub sealed_at: Option<String>,
    /// Why the session was sealed (e.g. `superseded`, `card-moved`).
    pub sealed_reason: Option<String>,
}

#[derive(Insertable, Deserialize, Debug, Default)]
#[diesel(table_name = sessions)]
pub struct NewSession {
    pub id: String,
    pub name: String,
    pub folder_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub is_worker: bool,
    pub project_id: Option<String>,
    pub card_id: Option<String>,
    pub conversation_id: Option<String>,
    pub created_at: String,
    pub last_activity: String,
    pub is_expert: bool,
    pub expert_kind: Option<String>,
    pub knowledge_summary: Option<String>,
    pub knowledge_area: Option<String>,
    pub scope_path: Option<String>,
    pub is_permanent: bool,
    pub repeating_task_id: Option<String>,
    pub system_prompt: Option<String>,
    pub handover_run_id: Option<i64>,
    pub handover_to_model: Option<String>,
    pub pending_handover_doc: Option<String>,
    pub worker_step: Option<String>,
    pub user_id: Option<String>,
    pub context_reset_ts: Option<i64>,
    pub system_prompt_name: Option<String>,
    pub model_autoswitch: Option<bool>,
    pub is_temp: bool,
    pub parent_session_id: Option<String>,
    pub subagent_completed_at: Option<String>,
}
#[derive(AsChangeset, Deserialize, Debug, Default)]
#[diesel(table_name = sessions)]
pub struct UpdateSession {
    pub name: Option<String>,
    pub model: Option<Option<String>>,
    pub effort: Option<Option<String>>,
    pub project_id: Option<Option<String>>,
    pub card_id: Option<Option<String>>,
    pub conversation_id: Option<Option<String>>,
    pub last_activity: Option<String>,
    pub is_expert: Option<bool>,
    pub expert_kind: Option<Option<String>>,
    pub knowledge_summary: Option<Option<String>>,
    pub knowledge_area: Option<Option<String>>,
    pub scope_path: Option<Option<String>>,
    pub is_permanent: Option<bool>,
    pub system_prompt: Option<Option<String>>,
    pub handover_run_id: Option<Option<i64>>,
    pub handover_to_model: Option<Option<String>>,
    pub pending_handover_doc: Option<Option<String>>,
    pub system_prompt_name: Option<Option<String>>,
    pub worker_step: Option<Option<String>>,
    pub context_reset_ts: Option<Option<i64>>,
    pub model_autoswitch: Option<Option<bool>>,
    pub pending_plan_review: Option<bool>,
    pub is_temp: Option<bool>,
}
// ── Repeating Tasks ──────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = repeating_tasks)]
pub struct RepeatingTask {
    pub id: String,
    pub name: String,
    pub description: String,
    pub folder_id: String,
    pub prompt: String,
    pub schedule_kind: String,
    pub schedule_value: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub enabled: bool,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub timezone: Option<String>,
    /// `None` = each run spawns a fresh session; `Some("assistant")` = the
    /// run is performed by the Assistant (the voice session). See
    /// [`crate::repeating::TARGET_ASSISTANT`].
    pub target: Option<String>,
    /// Which assistant performs an Assistant-target task (`assistants.id`);
    /// `None` = the default one. Set with
    /// `Db::set_repeating_task_assistant`.
    pub assistant_id: Option<String>,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = repeating_tasks)]
pub struct NewRepeatingTask {
    pub id: String,
    pub name: String,
    pub description: String,
    pub folder_id: String,
    pub prompt: String,
    pub schedule_kind: String,
    pub schedule_value: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub enabled: bool,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub timezone: Option<String>,
    pub target: Option<String>,
}

#[derive(AsChangeset, Debug, Default)]
#[diesel(table_name = repeating_tasks)]
pub struct UpdateRepeatingTask {
    pub name: Option<String>,
    pub description: Option<String>,
    pub folder_id: Option<String>,
    pub prompt: Option<String>,
    pub schedule_kind: Option<String>,
    pub schedule_value: Option<String>,
    pub model: Option<Option<String>>,
    pub effort: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub next_run_at: Option<Option<String>>,
    pub last_run_at: Option<Option<String>>,
    pub updated_at: Option<String>,
    pub timezone: Option<Option<String>>,
    pub target: Option<Option<String>>,
}

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = repeating_task_runs)]
pub struct RepeatingTaskRun {
    pub id: String,
    pub task_id: String,
    pub session_id: Option<String>,
    pub started_at: String,
    pub status: String,
    pub trigger: String,
    pub detail: Option<String>,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = repeating_task_runs)]
pub struct NewRepeatingTaskRun {
    pub id: String,
    pub task_id: String,
    pub session_id: Option<String>,
    pub started_at: String,
    pub status: String,
    pub trigger: String,
    pub detail: Option<String>,
}

// ── Projects ─────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = projects)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub context: String,
    pub folder_id: String,
    pub worker_count: i32,
    pub status: String,
    pub workflow: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub parallel_instructions: bool,
    pub auto_notify_changes: bool,
    pub worker_communication: bool,
    pub worktree_isolation: bool,
    pub created_at: String,
    pub last_accessed_at: String,
    pub pause_reason: Option<String>,
    pub budget_usd_cents: Option<i32>,
    pub budget_period: Option<String>,
    /// Whether cards pass through the shared `review` step (a fresh
    /// session verifies the work) before `done`.
    pub review_enabled: bool,
    /// Reviewer model; NULL = same as the project's `model`.
    pub review_model: Option<String>,
    /// Reviewer effort; NULL = same as the project's `effort`.
    pub review_effort: Option<String>,
}

/// Insert shape for `projects`. The review settings are deliberately absent:
/// the column defaults (review on, same model/effort as the project) apply,
/// and callers that take explicit review settings follow the insert with an
/// `UpdateProject`.
#[derive(Insertable, Deserialize, Debug)]
#[diesel(table_name = projects)]
pub struct NewProject {
    pub id: String,
    pub name: String,
    pub context: String,
    pub folder_id: String,
    pub worker_count: i32,
    pub status: String,
    pub workflow: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub parallel_instructions: bool,
    pub auto_notify_changes: bool,
    pub worker_communication: bool,
    pub created_at: String,
    pub worktree_isolation: bool,
    pub last_accessed_at: String,
    pub budget_usd_cents: Option<i32>,
    pub budget_period: Option<String>,
}

#[derive(AsChangeset, Deserialize, Debug, Default)]
#[diesel(table_name = projects)]
pub struct UpdateProject {
    pub name: Option<String>,
    pub context: Option<String>,
    pub worker_count: Option<i32>,
    pub status: Option<String>,
    pub workflow: Option<String>,
    pub model: Option<Option<String>>,
    pub effort: Option<Option<String>>,
    pub parallel_instructions: Option<bool>,
    pub auto_notify_changes: Option<bool>,
    pub worker_communication: Option<bool>,
    pub last_accessed_at: Option<String>,
    pub pause_reason: Option<Option<String>>,
    pub budget_usd_cents: Option<Option<i32>>,
    pub worktree_isolation: Option<bool>,
    pub budget_period: Option<Option<String>>,
    pub review_enabled: Option<bool>,
    pub review_model: Option<Option<String>>,
    pub review_effort: Option<Option<String>>,
}

// ── Cards ────────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = cards)]
pub struct Card {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub description: String,
    pub step: String,
    pub priority: i32,
    pub workflow: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub worker_session_id: Option<String>,
    pub last_worker_session_id: Option<String>,
    pub handoff_context: Option<String>,
    pub blocked: bool,
    pub block_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// Cost-aware auto-switch opt-in for workers on this card. `None`
    /// inherits the default (ON — cards spawn workers); `Some` forces it.
    /// Copied onto the spawned worker session's own `model_autoswitch`.
    pub model_autoswitch: Option<bool>,
    pub completed_at: Option<String>,
    /// Name of the library system prompt (`system_prompts.name`) attached to
    /// this card, if any. Resolved to a body and applied to the worker
    /// session's `system_prompt` at spawn. `None` = none attached.
    pub system_prompt_name: Option<String>,
    /// Why this card's git worktree is still unmerged: `dirty`, `conflict`,
    /// `cleanup_failed`, or `worktree_missing`. `None` = nothing pending. Durable so the state
    /// survives a restart and the UI can offer a retry.
    pub worktree_unmerged_reason: Option<String>,
    /// Git stderr / explanation behind `worktree_unmerged_reason`.
    pub worktree_unmerged_detail: Option<String>,
    /// The reviewer's `finish_card` summary, kept apart from
    /// `handoff_context` (which later steps overwrite). `None` = not reviewed.
    pub review_summary: Option<String>,
    /// `pass` | `changes_requested`.
    pub review_verdict: Option<String>,
    /// When (RFC3339) the review finished.
    pub reviewed_at: Option<String>,
    /// Model the card's most recent review run used (newest `review` row in
    /// `card_sessions`). Derived at query time; `None` = never reviewed.
    #[diesel(select_expression = diesel::dsl::sql::<diesel::sql_types::Nullable<diesel::sql_types::Text>>(
        "(SELECT model FROM card_sessions WHERE card_sessions.card_id = cards.id \
          AND card_sessions.role = 'review' ORDER BY card_sessions.started_at DESC LIMIT 1)"
    ))]
    #[diesel(select_expression_type = diesel::expression::SqlLiteral<diesel::sql_types::Nullable<diesel::sql_types::Text>>)]
    pub reviewer_model: Option<String>,
    /// Number of `card_sessions` rows (worker runs) recorded for this card.
    /// Derived at query time by a correlated subquery, never stored.
    #[diesel(select_expression = diesel::dsl::sql::<diesel::sql_types::BigInt>(
        "(SELECT COUNT(*) FROM card_sessions WHERE card_sessions.card_id = cards.id)"
    ))]
    #[diesel(select_expression_type = diesel::expression::SqlLiteral<diesel::sql_types::BigInt>)]
    pub session_count: i64,
}

#[derive(Insertable, Deserialize, Debug)]
#[diesel(table_name = cards)]
pub struct NewCard {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub description: String,
    pub step: String,
    pub priority: i32,
    pub workflow: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub blocked: bool,
    pub block_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub system_prompt_name: Option<String>,
}

#[derive(AsChangeset, Deserialize, Debug, Default)]
#[diesel(table_name = cards)]
pub struct UpdateCard {
    pub title: Option<String>,
    pub description: Option<String>,
    pub step: Option<String>,
    pub priority: Option<i32>,
    pub workflow: Option<String>,
    pub model: Option<Option<String>>,
    pub effort: Option<Option<String>>,
    pub worker_session_id: Option<Option<String>>,
    pub last_worker_session_id: Option<Option<String>>,
    pub handoff_context: Option<Option<String>>,
    pub blocked: Option<bool>,
    pub block_reason: Option<Option<String>>,
    pub updated_at: Option<String>,
    pub completed_at: Option<Option<String>>,
    pub system_prompt_name: Option<Option<String>>,
    pub worktree_unmerged_reason: Option<Option<String>>,
    pub worktree_unmerged_detail: Option<Option<String>>,
    pub model_autoswitch: Option<Option<bool>>,
    pub review_summary: Option<Option<String>>,
    pub review_verdict: Option<Option<String>>,
    pub reviewed_at: Option<Option<String>>,
}

// ── Card sessions (run history) ──────────────────────────────────────

/// One worker run on a card: written when a worker session claims the card,
/// closed with an outcome + summary when the run ends. `session_id` has no
/// FK — the row outlives a deleted session.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = card_sessions)]
pub struct CardSession {
    pub id: String,
    pub card_id: String,
    pub session_id: String,
    pub step: String,
    /// `work` | `review`.
    pub role: String,
    pub model: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    /// advanced | finished | reviewed | changes_requested | stopped | moved |
    /// wont_do | crashed | superseded. `None` while the run is open.
    pub outcome: Option<String>,
    pub summary: Option<String>,
}

// ── Card dependencies ────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = card_dependencies)]
pub struct CardDependency {
    pub card_id: String,
    pub depends_on_card_id: String,
    pub created_at: String,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = card_dependencies)]
pub struct NewCardDependency {
    pub card_id: String,
    pub depends_on_card_id: String,
    pub created_at: String,
}

// ── Events ───────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = events)]
pub struct Event {
    pub id: String,
    pub session_id: String,
    pub seq: i32,
    pub ts: i64,
    pub kind: String,
    pub data: String,
}

#[derive(Insertable, Deserialize, Debug)]
#[diesel(table_name = events)]
pub struct NewEvent {
    pub id: String,
    pub session_id: String,
    pub seq: i32,
    pub ts: i64,
    pub kind: String,
    pub data: String,
}

// ── Users ────────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = users)]
pub struct User {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub password_hash: String,
    pub role: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Insertable, Deserialize, Debug)]
#[diesel(table_name = users)]
pub struct NewUser {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub password_hash: String,
    pub role: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(AsChangeset, Deserialize, Debug, Default)]
#[diesel(table_name = users)]
pub struct UpdateUser {
    pub username: Option<String>,
    pub email: Option<Option<String>>,
    pub password_hash: Option<String>,
    pub role: Option<String>,
    pub updated_at: Option<String>,
}

// ── Auth Sessions ────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = auth_sessions)]
pub struct AuthSession {
    pub id: String,
    pub user_id: String,
    pub token_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used_at: Option<i64>,
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
    /// The remote-access device this session was created through, if any.
    pub remote_device_id: Option<String>,
}

/// `remote_device_id` is set separately, by `Db::create_auth_session_via`.
#[derive(Insertable, Deserialize, Debug)]
#[diesel(table_name = auth_sessions)]
pub struct NewAuthSession {
    pub id: String,
    pub user_id: String,
    pub token_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
}

// ── Push Subscriptions ───────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = push_subscriptions)]
pub struct PushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth_key: String,
    pub created_at: String,
}

#[derive(Insertable, Deserialize, Debug)]
#[diesel(table_name = push_subscriptions)]
pub struct NewPushSubscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth_key: String,
    pub created_at: String,
}

// ── Queued Messages ──────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = queued_messages)]
pub struct QueuedMessage {
    pub id: i64,
    pub session_id: String,
    pub text: String,
    pub queued_at: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// JSON array of attachment ids; bytes are re-resolved from the
    /// attachments dir when the message is delivered.
    pub attachment_ids: Option<String>,
    /// True when the enqueuer already appended the `user` event (the
    /// /message route does). The drain appends one only when false, so
    /// a queued message never shows up twice in the transcript.
    pub user_event_appended: bool,
}

#[derive(Insertable, Deserialize, Debug, Default)]
#[diesel(table_name = queued_messages)]
pub struct NewQueuedMessage {
    pub session_id: String,
    pub text: String,
    pub queued_at: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub attachment_ids: Option<String>,
    pub user_event_appended: bool,
}

// ── Announcements ────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = announcements)]
pub struct Announcement {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub message: String,
    pub detail: Option<String>,
    pub created_at: String,
}

#[derive(Insertable, Deserialize, Debug)]
#[diesel(table_name = announcements)]
pub struct NewAnnouncement {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub message: String,
    pub detail: Option<String>,
    pub created_at: String,
}

// ── Todos ────────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = todos)]
pub struct TodoRow {
    pub session_id: String,
    pub position: i32,
    pub content: String,
    pub status: String,
    pub active_form: Option<String>,
    pub updated_at: String,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = todos)]
pub struct NewTodoRow {
    pub session_id: String,
    pub position: i32,
    pub content: String,
    pub status: String,
    pub active_form: Option<String>,
    pub updated_at: String,
}

// ── User tabs ────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Insertable, Serialize, Deserialize, Debug, Clone)]
#[diesel(table_name = user_tabs)]
pub struct UserTab {
    pub user_id: String,
    pub item_type: String,
    pub item_id: String,
    pub last_active: String,
}

// ── Interactive terminals ───────────────────────────────────────────

/// One interactive SSH terminal the user opened (see `crate::terminal`).
/// Carries the host REFERENCE (owning plugin + its host record id) and the
/// remote tmux session name it reattaches to — never a credential.
/// `closed_at` set = the user closed it; such rows are hidden from the list.
#[derive(Queryable, Selectable, Insertable, Serialize, Deserialize, Debug, Clone)]
#[diesel(table_name = terminals)]
pub struct Terminal {
    pub id: String,
    pub user_id: String,
    pub plugin_id: String,
    pub host_id: String,
    pub name: String,
    /// `user@host:port` — identity only, for display.
    pub host_label: String,
    pub tmux_session: String,
    /// Whether the remote shell runs inside tmux (survives restarts and
    /// network drops). Learned on the first connect.
    pub persistent: bool,
    pub created_at: String,
    pub last_active_at: String,
    pub closed_at: Option<String>,
}

// ── Saved multi-session views ───────────────────────────────────────────

#[derive(Queryable, Selectable, Insertable, Serialize, Deserialize, Debug, Clone)]
#[diesel(table_name = session_views)]
pub struct SessionView {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
}

/// One node of a saved view's layout tree. `kind` is `split` (with `dir`)
/// or `leaf` (with an optional `session_id` or `terminal_id`, never both);
/// `ratio` is this node's share of its parent split and `position` orders
/// siblings.
#[derive(Queryable, Selectable, Insertable, Debug, Clone)]
#[diesel(table_name = session_view_nodes)]
pub struct SessionViewNode {
    pub id: String,
    pub view_id: String,
    pub parent_node_id: Option<String>,
    pub position: i32,
    pub kind: String,
    pub dir: Option<String>,
    pub ratio: f64,
    pub session_id: Option<String>,
    pub terminal_id: Option<String>,
}

/// One widget of a saved view's dashboard (`dashboard_widgets`): a
/// rectangle on the 12-column grid showing the target named by the ref
/// column(s) `kind` uses, or note `body` / `report_ref`.
#[derive(Queryable, Selectable, Insertable, Debug, Clone)]
#[diesel(table_name = dashboard_widgets)]
pub struct ViewWidgetRow {
    pub id: String,
    pub view_id: String,
    pub kind: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub session_id: Option<String>,
    pub terminal_id: Option<String>,
    pub project_id: Option<String>,
    pub card_id: Option<String>,
    pub report_ref: Option<String>,
    pub body: Option<String>,
    pub host_ref: Option<String>,
    /// JSON object of widget filter state; `None` = no filters.
    pub filters: Option<String>,
}

// ── Project workflow instructions ────────────────────────────────────

#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = project_workflow_instructions)]
pub struct ProjectWorkflowInstruction {
    pub project_id: String,
    pub workflow_id: String,
    pub step: String,
    pub instructions: String,
    pub created_at: String,
    pub updated_at: String,
}

// ── Plugin settings ──────────────────────────────────────────────────

#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = plugin_settings)]
pub struct PluginSettingRow {
    pub plugin_id: String,
    pub key: String,
    pub value: String,
    pub updated_at: String,
}

// ── Plugin document store + session metadata (generic plugin storage) ──

/// One row in a plugin's document store (`plugin_data`). `data` is opaque
/// per-plugin JSON keyed by `(plugin_id, collection, key)`; core never
/// queries into it. Written via the `data_store`-gated host functions.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = plugin_data)]
pub struct PluginDataRow {
    pub plugin_id: String,
    pub collection: String,
    pub key: String,
    pub data: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Plugin-namespaced metadata attached to a core session
/// (`plugin_session_meta`). One opaque JSON blob per `(session_id,
/// plugin_id)`, so "what is an expert" lives in the plugin, not core
/// columns. Written via the `session_write`-gated host functions.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = plugin_session_meta)]
pub struct PluginSessionMetaRow {
    pub session_id: String,
    pub plugin_id: String,
    pub data: String,
    pub updated_at: String,
}

// ── Plugin grants ────────────────────────────────────────────────────

/// One operator decision on a component plugin (table `plugin_grants`).
/// `sha256` names the exact component bytes the decision was made for;
/// `status` is `"granted"` or `"denied"`; `grant_json` is the serialized
/// `peckboard_plugin_manifest::Grant`. The retired `plugin_approvals` table
/// is left in place and never read.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = plugin_grants)]
pub struct PluginGrantRow {
    pub plugin_id: String,
    pub sha256: String,
    pub status: String,
    pub grant_json: String,
    pub decided_at: String,
}

/// One plugin audit record (table `plugin_audit`): a denial, or an allowed
/// network, program, SSH, path or session-control call, or an operator
/// change the audit log must show (an origin setting written through the
/// admin API). `outcome` is `"allowed"` or `"denied"`. `count` is how many
/// identical denials the row stands for (repeats within the audit writer's
/// coalescing window are folded into the first row); `last_at_ms` is when
/// the last of them happened (`None` while `count` is 1).
#[derive(Queryable, Selectable, Serialize, Debug, Clone, PartialEq, Eq)]
#[diesel(table_name = plugin_audit)]
pub struct PluginAuditRow {
    pub id: i32,
    pub plugin_id: String,
    pub call_id: i64,
    pub hook: String,
    pub import: String,
    pub capability: Option<String>,
    pub outcome: String,
    pub detail: String,
    pub at_ms: i64,
    pub count: i32,
    pub last_at_ms: Option<i64>,
}

/// A new `plugin_audit` row (the id is assigned by SQLite).
#[derive(Insertable, Debug, Clone)]
#[diesel(table_name = plugin_audit)]
pub struct NewPluginAudit {
    pub plugin_id: String,
    pub call_id: i64,
    pub hook: String,
    pub import: String,
    pub capability: Option<String>,
    pub outcome: String,
    pub detail: String,
    pub at_ms: i64,
}

/// One plugin registry source. `url` is the resolved registry.json URL;
/// `label` is what the operator entered (an `owner/repo` slug or a URL).
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = plugin_repositories)]
pub struct PluginRepositoryRow {
    pub url: String,
    pub label: String,
    pub added_at: String,
}

// ── Usage events ─────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = usage_events)]
pub struct UsageEvent {
    pub id: String,
    pub session_id: String,
    pub event_id: Option<String>,
    pub turn_seq: Option<i32>,
    pub ts: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub total_tokens: i64,
    pub context_tokens: i64,
    pub model: Option<String>,
    /// The Claude account this turn billed against, or `None` for the
    /// implicit Default account (host credentials). Derived at spawn from
    /// the `@<account_id>` suffix on the session's model id.
    pub account_id: Option<String>,
}

#[derive(Insertable, Debug, Default)]
#[diesel(table_name = usage_events)]
pub struct NewUsageEvent {
    pub id: String,
    pub session_id: String,
    pub event_id: Option<String>,
    /// Left `None` by live callers; [`Db::record_usage_event`] assigns
    /// the next per-session turn number on insert.
    pub turn_seq: Option<i32>,
    pub ts: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub total_tokens: i64,
    pub context_tokens: i64,
    pub model: Option<String>,
    pub account_id: Option<String>,
}

// ── Claude accounts ──────────────────────────────────────────────────

/// One Claude/Anthropic credential the spawned `claude` CLI can run as.
/// `kind` is `"api_key"` or `"oauth_token"`; see the migration for how
/// each maps onto a spawn-time env var. `credential` is stored as-is —
/// the data dir is host-local and the app is password-gated, so this is
/// the same trust boundary as the JWT secret already kept beside it.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = claude_accounts)]
pub struct ClaudeAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub credential: String,
    pub config_dir: Option<String>,
    pub budget_window_hours: Option<i32>,
    pub budget_limit_usd: Option<f64>,
    pub budget_limit_tokens: Option<i64>,
    pub warn_threshold: f64,
    pub critical_threshold: f64,
    pub created_at: i64,
    pub updated_at: i64,
    /// Refresh token for short-lived browser-login credentials; NULL for
    /// `api_key` accounts and legacy long-lived setup tokens.
    pub refresh_token: Option<String>,
    /// ms epoch when `credential` expires; NULL = long-lived.
    pub token_expires_at: Option<i64>,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = claude_accounts)]
pub struct NewClaudeAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub credential: String,
    pub config_dir: Option<String>,
    pub budget_window_hours: Option<i32>,
    pub budget_limit_usd: Option<f64>,
    pub budget_limit_tokens: Option<i64>,
    pub warn_threshold: f64,
    pub critical_threshold: f64,
    pub created_at: i64,
    pub updated_at: i64,
    pub refresh_token: Option<String>,
    pub token_expires_at: Option<i64>,
}

/// Mutable fields of an account. `None` leaves a field unchanged.
/// `credential` is `None` on a metadata-only edit so the UI never has to
/// round-trip the secret back just to rename or rebudget an account.
/// The doubly-wrapped budget fields distinguish "leave as-is" (outer
/// `None`) from "clear the budget" (`Some(None)`).
#[derive(AsChangeset, Debug, Default)]
#[diesel(table_name = claude_accounts)]
pub struct ClaudeAccountChanges {
    pub name: Option<String>,
    pub credential: Option<String>,
    pub budget_window_hours: Option<Option<i32>>,
    pub budget_limit_usd: Option<Option<f64>>,
    pub budget_limit_tokens: Option<Option<i64>>,
    pub warn_threshold: Option<f64>,
    pub critical_threshold: Option<f64>,
    pub updated_at: Option<i64>,
    pub refresh_token: Option<Option<String>>,
    pub token_expires_at: Option<Option<i64>>,
}

/// One Grok / xAI account the spawned `grok` CLI can run as. Mirrors
/// [`ClaudeAccount`]; see the `grok_accounts` migration for how each `kind`
/// (`"device"` / `"api_key"`) authenticates the CLI. For a `device` account
/// the `credential` is just the non-secret marker `"device"` — the real
/// credentials live in `config_dir/auth.json` (the per-account GROK_HOME).
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = grok_accounts)]
pub struct GrokAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub credential: String,
    pub config_dir: Option<String>,
    pub budget_window_hours: Option<i32>,
    pub budget_limit_usd: Option<f64>,
    pub budget_limit_tokens: Option<i64>,
    pub warn_threshold: f64,
    pub critical_threshold: f64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = grok_accounts)]
pub struct NewGrokAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub credential: String,
    pub config_dir: Option<String>,
    pub budget_window_hours: Option<i32>,
    pub budget_limit_usd: Option<f64>,
    pub budget_limit_tokens: Option<i64>,
    pub warn_threshold: f64,
    pub critical_threshold: f64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Mutable fields of a Grok account. `None` leaves a field unchanged; the
/// doubly-wrapped budget fields distinguish "leave as-is" (outer `None`)
/// from "clear the budget" (`Some(None)`). Mirrors [`ClaudeAccountChanges`].
#[derive(AsChangeset, Debug, Default)]
#[diesel(table_name = grok_accounts)]
pub struct GrokAccountChanges {
    pub name: Option<String>,
    pub credential: Option<String>,
    pub budget_window_hours: Option<Option<i32>>,
    pub budget_limit_usd: Option<Option<f64>>,
    pub budget_limit_tokens: Option<Option<i64>>,
    pub warn_threshold: Option<f64>,
    pub critical_threshold: Option<f64>,
    pub updated_at: Option<i64>,
}

/// One Moonshot AI / Kimi Code account the spawned `kimi` CLI can run as.
/// Mirrors [`GrokAccount`]; see the `kimi_accounts` migration for how each
/// `kind` (`"device"` / `"api_key"`) authenticates the CLI. For a `device`
/// account the `credential` is just the non-secret marker `"device"` — the
/// real OAuth tokens live inside `config_dir/config.toml` (the per-account
/// KIMI_CODE_HOME).
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = kimi_accounts)]
pub struct KimiAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub credential: String,
    pub config_dir: Option<String>,
    pub budget_window_hours: Option<i32>,
    pub budget_limit_usd: Option<f64>,
    pub budget_limit_tokens: Option<i64>,
    pub warn_threshold: f64,
    pub critical_threshold: f64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = kimi_accounts)]
pub struct NewKimiAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub credential: String,
    pub config_dir: Option<String>,
    pub budget_window_hours: Option<i32>,
    pub budget_limit_usd: Option<f64>,
    pub budget_limit_tokens: Option<i64>,
    pub warn_threshold: f64,
    pub critical_threshold: f64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Mutable fields of a Kimi account. `None` leaves a field unchanged; the
/// doubly-wrapped budget fields distinguish "leave as-is" (outer `None`)
/// from "clear the budget" (`Some(None)`). Mirrors [`GrokAccountChanges`].
#[derive(AsChangeset, Debug, Default)]
#[diesel(table_name = kimi_accounts)]
pub struct KimiAccountChanges {
    pub name: Option<String>,
    pub credential: Option<String>,
    pub budget_window_hours: Option<Option<i32>>,
    pub budget_limit_usd: Option<Option<f64>>,
    pub budget_limit_tokens: Option<Option<i64>>,
    pub warn_threshold: Option<f64>,
    pub critical_threshold: Option<f64>,
    pub updated_at: Option<i64>,
}

/// One OpenAI Codex CLI account the spawned `codex` CLI can run as.
/// Mirrors [`KimiAccount`]; see the `codex_accounts` migration. Kind is
/// always `"device"` (ChatGPT sign-in via `codex login --device-auth`).
/// The `credential` is the non-secret marker `"device"` — the real OAuth
/// tokens live inside `config_dir/auth.json` (the per-account CODEX_HOME).
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = codex_accounts)]
pub struct CodexAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub credential: String,
    pub config_dir: Option<String>,
    pub budget_window_hours: Option<i32>,
    pub budget_limit_usd: Option<f64>,
    pub budget_limit_tokens: Option<i64>,
    pub warn_threshold: f64,
    pub critical_threshold: f64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = codex_accounts)]
pub struct NewCodexAccount {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub credential: String,
    pub config_dir: Option<String>,
    pub budget_window_hours: Option<i32>,
    pub budget_limit_usd: Option<f64>,
    pub budget_limit_tokens: Option<i64>,
    pub warn_threshold: f64,
    pub critical_threshold: f64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Mutable fields of a Codex account. `None` leaves a field unchanged; the
/// doubly-wrapped budget fields distinguish "leave as-is" (outer `None`)
/// from "clear the budget" (`Some(None)`). Mirrors [`KimiAccountChanges`].
#[derive(AsChangeset, Debug, Default)]
#[diesel(table_name = codex_accounts)]
pub struct CodexAccountChanges {
    pub name: Option<String>,
    pub budget_window_hours: Option<Option<i32>>,
    pub budget_limit_usd: Option<Option<f64>>,
    pub budget_limit_tokens: Option<Option<i64>>,
    pub warn_threshold: Option<f64>,
    pub critical_threshold: Option<f64>,
    pub updated_at: Option<i64>,
}
// ── System Prompts ────────────────────────────────────

/// A named, reusable system prompt in the library. `name` is the stable
/// handle callers reference (unique); `source_url` records where an
/// imported prompt came from, `None` for hand-written ones.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = system_prompts)]
pub struct SystemPrompt {
    pub id: String,
    pub name: String,
    pub body: String,
    pub source_url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Insertable)]
#[diesel(table_name = system_prompts)]
pub struct NewSystemPrompt {
    pub id: String,
    pub name: String,
    pub body: String,
    pub source_url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

// ── Env Vars ─────────────────────────────────────

/// A user-defined environment variable, injected into the commands agents
/// run — never into the agent process itself (see `plugin::api::exec::exec_impl`,
/// which also masks secret values out of console output). Either
/// plaintext (`value` set, `encrypted = false`) or encrypted with a user's
/// login password (`ciphertext`/`nonce`/`kdf_salt` set, `encrypted = true`,
/// `encrypted_by` = the unlocking user's id). Scoped by `folder_id` (NULL =
/// global); `name` is unique per scope, and a folder var shadows a global
/// one with the same name for sessions in that folder.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = env_vars)]
pub struct EnvVar {
    pub id: String,
    pub name: String,
    pub value: Option<String>,
    pub ciphertext: Option<String>,
    pub nonce: Option<String>,
    pub kdf_salt: Option<String>,
    pub encrypted: bool,
    pub encrypted_by: Option<String>,
    pub folder_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = env_vars)]
pub struct NewEnvVar {
    pub id: String,
    pub name: String,
    pub value: Option<String>,
    pub ciphertext: Option<String>,
    pub nonce: Option<String>,
    pub kdf_salt: Option<String>,
    pub encrypted: bool,
    pub encrypted_by: Option<String>,
    pub folder_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

// ── SSH Keys ─────────────────────────────────────

/// A named SSH private key, encrypted at rest under the server-held vault
/// key (`service::ssh_keys::load_or_create_vault_key` — NOT a user
/// password, unlike `EnvVar`, since agents/workers/repeating tasks use
/// these headlessly). `private_key_ciphertext`/`private_key_nonce` hold the
/// AES-256-GCM-sealed private key PEM; `passphrase_ciphertext`/
/// `passphrase_nonce` optionally seal a passphrase the PEM itself is
/// encrypted under (set only when the imported key was passphrase-
/// protected). Never serialize the ciphertext/nonce fields into an API
/// response — routes build a dedicated view type instead.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = ssh_keys)]
pub struct SshKey {
    pub id: String,
    pub name: String,
    pub key_type: String,
    pub public_key: String,
    pub fingerprint: String,
    pub private_key_ciphertext: String,
    pub private_key_nonce: String,
    pub passphrase_ciphertext: Option<String>,
    pub passphrase_nonce: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<String>,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = ssh_keys)]
pub struct NewSshKey {
    pub id: String,
    pub name: String,
    pub key_type: String,
    pub public_key: String,
    pub fingerprint: String,
    pub private_key_ciphertext: String,
    pub private_key_nonce: String,
    pub passphrase_ciphertext: Option<String>,
    pub passphrase_nonce: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub created_by: Option<String>,
}

/// Rename-only changeset — the crypto fields are immutable after import/
/// generate (re-keying is a delete + re-import, not an update).
#[derive(AsChangeset, Debug)]
#[diesel(table_name = ssh_keys)]
pub struct SshKeyRename {
    pub name: String,
    pub updated_at: String,
}

// ── Devices ──────────────────────────────────────

/// An enrolled remote-control machine (the peckboard-agent daemon). The
/// daemon dials home over an outbound WebSocket and authenticates with a
/// one-time enrollment token; only the SHA-256 hex of that 32-byte token
/// is stored (`secret_hash`), never the token itself. `status` is one of
/// `active` / `disabled` (admin kill-switch) / `revoked` (see the
/// `device_status` consts). `last_seen_at` is an RFC3339 timestamp, NULL
/// until the device first connects.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = devices)]
pub struct Device {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub platform: String,
    /// Never serialized — `skip_serializing` keeps the credential hash out
    /// of any JSON this row is ever fed into (API bodies, WS frames,
    /// exports); `DeviceView` additionally omits it by construction.
    #[serde(skip_serializing)]
    pub secret_hash: String,
    pub status: String,
    pub last_seen_at: Option<String>,
    pub created_at: String,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = devices)]
pub struct NewDevice {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub platform: String,
    pub secret_hash: String,
    pub status: String,
    pub last_seen_at: Option<String>,
    pub created_at: String,
}

/// Valid `Device::status` values.
pub mod device_status {
    pub const ACTIVE: &str = "active";
    pub const DISABLED: &str = "disabled";
    pub const REVOKED: &str = "revoked";
}

// ── Remote-Access Devices ────────────────────────

/// A device paired for remote access through the relay. The 32-byte
/// pairing secret is stored sealed (AES-256-GCM under the server-held
/// `remote_access_key`, AAD = `id`) and only ever opened by
/// `service::remote_access`. Deliberately NOT `Serialize`: a row can't be
/// fed into a response by accident — routes build their own view.
#[derive(Queryable, Selectable, Clone)]
#[diesel(table_name = remote_devices)]
pub struct RemoteDevice {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub secret_ciphertext: Vec<u8>,
    pub secret_nonce: Vec<u8>,
    pub created_at: String,
    pub last_connected_at: Option<String>,
}

#[derive(Insertable)]
#[diesel(table_name = remote_devices)]
pub struct NewRemoteDevice {
    pub id: String,
    pub user_id: String,
    pub name: String,
    pub secret_ciphertext: Vec<u8>,
    pub secret_nonce: Vec<u8>,
    pub created_at: String,
    pub last_connected_at: Option<String>,
}

/// Pairing-v2 state of a remote-access device (`remote_device_enrollments`;
/// see the migration for the state machine). No row = legacy pairing. The
/// sealed blobs (`R`, and `S` once moved to the refuse loop) are only ever
/// opened by `service::remote_access`. Not `Serialize`, like
/// [`RemoteDevice`]: routes build their own view.
#[derive(Queryable, Selectable, Clone, Debug)]
#[diesel(table_name = remote_device_enrollments)]
pub struct RemoteDeviceEnrollment {
    pub device_id: String,
    /// `pending` | `staged` | `active` ([`enrollment_state`]).
    pub state: String,
    pub link_expires_at: Option<String>,
    pub device_pubkey: Option<Vec<u8>>,
    pub rendezvous_ciphertext: Option<Vec<u8>>,
    pub rendezvous_nonce: Option<Vec<u8>>,
    pub link_secret_ciphertext: Option<Vec<u8>>,
    pub link_secret_nonce: Option<Vec<u8>>,
    pub link_refuse_until: Option<String>,
    pub enrolled_at: Option<String>,
    pub enrolled_from: Option<String>,
    pub device_name_hint: Option<String>,
    pub activated_at: Option<String>,
    pub reuse_attempts: i32,
    pub last_reuse_at: Option<String>,
    pub last_reuse_from: Option<String>,
    pub created_at: String,
}

/// Valid `RemoteDeviceEnrollment::state` values.
pub mod enrollment_state {
    pub const PENDING: &str = "pending";
    pub const STAGED: &str = "staged";
    pub const ACTIVE: &str = "active";
}

#[derive(Insertable)]
#[diesel(table_name = remote_device_enrollments)]
pub struct NewRemoteDeviceEnrollment {
    pub device_id: String,
    pub state: String,
    pub link_expires_at: Option<String>,
    pub device_pubkey: Option<Vec<u8>>,
    pub rendezvous_ciphertext: Option<Vec<u8>>,
    pub rendezvous_nonce: Option<Vec<u8>>,
    pub enrolled_at: Option<String>,
    pub enrolled_from: Option<String>,
    pub device_name_hint: Option<String>,
    pub created_at: String,
}

/// One bridged remote-agent action against a device — the audit log the
/// Agents panel's recent-actions drawer renders. `args_summary` is a
/// short redacted summary of the request arguments (never the payload
/// itself and never any output); `status` is `ok` or a short failure
/// word (`offline` / `timeout` / `disconnected` / `error`).
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = device_activity)]
pub struct DeviceActivity {
    pub id: String,
    pub device_id: String,
    pub session_id: Option<String>,
    pub capability: String,
    pub args_summary: String,
    pub status: String,
    pub created_at: String,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = device_activity)]
pub struct NewDeviceActivity {
    pub id: String,
    pub device_id: String,
    pub session_id: Option<String>,
    pub capability: String,
    pub args_summary: String,
    pub status: String,
    pub created_at: String,
}

/// A relay held for the voice assistant session (`service::voice_gate`):
/// another session's question or turn-end update, or a due Assistant-target
/// repeating task, waiting until the user is quiet and the topic fits.
/// `kind` is `question`, `update` or `scheduled`; `question_event_id` is set
/// for questions; `source_session_id` is `None` only for `scheduled` (a due
/// task, or a hand-off from another assistant, whose sender is then named
/// in `source_name` so it outlives that assistant). `delivered_at` is set
/// once the relay was handed to the assistant: the row is deleted when that
/// turn ends. `run_id` is the repeating-task run of a scheduled task.
#[derive(Queryable, Selectable, Insertable, Debug, Clone)]
#[diesel(table_name = voice_relay_queue)]
pub struct VoiceRelayItem {
    pub id: String,
    pub voice_session_id: String,
    pub source_session_id: Option<String>,
    pub kind: String,
    pub question_event_id: Option<String>,
    pub text: String,
    pub summary: String,
    pub created_at: String,
    pub delivered_at: Option<String>,
    pub source_name: Option<String>,
    pub run_id: Option<String>,
}

/// "This voice session sent work to that session: report back when it
/// finishes" (`service::voice_relay` links), persisted so a restart keeps it.
#[derive(Queryable, Selectable, Insertable, Debug, Clone, PartialEq)]
#[diesel(table_name = voice_session_links)]
pub struct VoiceSessionLink {
    pub target_session_id: String,
    pub voice_session_id: String,
    pub created_at: String,
}

/// A message from another session held for a chat session while the user
/// is actively talking to it (focus mode, `service::chat_focus`).
/// `source_session_id` goes NULL if the sender is deleted; `source_name`
/// keeps who sent it. Deleted on delivery.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = chat_focus_queue)]
pub struct ChatFocusItem {
    pub id: String,
    pub session_id: String,
    pub source_session_id: Option<String>,
    pub source_name: String,
    pub text: String,
    pub created_at: String,
}
// ── TTS Lexicon ──────────────────────────────────

/// A custom TTS pronunciation (`service::tts::lexicon`). `word` is the
/// lowercased match key; `display` the word as typed. `source` is
/// `default` (built-in seed) or `user`.
#[derive(Queryable, Selectable, Insertable, AsChangeset, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = tts_lexicon, treat_none_as_null = true)]
pub struct TtsLexiconEntry {
    pub word: String,
    pub display: String,
    pub respelling: Option<String>,
    pub phonemes: String,
    pub source: String,
    pub updated_at: String,
}

/// A word misaki had no pronunciation for, with how often it was spoken.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = tts_unknown_words)]
pub struct TtsUnknownWord {
    pub word: String,
    pub count: i64,
    pub first_seen: String,
    pub last_seen: String,
}
// ── Voice Prompt Versions ────────────────────────

/// One saved version of the voice assistant's system prompt
/// (`service::voice_prompt`). The newest row is active; `source` is
/// `default` (reset — the live built-in is active, `content` is a
/// snapshot), `user` or `assistant`.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = voice_prompt_versions)]
pub struct VoicePromptVersion {
    pub id: String,
    pub content: String,
    pub source: String,
    pub note: Option<String>,
    pub created_at: String,
    pub created_by: Option<String>,
}

// ── Pending Actions ──────────────────────────────

/// One gated tool call parked for a human confirmation
/// (`service::voice_actions`). `status` is `pending`, `confirmed`,
/// `cancelled` or `expired`; rows are kept as the audit log.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = pending_actions)]
pub struct PendingAction {
    pub id: String,
    pub user_id: String,
    pub session_id: String,
    pub channel: String,
    pub tool: String,
    pub args_json: String,
    pub summary: String,
    pub status: String,
    pub created_at: String,
    pub expires_at: String,
    pub resolved_at: Option<String>,
    pub resolved_by: Option<String>,
    pub result_json: Option<String>,
}

// ── Voice Topics ─────────────────────────────────

/// One topic on the voice assistant's ring (the full-page Assistant view),
/// curated by the assistant model's `assistant_topics` tool
/// (`service::voice_topics`). `kind` is `conversation`, `session` or
/// `project`; the latter two point at `ref_id`. `status` is `open` or
/// `closed`; at most one topic per voice session `is_current`.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = voice_topics)]
pub struct VoiceTopic {
    pub id: String,
    pub session_id: String,
    pub kind: String,
    pub title: String,
    pub summary: Option<String>,
    pub ref_id: Option<String>,
    pub status: String,
    pub is_current: bool,
    pub created_at: String,
    pub updated_at: String,
}

// ── Assistants ────────────────────────────────────
/// Network speaker configured by an admin. `address` is resolved and
/// checked again on every connection, then pinned for the request.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = audio_outputs)]
pub struct AudioOutput {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub address: String,
    pub sample_rate: i32,
    pub volume: f64,
    pub allow_public_address: bool,
    pub created_at: String,
    pub updated_at: String,
    /// Speaker microphones: core holds one hub WebSocket while this is on.
    pub mic_enabled: bool,
    /// Hub WebSocket (`ws://host:8080/`); `None` = port 8080 on the speaker host.
    pub hub_url: Option<String>,
    /// Optional hub token. Write-only: never serialized to clients.
    #[serde(skip_serializing)]
    pub hub_token: Option<String>,
    /// Equalizer gains in dB, -12..=12 (0 = flat): low shelf 120 Hz, peak
    /// 1 kHz, high shelf 4 kHz (`service::audio_outputs::eq`).
    pub eq_bass_db: f64,
    pub eq_mid_db: f64,
    pub eq_treble_db: f64,
}

/// One named voice assistant (`db::crud::assistants`). `job` is its role
/// and instructions, added to the shared voice rules; `voice` is a TTS
/// voice id (`None` = the browser's chosen voice); `session_id` is the
/// voice session holding its conversation, `None` until first opened.
/// Exactly one row `is_default`: who answers when no name is said.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = assistants)]
pub struct Assistant {
    pub id: String,
    pub name: String,
    pub job: String,
    pub voice: Option<String>,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub template: Option<String>,
    pub session_id: Option<String>,
    pub is_default: bool,
    pub position: i32,
    pub created_at: String,
    pub updated_at: String,
    /// The preset this assistant was installed from (`None` = made by
    /// hand): its skill source (`None` for a private preset)...
    pub origin_source_id: Option<String>,
    /// ...its name there...
    pub origin_slug: Option<String>,
    /// ...and the version installed.
    pub origin_version: Option<String>,
    /// Deprecated since speakers became standalone: never read or written,
    /// and not sent to clients.
    #[serde(skip_serializing)]
    pub audio_output_id: Option<String>,
    pub speech_rate: f64,
    /// Said near a speaker, addresses this assistant. Unique (case- and
    /// punctuation-insensitive); `None` = cannot be woken from a speaker.
    pub wake_phrase: Option<String>,
}

/// One entry of the voice Assistant's temporary memory
/// (`service::assistant_memory`): a short fact recorded at a topic boundary.
/// `kind` is `did`, `learned` or `pending`; `source` is `assistant` (the
/// model wrote it) or `fallback` (topic title + ring summary, written when a
/// topic ended without one). Rows are written only through
/// `Db::insert_assistant_memory`, whose input carries redacted text.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq, Eq)]
#[diesel(table_name = assistant_memories)]
pub struct AssistantMemory {
    pub id: String,
    pub voice_session_id: String,
    pub topic_id: Option<String>,
    pub topic_title: String,
    pub kind: String,
    pub summary: String,
    pub ref_kind: Option<String>,
    pub ref_id: Option<String>,
    pub source: String,
    pub created_at: String,
    pub expires_at: String,
}
// ── Agent Vars ───────────────────────────────────

/// A user-defined agent variable: plain name/value state agents read AND
/// write via the MCP tools (`list_variables` / `set_variable` /
/// `delete_variable`) and users manage in Settings. Scoped by `folder_id`
/// (NULL = global); `name` is unique per scope, and a folder var shadows a
/// global one with the same name. Never injected into command environments
/// and never encrypted — values are agent-readable by design, so they must
/// not hold secrets.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = agent_vars)]
pub struct AgentVar {
    pub id: String,
    pub name: String,
    pub value: String,
    pub folder_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = agent_vars)]
pub struct NewAgentVar {
    pub id: String,
    pub name: String,
    pub value: String,
    pub folder_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}
// ── Plans ────────────────────────────────────────

/// A durable plan authored by a session. Survives model switches,
/// termination, and clear_session because it lives in its own table.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = plans)]
pub struct Plan {
    pub id: String,
    /// Creator session (worker or chat).
    pub session_id: String,
    /// Set when the creator is a worker on a card.
    pub card_id: Option<String>,
    pub project_id: Option<String>,
    pub title: String,
    pub markdown: String,
    /// proposed | commenting | revising | approved | implementing |
    /// implemented | reviewed
    pub status: String,
    pub version: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Insertable, Debug, Default)]
#[diesel(table_name = plans)]
pub struct NewPlan {
    pub id: String,
    pub session_id: String,
    pub card_id: Option<String>,
    pub project_id: Option<String>,
    pub title: String,
    pub markdown: String,
    pub status: String,
    pub version: i32,
    pub created_at: String,
    pub updated_at: String,
}
// ── Session memories ─────────────────────────────

/// One entry in a session's durable memory pool. Written by the agent via
/// the `memory_*` MCP tools, rendered into the system prompt on every
/// spawn. Survives `clear_session` and compaction; deleted with the session
/// (FK cascade).
#[derive(Queryable, Selectable, Serialize, Debug, Clone, PartialEq, Eq)]
#[diesel(table_name = session_memories)]
pub struct SessionMemory {
    pub id: String,
    pub session_id: String,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
    /// Short-term note: deleted once this time passes. `None` = never
    /// expires (every note written before short-term memory existed).
    pub expires_at: Option<String>,
    /// Where it came from: `None` for a note the agent or the user wrote,
    /// `memory:<name>@<version>` for one installed from a memory item.
    pub origin: Option<String>,
    /// The memory item's note category (`fact`, `convention`, …) for an
    /// installed note; `None` for one the agent or the user wrote.
    pub category: Option<String>,
}

#[derive(Insertable, Debug, Default)]
#[diesel(table_name = session_memories)]
pub struct NewSessionMemory {
    pub id: String,
    pub session_id: String,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
    pub expires_at: Option<String>,
    pub origin: Option<String>,
    pub category: Option<String>,
}

/// One long-term memory note of a folder: architecture, a design decision,
/// code structure, project layout, or a working convention. Shared by every
/// session in the folder, rendered into their system prompt on spawn, never
/// expires; deleted with the folder (FK cascade).
#[derive(Queryable, Selectable, Serialize, Debug, Clone, PartialEq, Eq)]
#[diesel(table_name = folder_memories)]
pub struct FolderMemory {
    pub id: String,
    pub folder_id: String,
    pub category: String,
    pub title: String,
    pub content: String,
    pub source_session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Insertable, Debug, Default)]
#[diesel(table_name = folder_memories)]
pub struct NewFolderMemory {
    pub id: String,
    pub folder_id: String,
    pub category: String,
    pub title: String,
    pub content: String,
    pub source_session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

// ── Teams ─────────────────────────────────────────

/// A team of PeckBoard servers this server founded, belongs to, has asked
/// to join, or was in (`state`: member | pending | left | removed).
/// `log_len` / `log_head` pin the newest membership-log state this server
/// has verified. Never serialized as is: `invite_secret` must not leave the
/// server (`service::teams` builds the view).
#[derive(Queryable, Selectable, Insertable, AsChangeset, Debug, Clone, PartialEq, Eq)]
#[diesel(table_name = teams)]
#[diesel(treat_none_as_null = true)]
pub struct TeamRow {
    pub id: String,
    pub name: String,
    pub state: String,
    pub role: Option<String>,
    pub log_len: i64,
    pub log_head: String,
    pub request_id: Option<String>,
    pub invite_id: Option<String>,
    pub invite_secret: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// An open invite this server created; `secret` never leaves the server.
#[derive(Queryable, Selectable, Insertable, Debug, Clone, PartialEq, Eq)]
#[diesel(table_name = team_invites)]
pub struct TeamInviteRow {
    pub invite_id: String,
    pub team_id: String,
    pub secret: String,
    pub expires_at: String,
    pub created_at: String,
}
// ── Document Reviews ─────────────────────────────

/// A review pass over one markdown document. The document's text lives in
/// [`DocReviewVersion`] rows (one per revision), never on this row, so no
/// revision can silently overwrite an earlier one.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = doc_reviews)]
pub struct DocReview {
    pub id: String,
    pub title: String,
    /// file | report | plan — selects the source adapter.
    pub source_kind: String,
    /// Addresses the document within its `source_kind`:
    /// file -> "<folder_id>:<relative/path.md>", report ->
    /// "<YYYY-MM-DD>/<file.md>", plan -> "<plan_id>".
    pub source_ref: String,
    pub folder_id: Option<String>,
    pub project_id: Option<String>,
    /// The review AI session, created lazily on the first pass. Nulled if
    /// that session is later deleted.
    pub session_id: Option<String>,
    /// annotating | running | needs_input | approved
    pub status: String,
    /// Highest version number in `doc_review_versions` for this review.
    pub current_version: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Insertable, Debug, Default)]
#[diesel(table_name = doc_reviews)]
pub struct NewDocReview {
    pub id: String,
    pub title: String,
    pub source_kind: String,
    pub source_ref: String,
    pub folder_id: Option<String>,
    pub project_id: Option<String>,
    pub session_id: Option<String>,
    pub status: String,
    pub current_version: i32,
    pub created_at: String,
    pub updated_at: String,
}

/// One immutable snapshot of the document under review.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = doc_review_versions)]
pub struct DocReviewVersion {
    pub review_id: String,
    pub version: i32,
    pub markdown: String,
    /// What changed in this version ("initial", the assistant's revision
    /// note, or "revert to vN").
    pub note: String,
    /// user | assistant
    pub created_by: String,
    pub created_at: String,
}

/// Version metadata without the markdown body — what the history list
/// needs. Selecting the body for every version would ship the whole
/// document N times just to render a list of revisions.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = doc_review_versions)]
pub struct DocReviewVersionMeta {
    pub review_id: String,
    pub version: i32,
    pub note: String,
    pub created_by: String,
    pub created_at: String,
}

#[derive(Insertable, Debug, Default)]
#[diesel(table_name = doc_review_versions)]
pub struct NewDocReviewVersion {
    pub review_id: String,
    pub version: i32,
    pub markdown: String,
    pub note: String,
    pub created_by: String,
    pub created_at: String,
}

/// A user annotation anchored to a line range of a given version.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = doc_review_comments)]
pub struct DocReviewComment {
    pub id: String,
    pub review_id: String,
    /// Document version the line range refers to.
    pub version: i32,
    /// 1-based inclusive line range in that version's markdown.
    pub start_line: i32,
    pub end_line: i32,
    /// Snapshot of the annotated text, for display after a revision moves
    /// the lines.
    pub quote: Option<String>,
    /// comment | suggest | wrong | expand | shorten
    pub kind: String,
    pub body: String,
    /// pending | sent | fixed | declined | answered
    pub status: String,
    /// How the assistant resolved it, set alongside a terminal status.
    pub resolution_note: Option<String>,
    pub created_at: String,
    /// Set when the annotation was imported from somewhere else —
    /// `github_pr` plus the GitHub review-comment id. A resolution on one of
    /// these is replied back to that thread.
    pub external_kind: Option<String>,
    pub external_id: Option<String>,
}

#[derive(Insertable, Debug, Default)]
#[diesel(table_name = doc_review_comments)]
pub struct NewDocReviewComment {
    pub id: String,
    pub review_id: String,
    pub version: i32,
    pub start_line: i32,
    pub end_line: i32,
    pub quote: Option<String>,
    pub kind: String,
    pub body: String,
    pub status: String,
    pub resolution_note: Option<String>,
    pub created_at: String,
    pub external_kind: Option<String>,
    pub external_id: Option<String>,
}

/// The pull request a file review is tied to.
#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = doc_review_pr_links)]
pub struct DocReviewPrLink {
    pub review_id: String,
    pub owner: String,
    pub repo: String,
    pub number: i32,
    /// Repo-relative path of the reviewed file, matched against the `path`
    /// GitHub reports on each review comment.
    pub file_path: String,
    pub last_synced_at: Option<String>,
    pub created_at: String,
}

#[derive(Insertable, Debug, Default)]
#[diesel(table_name = doc_review_pr_links)]
pub struct NewDocReviewPrLink {
    pub review_id: String,
    pub owner: String,
    pub repo: String,
    pub number: i32,
    pub file_path: String,
    pub last_synced_at: Option<String>,
    pub created_at: String,
}

// ── Custom workflows ─────────────────────────────────────────────────

#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = custom_workflows)]
pub struct CustomWorkflowRow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub priority: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone)]
#[diesel(table_name = custom_workflow_steps)]
pub struct CustomWorkflowStepRow {
    pub workflow_id: String,
    pub position: i32,
    pub step: String,
    pub instructions: String,
}

// ── MFA ──────────────────────────────────────────────────────────────

#[derive(Queryable, Selectable, Serialize, Debug, Clone)]
#[diesel(table_name = mfa_methods)]
pub struct MfaMethodRow {
    pub id: String,
    pub user_id: String,
    pub kind: String,
    pub label: Option<String>,
    pub secret_ct: Option<String>,
    pub secret_nonce: Option<String>,
    pub last_timestep: Option<i64>,
    pub created_at: String,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = mfa_methods)]
pub struct NewMfaMethod {
    pub id: String,
    pub user_id: String,
    pub kind: String,
    pub label: Option<String>,
    pub secret_ct: Option<String>,
    pub secret_nonce: Option<String>,
    pub last_timestep: Option<i64>,
    pub created_at: String,
}

#[derive(Queryable, Selectable, Debug, Clone)]
#[diesel(table_name = mfa_recovery_codes)]
pub struct MfaRecoveryCode {
    pub id: String,
    pub user_id: String,
    pub code_hash: String,
    pub used_at: Option<String>,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = mfa_recovery_codes)]
pub struct NewMfaRecoveryCode {
    pub id: String,
    pub user_id: String,
    pub code_hash: String,
    pub used_at: Option<String>,
}

#[derive(Queryable, Selectable, Debug, Clone)]
#[diesel(table_name = mfa_challenges)]
pub struct MfaChallengeRow {
    pub id: String,
    pub user_id: String,
    pub token_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub consumed_at: Option<i64>,
    pub failures: i32,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = mfa_challenges)]
pub struct NewMfaChallenge {
    pub id: String,
    pub user_id: String,
    pub token_hash: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub consumed_at: Option<i64>,
    pub failures: i32,
}

#[derive(Queryable, Selectable, Debug, Clone)]
#[diesel(table_name = mfa_pending)]
pub struct MfaPending {
    pub id: String,
    pub user_id: String,
    pub kind: String,
    pub secret_ct: String,
    pub secret_nonce: String,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Insertable, Debug)]
#[diesel(table_name = mfa_pending)]
pub struct NewMfaPending {
    pub id: String,
    pub user_id: String,
    pub kind: String,
    pub secret_ct: String,
    pub secret_nonce: String,
    pub created_at: i64,
    pub expires_at: i64,
}

// ── OAuth clients (client_credentials for `/mcp`) ──────────────────────

/// An OAuth `client_credentials` client allowed to call `/mcp` as its
/// backing session (`session_id`). `secret_hash` is the SHA-256 (hex) of the
/// client secret; the secret itself is never stored. Never serialized as-is
/// — the admin API projects it to a view without the hash.
#[derive(Queryable, Selectable, Insertable, Debug, Clone)]
#[diesel(table_name = oauth_clients)]
pub struct OAuthClient {
    pub id: String,
    pub name: String,
    pub client_id: String,
    pub secret_hash: String,
    pub folder_id: String,
    pub project_id: Option<String>,
    pub session_id: String,
    pub created_by: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
}

/// An issued access token, keyed by the SHA-256 (hex) of the bearer value.
/// `expires_at` is RFC3339 UTC at second precision (`…Z`), so string
/// comparison orders it correctly.
#[derive(Queryable, Selectable, Insertable, Debug, Clone)]
#[diesel(table_name = oauth_access_tokens)]
pub struct OAuthAccessToken {
    pub token_hash: String,
    pub oauth_client_id: String,
    pub expires_at: String,
    pub created_at: String,
}

// ── TLS certificates (multi-cert SNI + Let's Encrypt DNS-01) ───────────

/// Stored DNS provider credentials for ACME DNS-01 (`service::acme::dns`).
/// `credentials` is the JSON field map the provider reads. Never serialized
/// as-is — the settings API masks the secret fields.
#[derive(Queryable, Selectable, Insertable, Debug, Clone)]
#[diesel(table_name = dns_credentials)]
pub struct DnsCredentialRow {
    pub id: String,
    pub provider: String,
    pub label: String,
    pub credentials: String,
    pub created_at: String,
}

/// A certificate the HTTPS listener serves by SNI. `domains` is a JSON
/// array of SANs; key material lives under `<data>/certs/managed/<id>/`.
#[derive(Queryable, Selectable, Insertable, Debug, Clone)]
#[diesel(table_name = tls_certificates)]
pub struct TlsCertificateRow {
    pub id: String,
    pub source: String,
    pub domains: String,
    pub dns_credential_id: Option<String>,
    pub acme_email: Option<String>,
    pub staging: bool,
    pub status: String,
    pub last_error: Option<String>,
    pub not_after: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

// ── Skills (service::skills) ───────────────────────────────────────────

/// Where non-local skills come from: a `public` index.json URL or a `team`
/// git repo. `secret_ref` names a credential (`ssh_key:<id>` /
/// `env:<NAME>`), never holds one.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = skill_sources)]
pub struct SkillSourceRow {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub url: String,
    pub branch: String,
    pub secret_ref: Option<String>,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    /// The Team a team source belongs to (`None` = not linked). A preset
    /// part written `team:<team_id>` is read from this source.
    pub team_id: Option<String>,
}

/// An installed item of the skills system (local, or a subscribed remote
/// one): a skill, or an assistant preset (`kind`, see
/// `service::skills::Kind`). `version` is the newest stored version; `tags`
/// is a JSON string array.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = skills)]
pub struct SkillRow {
    pub id: String,
    pub scope: String,
    pub source_id: Option<String>,
    pub name: String,
    pub description: String,
    pub tags: String,
    pub version: String,
    pub created_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// `skill` or `assistant`. Read it through `service::skills::Kind`.
    pub kind: String,
    /// Off = still installed, but no agent session gets it. Only means
    /// something for a skill.
    pub enabled: bool,
}

/// One immutable stored version of a skill body.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = skill_versions)]
pub struct SkillVersionRow {
    pub id: String,
    pub skill_id: String,
    pub version: String,
    pub body: String,
    pub sha256: String,
    pub created_at: String,
}

/// A subscription to a remote skill; `pinned_version` NULL = latest.
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = skill_subscriptions)]
pub struct SkillSubscriptionRow {
    pub skill_id: String,
    pub pinned_version: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// A named bundle of skills (members by skill name in
/// `skill_group_members`).
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = skill_groups)]
pub struct SkillGroupRow {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub scope: String,
    pub source_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = skill_group_members)]
pub struct SkillGroupMemberRow {
    pub group_id: String,
    pub skill_name: String,
}

/// A skill or group assigned to a session (exactly one of the two ids).
#[derive(Queryable, Selectable, Insertable, Serialize, Debug, Clone, PartialEq)]
#[diesel(table_name = session_skills)]
pub struct SessionSkillRow {
    pub id: String,
    pub session_id: String,
    pub skill_id: Option<String>,
    pub group_id: Option<String>,
    pub created_at: String,
}

//! Human confirmation policy and server-issued one-time confirmations
//! ("pending actions") for user-owned voice and chat sessions.
//!
//! Most MCP tools run immediately. Actions matching the hub websites'
//! confirmation class wait for the same explicit user approval when an agent
//! calls them, and deleting another voice assistant keeps its existing gate.
//! A gated call is never trusted to the model's own say-so:
//!
//! 1. An owned voice or chat session calls a [`ToolPolicy::Gated`] tool.
//!    [`gate_call`] does NOT run it: it stores the exact call (tool + args) as
//!    `pending_actions` row, with a summary rendered by the server from the
//!    args (never model prose), and returns "awaiting user confirmation".
//! 2. The web voice panel shows the action with Confirm / Cancel. Only the
//!    owning user's press on the authenticated route
//!    (`POST /api/voice/actions/:id/{confirm,cancel}`) resolves it. A spoken
//!    "yes" reaches that same route from the browser's own recognizer.
//! 3. [`confirm`] flips the row `pending → confirmed` in one conditional
//!    UPDATE (single use, unexpired, owner only) and hands back a
//!    [`ConfirmedAction`]: the only way to run a gated call
//!    (`mcp_server::run_confirmed_action`). It runs the STORED call.
//!
//! Nothing the model writes — a `confirmed: true` argument, "yes" in its
//! text, a relayed "User: yes" — reaches any of this. Rows are kept as the
//! audit log. `channel` is `web` today; IM / phone channels reuse the same
//! rows and the same confirm / cancel calls.

use serde_json::{Value, json};

use crate::db::Db;
use crate::db::models::{PendingAction, Session};
use crate::service::voice_relay::{RELAY_PREFIX, VOICE_EXPERT_KIND};
use crate::ws::broadcaster::{Broadcaster, WsEvent};
use peckboard_skill_format::actions::{
    ActionClass, ActionKind, ApproveJoinParams, JoinRole, WebAction,
};

/// Channel of an action confirmed on the web voice panel.
pub const CHANNEL_WEB: &str = "web";

/// How long a parked action stays confirmable.
pub const ACTION_TTL_SECS: i64 = 5 * 60;

/// WS event on the voice session's stream: an action was parked or
/// resolved, so the panel refetches its list.
pub const VOICE_ACTION_EVENT: &str = "voice-action";

/// What the voice session may do with a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPolicy {
    /// Runs immediately.
    Free,
    /// Parked for human confirmation before dispatch.
    Gated,
}

/// Confirmation policy for one MCP call. Ordinary tools run unconfirmed;
/// grouped hub actions mirror the website safety boundary.
pub fn policy(tool: &str, args: &Value) -> ToolPolicy {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let params = args.get("params").unwrap_or(args);
    let role = params
        .get("role")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("member");
    let class = match tool {
        "assistant_delete" => Some(ActionKind::DeleteAssistant.class()),
        "assistant_update" if args.get("job").is_some() || args.get("skills").is_some() => {
            Some(ActionKind::Update.class())
        }
        "skill_create"
        | "skill_update"
        | "skill_set_version"
        | "skill_source_sync"
        | "skill_sync_fork"
        | "skill_merge_request_create"
        | "skill_merge_request_comment"
        | "skill_merge_request_merge"
        | "skill_merge_request_close" => Some(ActionKind::Update.class()),
        "skill_delete" | "skill_unsubscribe" => Some(ActionKind::RemoveSkill.class()),
        "skill_subscribe" | "skill_fork" => Some(ActionKind::Install.class()),
        "skill_set_enabled" => Some(ActionKind::SetEnabled.class()),
        "skill_publish" => Some(ActionKind::Publish.class()),
        "skills_hub" => match action {
            "install" | "create_source" | "accept_request" | "fork" => {
                Some(ActionKind::Install.class())
            }
            "delete" | "uninstall" | "delete_source" | "close_merge_request" => {
                Some(ActionKind::RemoveSkill.class())
            }
            "set_enabled" => Some(ActionKind::SetEnabled.class()),
            "publish" => Some(ActionKind::Publish.class()),
            "create"
            | "update"
            | "set_version"
            | "sync_source"
            | "set_source_team"
            | "sync_fork"
            | "create_merge_request"
            | "comment_merge_request"
            | "merge" => Some(ActionKind::Update.class()),
            _ => None,
        },
        "assistant_hub" => match action {
            "add" | "install" => Some(ActionKind::Install.class()),
            "delete" => Some(ActionKind::RemoveSkill.class()),
            "delete_assistant" => Some(ActionKind::DeleteAssistant.class()),
            "share" | "publish" => Some(ActionKind::Publish.class()),
            "unpublish" => Some(ActionKind::Unpublish.class()),
            "update" | "update_assistant" | "restore" => Some(ActionKind::Update.class()),
            _ => None,
        },
        "memory_hub" => match action {
            "add" | "install" => Some(ActionKind::Install.class()),
            "delete" => Some(ActionKind::RemoveSkill.class()),
            "share" | "publish" => Some(ActionKind::Publish.class()),
            _ => None,
        },
        "team_hub" => match action {
            "approve_request" => Some(
                WebAction::ApproveJoin(ApproveJoinParams {
                    team_id: String::new(),
                    request_id: String::new(),
                    role: if role == "admin" {
                        JoinRole::Admin
                    } else {
                        JoinRole::Member
                    },
                })
                .class(),
            ),
            "forget" | "leave" => Some(ActionKind::LeaveTeam.class()),
            "set_role" | "remove_member" | "revoke_invite" => {
                Some(ActionKind::RemoveMember.class())
            }
            "transfer" => Some(ActionKind::Transfer.class()),
            _ => None,
        },
        _ => None,
    };
    if class == Some(ActionClass::Confirm) {
        ToolPolicy::Gated
    } else {
        ToolPolicy::Free
    }
}

fn is_hub_tool(tool: &str) -> bool {
    matches!(
        tool,
        "skills_hub" | "assistant_hub" | "memory_hub" | "team_hub"
    )
}

fn canonicalize_hub_action(tool: &str, args: &mut Value) -> anyhow::Result<()> {
    if !is_hub_tool(tool) {
        return Ok(());
    }
    let object = args
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("hub tool arguments must be an object"))?;
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("give action"))?
        .to_string();
    object.insert("action".into(), action.into());
    Ok(())
}

/// Outcome of [`gate_call`].
pub enum Gate {
    /// A free tool may dispatch normally.
    Proceed,
    /// Parked; return this to the model instead of running the tool.
    Parked(Value),
}

fn is_voice(s: &Session) -> bool {
    s.expert_kind.as_deref() == Some(VOICE_EXPERT_KIND)
}

fn is_owned_voice_or_chat(s: &Session) -> bool {
    s.user_id.is_some() && !s.is_worker && (is_voice(s) || !s.is_expert)
}

/// Fixed-width UTC timestamp, so `expires_at` compares correctly as text.
fn ts(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn now() -> String {
    ts(chrono::Utc::now())
}

/// The confirmation gate at dispatch. Hub action names are canonicalized
/// before classification and dispatch. Free tools proceed. Gated tools are
/// parked only for an owned voice or ordinary chat session; every other caller
/// fails closed. A model-sent `confirmed` argument is dropped and means nothing.
pub async fn gate_call(
    db: &Db,
    broadcaster: &Broadcaster,
    caller_session_id: &str,
    tool: &str,
    args: &mut Value,
) -> anyhow::Result<Gate> {
    if let Some(o) = args.as_object_mut() {
        o.remove("confirmed");
    }
    canonicalize_hub_action(tool, args)?;
    let policy = policy(tool, args);
    let session = if is_hub_tool(tool) || policy == ToolPolicy::Gated {
        Some(
            db.get_session(caller_session_id)
                .await?
                .filter(is_owned_voice_or_chat)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "tool '{tool}' is available only to an owned voice or ordinary chat session"
                    )
                })?,
        )
    } else {
        None
    };
    match policy {
        ToolPolicy::Free => Ok(Gate::Proceed),
        ToolPolicy::Gated => {
            let session = session
                .ok_or_else(|| anyhow::anyhow!("confirmation gate lost its owned session"))?;
            // Refuse an unknown or default assistant before making a confirmation
            // card. Store the canonical id so confirmation cannot resolve a later
            // assistant that happens to reuse the same name.
            if tool == "assistant_delete" {
                let selector = args
                    .get("assistant")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("give assistant (an assistant id or name)"))?;
                let target = crate::service::mcp_server::resolve_assistant(db, selector).await?;
                if target.is_default {
                    anyhow::bail!(
                        "{} is the default assistant and cannot be deleted",
                        target.name
                    );
                }
                if let Some(object) = args.as_object_mut() {
                    object.insert("assistant".into(), target.id.into());
                }
            }
            let action = create(db, &session, CHANNEL_WEB, tool, args).await?;
            broadcast(broadcaster, &action);
            Ok(Gate::Parked(json!({
                "status": "awaiting_confirmation",
                "action_id": action.id,
                "summary": action.summary,
                "message": format!(
                    "Awaiting user confirmation, action {}. Nothing has run. The user sees a \
                     Confirm / Cancel card for: {}. Tell them in one sentence what is waiting; \
                     do not call the tool again.",
                    action.id, action.summary
                ),
            })))
        }
    }
}

/// Park one gated call for `session`'s owner.
pub async fn create(
    db: &Db,
    session: &Session,
    channel: &str,
    tool: &str,
    args: &Value,
) -> anyhow::Result<PendingAction> {
    let Some(user_id) = session.user_id.clone() else {
        anyhow::bail!(
            "tool '{tool}' needs the user's confirmation, but this session has no owner to ask"
        );
    };
    let created = chrono::Utc::now();
    let row = PendingAction {
        id: uuid::Uuid::new_v4().to_string(),
        user_id,
        session_id: session.id.clone(),
        channel: channel.to_string(),
        tool: tool.to_string(),
        args_json: args.to_string(),
        summary: summarize(db, tool, args).await,
        status: "pending".into(),
        created_at: ts(created),
        expires_at: ts(created + chrono::Duration::seconds(ACTION_TTL_SECS)),
        resolved_at: None,
        resolved_by: None,
        result_json: None,
    };
    db.insert_pending_action(row.clone()).await?;
    tracing::info!(
        action_id = %row.id, session_id = %row.session_id, user_id = %row.user_id,
        tool, summary = %row.summary, "pending action created"
    );
    Ok(row)
}

/// Tell browsers on the action's session stream to refetch.
pub fn broadcast(broadcaster: &Broadcaster, action: &PendingAction) {
    broadcaster.broadcast(WsEvent {
        event_type: VOICE_ACTION_EVENT.into(),
        session_id: action.session_id.clone(),
        data: json!({ "id": action.id, "status": action.status }),
    });
}

/// `user_id`'s open actions (expiring stale ones first).
pub async fn list_open(db: &Db, user_id: &str) -> anyhow::Result<Vec<PendingAction>> {
    let now = now();
    db.expire_pending_actions(&now).await?;
    db.list_open_pending_actions(user_id, &now).await
}

/// Why a confirm / cancel did nothing.
#[derive(Debug)]
pub enum ActionError {
    /// No such action for this user.
    NotFound,
    /// Already confirmed, cancelled, or expired.
    Resolved(String),
    Expired,
    Failed(anyhow::Error),
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ActionError::NotFound => write!(f, "action not found"),
            ActionError::Resolved(s) => write!(f, "action already {s}"),
            ActionError::Expired => write!(f, "action expired; ask the assistant again"),
            ActionError::Failed(e) => write!(f, "{e}"),
        }
    }
}

impl From<anyhow::Error> for ActionError {
    fn from(e: anyhow::Error) -> Self {
        ActionError::Failed(e)
    }
}

// Proof token: bearer won the single-use `pending → confirmed` transition
// of a pending action for its owner via `confirm`, i.e. a human pressed
// Confirm on an authenticated route. See `routes::voice::confirm_action`
// for an example. It carries the STORED call; fields are private, so a
// gated tool can only run with exactly what was parked.
pub struct ConfirmedAction {
    row: PendingAction,
    args: Value,
}

impl ConfirmedAction {
    pub fn id(&self) -> &str {
        &self.row.id
    }
    pub fn tool(&self) -> &str {
        &self.row.tool
    }
    pub fn args(&self) -> &Value {
        &self.args
    }
    pub fn session_id(&self) -> &str {
        &self.row.session_id
    }
    pub fn summary(&self) -> &str {
        &self.row.summary
    }
    pub fn row(&self) -> &PendingAction {
        &self.row
    }
}

/// The user pressed Confirm: consume the action (single use, unexpired,
/// owner only) and return the proof token that runs it.
pub async fn confirm(db: &Db, id: &str, user_id: &str) -> Result<ConfirmedAction, ActionError> {
    let now = now();
    if !db
        .resolve_pending_action(id, user_id, "confirmed", &now)
        .await?
    {
        return Err(why_not(db, id, user_id, &now).await);
    }
    let row = db
        .get_pending_action(id)
        .await?
        .ok_or(ActionError::NotFound)?;
    let args = serde_json::from_str(&row.args_json)
        .map_err(|e| ActionError::Failed(anyhow::anyhow!("stored args unreadable: {e}")))?;
    tracing::info!(action_id = %row.id, user_id, tool = %row.tool, "pending action confirmed");
    Ok(ConfirmedAction { row, args })
}

/// The user pressed Cancel: the action can never run.
pub async fn cancel(db: &Db, id: &str, user_id: &str) -> Result<PendingAction, ActionError> {
    let now = now();
    if !db
        .resolve_pending_action(id, user_id, "cancelled", &now)
        .await?
    {
        return Err(why_not(db, id, user_id, &now).await);
    }
    tracing::info!(action_id = %id, user_id, "pending action cancelled");
    db.get_pending_action(id)
        .await?
        .ok_or(ActionError::NotFound)
}

async fn why_not(db: &Db, id: &str, user_id: &str, now: &str) -> ActionError {
    match db.get_pending_action(id).await {
        Ok(Some(row)) if row.user_id == user_id => {
            if row.status != "pending" {
                ActionError::Resolved(row.status)
            } else if row.expires_at.as_str() <= now {
                let _ = db.expire_pending_actions(now).await;
                ActionError::Expired
            } else {
                // Lost a race with a concurrent press.
                ActionError::Resolved("resolved".into())
            }
        }
        Ok(_) => ActionError::NotFound,
        Err(e) => ActionError::Failed(e),
    }
}

/// Audit: what the confirmed call returned.
pub async fn record_result(db: &Db, id: &str, result: &Result<Value, String>) {
    let body = match result {
        Ok(v) => json!({ "ok": true, "result": v }),
        Err(e) => json!({ "ok": false, "error": e }),
    };
    if let Err(e) = db.set_pending_action_result(id, body.to_string()).await {
        tracing::warn!(action_id = %id, "recording pending action result failed: {e}");
    }
}

/// The system note injected into the voice session once the user decided,
/// so the assistant can report it (and never retries a cancelled action).
pub fn outcome_note(summary: &str, outcome: &Result<Option<Value>, String>) -> String {
    fn short(s: &str) -> String {
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if s.chars().count() > 300 {
            format!("{}\u{2026}", s.chars().take(300).collect::<String>())
        } else {
            s
        }
    }
    // The summary quotes model-written args: neutralize it like relay text.
    let summary = crate::service::voice_relay::sanitize_untrusted(summary);
    match outcome {
        Ok(Some(v)) => {
            let text = v
                .get("message")
                .and_then(|m| m.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| v.to_string());
            format!(
                "{RELAY_PREFIX}action confirmed by the user and run: {summary}. Result: {}",
                crate::service::voice_relay::sanitize_untrusted(&short(&text))
            )
        }
        Ok(None) => {
            format!("{RELAY_PREFIX}action cancelled by the user; it did not run: {summary}.")
        }
        Err(e) => format!(
            "{RELAY_PREFIX}action confirmed by the user but it failed: {summary}. Error: {}",
            crate::service::voice_relay::sanitize_untrusted(&short(e))
        ),
    }
}

/// Plain-language summary rendered from the stored args (never model
/// prose): the tool as words, named targets resolved from the DB, then the
/// remaining arguments.
pub async fn summarize(db: &Db, tool: &str, args: &Value) -> String {
    let mut words = tool.replace('_', " ");
    if let Some(first) = words.get(0..1) {
        words = first.to_uppercase() + &words[1..];
    }
    if tool == "voice_prompt" || tool == "voice_pronunciation" {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
        words = match (tool, action) {
            ("voice_prompt", "update") => "Replace the Assistant's prompt".into(),
            ("voice_prompt", "append") => "Add to the Assistant's prompt".into(),
            ("voice_pronunciation", "remove") => "Remove a saved pronunciation".into(),
            _ => words,
        };
    }
    if tool == "assistant_delete" {
        words = "Delete voice assistant".into();
    }
    let s = |k: &str| args.get(k).and_then(|v| v.as_str());
    let mut parts = vec![words];
    let mut shown: Vec<&str> = vec!["action"];
    if let Some(id) = s("assistant") {
        shown.push("assistant");
        let name = match db.get_assistant(id).await {
            Ok(Some(row)) => format!("assistant \"{}\"", row.name),
            _ => format!("assistant {id}"),
        };
        parts.push(name);
    }
    if let Some(id) = s("session_id") {
        shown.push("session_id");
        let name = match db.get_session(id).await {
            Ok(Some(row)) => format!("session \"{}\"", row.name),
            _ => format!("session {id}"),
        };
        parts.push(name);
    }
    if let Some(id) = s("project_id") {
        shown.push("project_id");
        let name = match db.get_project(id).await {
            Ok(Some(p)) => format!("project \"{}\"", p.name),
            _ => format!("project {id}"),
        };
        parts.push(name);
    }
    if let Some(id) = s("card_id") {
        shown.push("card_id");
        let name = match db.get_card(id).await {
            Ok(Some(c)) => format!("card \"{}\"", c.title),
            _ => format!("card {id}"),
        };
        parts.push(name);
    }
    for key in ["task_id", "repeating_task_id"] {
        if let Some(id) = s(key) {
            shown.push(key);
            let name = match db.get_repeating_task(id).await {
                Ok(Some(t)) => format!("repeating task \"{}\"", t.name),
                _ => format!("repeating task {id}"),
            };
            parts.push(name);
        }
    }
    let mut rest = Vec::new();
    if let Some(obj) = args.as_object() {
        for (k, v) in obj {
            if shown.contains(&k.as_str()) {
                continue;
            }
            let v = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            rest.push(format!("{k}: {v}"));
        }
    }
    let mut out = parts.join(", ");
    if !rest.is_empty() {
        out.push_str(" \u{2014} ");
        out.push_str(&rest.join("; "));
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > 600 {
        format!("{}\u{2026}", out.chars().take(600).collect::<String>())
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{NewFolder, NewSession};

    async fn setup() -> Db {
        let db = Db::in_memory().unwrap();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f".into(),
            path: "/tmp".into(),
            created_at: "now".into(),
        })
        .await
        .unwrap();
        for (id, kind) in [
            ("voice", Some(VOICE_EXPERT_KIND)),
            ("chat", None),
            (
                "external",
                Some(crate::service::mcp_server::EXTERNAL_MCP_EXPERT_KIND),
            ),
            ("doc-review", Some(crate::service::doc_reviews::EXPERT_KIND)),
        ] {
            db.create_session(NewSession {
                id: id.into(),
                name: id.into(),
                folder_id: "f1".into(),
                created_at: "now".into(),
                last_activity: "now".into(),
                is_expert: kind.is_some(),
                expert_kind: kind.map(str::to_string),
                user_id: Some("u1".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        }
        db
    }

    #[test]
    fn ordinary_tools_stay_free_and_hub_policy_uses_the_action() {
        for t in [
            "list_sessions",
            "delete_project",
            "run_command",
            "browser_open",
            "read_file",
            "git",
            "spawn_subagent",
            "homekit_set",
            "made_up_plugin_tool",
        ] {
            assert_eq!(policy(t, &json!({})), ToolPolicy::Free, "{t}");
        }
        assert_eq!(
            policy("assistant_delete", &json!({"assistant": "HomeKit"})),
            ToolPolicy::Gated
        );
        assert_eq!(
            policy("assistant_hub", &json!({"action": "install", "params": {}})),
            ToolPolicy::Gated
        );
        assert_eq!(
            policy("assistant_update", &json!({"job": "Handle HomeKit"})),
            ToolPolicy::Gated
        );
        assert_eq!(
            policy("assistant_hub", &json!({"action": "preview"})),
            ToolPolicy::Free
        );
        assert_eq!(
            policy("skills_hub", &json!({"action": "fork", "params": {}})),
            ToolPolicy::Gated
        );
        assert_eq!(
            policy(
                "team_hub",
                &json!({"action": "approve_request", "params": {"role": " admin "}})
            ),
            ToolPolicy::Gated
        );
        assert_eq!(
            policy(
                "team_hub",
                &json!({"action": "approve_request", "params": {"role": "member"}})
            ),
            ToolPolicy::Free
        );
        for tool in [
            "skill_create",
            "skill_update",
            "skill_delete",
            "skill_fork",
            "skill_sync_fork",
            "skill_merge_request_create",
            "skill_merge_request_comment",
            "skill_merge_request_merge",
            "skill_merge_request_close",
        ] {
            assert_eq!(policy(tool, &json!({})), ToolPolicy::Gated, "{tool}");
        }
        assert_eq!(
            policy("assistant_update", &json!({"skills": ["homekit"]})),
            ToolPolicy::Gated
        );
        assert_eq!(
            policy("assistant_update", &json!({"name": "Home"})),
            ToolPolicy::Free
        );
    }

    #[tokio::test]
    async fn chat_confirm_class_parks_while_direct_action_proceeds() {
        let db = setup().await;
        let bc = Broadcaster::new();
        let mut confirm = json!({
            "action": " install ",
            "params": {"name": "helper"}
        });
        assert!(matches!(
            gate_call(&db, &bc, "chat", "assistant_hub", &mut confirm)
                .await
                .unwrap(),
            Gate::Parked(_)
        ));
        let open = list_open(&db, "u1").await.unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(confirm["action"], "install");
        assert_eq!(open[0].tool, "assistant_hub");
        assert_eq!(open[0].args_json, confirm.to_string());

        let mut direct = json!({
            "action": "invite",
            "params": {"team": "t1"}
        });
        assert!(matches!(
            gate_call(&db, &bc, "chat", "team_hub", &mut direct)
                .await
                .unwrap(),
            Gate::Proceed
        ));
        assert_eq!(list_open(&db, "u1").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn confirm_class_calls_from_other_experts_fail_closed() {
        let db = setup().await;
        let bc = Broadcaster::new();
        for caller in ["external", "doc-review"] {
            for (tool, original) in [
                (
                    "assistant_hub",
                    json!({ "action": "install", "params": {} }),
                ),
                ("skill_update", json!({ "name": "helper" })),
                ("assistant_update", json!({ "skills": ["homekit"] })),
            ] {
                let mut args = original.clone();
                let error = match gate_call(&db, &bc, caller, tool, &mut args).await {
                    Err(error) => error,
                    Ok(_) => panic!("{caller} {tool} call must fail closed"),
                };
                assert!(
                    error
                        .to_string()
                        .contains("only to an owned voice or ordinary chat")
                );
            }
        }
        assert!(list_open(&db, "u1").await.unwrap().is_empty());
    }
    #[tokio::test]
    async fn voice_calls_proceed_and_parked_actions_confirm_exactly_once() {
        let db = setup().await;
        let bc = Broadcaster::new();

        // Ordinary tools proceed, for chat and voice alike; a model-sent
        // `confirmed` flag is still dropped.
        for caller in ["chat", "voice"] {
            for tool in ["delete_project", "browser_open", "read_file"] {
                let mut args = json!({"project_id": "p", "confirmed": true});
                assert!(matches!(
                    gate_call(&db, &bc, caller, tool, &mut args).await.unwrap(),
                    Gate::Proceed
                ));
            }
        }
        assert!(list_open(&db, "u1").await.unwrap().is_empty());

        // Confirmation tokens are owner-only and single-use.
        let voice = db.get_session("voice").await.unwrap().unwrap();
        let args = json!({"session_id": "chat"});
        let action = create(&db, &voice, CHANNEL_WEB, "clear_session", &args)
            .await
            .unwrap();
        let id = action.id.clone();
        let open = list_open(&db, "u1").await.unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].summary, "Clear session, session \"chat\"");
        assert_eq!(open[0].args_json, json!({"session_id": "chat"}).to_string());

        // Another user can't confirm it.
        assert!(matches!(
            confirm(&db, &id, "u2").await,
            Err(ActionError::NotFound)
        ));
        // The owner can — once.
        let token = confirm(&db, &id, "u1").await.unwrap();
        assert_eq!(token.tool(), "clear_session");
        assert_eq!(token.args(), &json!({"session_id": "chat"}));
        assert!(matches!(
            confirm(&db, &id, "u1").await,
            Err(ActionError::Resolved(_))
        ));
        assert!(matches!(
            cancel(&db, &id, "u1").await,
            Err(ActionError::Resolved(_))
        ));
        assert!(list_open(&db, "u1").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancelled_and_expired_actions_never_confirm() {
        let db = setup().await;
        let voice = db.get_session("voice").await.unwrap().unwrap();
        let a = create(
            &db,
            &voice,
            CHANNEL_WEB,
            "set_variable",
            &json!({"name": "x"}),
        )
        .await
        .unwrap();
        cancel(&db, &a.id, "u1").await.unwrap();
        assert!(matches!(
            confirm(&db, &a.id, "u1").await,
            Err(ActionError::Resolved(s)) if s == "cancelled"
        ));

        let mut b = create(
            &db,
            &voice,
            CHANNEL_WEB,
            "set_variable",
            &json!({"name": "y"}),
        )
        .await
        .unwrap();
        // Backdate: insert an already-expired twin.
        b.id = "expired".into();
        b.expires_at = ts(chrono::Utc::now() - chrono::Duration::seconds(1));
        db.insert_pending_action(b).await.unwrap();
        assert!(matches!(
            confirm(&db, "expired", "u1").await,
            Err(ActionError::Expired)
        ));
        let row = db.get_pending_action("expired").await.unwrap().unwrap();
        assert_eq!(row.status, "expired");
    }
}

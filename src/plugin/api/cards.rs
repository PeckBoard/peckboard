//! Cards (`list_cards`, `create_card`, `update_card`).

use serde::Deserialize;

use super::error_json;
use crate::db::Db;
use crate::db::models::NewCard;

/// JSON request for `peckboard_list_cards`. All fields optional; a missing
/// `project_id` lists cards across every project, and `step` filters the
/// result to a single workflow step.
#[derive(Deserialize)]
struct ListCardsRequest {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    step: Option<String>,
}

/// JSON request for `peckboard_create_card`.
#[derive(Deserialize)]
struct CreateCardRequest {
    project_id: String,
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    step: Option<String>,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default)]
    workflow: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    blocked: Option<bool>,
    #[serde(default)]
    block_reason: Option<String>,
}

/// JSON request for `peckboard_update_card`.
#[derive(Deserialize)]
struct UpdateCardRequest {
    card_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    step: Option<String>,
    #[serde(default)]
    priority: Option<i32>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    blocked: Option<bool>,
    #[serde(default)]
    block_reason: Option<String>,
}
/// `peckboard_list_cards` — list cards, optionally filtered by project and
/// step (read).
pub(crate) fn list_cards_impl(db: &Db, input: &str) -> String {
    let req: ListCardsRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };

    match db.list_cards_blocking(req.project_id.as_deref()) {
        Ok(mut cards) => {
            if let Some(step) = req.step.as_deref() {
                cards.retain(|c| c.step == step);
            }
            serde_json::json!({ "cards": cards }).to_string()
        }
        Err(e) => error_json(e),
    }
}

/// `peckboard_create_card` — create a card on a project (write).
///
/// Mirrors the validation the HTTP route does (priority in the allowed set,
/// project must exist, explicit workflow ids validated, workflow inherited
/// from the project otherwise) but does NOT fire the `card.create.before`
/// hook or broadcast — it is the generic data primitive; policy lives in the
/// calling plugin.
pub(crate) fn create_card_impl(db: &Db, input: &str) -> String {
    let req: CreateCardRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };

    let title = req.title.trim();
    if title.is_empty() {
        return error_json("title is required");
    }

    if let Err(e) = crate::provider::registry::check_model(req.model.as_deref()) {
        return error_json(e);
    }
    let priority = req.priority.unwrap_or(2);
    if !crate::routes::misc::is_valid_priority(priority) {
        return error_json(format!(
            "invalid priority: {priority} (allowed: 0=Critical, 1=High, 2=Medium, 3=Low)"
        ));
    }

    // Project must exist; we also need its workflow as the inherited default.
    let project = match db.get_project_blocking(&req.project_id) {
        Ok(Some(p)) => p,
        Ok(None) => return error_json("project not found"),
        Err(e) => return error_json(e),
    };

    // Resolve the card's workflow: validate an explicit non-empty id against
    // the registry, otherwise copy the project's.
    let workflow = match req.workflow.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => {
            if crate::workflow::workflow_by_id(id).is_none() {
                return error_json(format!("unknown workflow id '{id}'"));
            }
            id.to_string()
        }
        _ => project.workflow.clone(),
    };

    // A non-empty block_reason implicitly blocks the card, matching the route.
    let block_reason = req
        .block_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let blocked = req.blocked.unwrap_or(block_reason.is_some());

    let step = req
        .step
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("backlog")
        .to_string();

    // Same canonical-effort validation as the MCP create_card handler —
    // junk like "very high" used to be stored verbatim.
    if let Some(e) = req.effort.as_deref()
        && !crate::provider::registry::standard_effort_levels()
            .iter()
            .any(|l| l.id == e)
    {
        return error_json(format!(
            "invalid effort `{e}` — use one of low|medium|high|xhigh|max (or omit it)"
        ));
    }
    let now = chrono::Utc::now().to_rfc3339();
    let new = NewCard {
        id: uuid::Uuid::new_v4().to_string(),
        project_id: req.project_id.clone(),
        title: title.to_string(),
        description: req.description.unwrap_or_default(),
        step,
        priority,
        workflow,
        model: req.model,
        effort: req.effort,
        blocked,
        block_reason,
        created_at: now.clone(),
        updated_at: now,
        system_prompt_name: None,
    };

    match db.create_card_blocking(&new) {
        Ok(card) => serde_json::json!({ "card": card }).to_string(),
        Err(e) => error_json(e),
    }
}

/// `peckboard_update_card` — update fields on an existing card (write).
///
/// Performs the same validation as the HTTP update route for priority and
/// effort. Does NOT fire hooks or broadcast — that is the calling plugin's
/// responsibility. Gated by the **`cards_write`** permission.
pub(crate) fn update_card_impl(db: &Db, input: &str) -> String {
    let req: UpdateCardRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };

    let card_id = req.card_id.trim();
    if let Err(e) = crate::provider::registry::check_model(req.model.as_deref()) {
        return error_json(e);
    }
    if card_id.is_empty() {
        return error_json("card_id is required");
    }

    if let Some(p) = req.priority {
        if !crate::routes::misc::is_valid_priority(p) {
            return error_json(format!(
                "invalid priority: {p} (allowed: 0=Critical, 1=High, 2=Medium, 3=Low)"
            ));
        }
    }

    if let Some(e) = req.effort.as_deref() {
        if !crate::provider::registry::standard_effort_levels()
            .iter()
            .any(|l| l.id == e)
        {
            return error_json(format!(
                "invalid effort `{e}` — use one of low|medium|high|xhigh|max (or omit it)"
            ));
        }
    }

    let now = chrono::Utc::now().to_rfc3339();

    // A non-empty block_reason implicitly blocks the card (matching the route).
    let block_reason = req
        .block_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let blocked = req.blocked.or_else(|| block_reason.as_ref().map(|_| true));

    let update = crate::db::models::UpdateCard {
        title: req
            .title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        description: req.description,
        step: req
            .step
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        priority: req.priority,
        workflow: None,
        model: req.model.map(Some),
        effort: req.effort.map(Some),
        worker_session_id: None,
        last_worker_session_id: None,
        handoff_context: None,
        blocked,
        block_reason: block_reason.map(Some),
        updated_at: Some(now),
        completed_at: None,
        review_summary: None,
        review_verdict: None,
        reviewed_at: None,
        system_prompt_name: None,
        worktree_unmerged_reason: None,
        worktree_unmerged_detail: None,
        model_autoswitch: None,
    };

    match db.update_card_blocking(card_id, update) {
        Ok(Some(card)) => serde_json::json!({ "card": card }).to_string(),
        Ok(None) => error_json("card not found"),
        Err(e) => error_json(e),
    }
}

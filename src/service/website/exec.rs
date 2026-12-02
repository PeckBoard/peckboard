//! What each website action does, through the same services the app's own
//! pages use. Nothing here takes text, a version or a source from the
//! website: an item comes from this server's public source.
//!
//! The only public ways in are [`direct`] (needs a [`TrustedWebSession`])
//! and [`confirmed`] (needs an [`AdminConfirmation`]).

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::response::Response;
use peckboard_skill_format::actions::{
    ActionStatus, ItemRef, JoinRole, SetEnabledParams, WebAction,
};
use serde_json::{Value, json};

use super::gate::{AdminConfirmation, TrustedWebSession};
use super::{SKILLS_CHANGED_EVENT, TEAM_CHANGED_EVENT};
use crate::db::models::SkillRow;
use crate::routes::assistants;
use crate::service::skills::format::Kind;
use crate::service::skills::{self, Actor, SkillError, bundles, collab, presets, versions};
use crate::service::teams::{self, TeamError};
use crate::state::AppState;

/// How a run ended.
pub struct Outcome {
    pub status: ActionStatus,
    pub code: Option<&'static str>,
    pub message: String,
    /// What an admin can do to take a direct action back, sent with the
    /// `website-action` event only (never stored, never sent to the hub).
    /// Today only a rename: `{assistant_id, name}` with the old name.
    pub undo: Option<Value>,
}

fn done(message: impl Into<String>) -> Outcome {
    Outcome {
        status: ActionStatus::Done,
        code: None,
        message: message.into(),
        undo: None,
    }
}

fn failed(code: &'static str, message: impl Into<String>) -> Outcome {
    Outcome {
        status: ActionStatus::Failed,
        code: Some(code),
        message: message.into(),
        undo: None,
    }
}

fn refused(code: &'static str, message: impl Into<String>) -> Outcome {
    Outcome {
        status: ActionStatus::Refused,
        code: Some(code),
        message: message.into(),
        undo: None,
    }
}

const OOPS: &str = "Something went wrong on this PeckBoard. Check its log.";

fn skill_failed(e: SkillError) -> Outcome {
    match e {
        SkillError::NotFound(m) => failed("not_found", m),
        SkillError::BadRequest(m) => failed("invalid", m),
        SkillError::Proprietary(_) => failed(
            "invalid",
            "The text contains something that looks private, so it was not shared.",
        ),
        SkillError::Forbidden(m) => refused("not_allowed", m),
        SkillError::Conflict(m) => failed("conflict", m),
        SkillError::Refused {
            status, message, ..
        } => failed(if status == 429 { "limit" } else { "conflict" }, message),
        SkillError::Upstream(m) => failed("internal", m),
        SkillError::Internal(e) => {
            tracing::warn!("website action: {e:#}");
            failed("internal", OOPS)
        }
    }
}

fn team_failed(e: TeamError) -> Outcome {
    match e.status {
        400 => failed("invalid", e.message),
        403 => refused("not_allowed", e.message),
        404 => failed("not_found", e.message),
        409 => failed("conflict", e.message),
        429 => failed("limit", e.message),
        _ => failed("internal", e.message),
    }
}

fn db_failed(e: anyhow::Error) -> Outcome {
    tracing::warn!("website action: {e:#}");
    failed("internal", OOPS)
}

/// Run a direct-class action of a trusted website session.
pub async fn direct(
    state: &Arc<AppState>,
    token: &TrustedWebSession,
    action: WebAction,
) -> Outcome {
    if action.kind() != token.kind() {
        return refused("not_allowed", "That action was not approved.");
    }
    run(state, token.admin_id(), action, None).await
}

/// Run an action an admin confirmed inside PeckBoard. `answers`: what they
/// chose in its dialog (an assistant update only).
pub async fn confirmed(
    state: &Arc<AppState>,
    token: &AdminConfirmation,
    action: WebAction,
    answers: Option<Value>,
) -> Outcome {
    run(state, token.admin_id(), action, answers).await
}

/// A direct kind whose own rule still wants a confirmation: approving a join
/// runs at once only for a request whose invite proof this server checked
/// (a public-page request has only the hub's word for who it is).
pub async fn needs_confirmation(state: &AppState, action: &WebAction) -> bool {
    let WebAction::ApproveJoin(p) = action else {
        return false;
    };
    let Ok(list) = teams::list_requests(&state.db, &state.config.data_dir, &p.team_id).await else {
        return true;
    };
    !list["requests"]
        .as_array()
        .and_then(|rs| rs.iter().find(|r| r["request_id"] == p.request_id.as_str()))
        .is_some_and(|r| {
            r["source"] == "invite" && r["genuine"] == true && r["can_approve"] == true
        })
}

async fn run(
    state: &Arc<AppState>,
    admin_id: &str,
    action: WebAction,
    answers: Option<Value>,
) -> Outcome {
    let actor = Actor {
        user_id: Some(admin_id.to_string()),
        is_admin: true,
    };
    let db = &state.db;
    let dir = state.config.data_dir.as_path();
    match action {
        WebAction::Install(i) => install(state, &actor, &i, false).await,
        WebAction::Update(i) => update_item(state, &actor, &i, answers).await,
        WebAction::SetEnabled(p) => set_enabled(state, &actor, &p).await,
        WebAction::RemoveSkill(i) => remove_item(state, &actor, &i).await,
        WebAction::Publish(i) => publish(state, &actor, &i).await,
        WebAction::Unpublish(p) => {
            match versions::unpublish_public(
                db,
                dir,
                &actor,
                p.item_kind,
                &p.name,
                p.version.as_deref(),
            )
            .await
            {
                Ok(gone) => {
                    skills_done(
                        state,
                        format!("Unpublished {} {}.", p.name, gone.join(", ")),
                    )
                    .await
                }
                Err(e) => skill_failed(e),
            }
        }
        WebAction::RenameAssistant(p) => {
            let old = state.db.get_assistant(&p.assistant_id).await.ok().flatten();
            let mut out = update_assistant(state, &p.assistant_id, json!({ "name": p.name })).await;
            if let (ActionStatus::Done, Some(old)) = (out.status, old) {
                out.message = format!("Renamed {} to {}.", old.name, p.name);
                out.undo = Some(json!({ "assistant_id": p.assistant_id, "name": old.name }));
            }
            out
        }
        WebAction::EditAssistantJob(p) => {
            update_assistant(state, &p.assistant_id, json!({ "job": p.job })).await
        }
        WebAction::DeleteAssistant(p) => {
            let response = assistants::remove(State(state.clone()), AxumPath(p.assistant_id)).await;
            from_response(response, "Assistant deleted.").await
        }
        WebAction::ApproveJoin(p) => {
            let role = match p.role {
                JoinRole::Member => "member",
                JoinRole::Admin => "admin",
            };
            let r = teams::approve_request_as(db, dir, &p.team_id, &p.request_id, role).await;
            team_done(state, r.map(|v| format!("Joined {}.", v.name))).await
        }
        WebAction::DeclineJoin(p) => {
            let r = teams::reject_request(db, dir, &p.team_id, &p.request_id).await;
            team_done(state, r.map(|()| "Join request declined.".into())).await
        }
        WebAction::Invite(p) => {
            let ttl = chrono::Duration::hours(i64::from(p.expires_in_hours));
            let r = teams::create_invite_for(db, dir, &p.team_id, ttl).await;
            // The link holds the invite secret: it never goes to the hub.
            team_done(
                state,
                r.map(|_| {
                    "Invite made. The link is in PeckBoard: Settings → Marketplace → Teams.".into()
                }),
            )
            .await
        }
        WebAction::EditListing(p) => {
            let r =
                teams::set_listing(db, dir, &p.team_id, p.listed, &p.name, &p.description).await;
            let text = if p.listed {
                "Public listing saved."
            } else {
                "Taken off the public list."
            };
            super::snapshot::forget_listings(state);
            team_done(state, r.map(|_| text.into())).await
        }
        WebAction::RemoveMember(p) => {
            let r = teams::remove_member(db, dir, &p.team_id, &p.member_key).await;
            team_done(state, r.map(|_| "Member removed.".into())).await
        }
        WebAction::LeaveTeam(p) => {
            let r = teams::leave(db, dir, &p.team_id).await;
            team_done(state, r.map(|_| "Left the team.".into())).await
        }
        WebAction::Transfer(p) => {
            let r = teams::transfer(db, dir, &p.team_id, &p.member_key).await;
            team_done(state, r.map(|_| "Ownership transferred.".into())).await
        }
    }
}

async fn team_done(state: &AppState, r: Result<String, TeamError>) -> Outcome {
    // Success or not ("not found" means the list was stale), re-read the
    // open join requests: the dashboard's list is built from them, and an
    // answered row left there would be offered again.
    super::requests::refresh_joins(state).await;
    match r {
        Ok(message) => {
            super::to_admins(state, TEAM_CHANGED_EVENT, json!({})).await;
            done(message)
        }
        Err(e) => team_failed(e),
    }
}

fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::Skill => "skill",
        Kind::Assistant => "assistant preset",
        Kind::Memory => "memory item",
    }
}

/// The installed row of `kind` named `name`: from the public source, else a
/// local one.
async fn installed(
    state: &AppState,
    kind: Kind,
    name: &str,
    public_id: &str,
) -> Result<Option<SkillRow>, anyhow::Error> {
    for source in [Some(public_id), None] {
        if let Some(row) = state.db.find_skill(source, name).await?
            && row.kind == kind.as_str()
        {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

async fn skills_done(state: &AppState, message: String) -> Outcome {
    super::to_admins(state, SKILLS_CHANGED_EVENT, json!({})).await;
    done(message)
}

/// What an admin chose in the update dialog for a website `update`.
#[derive(serde::Deserialize, Default)]
struct UpdateAnswers {
    /// Which assistant; `None` = every one from that preset.
    #[serde(default)]
    assistant_id: Option<String>,
    #[serde(flatten)]
    update: versions::UpdateInput,
}

/// The assistants here installed from the preset `name` of `source_id`.
async fn from_preset(
    state: &AppState,
    source_id: &str,
    name: &str,
) -> anyhow::Result<Vec<crate::db::models::Assistant>> {
    Ok(state
        .db
        .list_assistants()
        .await?
        .into_iter()
        .filter(|a| {
            a.origin_source_id.as_deref() == Some(source_id)
                && a.origin_slug.as_deref() == Some(name)
        })
        .collect())
}

/// For a held action: the assistants an assistant-preset `update` would
/// change (`[{id, name}]`), so it can be reviewed before confirming.
pub async fn update_targets(state: &AppState, params: &str) -> Vec<Value> {
    let Ok(WebAction::Update(item)) = serde_json::from_str::<WebAction>(params) else {
        return Vec::new();
    };
    if item.item_kind != Kind::Assistant {
        return Vec::new();
    }
    let Ok(source) = collab::public_source(&state.db).await else {
        return Vec::new();
    };
    from_preset(state, &source.id, &item.name)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|a| json!({ "id": a.id, "name": a.name }))
        .collect()
}

/// An `update`: assistants installed from that preset move to the version
/// the admin reviewed (with their choices); otherwise the installed item
/// moves to the newest version.
async fn update_item(
    state: &Arc<AppState>,
    actor: &Actor,
    item: &ItemRef,
    answers: Option<Value>,
) -> Outcome {
    if item.item_kind != Kind::Assistant {
        return install(state, actor, item, true).await;
    }
    let source = match collab::public_source(&state.db).await {
        Ok(s) => s,
        Err(e) => return skill_failed(e),
    };
    let answers: UpdateAnswers = match answers.map(serde_json::from_value).transpose() {
        Ok(a) => a.unwrap_or_default(),
        Err(e) => return failed("invalid", format!("unreadable choices: {e}")),
    };
    let targets: Vec<_> = match from_preset(state, &source.id, &item.name).await {
        Ok(all) => all
            .into_iter()
            .filter(|a| answers.assistant_id.as_ref().is_none_or(|id| id == &a.id))
            .collect(),
        Err(e) => return db_failed(e),
    };
    if targets.is_empty() {
        return install(state, actor, item, true).await;
    }
    // Apply exactly the version the admin reviewed in the update dialog,
    // never whatever is newest by the time it runs.
    if answers.update.version.as_deref().is_none_or(str::is_empty) {
        return failed(
            "invalid",
            "Review the update first: choose the version shown in the request.",
        );
    }
    let mut done_lines = Vec::new();
    for a in targets {
        let r = match crate::service::assistants::resolve(&state.db, Some(&a.id)).await {
            Ok(Some(r)) if r.assistant().id == a.id => r,
            Ok(_) => {
                return failed("conflict", format!("{} has no conversation yet.", a.name));
            }
            Err(e) => return db_failed(e),
        };
        match versions::apply(state, actor, &r, &answers.update).await {
            Ok(v) => done_lines.push(format!(
                "{} is on {}.",
                a.name,
                v["version"].as_str().unwrap_or_default()
            )),
            Err(e) => return skill_failed(e),
        }
    }
    done(done_lines.join(" "))
}
/// Install (or update) from this server's own public source.
async fn install(state: &Arc<AppState>, actor: &Actor, item: &ItemRef, update: bool) -> Outcome {
    let source = match collab::public_source(&state.db).await {
        Ok(s) => s,
        Err(e) => return skill_failed(e),
    };
    let kind = item.item_kind;
    let existing = match state.db.find_skill(Some(&source.id), &item.name).await {
        Ok(r) => r.filter(|r| r.kind == kind.as_str()),
        Err(e) => return db_failed(e),
    };
    if update && existing.is_none() {
        return failed(
            "not_found",
            format!(
                "The {} '{}' is not installed from {}.",
                kind_word(kind),
                item.name,
                source.name
            ),
        );
    }
    let dir = state.config.data_dir.as_path();
    // An assistant that brings skills or memory is installed with them, as
    // a new assistant; a copy of a part that differs is kept.
    if kind == Kind::Assistant && !update {
        match bundles::plan(&state.db, dir, Some(&source.id), &item.name, None).await {
            Ok(plan) if !plan.parts.is_empty() => {
                let input = bundles::InstallInput {
                    source_id: Some(source.id.clone()),
                    name: item.name.clone(),
                    version: Some(plan.version.clone()),
                    ..Default::default()
                };
                return match bundles::install(state, actor, input, true).await {
                    Ok(v) => {
                        let name = v["assistant_name"].as_str().unwrap_or(&item.name);
                        skills_done(state, format!("Added {name} with what it brings.")).await
                    }
                    Err(e) => skill_failed(e),
                };
            }
            Ok(_) => {}
            Err(e) => return skill_failed(e),
        }
    }
    let result = match (kind, update) {
        (Kind::Assistant, false) => presets::add(&state.db, dir, actor, &source.id, &item.name)
            .await
            .map(|p| p.version.unwrap_or_default()),
        _ => skills::subscribe(&state.db, dir, actor, kind, &source.id, &item.name, None)
            .await
            .map(|v| v.version),
    };
    match result {
        Ok(version) => {
            let verb = if update { "Updated" } else { "Installed" };
            let message = match version.as_str() {
                "" => format!("{verb} {}.", item.name),
                v => format!("{verb} {} {v}.", item.name),
            };
            skills_done(state, message).await
        }
        Err(e) => skill_failed(e),
    }
}

/// Switch the skill on or off: every installed copy of that name, since the
/// website names a skill and not a copy (off must mean no session gets it).
async fn set_enabled(state: &AppState, actor: &Actor, p: &SetEnabledParams) -> Outcome {
    let rows = match state.db.list_skills(Kind::Skill).await {
        Ok(r) => r,
        Err(e) => return db_failed(e),
    };
    let named: Vec<&SkillRow> = rows.iter().filter(|r| r.name == p.name).collect();
    if named.is_empty() {
        return failed(
            "not_found",
            format!("The skill '{}' is not installed.", p.name),
        );
    }
    for row in named {
        if let Err(e) = skills::set_enabled(&state.db, actor, &row.id, p.enabled).await {
            return skill_failed(e);
        }
    }
    let word = if p.enabled { "on" } else { "off" };
    skills_done(state, format!("Turned {} {word}.", p.name)).await
}

async fn remove_item(state: &AppState, actor: &Actor, item: &ItemRef) -> Outcome {
    let source = match collab::public_source(&state.db).await {
        Ok(s) => s,
        Err(e) => return skill_failed(e),
    };
    let row = match installed(state, item.item_kind, &item.name, &source.id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return failed(
                "not_found",
                format!(
                    "The {} '{}' is not installed.",
                    kind_word(item.item_kind),
                    item.name
                ),
            );
        }
        Err(e) => return db_failed(e),
    };
    let result = if row.source_id.is_some() {
        skills::unsubscribe(&state.db, actor, item.item_kind, &row.id).await
    } else {
        skills::delete(&state.db, actor, item.item_kind, &row.id).await
    };
    match result {
        Ok(()) => skills_done(state, format!("Removed {}.", item.name)).await,
        Err(e) => skill_failed(e),
    }
}

async fn publish(state: &AppState, actor: &Actor, item: &ItemRef) -> Outcome {
    let source = match collab::public_source(&state.db).await {
        Ok(s) => s,
        Err(e) => return skill_failed(e),
    };
    let row = match state.db.find_skill(None, &item.name).await {
        Ok(r) => r.filter(|r| r.kind == item.item_kind.as_str()),
        Err(e) => return db_failed(e),
    };
    let Some(row) = row else {
        return failed(
            "not_found",
            format!(
                "There is no {} named '{}' of this PeckBoard's own to publish.",
                kind_word(item.item_kind),
                item.name
            ),
        );
    };
    let dir = state.config.data_dir.as_path();
    match skills::publish(&state.db, dir, actor, item.item_kind, &row.id, &source.id).await {
        Ok(_) => skills_done(state, format!("Published {}.", item.name)).await,
        Err(e) => skill_failed(e),
    }
}

async fn update_assistant(state: &Arc<AppState>, id: &str, patch: Value) -> Outcome {
    let body: assistants::UpdateBody = match serde_json::from_value(patch) {
        Ok(b) => b,
        Err(e) => return db_failed(e.into()),
    };
    let response =
        assistants::update(State(state.clone()), AxumPath(id.to_string()), Json(body)).await;
    from_response(response, "Assistant updated.").await
}

/// The outcome of a route handler called as a function.
async fn from_response(response: Response, ok: &str) -> Outcome {
    let status = response.status().as_u16();
    if status < 300 {
        return done(ok);
    }
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let message = body
        .and_then(|v| v["error"].as_str().map(str::to_string))
        .unwrap_or_else(|| OOPS.into());
    let code = match status {
        400 => "invalid",
        403 => "not_allowed",
        404 => "not_found",
        409 => "conflict",
        _ => "internal",
    };
    failed(code, message)
}

async fn team_name(state: &AppState, id: &str) -> String {
    match state.db.get_team(id).await {
        Ok(Some(t)) => t.name,
        _ => "a team".into(),
    }
}

async fn assistant_name(state: &AppState, id: &str) -> String {
    match state.db.get_assistant(id).await {
        Ok(Some(a)) => a.name,
        _ => "an assistant".into(),
    }
}

async fn member_name(state: &AppState, team: &str, key: &str) -> String {
    teams::get(&state.db, &state.config.data_dir, team)
        .await
        .ok()
        .and_then(|t| t.members.into_iter().find(|m| m.key == key))
        .map(|m| m.label)
        .unwrap_or_else(|| "a member".into())
}

/// Who asked to join, as last read from the team service.
fn joiner(state: &AppState, request_id: &str) -> String {
    super::runtime(&state.config.data_dir)
        .joins
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|j| j["request_id"] == request_id)
        .and_then(|j| j["label"].as_str().map(str::to_string))
        .unwrap_or_else(|| "A server".into())
}

/// " It brings the skill a 1.0.0, …" for a preset with parts, else "".
async fn brings(state: &AppState, name: &str) -> String {
    let plan = async {
        let source = collab::public_source(&state.db).await?;
        bundles::plan(
            &state.db,
            &state.config.data_dir,
            Some(&source.id),
            name,
            None,
        )
        .await
    };
    let Ok(plan) = plan.await else {
        return String::new();
    };
    if plan.parts.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = plan
        .parts
        .iter()
        .map(|p| {
            let left = match p.status {
                "not_included" | "missing" => " (not included)",
                _ => "",
            };
            format!("{} {} {}{left}", p.kind.as_str(), p.name, p.version)
        })
        .collect();
    format!(" It becomes a new assistant with: {}.", parts.join(", "))
}

/// The full text a held action would write, for the Requests item: the new
/// instructions of `edit_assistant_job`, the listing text of `edit_listing`.
/// The admin confirms what they read in full, never a shortened summary.
pub fn details(params: &str) -> Option<Value> {
    match serde_json::from_str::<WebAction>(params).ok()? {
        WebAction::EditAssistantJob(p) => {
            Some(json!({ "label": "New instructions", "text": p.job }))
        }
        WebAction::EditListing(p) if p.listed => Some(json!({
            "label": "Public listing",
            "text": format!("{}\n\n{}", p.name, p.description),
        })),
        _ => None,
    }
}

/// What the action will do, in plain words, for the person confirming it.
pub async fn summary(state: &AppState, action: &WebAction) -> String {
    match action {
        WebAction::Install(i) if i.item_kind == Kind::Assistant => {
            format!(
                "Install the assistant preset '{}'.{}",
                i.name,
                brings(state, &i.name).await
            )
        }
        WebAction::Install(i) => format!("Install the {} '{}'.", kind_word(i.item_kind), i.name),
        WebAction::Update(i) => format!(
            "Update the {} '{}' to the newest version.",
            kind_word(i.item_kind),
            i.name
        ),
        WebAction::SetEnabled(p) => format!(
            "Turn the skill '{}' {}.",
            p.name,
            if p.enabled { "on" } else { "off" }
        ),
        WebAction::RenameAssistant(p) => format!(
            "Rename {} to '{}'.",
            assistant_name(state, &p.assistant_id).await,
            p.name
        ),
        // The full text is in the request's `details` (see [`details`]): a
        // summary cut short would let a harmless start hide the rest.
        WebAction::EditAssistantJob(p) => format!(
            "Change the instructions of {} ({} characters, shown in full below).",
            assistant_name(state, &p.assistant_id).await,
            p.job.chars().count()
        ),
        WebAction::DeleteAssistant(p) => format!(
            "Delete the assistant {}.",
            assistant_name(state, &p.assistant_id).await
        ),
        WebAction::ApproveJoin(p) => format!(
            "Let {} join {} as {}.",
            joiner(state, &p.request_id),
            team_name(state, &p.team_id).await,
            match p.role {
                JoinRole::Member => "a member",
                JoinRole::Admin => "an admin",
            }
        ),
        WebAction::DeclineJoin(p) => format!(
            "Decline {}'s request to join {}.",
            joiner(state, &p.request_id),
            team_name(state, &p.team_id).await
        ),
        WebAction::Invite(p) => format!(
            "Create an invite to {} that lasts {} hours.",
            team_name(state, &p.team_id).await,
            p.expires_in_hours
        ),
        WebAction::EditListing(p) if p.listed => format!(
            "List {} publicly as '{}': {}",
            team_name(state, &p.team_id).await,
            p.name,
            p.description
        ),
        WebAction::EditListing(p) => format!(
            "Take {} off the public list.",
            team_name(state, &p.team_id).await
        ),
        WebAction::RemoveSkill(i) => {
            format!("Remove the {} '{}'.", kind_word(i.item_kind), i.name)
        }
        WebAction::RemoveMember(p) => format!(
            "Remove {} from {}.",
            member_name(state, &p.team_id, &p.member_key).await,
            team_name(state, &p.team_id).await
        ),
        WebAction::LeaveTeam(p) => {
            format!("Leave the team {}.", team_name(state, &p.team_id).await)
        }
        WebAction::Publish(i) => format!(
            "Publish the {} '{}' for everyone.",
            kind_word(i.item_kind),
            i.name
        ),
        WebAction::Unpublish(p) => format!(
            "Unpublish '{}' ({}).",
            p.name,
            p.version.as_deref().unwrap_or("every version")
        ),
        WebAction::Transfer(p) => format!(
            "Make {} an owner of {}. This server becomes an admin.",
            member_name(state, &p.team_id, &p.member_key).await,
            team_name(state, &p.team_id).await
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_team_answer_drops_answered_requests_from_the_dashboard_list() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        let rt = super::super::runtime(&state.config.data_dir);
        // A request this server no longer has (answered meanwhile).
        *rt.joins.lock().unwrap() = vec![json!({"team_id": "t1", "request_id": "old"})];
        let out = team_done(&state, Ok("Join request declined.".into())).await;
        assert_eq!(out.status, ActionStatus::Done);
        assert!(
            rt.joins.lock().unwrap().is_empty(),
            "the stale request stayed listed"
        );
    }
}

//! Named voice assistants (`service::assistants`). Admin-only, like the
//! voice session itself: an assistant can act on every session.
//!
//! - `GET    /api/assistants` → `{assistants: [Assistant + model, waiting,
//!   waiting_items, working, scheduled_tasks], max, templates}`
//! - `POST   /api/assistants {name, job?, voice?, color?, icon?, template?}` → 201
//!   assistant (+ `warning` when its conversation could not be made yet)
//! - `PATCH  /api/assistants/{id} {name?, job?, voice?, color?, icon?, position?, is_default?}` → assistant
//! - `DELETE /api/assistants/{id}` → 200 `{moved_tasks, moved_updates,
//!   moved_to}`: its conversation goes, what waited for it and its
//!   scheduled tasks go to the default assistant (which can't be deleted)
//! - `GET    /api/assistant-presets` → `{presets}`: this install's presets
//!   besides the built-ins (private ones, and added team / public ones)
//! - `POST   /api/assistant-presets {title, summary?, name?, color?, job}` → 201
//!   a new private preset; `PUT /api/assistant-presets/{id}` changes one
//! - `DELETE /api/assistant-presets/{id}` → 204: deletes a private preset,
//!   or takes a team / public one out of the gallery
//! - `GET    /api/assistant-presets/browse?q=&source_id=` → `{items, errors}`:
//!   the team and public catalogs
//! - `GET    /api/assistant-presets/preview?source_id=&name=` → one catalog
//!   preset with its job, without adding it
//! - `POST   /api/assistant-presets/add {source_id, name}` → 201: add a
//!   catalog preset to the gallery
//! - `POST   /api/assistant-presets/{id}/share {target_source_id}`: share it
//!   with a team source or the public registry
//! - `GET    /api/assistants/{id}/skills` → `{skills, groups, resolved,
//!   memory: {recent, notes, installed}}`: the skills it always uses (those
//!   of its conversation) and how much it remembers; 409 while it has no
//!   conversation yet
//! - `PUT    /api/assistants/{id}/skills {skills: [id|name]}` → the same:
//!   replace its skills (its skill groups stay)
//! - Versions (`service::skills::versions`): `GET .../versions`,
//!   `GET .../update-plan?version=`, `POST .../update`,
//!   `POST .../backups/{backup}/restore`, `POST .../unpublish`,
//!   `GET .../delete-plan`, `POST .../delete {remove_skills, keep_memory,
//!   unpublish}`
//!
//! An assistant's voice session is made when it is created
//! (`routes::voice::create_assistant_session`); when that is not possible
//! yet (no folder), the first `POST /api/voice/session {"assistant": id}`
//! makes it.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use serde::Deserialize;

use crate::auth::middleware::{AuthUser, require_admin, require_auth};
use crate::db::crud::assistants::{
    AssistantError, AssistantPatch, DEFAULT_SPEECH_RATE, MAX_ASSISTANTS, NewAssistant,
    is_default_error,
};
use crate::db::models::{Assistant, RepeatingTask, UpdateSession};
use crate::repeating::TARGET_ASSISTANT;
use crate::routes::voice::{
    create_assistant_session, ensure_assistant_session, error_text, lock_voice_sessions,
};
use crate::service::assistants::AssistantRef;
use crate::service::skills::{Actor, SkillError, bundles, presets, versions};
use crate::state::AppState;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/assistants", get(list).post(create))
        .route("/api/assistants/{id}", patch(update).delete(remove))
        .route(
            "/api/assistants/{id}/skills",
            get(get_skills).put(put_skills),
        )
        .route("/api/assistants/{id}/publish-plan", get(publish_plan))
        .route("/api/assistants/{id}/publish/check", post(publish_check))
        .route("/api/assistants/{id}/versions", get(versions_view))
        .route("/api/assistants/{id}/update-plan", get(update_plan))
        .route("/api/assistants/{id}/update", post(apply_update))
        .route(
            "/api/assistants/{id}/backups/{backup}/restore",
            post(restore_backup),
        )
        .route("/api/assistants/{id}/unpublish", post(unpublish_version))
        .route("/api/assistants/{id}/delete-plan", get(delete_plan))
        .route("/api/assistants/{id}/delete", post(delete_with_options))
        .route("/api/assistants/{id}/publish", post(publish_bundle))
        .route("/api/assistant-presets/bundle", get(bundle_plan))
        .route("/api/assistant-presets/install", post(bundle_install))
        .route(
            "/api/assistant-presets",
            get(list_presets).post(create_preset),
        )
        .route("/api/assistant-presets/browse", get(browse_presets))
        .route("/api/assistant-presets/preview", get(preview_preset))
        .route("/api/assistant-presets/add", post(add_preset))
        .route(
            "/api/assistant-presets/{id}",
            put(update_preset).delete(remove_preset),
        )
        .route("/api/assistant-presets/{id}/share", post(share_preset))
        .route_layer(middleware::from_fn(require_admin))
        .route_layer(middleware::from_fn_with_state(state, require_auth))
}

fn err(status: StatusCode, msg: impl ToString) -> Response {
    (
        status,
        Json(serde_json::json!({ "error": msg.to_string() })),
    )
        .into_response()
}

fn internal(e: impl ToString) -> Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, e)
}

/// A refused or failed assistant write: name taken, limit reached and
/// is-default are 409, a malformed field 400, a database failure 500. The
/// body carries `code` next to `error` so the UI can put the message under
/// the field it is about.
fn assistant_err(e: AssistantError) -> Response {
    let status = match &e {
        AssistantError::NameTaken(_)
        | AssistantError::ReservedName(_)
        | AssistantError::LimitReached(_)
        | AssistantError::IsDefault(_) => StatusCode::CONFLICT,
        AssistantError::Invalid(_) => StatusCode::BAD_REQUEST,
        AssistantError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(serde_json::json!({ "error": e.to_string(), "code": e.code() })),
    )
        .into_response()
}

/// WS event: the roster changed (an assistant was added, edited, made the
/// default or deleted). Data `{}`: the browser reloads `GET /api/assistants`.
pub const ASSISTANTS_CHANGED_EVENT: &str = "assistants-changed";

/// Send [`ASSISTANTS_CHANGED_EVENT`] to every open tab of every admin (the
/// roster is server-wide and admin-only). A per-user frame with an empty
/// `session_id`, like `views-changed`, so it reaches tabs that are not
/// subscribed to any assistant's session.
pub(crate) async fn notify_roster_changed(state: &AppState) {
    // The website dashboard lists every assistant's name and job.
    crate::service::website::runtime(&state.config.data_dir).mark_dirty();
    send_roster_changed(&state.db, &state.broadcaster).await;
}

/// [`notify_roster_changed`] for a caller without the app state (the
/// update poller).
pub(crate) async fn send_roster_changed(
    db: &crate::db::Db,
    broadcaster: &crate::ws::broadcaster::Broadcaster,
) {
    let users = match db.list_users().await {
        Ok(users) => users,
        Err(e) => {
            tracing::warn!("assistants-changed: listing users failed: {e}");
            return;
        }
    };
    for u in users.iter().filter(|u| u.role == "admin") {
        broadcaster.send_to_user(
            &u.id,
            crate::ws::broadcaster::UserAudience::AllTabs,
            crate::ws::broadcaster::WsEvent {
                event_type: ASSISTANTS_CHANGED_EVENT.into(),
                session_id: String::new(),
                data: serde_json::json!({}),
            },
        );
    }
}
/// How many Assistant-target repeating tasks `a` performs: those naming it,
/// and for the default also those naming no assistant (or a deleted one).
fn scheduled_tasks(a: &Assistant, tasks: &[RepeatingTask], roster: &[Assistant]) -> usize {
    tasks
        .iter()
        .filter(|t| t.target.as_deref() == Some(TARGET_ASSISTANT))
        .filter(|t| match t.assistant_id.as_deref() {
            Some(id) if id == a.id => true,
            Some(id) => a.is_default && !roster.iter().any(|r| r.id == id),
            None => a.is_default,
        })
        .count()
}

/// How many of the updates held for an assistant the roster names
/// (`waiting_items`); `waiting` counts them all.
const WAITING_PREVIEW: usize = 3;

/// The name the gate gives a held scheduled task, which came from nobody
/// (`service::voice_gate::SCHEDULED_SOURCE_NAME`; private there, and the
/// roster test fails if the two drift apart).
const NO_SENDER: &str = "scheduled task";

/// An assistant as the UI sees it: the row, the model its session runs,
/// how many updates are held for it (`waiting`: scheduled tasks that came
/// due, hand-offs, other sessions' news), the first few of them in queue
/// order (`waiting_items`: `{summary, from}`, `from` = the assistant or
/// session it came from, `null` for a scheduled task), whether it is
/// working on something right now (`working`) and how many repeating tasks
/// it performs (`scheduled_tasks`).
async fn to_json(state: &AppState, a: &Assistant) -> serde_json::Value {
    let mut model = None;
    let mut waiting = 0;
    let mut waiting_items: Vec<serde_json::Value> = Vec::new();
    let mut working = false;
    if let Some(sid) = a.session_id.as_deref() {
        model = state
            .db
            .get_session(sid)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.model);
        let held = crate::service::voice_gate::list(sid);
        waiting = held.len();
        waiting_items = held
            .iter()
            .take(WAITING_PREVIEW)
            .map(|h| {
                let from = h.source_name.as_str();
                let named = !from.is_empty() && from != NO_SENDER;
                serde_json::json!({ "summary": h.summary, "from": named.then_some(from) })
            })
            .collect();
        let manager = &state.session_manager;
        working = manager.is_running(sid).await && !manager.is_lingering(sid).await;
    }
    let tasks = state.db.list_repeating_tasks().await.unwrap_or_default();
    let roster = state.db.list_assistants().await.unwrap_or_default();
    let mut v = serde_json::to_value(a).unwrap_or_default();
    v["model"] = model.into();
    v["waiting"] = waiting.into();
    v["waiting_items"] = waiting_items.into();
    v["working"] = working.into();
    v["scheduled_tasks"] = scheduled_tasks(a, &tasks, &roster).into();
    // From the last look only; nothing remote is asked here.
    if a.origin_slug.is_some()
        && let Ok(s) =
            crate::service::skills::versions::status(&state.db, &state.config.data_dir, a).await
    {
        v["update_available"] = s.update_available.into();
    }
    v
}

/// The roster changed (someone was added, renamed, given a new job or
/// removed): every assistant's prompt names the others, so bring them all
/// up to date. Each live agent picks it up after its current turn.
pub(crate) async fn refresh_prompts(state: &AppState) -> Result<(), Response> {
    crate::service::voice_prompt::apply_to_voice_session(&state.db, Some(&state.provider_registry))
        .await
        .map(|_| ())
        .map_err(internal)
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    let all = match state.db.list_assistants().await {
        Ok(all) => all,
        Err(e) => return internal(e),
    };
    let mut assistants = Vec::with_capacity(all.len());
    for a in &all {
        assistants.push(to_json(&state, a).await);
    }
    Json(serde_json::json!({
        "assistants": assistants,
        "max": MAX_ASSISTANTS,
        "templates": presets::gallery(&state.db).await,
    }))
    .into_response()
}

fn default_speech_rate() -> f64 {
    DEFAULT_SPEECH_RATE
}

#[derive(Deserialize)]
pub(crate) struct CreateBody {
    name: String,
    #[serde(default)]
    job: Option<String>,
    #[serde(default)]
    voice: Option<String>,
    #[serde(default = "default_speech_rate")]
    speech_rate: f64,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    template: Option<String>,
    #[serde(default, alias = "audio_output")]
    audio_output_id: Option<String>,
    /// The preset the form was filled from, so its later versions can be
    /// offered.
    #[serde(default)]
    from_preset: Option<FromPreset>,
}

#[derive(Deserialize)]
struct FromPreset {
    #[serde(default)]
    source_id: Option<String>,
    name: String,
    #[serde(default)]
    version: Option<String>,
}

pub(crate) async fn create(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<CreateBody>,
) -> Response {
    if let Err(r) = validate_audio_output_id(&state, body.audio_output_id.as_deref()).await {
        return r;
    }
    if let Some(p) = &body.from_preset {
        return create_from_preset(&state, &user, &body, p).await;
    }
    let new = NewAssistant {
        name: body.name,
        job: body.job.unwrap_or_default(),
        voice: body.voice,
        color: body.color,
        icon: body.icon,
        template: body.template,
        speech_rate: body.speech_rate,
    };
    let mut created = match state.db.create_assistant(new).await {
        Ok(a) => a,
        Err(e) => return assistant_err(e),
    };
    if let Some(id) = body.audio_output_id.as_deref() {
        if let Err(e) = state
            .db
            .set_assistant_audio_output(&created.id, Some(id))
            .await
        {
            return internal(e);
        }
        created.audio_output_id = Some(id.to_string());
    }
    // Its conversation exists from the start, so a hand-off or a scheduled
    // task can reach it before anyone opened it. Not being able to make it
    // yet (no folder) doesn't stop the assistant: the first open makes it.
    let mut warning = None;
    {
        let lock = lock_voice_sessions().await;
        match create_assistant_session(&lock, &state, &created, Some(&user.user_id), None).await {
            Ok(session) => created.session_id = Some(session.id),
            Err(e) => {
                let name = &created.name;
                tracing::warn!(assistant = %name, "new assistant has no conversation yet: {}", error_text(&e));
                warning = Some(format!(
                    "{name} was added, but its conversation could not be started yet ({}). Open {name} once on the Assistant page.",
                    error_text(&e)
                ));
            }
        }
    }
    notify_roster_changed(&state).await;
    if let Err(r) = refresh_prompts(&state).await {
        return r;
    }
    let mut out = to_json(&state, &created).await;
    if let Some(w) = warning {
        out["warning"] = w.into();
    }
    (StatusCode::CREATED, Json(out)).into_response()
}

/// An assistant started from a preset goes through [`bundles::install_with`],
/// like every other install: the preset's skills and memory come with it, and
/// the assistant and the preset it came from are written together. The form's
/// own name, job, voice, colour and icon win over the preset's.
async fn create_from_preset(
    state: &Arc<AppState>,
    user: &AuthUser,
    body: &CreateBody,
    p: &FromPreset,
) -> Response {
    let input = bundles::InstallInput {
        source_id: p.source_id.clone().filter(|s| !s.is_empty()),
        name: p.name.clone(),
        version: p.version.clone(),
        assistant_name: Some(body.name.clone()),
        choices: Default::default(),
    };
    let overrides = bundles::Overrides {
        job: body.job.clone(),
        voice: body.voice.clone(),
        color: body.color.clone(),
        icon: body.icon.clone(),
        speech_rate: Some(body.speech_rate),
    };
    let done = match bundles::install_with(state, &preset_actor(user), input, true, overrides).await
    {
        Ok(v) => v,
        Err(e) => return preset_err(e),
    };
    let mut created = match done["assistant_id"].as_str() {
        Some(id) => match state.db.get_assistant(id).await {
            Ok(Some(a)) => a,
            Ok(None) => return err(StatusCode::NOT_FOUND, "no such assistant"),
            Err(e) => return internal(e),
        },
        None => return internal("the install returned no assistant"),
    };
    if let Some(id) = body.audio_output_id.as_deref() {
        if let Err(e) = state
            .db
            .set_assistant_audio_output(&created.id, Some(id))
            .await
        {
            return internal(e);
        }
        created.audio_output_id = Some(id.to_string());
    }
    let mut out = to_json(state, &created).await;
    let warnings: Vec<&str> = done["warnings"]
        .as_array()
        .map(|w| w.iter().filter_map(|w| w.as_str()).collect())
        .unwrap_or_default();
    if !warnings.is_empty() {
        out["warning"] = warnings.join(" ").into();
    }
    (StatusCode::CREATED, Json(out)).into_response()
}

/// Present-and-null clears a field; absent leaves it alone.
fn nullable<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

async fn validate_audio_output_id(state: &AppState, id: Option<&str>) -> Result<(), Response> {
    if let Some(id) = id {
        match state.db.get_audio_output(id).await {
            Ok(Some(_)) => {}
            Ok(None) => return Err(err(StatusCode::BAD_REQUEST, "no such audio output")),
            Err(e) => return Err(internal(e)),
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub(crate) struct UpdateBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    job: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    voice: Option<Option<String>>,
    #[serde(default)]
    speech_rate: Option<f64>,
    #[serde(default, deserialize_with = "nullable")]
    color: Option<Option<String>>,
    #[serde(default, deserialize_with = "nullable")]
    icon: Option<Option<String>>,
    #[serde(default, alias = "audio_output", deserialize_with = "nullable")]
    audio_output_id: Option<Option<String>>,
    #[serde(default)]
    position: Option<i32>,
    /// Only `true` is meaningful: make this one the default.
    #[serde(default)]
    is_default: Option<bool>,
}

pub(crate) async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateBody>,
) -> Response {
    if let Some(Some(id)) = &body.audio_output_id {
        if let Err(r) = validate_audio_output_id(&state, Some(id)).await {
            return r;
        }
    }
    let patch = AssistantPatch {
        name: body.name,
        job: body.job,
        voice: body.voice,
        color: body.color,
        icon: body.icon,
        position: body.position,
        speech_rate: body.speech_rate,
    };
    let mut updated = match state.db.update_assistant(&id, patch).await {
        Ok(Some(a)) => a,
        Ok(None) => return err(StatusCode::NOT_FOUND, "no such assistant"),
        Err(e) => return assistant_err(e),
    };
    if let Some(id) = body.audio_output_id {
        if let Err(e) = state
            .db
            .set_assistant_audio_output(&updated.id, id.as_deref())
            .await
        {
            return internal(e);
        }
        updated.audio_output_id = id;
    }
    if body.is_default == Some(true) && !updated.is_default {
        // Same lock as delete: an assistant can't become the default
        // between delete's check and its row removal.
        let _lock = lock_voice_sessions().await;
        updated = match state.db.set_default_assistant(&id).await {
            Ok(Some(a)) => a,
            Ok(None) => return err(StatusCode::NOT_FOUND, "no such assistant"),
            Err(e) => return internal(e),
        };
    }
    notify_roster_changed(&state).await;
    // Its session carries its name in the sessions list.
    if let Some(sid) = updated.session_id.as_deref() {
        let rename = UpdateSession {
            name: Some(updated.name.clone()),
            ..Default::default()
        };
        match state.db.update_session(sid, rename).await {
            Ok(Some(session)) => {
                state
                    .broadcaster
                    .broadcast(crate::ws::broadcaster::WsEvent {
                        event_type: "session-updated".into(),
                        session_id: session.id.clone(),
                        data: serde_json::to_value(&session).unwrap_or(serde_json::Value::Null),
                    });
            }
            Ok(None) => {}
            Err(e) => return internal(e),
        }
    }
    if let Err(r) = refresh_prompts(&state).await {
        return r;
    }
    Json(to_json(&state, &updated).await).into_response()
}

/// Hand what waited for the assistant to the default one, then delete the
/// session, then the row. Before the session goes: every relay held for it
/// (hand-offs, scheduled runs, updates, questions) moves to the default
/// assistant's conversation in its order, and its repeating tasks become
/// the default's — refused (409) rather than dropped when the default has
/// no conversation and none can be made. A failed session delete leaves the
/// assistant in place (and owning its session) for a retry, instead of a
/// live voice session with no owner. Holds the voice get-or-create lock so
/// an open racing the delete can't create a session for the departing row.
pub(crate) async fn remove(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let lock = lock_voice_sessions().await;
    let row = match state.db.get_assistant(&id).await {
        Ok(Some(a)) => a,
        Ok(None) => return err(StatusCode::NOT_FOUND, "no such assistant"),
        Err(e) => return internal(e),
    };
    if row.is_default {
        return assistant_err(is_default_error(&row));
    }
    let default = match state.db.default_assistant().await {
        Ok(a) => a,
        Err(e) => return internal(e),
    };
    let session = match row.session_id.as_deref() {
        Some(sid) => match state.db.get_session(sid).await {
            Ok(s) => s,
            Err(e) => return internal(e),
        },
        None => None,
    };
    let mut moved_updates = 0;
    if let Some(session) = &session {
        let to = match ensure_assistant_session(&lock, &state, &default).await {
            Ok(s) => s,
            Err(e) => {
                return (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": format!(
                            "{} can't be deleted yet: what is waiting for it would go to {}, who has no conversation ({}). Open {} once on the Assistant page, then try again.",
                            row.name, default.name, error_text(&e), default.name
                        ),
                        "code": "default_has_no_conversation",
                    })),
                )
                    .into_response();
            }
        };
        // Stop its turn first: what that turn was given is done with it,
        // not waiting. Messages queued behind it go before, or the next one
        // would start (its relays return to the gate, and move along).
        crate::provider::manager::clear_queued_message(&state.db, &state.broadcaster, &session.id)
            .await;
        if state.session_manager.is_running(&session.id).await {
            state.session_manager.cancel_and_wait(&session.id).await;
            // The turn's own end reaches the gate from the provider's
            // event task, possibly after the move below: tell it now, so
            // what that turn was given is not moved along as still waiting.
            crate::service::voice_gate::note_turn_end(&session.id);
        }
        moved_updates =
            match crate::service::voice_gate::move_all(&state.db, &session.id, &to.id, &row.name)
                .await
            {
                Ok(n) => n,
                Err(e) => return internal(e),
            };
        // What the sessions it gave work to report back goes there too.
        match crate::service::voice_relay::move_links(&state.db, &session.id, &to.id).await {
            Ok(n) => {
                tracing::info!(assistant = %row.name, to = %default.name, links = n, "deleted assistant's sessions report to the default one now")
            }
            Err(e) => return internal(e),
        }
    }
    let moved_tasks = match state.db.release_repeating_tasks_of_assistant(&id).await {
        Ok(n) => n,
        Err(e) => return internal(e),
    };
    if let Some(session) = &session
        && let Err(e) = crate::routes::sessions::delete_session_core(&state, &session.id).await
    {
        return internal(format!(
            "{} could not be deleted ({e}); its waiting updates and scheduled tasks were already moved to {}",
            row.name, default.name
        ));
    }
    match state.db.delete_assistant(&id).await {
        Ok(Some(_)) => {}
        Ok(None) => return err(StatusCode::NOT_FOUND, "no such assistant"),
        Err(e) => return assistant_err(e),
    }
    drop(lock);
    notify_roster_changed(&state).await;
    if let Err(r) = refresh_prompts(&state).await {
        return r;
    }
    Json(serde_json::json!({
        "moved_tasks": moved_tasks,
        "moved_updates": moved_updates,
        "moved_to": default.name,
    }))
    .into_response()
}

// ── Skills and memory ─────────────────────────────────────────────────────
//
// An assistant's skills are the skills of its voice session (the same
// `session_skills` rows every session has), so its conversation loads them
// like any other session's: on the next spawn.

/// The assistant `id` with its conversation, or the response to send: 404
/// for no such assistant, 409 while it has no conversation yet.
pub(crate) async fn assistant_ref(state: &AppState, id: &str) -> Result<AssistantRef, Response> {
    match crate::service::assistants::resolve(&state.db, Some(id)).await {
        Ok(Some(r)) if r.assistant().id == id => Ok(r),
        Ok(_) => match state.db.get_assistant(id).await {
            Ok(Some(a)) => Err(err(
                StatusCode::CONFLICT,
                format!(
                    "{0} has no conversation yet. Open {0} once on the Assistant page.",
                    a.name
                ),
            )),
            Ok(None) => Err(err(StatusCode::NOT_FOUND, "no such assistant")),
            Err(e) => Err(internal(e)),
        },
        Err(e) => Err(internal(e)),
    }
}

/// How much an assistant remembers: `recent` (its Recent Memory ring),
/// `notes` (its conversation's own notes) and how many of those were
/// `installed` from a memory item.
async fn memory_summary(state: &AppState, a: &AssistantRef) -> serde_json::Value {
    let now = chrono::Utc::now();
    let recent = crate::service::assistant_memory::list_live(&state.db, a.session_id(), now)
        .await
        .map(|m| m.len())
        .unwrap_or_default();
    let notes = state
        .db
        .list_session_memories(a.session_id())
        .await
        .unwrap_or_default();
    let installed = notes.iter().filter(|n| n.origin.is_some()).count();
    serde_json::json!({ "recent": recent, "notes": notes.len(), "installed": installed })
}

/// `{skills, groups, resolved, memory}`: the session-skills shape of its
/// conversation plus [`memory_summary`].
async fn skills_json(state: &AppState, a: &AssistantRef) -> Response {
    let mut v = match crate::service::skills::session_skills(&state.db, a.session_id()).await {
        Ok(v) => v,
        Err(e) => return preset_err(e),
    };
    v["memory"] = memory_summary(state, a).await;
    Json(v).into_response()
}

/// `GET /api/assistants/{id}/skills`.
async fn get_skills(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match assistant_ref(&state, &id).await {
        Ok(a) => skills_json(&state, &a).await,
        Err(r) => r,
    }
}

#[derive(Deserialize)]
pub(crate) struct SkillsBody {
    /// Installed skills, by id or name. Only skills: a preset or memory
    /// item id is "not found".
    skills: Vec<String>,
}
/// `PUT /api/assistants/{id}/skills {skills}`: replace the skills the
/// assistant always uses. Skill groups its conversation has stay.
pub(crate) async fn put_skills(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<SkillsBody>,
) -> Response {
    let a = match assistant_ref(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let groups: Vec<String> = match state.db.list_session_skills(a.session_id()).await {
        Ok(rows) => rows.into_iter().filter_map(|r| r.group_id).collect(),
        Err(e) => return internal(e),
    };
    if let Err(e) =
        crate::service::skills::set_session_skills(&state.db, a.session_id(), body.skills, groups)
            .await
    {
        return preset_err(e);
    }
    skills_json(&state, &a).await
}

/// Execute an assistant marker returned by a core MCP handler through the
/// same route handlers as the web UI. The marker has already been validated
/// against the calling voice session; route handlers remain the authority for
/// name limits, roster size, prompt refresh, session creation, and deletion.
pub(crate) async fn apply_mcp_action(
    state: Arc<AppState>,
    user_id: &str,
    marker: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let action = marker
        .get("action")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "assistant action has no action".to_string())?;
    let assistant_id = || {
        marker
            .get("assistant_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "assistant action has no assistant id".to_string())
    };
    match action {
        "create" => {
            let body: CreateBody =
                serde_json::from_value(marker.get("body").cloned().unwrap_or_default())
                    .map_err(|e| format!("invalid assistant create action: {e}"))?;
            let from_preset = body.from_preset.is_some();
            let user = AuthUser {
                user_id: user_id.to_string(),
                role: "admin".into(),
                session_id: String::new(),
            };
            let response = create(State(state.clone()), Extension(user), Json(body)).await;
            let created = response_value(response).await?;
            if let Some(mut skills) = marker
                .get("skills")
                .and_then(serde_json::Value::as_array)
                .cloned()
            {
                let id = created
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| "created assistant response has no id".to_string())?;
                // A preset's required skills stay attached; explicitly named
                // skills are added to them rather than replacing the bundle.
                if from_preset
                    && let Ok(a) = assistant_ref(&state, id).await
                    && let Ok(rows) = state.db.list_session_skills(a.session_id()).await
                {
                    let existing = rows.into_iter().filter_map(|row| row.skill_id);
                    skills.extend(existing.map(serde_json::Value::String));
                }
                let response = put_skills(
                    State(state.clone()),
                    Path(id.to_string()),
                    Json(SkillsBody {
                        skills: skills
                            .into_iter()
                            .filter_map(|value| value.as_str().map(str::to_string))
                            .collect(),
                    }),
                )
                .await;
                response_value(response).await?;
            }
            Ok(created)
        }
        "update" => {
            let id = assistant_id()?;
            let body_value = marker.get("body").cloned().unwrap_or_default();
            let mut updated = if body_value.as_object().is_some_and(|body| !body.is_empty()) {
                let body: UpdateBody = serde_json::from_value(body_value)
                    .map_err(|e| format!("invalid assistant update action: {e}"))?;
                response_value(update(State(state.clone()), Path(id.clone()), Json(body)).await)
                    .await?
            } else {
                let row = state
                    .db
                    .get_assistant(&id)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "no such assistant".to_string())?;
                serde_json::json!({ "id": row.id, "name": row.name })
            };
            if let Some(skills) = marker.get("skills").and_then(serde_json::Value::as_array) {
                let response = put_skills(
                    State(state.clone()),
                    Path(id),
                    Json(SkillsBody {
                        skills: skills
                            .iter()
                            .filter_map(|value| value.as_str().map(str::to_string))
                            .collect(),
                    }),
                )
                .await;
                let skill_result = response_value(response).await?;
                updated["skills"] = skill_result["skills"].clone();
            }
            Ok(updated)
        }
        "delete" | "delete_with_options" => {
            let options = if action == "delete_with_options" {
                serde_json::from_value(marker.get("options").cloned().unwrap_or_default())
                    .map_err(|e| format!("invalid assistant delete options: {e}"))?
            } else {
                versions::DeleteOptions {
                    remove_skills: false,
                    keep_memory: true,
                    unpublish: false,
                }
            };
            let user = AuthUser {
                user_id: user_id.to_string(),
                role: "admin".into(),
                session_id: String::new(),
            };
            response_value(
                delete_with_options(
                    State(state),
                    Extension(user),
                    Path(assistant_id()?),
                    Json(options),
                )
                .await,
            )
            .await
        }
        other => Err(format!("unknown assistant action {other}")),
    }
}

async fn response_value(response: Response) -> Result<serde_json::Value, String> {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 128 * 1024)
        .await
        .map_err(|e| e.to_string())?;
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    if status.is_success() {
        Ok(body)
    } else {
        Err(body
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("assistant action failed")
            .to_string())
    }
}
// ── Presets ───────────────────────────────────────────────────────────────
//
// The "Start from" gallery. Presets are items of the skills system
// (`service::skills::presets`), so these are thin wrappers, as
// `routes::skills` is for skills. Admin-only like the rest of this file: a
// preset is the instructions of something that can act on every session.

/// The actor every preset call runs as. The router already requires an
/// admin; the user id is kept as the preset's author.
pub(crate) fn preset_actor(user: &AuthUser) -> Actor {
    Actor {
        user_id: Some(user.user_id.clone()),
        is_admin: user.is_admin(),
    }
}

pub(crate) fn preset_err(e: SkillError) -> Response {
    if let SkillError::Internal(inner) = &e {
        tracing::warn!("assistant presets route: {inner:#}");
    }
    (
        StatusCode::from_u16(e.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        Json(e.body()),
    )
        .into_response()
}

async fn list_presets(State(state): State<Arc<AppState>>) -> Response {
    match presets::installed(&state.db).await {
        Ok(items) => Json(serde_json::json!({ "presets": items })).into_response(),
        Err(e) => preset_err(e),
    }
}

#[derive(Deserialize, Default)]
struct BrowseQuery {
    q: Option<String>,
    source_id: Option<String>,
}

async fn browse_presets(
    State(state): State<Arc<AppState>>,
    Query(q): Query<BrowseQuery>,
) -> Response {
    match presets::browse(
        &state.db,
        &state.config.data_dir,
        q.q.as_deref(),
        q.source_id.as_deref(),
    )
    .await
    {
        Ok(v) => Json(v).into_response(),
        Err(e) => preset_err(e),
    }
}

#[derive(Deserialize)]
struct CatalogRef {
    source_id: String,
    name: String,
}

async fn preview_preset(
    State(state): State<Arc<AppState>>,
    Query(q): Query<CatalogRef>,
) -> Response {
    match presets::preview(&state.db, &state.config.data_dir, &q.source_id, &q.name).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => preset_err(e),
    }
}

async fn create_preset(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<presets::PresetInput>,
) -> Response {
    match presets::create(&state.db, &preset_actor(&user), body).await {
        Ok(v) => {
            notify_roster_changed(&state).await;
            (StatusCode::CREATED, Json(v)).into_response()
        }
        Err(e) => preset_err(e),
    }
}

async fn add_preset(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<CatalogRef>,
) -> Response {
    match presets::add(
        &state.db,
        &state.config.data_dir,
        &preset_actor(&user),
        &body.source_id,
        &body.name,
    )
    .await
    {
        Ok(v) => {
            notify_roster_changed(&state).await;
            (StatusCode::CREATED, Json(v)).into_response()
        }
        Err(e) => preset_err(e),
    }
}

async fn update_preset(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(body): Json<presets::PresetInput>,
) -> Response {
    match presets::update(&state.db, &preset_actor(&user), &id, body).await {
        Ok(v) => {
            notify_roster_changed(&state).await;
            Json(v).into_response()
        }
        Err(e) => preset_err(e),
    }
}

async fn remove_preset(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    match presets::remove(&state.db, &preset_actor(&user), &id).await {
        Ok(()) => {
            notify_roster_changed(&state).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => preset_err(e),
    }
}

#[derive(Deserialize)]
struct ShareBody {
    target_source_id: String,
}

async fn share_preset(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(body): Json<ShareBody>,
) -> Response {
    match presets::share(
        &state.db,
        &state.config.data_dir,
        &preset_actor(&user),
        &id,
        &body.target_source_id,
    )
    .await
    {
        Ok(v) => Json(v).into_response(),
        Err(e) => preset_err(e),
    }
}

// ── Bundles ───────────────────────────────────────────────────────────────
//
// An assistant published with its skills and memory, and installed with
// them (`service::skills::bundles`).

/// `GET /api/assistants/{id}/publish-plan`.
async fn publish_plan(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let a = match assistant_ref(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match bundles::publish_plan(&state.db, &a).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => preset_err(e),
    }
}

/// `POST /api/assistants/{id}/publish/check`.
async fn publish_check(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<bundles::PublishInput>,
) -> Response {
    let a = match assistant_ref(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match bundles::check(&state.db, &state.config.data_dir, &a, &body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => preset_err(e),
    }
}

/// `POST /api/assistants/{id}/publish`. A failure also says what had
/// already gone out (`published`) and, for a refused check, `problems`.
async fn publish_bundle(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(body): Json<bundles::PublishInput>,
) -> Response {
    let a = match assistant_ref(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let actor = preset_actor(&user);
    match bundles::publish(&state.db, &state.config.data_dir, &actor, &a, &body).await {
        Ok(v) => {
            notify_roster_changed(&state).await;
            Json(v).into_response()
        }
        Err(f) => {
            let mut out = f.error.body();
            out["published"] = f.published.into();
            out["problems"] = f.problems.into();
            (
                StatusCode::from_u16(f.error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                Json(out),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct BundleQuery {
    #[serde(default)]
    source_id: Option<String>,
    name: String,
    #[serde(default)]
    version: Option<String>,
}

/// `GET /api/assistant-presets/bundle?source_id=&name=&version=`.
async fn bundle_plan(State(state): State<Arc<AppState>>, Query(q): Query<BundleQuery>) -> Response {
    match bundles::plan(
        &state.db,
        &state.config.data_dir,
        q.source_id.as_deref().filter(|s| !s.is_empty()),
        &q.name,
        q.version.as_deref(),
    )
    .await
    {
        Ok(v) => Json(v).into_response(),
        Err(e) => preset_err(e),
    }
}

/// `POST /api/assistant-presets/install`: "Install all".
async fn bundle_install(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<bundles::InstallInput>,
) -> Response {
    match bundles::install(&state, &preset_actor(&user), body, false).await {
        Ok(v) => (StatusCode::CREATED, Json(v)).into_response(),
        Err(e) => preset_err(e),
    }
}
// ── Versions, update, restore, delete ────────────────────────────────────

async fn assistant_row(state: &AppState, id: &str) -> Result<Assistant, Response> {
    match state.db.get_assistant(id).await {
        Ok(Some(a)) => Ok(a),
        Ok(None) => Err(err(StatusCode::NOT_FOUND, "no such assistant")),
        Err(e) => Err(internal(e)),
    }
}

fn answer(r: Result<serde_json::Value, SkillError>) -> Response {
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => preset_err(e),
    }
}

/// `GET /api/assistants/{id}/versions`.
async fn versions_view(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let a = match assistant_row(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    answer(versions::view(&state.db, &state.config.data_dir, &a).await)
}

#[derive(Deserialize)]
struct VersionQuery {
    #[serde(default)]
    version: Option<String>,
}

/// `GET /api/assistants/{id}/update-plan?version=`.
async fn update_plan(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<VersionQuery>,
) -> Response {
    let a = match assistant_ref(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match versions::update_plan(&state.db, &state.config.data_dir, &a, q.version.as_deref()).await {
        Ok(plan) => Json(plan).into_response(),
        Err(e) => preset_err(e),
    }
}

/// `POST /api/assistants/{id}/update`.
async fn apply_update(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(body): Json<versions::UpdateInput>,
) -> Response {
    let a = match assistant_ref(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    answer(versions::apply(&state, &preset_actor(&user), &a, &body).await)
}

/// `POST /api/assistants/{id}/backups/{backup}/restore`.
async fn restore_backup(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path((id, backup)): Path<(String, String)>,
) -> Response {
    let a = match assistant_ref(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    answer(versions::restore(&state, &preset_actor(&user), &a, &backup).await)
}

#[derive(Deserialize)]
struct UnpublishBody {
    version: String,
    source_id: String,
}

/// `POST /api/assistants/{id}/unpublish`: one version this server published
/// for this assistant.
async fn unpublish_version(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(body): Json<UnpublishBody>,
) -> Response {
    let published = match state.db.assistant_publications(&id).await {
        Ok(list) => list,
        Err(e) => return internal(e),
    };
    let Some(p) = published.into_iter().find(|p| {
        p.version == body.version
            && p.target_source_id == body.source_id
            && !p.target_source_id.is_empty()
    }) else {
        return err(
            StatusCode::NOT_FOUND,
            "this PeckBoard did not publish that version",
        );
    };
    answer(
        versions::unpublish(
            &state.db,
            &state.config.data_dir,
            &preset_actor(&user),
            &p.target_source_id,
            crate::service::skills::Kind::Assistant,
            &p.preset_name,
            &p.version,
        )
        .await
        .map(|()| serde_json::json!({ "unpublished": p.version })),
    )
}

/// `GET /api/assistants/{id}/delete-plan`.
async fn delete_plan(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let a = match assistant_row(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match versions::delete_plan(&state.db, &a).await {
        Ok(plan) => Json(plan).into_response(),
        Err(e) => preset_err(e),
    }
}

/// `POST /api/assistants/{id}/delete`: [`remove`] with the choices of the
/// delete dialog.
async fn delete_with_options(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(options): Json<versions::DeleteOptions>,
) -> Response {
    let a = match assistant_row(&state, &id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    if a.is_default {
        return assistant_err(is_default_error(&a));
    }
    let actor = preset_actor(&user);
    let mut leaving = match versions::before_delete(&state.db, &actor, &a, &options).await {
        Ok(l) => l,
        Err(e) => return preset_err(e),
    };
    let response = remove(State(state.clone()), Path(id)).await;
    if !response.status().is_success() {
        return response;
    }
    // The assistant is gone: now what it leaves behind (the hub can't undo a
    // yank, so nothing is yanked before this point).
    let removed =
        versions::after_delete(&state.db, &state.config.data_dir, &actor, &mut leaving).await;
    let moved = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .unwrap_or_default();
    if !removed.is_empty() || leaving.memory_item.is_some() {
        state
            .broadcaster
            .broadcast(crate::ws::broadcaster::WsEvent {
                event_type: crate::service::website::SKILLS_CHANGED_EVENT.into(),
                session_id: String::new(),
                data: serde_json::json!({}),
            });
    }
    let mut out = moved;
    out["removed_skills"] = removed.into();
    out["memory_item"] = leaving.memory_item.into();
    out["unpublished"] = leaving.unpublished.into();
    out["warnings"] = leaving.warnings.into();
    Json(out).into_response()
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::middleware::tests::{
        seed_authenticated_user, seed_authenticated_user_with_suffix, test_state,
    };
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn call(
        state: &Arc<AppState>,
        token: &str,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let app = router(state.clone())
            .merge(crate::routes::voice::router(state.clone()))
            .merge(crate::routes::repeating_tasks::router(state.clone()))
            .with_state(state.clone());
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(match body {
                Some(b) => Body::from(b.to_string()),
                None => Body::empty(),
            })
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    fn mcp_ctx(
        state: &Arc<AppState>,
        session: &crate::db::models::Session,
    ) -> crate::service::mcp_server::ToolCallContext {
        crate::service::mcp_server::ToolCallContext {
            session_id: session.id.clone(),
            project_id: None,
            card_id: None,
            folder_id: session.folder_id.clone(),
            db: Arc::new(state.db.clone()),
            broadcaster: state.broadcaster.clone(),
            provider_registry: Some(state.provider_registry.clone()),
            data_dir: Some(state.config.data_dir.clone()),
            device_registry: Some(state.device_registry.clone()),
            background: Some(state.background.clone()),
        }
    }

    #[tokio::test]
    async fn voice_mcp_creates_and_renames_an_assistant_with_its_own_roster_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let user_id = state
            .db
            .list_users()
            .await
            .unwrap()
            .into_iter()
            .find(|user| user.role == "admin")
            .unwrap()
            .id;
        state
            .db
            .create_folder(crate::db::models::NewFolder {
                id: "mcp-assistant-folder".into(),
                name: "mcp assistants".into(),
                path: dir.path().to_string_lossy().into_owned(),
                created_at: "now".into(),
            })
            .await
            .unwrap();
        let (status, opened) = call(
            &state,
            &token,
            "POST",
            "/api/voice/session",
            Some(serde_json::json!({ "model": "mock:happy-path" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{opened}");
        let voice_id = opened["session_id"].as_str().unwrap();
        let voice = state.db.get_session(voice_id).await.unwrap().unwrap();
        let ctx = mcp_ctx(&state, &voice);
        let registry = crate::service::mcp_server::McpToolRegistry::new();

        let create = registry
            .handle_tool_call(
                "assistant_create",
                serde_json::json!({
                    "name": "HomeKit",
                    "job": "Handle HomeKit actions."
                }),
                &ctx,
            )
            .await
            .unwrap();
        let created =
            apply_mcp_action(state.clone(), &user_id, create["_assistant_action"].clone())
                .await
                .unwrap();
        let homekit = state
            .db
            .get_assistant(created["id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let homekit_session = state
            .db
            .get_session(homekit.session_id.as_deref().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_ne!(homekit_session.id, voice.id);
        let homekit_prompt = homekit_session.system_prompt.unwrap_or_default();
        assert!(homekit_prompt.contains("Your name is HomeKit."));
        assert!(homekit_prompt.contains("Handle HomeKit actions."));
        assert!(homekit_prompt.contains("Assistant"));

        let update = registry
            .handle_tool_call(
                "assistant_update",
                serde_json::json!({
                    "assistant": "homekit",
                    "name": "Home Pilot"
                }),
                &ctx,
            )
            .await
            .unwrap();
        apply_mcp_action(state.clone(), &user_id, update["_assistant_action"].clone())
            .await
            .unwrap();
        let renamed = state.db.get_assistant(&homekit.id).await.unwrap().unwrap();
        assert_eq!(renamed.name, "Home Pilot");
        assert_eq!(
            state
                .db
                .get_session(renamed.session_id.as_deref().unwrap())
                .await
                .unwrap()
                .unwrap()
                .name,
            "Home Pilot"
        );

        let default = state.db.default_assistant().await.unwrap();
        for selector in [default.name.as_str(), "missing assistant"] {
            let error = crate::service::mcp_server::dispatch_tool_call(
                &state.plugins,
                &registry,
                "assistant_delete",
                serde_json::json!({ "assistant": selector }),
                &ctx,
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("default assistant") || error.contains("no assistant"),
                "{error}"
            );
            assert!(
                crate::service::voice_actions::list_open(&state.db, &user_id)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }

        let parked = crate::service::mcp_server::dispatch_tool_call(
            &state.plugins,
            &registry,
            "assistant_delete",
            serde_json::json!({ "assistant": "Home Pilot" }),
            &ctx,
        )
        .await
        .unwrap();
        assert_eq!(parked["status"], "awaiting_confirmation");
        assert_eq!(
            crate::service::voice_actions::list_open(&state.db, &user_id)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(state.db.get_assistant(&homekit.id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn assistant_mcp_tools_refuse_a_non_voice_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        state
            .db
            .create_folder(crate::db::models::NewFolder {
                id: "mcp-chat-folder".into(),
                name: "chat".into(),
                path: dir.path().to_string_lossy().into_owned(),
                created_at: "now".into(),
            })
            .await
            .unwrap();
        state
            .db
            .create_session(crate::db::models::NewSession {
                id: "plain-chat".into(),
                name: "plain".into(),
                folder_id: "mcp-chat-folder".into(),
                created_at: "now".into(),
                last_activity: "now".into(),
                user_id: Some("u1".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let session = state.db.get_session("plain-chat").await.unwrap().unwrap();
        let error = crate::service::mcp_server::McpToolRegistry::new()
            .handle_tool_call(
                "assistant_list",
                serde_json::json!({}),
                &mcp_ctx(&state, &session),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("only available to a voice assistant"),
            "{error}"
        );
    }

    /// Two assistants get two separate voice sessions, each knows its own
    /// name and job and the other's; deleting one removes its session and
    /// drops it from the other's prompt.
    #[tokio::test]
    async fn assistants_have_their_own_sessions_and_know_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let admin = seed_authenticated_user(&state, "admin").await;
        let user = seed_authenticated_user_with_suffix(&state, "user", "b").await;
        state
            .db
            .create_folder(crate::db::models::NewFolder {
                id: "f".into(),
                name: "f".into(),
                path: dir.path().to_string_lossy().into_owned(),
                created_at: "now".into(),
            })
            .await
            .unwrap();

        let (s, _) = call(&state, &user, "GET", "/api/assistants", None).await;
        assert_eq!(s, StatusCode::FORBIDDEN);

        // The default exists from the start and is the only one.
        let (s, body) = call(&state, &admin, "GET", "/api/assistants", None).await;
        assert_eq!(s, StatusCode::OK);
        let default_id = body["assistants"][0]["id"].as_str().unwrap().to_string();
        assert_eq!(body["assistants"].as_array().unwrap().len(), 1);
        assert_eq!(body["assistants"][0]["is_default"], true);
        assert!(!body["templates"].as_array().unwrap().is_empty());

        // Every tab of every admin hears about roster changes.
        let admin_id = state
            .db
            .list_users()
            .await
            .unwrap()
            .into_iter()
            .find(|u| u.role == "admin")
            .unwrap()
            .id;
        let mut frames = state.broadcaster.subscribe_user_frames();
        state.broadcaster.register_connection(4242, &admin_id);
        let (s, nova) = call(
            &state,
            &admin,
            "POST",
            "/api/assistants",
            Some(serde_json::json!({ "name": "Nova", "job": "Reviews pull requests." })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let frame = frames.try_recv().expect("assistants-changed after create");
        assert!(frame.is_for(4242));
        assert_eq!(frame.event().event_type, ASSISTANTS_CHANGED_EVENT);
        assert_eq!(frame.event().session_id, "");
        let nova_id = nova["id"].as_str().unwrap().to_string();
        // Taken, also when it only sounds the same: 409 with a code.
        for name in ["nova", "Nóva"] {
            let (s, dup) = call(
                &state,
                &admin,
                "POST",
                "/api/assistants",
                Some(serde_json::json!({ "name": name })),
            )
            .await;
            assert_eq!(s, StatusCode::CONFLICT, "{dup}");
            assert_eq!(dup["code"], "name_taken");
        }
        let (s, bad) = call(
            &state,
            &admin,
            "POST",
            "/api/assistants",
            Some(serde_json::json!({ "name": "" })),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(bad["code"], "invalid");

        // An unknown `?assistant=` is 404 on reads and writes alike.
        let (s, gone) = call(
            &state,
            &admin,
            "GET",
            "/api/voice/topics?assistant=nope",
            None,
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(gone["error"], "no such assistant");
        let (s, gone) = call(
            &state,
            &admin,
            "POST",
            "/api/voice/topics/focus?assistant=nope",
            Some(serde_json::json!({ "id": "t" })),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(gone["error"], "no such assistant");

        // Opening each one creates its own session.
        let open = |assistant: Option<String>| {
            let (state, admin) = (state.clone(), admin.clone());
            async move {
                let body = match assistant {
                    Some(a) => serde_json::json!({ "assistant": a, "model": "mock:happy-path" }),
                    None => serde_json::json!({ "model": "mock:happy-path" }),
                };
                call(&state, &admin, "POST", "/api/voice/session", Some(body)).await
            }
        };
        let (s, d) = open(None).await;
        assert_eq!(s, StatusCode::OK, "{d}");
        assert_eq!(d["assistant_id"], default_id.as_str());
        let (_, n) = open(Some(nova_id.clone())).await;
        let (default_sid, nova_sid) = (
            d["session_id"].as_str().unwrap().to_string(),
            n["session_id"].as_str().unwrap().to_string(),
        );
        assert_ne!(default_sid, nova_sid);
        let (_, again) = open(Some(nova_id.clone())).await;
        assert_eq!(again["session_id"], nova_sid.as_str());
        let (s, _) = open(Some("nope".into())).await;
        assert_eq!(s, StatusCode::NOT_FOUND);

        let prompt = |sid: String| {
            let state = state.clone();
            async move {
                state
                    .db
                    .get_session(&sid)
                    .await
                    .unwrap()
                    .unwrap()
                    .system_prompt
                    .unwrap_or_default()
            }
        };
        // Opening the default first stored its prompt before Nova had a
        // session; re-opening brings it up to date.
        open(None).await;
        let p = prompt(nova_sid.clone()).await;
        assert!(p.contains("Your name is Nova.") && p.contains("Reviews pull requests."));
        assert!(
            prompt(default_sid.clone())
                .await
                .contains("- Nova: Reviews pull requests.")
        );
        let nova_session = state.db.get_session(&nova_sid).await.unwrap().unwrap();
        assert_eq!(nova_session.name, "Nova");

        // Rename + new job reach both prompts and the session's name.
        let (s, renamed) = call(
            &state,
            &admin,
            "PATCH",
            &format!("/api/assistants/{nova_id}"),
            Some(serde_json::json!({ "name": "Max", "job": "Watches the servers." })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(renamed["model"], "mock:happy-path");
        assert!(prompt(nova_sid.clone()).await.contains("Your name is Max."));
        assert!(
            prompt(default_sid.clone())
                .await
                .contains("- Max: Watches the servers.")
        );
        let nova_session = state.db.get_session(&nova_sid).await.unwrap().unwrap();
        assert_eq!(nova_session.name, "Max");

        // The per-assistant routes answer for the assistant named.
        let (s, topics) = call(
            &state,
            &admin,
            "GET",
            &format!("/api/voice/topics?assistant={nova_id}"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(topics["topics"].as_array().unwrap().is_empty());

        // The default can't be deleted; the other one takes its session along.
        let (s, refused) = call(
            &state,
            &admin,
            "DELETE",
            &format!("/api/assistants/{default_id}"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT);
        assert_eq!(refused["code"], "is_default");
        let (s, _) = call(
            &state,
            &admin,
            "DELETE",
            &format!("/api/assistants/{nova_id}"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert!(state.db.get_session(&nova_sid).await.unwrap().is_none());
        assert!(state.db.get_assistant(&nova_id).await.unwrap().is_none());
        assert!(!prompt(default_sid).await.contains("Max"));
    }

    /// A scheduled task set for one assistant is queued for that assistant
    /// when it runs; one that names no assistant goes to the default one.
    #[tokio::test]
    async fn a_scheduled_task_reaches_the_assistant_it_belongs_to() {
        use crate::service::voice_gate;
        let _gate = voice_gate::GATE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let admin = seed_authenticated_user(&state, "admin").await;
        state
            .db
            .create_folder(crate::db::models::NewFolder {
                id: "f".into(),
                name: "f".into(),
                path: dir.path().to_string_lossy().into_owned(),
                created_at: "now".into(),
            })
            .await
            .unwrap();
        let post = |path: String, body: serde_json::Value| {
            let (state, admin) = (state.clone(), admin.clone());
            async move { call(&state, &admin, "POST", &path, Some(body)).await }
        };
        let session = serde_json::json!({ "model": "mock:happy-path" });
        let (_, d) = post("/api/voice/session".into(), session.clone()).await;
        let default_sid = d["session_id"].as_str().unwrap().to_string();
        let (s, nova) = post(
            "/api/assistants".into(),
            serde_json::json!({ "name": "Nova" }),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED);
        let nova_id = nova["id"].as_str().unwrap().to_string();
        let mut open_nova = session.clone();
        open_nova["assistant"] = nova_id.clone().into();
        let (_, n) = post("/api/voice/session".into(), open_nova).await;
        let nova_sid = n["session_id"].as_str().unwrap().to_string();

        let task = |assistant_id: Option<&str>, target: Option<&str>| {
            let mut body = serde_json::json!({
                "name": "check in",
                "folder_id": "f",
                "prompt": "Say what changed.",
                "schedule_kind": "daily",
                "schedule_value": { "hour": 9, "minute": 0 },
            });
            if let Some(t) = target {
                body["target"] = t.into();
            }
            if let Some(a) = assistant_id {
                body["assistant_id"] = a.into();
            }
            post("/api/repeating-tasks".into(), body)
        };

        // An assistant can only be named on an Assistant-target task, and
        // must exist.
        let (s, _) = task(Some(&nova_id), None).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = task(Some("nope"), Some("assistant")).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        let (s, novas) = task(Some(&nova_id), Some("assistant")).await;
        assert_eq!(s, StatusCode::CREATED, "{novas}");
        assert_eq!(novas["assistant_id"], nova_id.as_str());
        let (s, _) = post(
            format!("/api/repeating-tasks/{}/run", novas["id"].as_str().unwrap()),
            serde_json::json!({}),
        )
        .await;
        assert!(s.is_success(), "{s}");
        assert_eq!(voice_gate::list(&nova_sid).len(), 1);
        assert!(voice_gate::list(&default_sid).is_empty());
        // The list says so, which is what the switcher's badge shows.
        let (_, listed) = call(&state, &admin, "GET", "/api/assistants", None).await;
        let row = listed["assistants"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == nova_id.as_str())
            .unwrap()
            .clone();
        assert_eq!(row["waiting"], 1);
        assert_eq!(row["working"], false);

        let (s, plain) = task(None, Some("assistant")).await;
        assert_eq!(s, StatusCode::CREATED);
        assert!(plain["assistant_id"].is_null());
        let (s, _) = post(
            format!("/api/repeating-tasks/{}/run", plain["id"].as_str().unwrap()),
            serde_json::json!({}),
        )
        .await;
        assert!(s.is_success(), "{s}");
        assert_eq!(voice_gate::list(&default_sid).len(), 1);
        assert_eq!(voice_gate::list(&nova_sid).len(), 1);

        // A task can be moved to another assistant, and back to the default.
        let patch = |id: &str, body: serde_json::Value| {
            let (state, admin, id) = (state.clone(), admin.clone(), id.to_string());
            async move {
                call(
                    &state,
                    &admin,
                    "PATCH",
                    &format!("/api/repeating-tasks/{id}"),
                    Some(body),
                )
                .await
            }
        };
        let plain_id = plain["id"].as_str().unwrap().to_string();
        let (s, moved) = patch(&plain_id, serde_json::json!({ "assistant_id": nova_id })).await;
        assert_eq!(s, StatusCode::OK, "{moved}");
        assert_eq!(moved["assistant_name"], "Nova");
        assert_eq!(moved["assistant_missing"], false);
        let (s, _) = patch(&plain_id, serde_json::json!({ "assistant_id": "nope" })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, back) = patch(&plain_id, serde_json::json!({ "assistant_id": null })).await;
        assert_eq!(s, StatusCode::OK);
        assert!(back["assistant_id"].is_null() && back["assistant_name"].is_null());
        let (s, kept) = patch(&plain_id, serde_json::json!({ "name": "renamed" })).await;
        assert_eq!(s, StatusCode::OK);
        assert!(kept["assistant_id"].is_null());
        let (_, listed) = call(&state, &admin, "GET", "/api/assistants", None).await;
        let count = |id: &str| {
            listed["assistants"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["id"] == id)
                .unwrap()["scheduled_tasks"]
                .clone()
        };
        assert_eq!(count(&nova_id), 1);
        let default_id = state.db.default_assistant().await.unwrap().id;
        assert_eq!(count(&default_id), 1);

        // Deleting Nova hands what waited for it, and its task, to the
        // default assistant.
        let (s, gone) = call(
            &state,
            &admin,
            "DELETE",
            &format!("/api/assistants/{nova_id}"),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{gone}");
        assert_eq!(gone["moved_updates"], 1);
        assert_eq!(gone["moved_tasks"], 1);
        assert_eq!(gone["moved_to"], "Assistant");
        assert_eq!(voice_gate::list(&default_sid).len(), 2);
        let novas_id = novas["id"].as_str().unwrap().to_string();
        let task_row = state
            .db
            .get_repeating_task(&novas_id)
            .await
            .unwrap()
            .unwrap();
        assert!(task_row.assistant_id.is_none());
        let (s, _) = post(
            format!("/api/repeating-tasks/{novas_id}/run"),
            serde_json::json!({}),
        )
        .await;
        assert!(s.is_success(), "{s}");
        assert_eq!(voice_gate::list(&default_sid).len(), 3);

        // A task naming an assistant that vanished some other way runs on
        // the default one, and says so.
        state
            .db
            .set_repeating_task_assistant(&novas_id, Some("vanished"))
            .await
            .unwrap();
        let (_, got) = call(
            &state,
            &admin,
            "GET",
            &format!("/api/repeating-tasks/{novas_id}"),
            None,
        )
        .await;
        assert_eq!(got["assistant_missing"], true);
        assert!(got["assistant_name"].is_null());
        let (s, _) = post(
            format!("/api/repeating-tasks/{novas_id}/run"),
            serde_json::json!({}),
        )
        .await;
        assert!(s.is_success(), "{s}");
        assert_eq!(voice_gate::list(&default_sid).len(), 4);
        let runs = state
            .db
            .list_repeating_task_runs(&novas_id, 1)
            .await
            .unwrap();
        assert_eq!(
            runs[0].detail.as_deref(),
            Some("run by Assistant: the assistant this task belonged to was deleted")
        );
        voice_gate::forget(&default_sid);
    }

    /// A new assistant gets its conversation at once, so a task can reach it
    /// before it is opened; without a folder it is still created, with a
    /// warning, and a task for it fails visibly instead of running elsewhere.
    #[tokio::test]
    async fn a_new_assistant_has_a_conversation_from_the_start() {
        use crate::service::voice_gate;
        let _gate = voice_gate::GATE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let admin = seed_authenticated_user(&state, "admin").await;
        let post = |path: &str, body: serde_json::Value| {
            let (state, admin, path) = (state.clone(), admin.clone(), path.to_string());
            async move { call(&state, &admin, "POST", &path, Some(body)).await }
        };

        // No folder yet: created anyway, with a plain warning.
        let (s, lone) = post("/api/assistants", serde_json::json!({ "name": "Lone" })).await;
        assert_eq!(s, StatusCode::CREATED, "{lone}");
        assert!(lone["session_id"].is_null());
        let warning = lone["warning"].as_str().unwrap();
        assert!(
            warning.contains("Lone") && warning.contains("folder"),
            "{warning}"
        );

        state
            .db
            .create_folder(crate::db::models::NewFolder {
                id: "f".into(),
                name: "f".into(),
                path: dir.path().to_string_lossy().into_owned(),
                created_at: "now".into(),
            })
            .await
            .unwrap();
        let (s, nova) = post("/api/assistants", serde_json::json!({ "name": "Nova" })).await;
        assert_eq!(s, StatusCode::CREATED);
        assert!(nova.get("warning").is_none());
        let nova_sid = nova["session_id"]
            .as_str()
            .expect("a conversation")
            .to_string();
        let session = state.db.get_session(&nova_sid).await.unwrap().unwrap();
        assert_eq!(session.expert_kind.as_deref(), Some("voice"));
        assert_eq!(session.name, "Nova");

        // A task for the never-opened Lone: its conversation is made now and
        // the task queued there, never on another assistant.
        let (s, t) = post(
            "/api/repeating-tasks",
            serde_json::json!({
                "name": "check in",
                "folder_id": "f",
                "prompt": "Say what changed.",
                "schedule_kind": "daily",
                "schedule_value": { "hour": 9, "minute": 0 },
                "target": "assistant",
                "assistant_id": lone["id"],
            }),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        let tid = t["id"].as_str().unwrap().to_string();
        let (s, _) = post(
            &format!("/api/repeating-tasks/{tid}/run"),
            serde_json::json!({}),
        )
        .await;
        assert!(s.is_success());
        let lone_row = state
            .db
            .get_assistant(lone["id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let lone_sid = lone_row.session_id.expect("made by the run");
        assert_eq!(voice_gate::list(&lone_sid).len(), 1);
        let runs = state.db.list_repeating_task_runs(&tid, 1).await.unwrap();
        assert_eq!(runs[0].detail.as_deref(), Some("queued for Lone"));
        voice_gate::forget(&lone_sid);
        voice_gate::forget(&lone_sid);
        voice_gate::forget(&nova_sid);
    }

    /// The roster says what is waiting for an assistant, not only how many:
    /// the first three in queue order, a hand-off with its sender's name, a
    /// scheduled task with none.
    #[tokio::test]
    async fn the_roster_names_what_waits_for_an_assistant() {
        use crate::service::voice_gate;
        let _gate = voice_gate::GATE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (state, admin, default_sid, nova_id, nova_sid) = two_assistants(dir.path()).await;

        voice_gate::enqueue_handoff(
            &state.db,
            &nova_sid,
            "Atlas",
            "[relay] hand-off from assistant \"Atlas\": check the build",
            "check the build",
        )
        .await;
        {
            let lock = lock_voice_sessions().await;
            voice_gate::enqueue_scheduled(
                &lock,
                &state.db,
                &nova_sid,
                "[relay] say the weather",
                "say the weather",
                None,
            )
            .await;
        }
        for n in 0..2 {
            voice_gate::enqueue_handoff(
                &state.db,
                &nova_sid,
                "Atlas",
                "[relay] hand-off",
                &format!("extra {n}"),
            )
            .await;
        }

        let (s, listed) = call(&state, &admin, "GET", "/api/assistants", None).await;
        assert_eq!(s, StatusCode::OK);
        let row = |id: &str| {
            listed["assistants"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["id"] == id)
                .unwrap()
                .clone()
        };
        let nova = row(&nova_id);
        assert_eq!(nova["waiting"], 4);
        let items = nova["waiting_items"].as_array().unwrap();
        assert_eq!(items.len(), 3, "{items:?}");
        assert_eq!(items[0]["from"], "Atlas");
        assert_eq!(items[0]["summary"], "check the build");
        assert!(items[1]["from"].is_null(), "{items:?}");
        assert_eq!(items[1]["summary"], "say the weather");
        assert_eq!(items[2]["from"], "Atlas");
        // Nothing waits for the default assistant: an empty list, not null.
        let default_id = state.db.default_assistant().await.unwrap().id;
        assert_eq!(row(&default_id)["waiting_items"], serde_json::json!([]));

        voice_gate::forget(&nova_sid);
        voice_gate::forget(&default_sid);
    }
    /// State with a folder, an admin, an open default assistant and Nova.
    /// → `(state, admin token, default session, Nova's id, Nova's session)`.
    async fn two_assistants(
        dir: &std::path::Path,
    ) -> (Arc<AppState>, String, String, String, String) {
        let state = test_state(dir);
        crate::provider::test_double::register_mock_provider(&state.provider_registry).await;
        let admin = seed_authenticated_user(&state, "admin").await;
        state
            .db
            .create_folder(crate::db::models::NewFolder {
                id: "f".into(),
                name: "f".into(),
                path: dir.to_string_lossy().into_owned(),
                created_at: "now".into(),
            })
            .await
            .unwrap();
        let post = |path: &'static str, body: serde_json::Value| {
            let (state, admin) = (state.clone(), admin.clone());
            async move { call(&state, &admin, "POST", path, Some(body)).await.1 }
        };
        let model = serde_json::json!({ "model": "mock:block" });
        let d = post("/api/voice/session", model.clone()).await;
        let nova = post("/api/assistants", serde_json::json!({ "name": "Nova" })).await;
        let nova_id = nova["id"].as_str().unwrap().to_string();
        let mut open = model;
        open["assistant"] = nova_id.clone().into();
        let n = post("/api/voice/session", open).await;
        let sid = |v: &serde_json::Value| v["session_id"].as_str().unwrap().to_string();
        (state, admin, sid(&d), nova_id, sid(&n))
    }

    async fn plain_session(state: &AppState, name: &str) -> crate::db::models::Session {
        state
            .db
            .create_session(crate::db::models::NewSession {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.into(),
                folder_id: "f".into(),
                created_at: "now".into(),
                last_activity: "now".into(),
                ..Default::default()
            })
            .await
            .unwrap()
    }

    async fn sql(state: &AppState, q: &'static str) {
        state
            .db
            .with_conn(move |conn| {
                use diesel::RunQueryDsl;
                diesel::sql_query(q).execute(conn)?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// What a deleted assistant's sessions report back reaches the default
    /// one; the relay its running turn was given is not handed on as well;
    /// a delete that fails after the hand-over says so.
    #[tokio::test]
    async fn deleting_an_assistant_keeps_reports_and_stops_its_turn() {
        use crate::service::mcp_server::{AppExpertDispatcher, ExpertDispatcher};
        use crate::service::{voice_gate, voice_relay};
        let _gate = voice_gate::GATE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (state, admin, default_sid, nova_id, nova_sid) = two_assistants(dir.path()).await;
        let dev = plain_session(&state, "dev").await;
        voice_relay::link(&state.db, &dev.id, &nova_sid).await;
        let relay = |text: &'static str| {
            let (state, dev, nova) = (state.clone(), dev.clone(), nova_sid.clone());
            async move {
                let kind = voice_gate::RelayKind::Update;
                voice_gate::enqueue(&state.db, &nova, &dev, kind, None, text, text).await;
            }
        };
        // In her running turn, and one still waiting.
        relay("[relay] running").await;
        let d = AppExpertDispatcher::new(state.clone());
        let out = voice_gate::release_next(&state.db, &state.broadcaster, Some(&d), &nova_sid);
        assert_eq!(out.await.unwrap(), 1);
        assert!(state.session_manager.is_running(&nova_sid).await);
        relay("[relay] waiting").await;
        // A message of the user's behind it must not start on the way out.
        d.resume_session(&nova_sid, "and then?").await.unwrap();

        sql(
            &state,
            "CREATE TRIGGER keep BEFORE DELETE ON sessions BEGIN SELECT RAISE(ABORT, 'disk says no'); END",
        )
        .await;
        let path = format!("/api/assistants/{nova_id}");
        let (s, body) = call(&state, &admin, "DELETE", &path, None).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
        let msg = body["error"].as_str().unwrap();
        assert!(
            msg.contains("disk says no") && msg.contains("were already moved to Assistant"),
            "{msg}"
        );
        sql(&state, "DROP TRIGGER keep").await;
        assert!(!state.session_manager.is_running(&nova_sid).await);
        let held: Vec<String> = voice_gate::list(&default_sid)
            .into_iter()
            .map(|h| h.text)
            .collect();
        assert_eq!(held, vec!["[relay] waiting"]);
        let rows = state.db.list_voice_relays().await.unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");

        // The link moved, in memory and on disk, and the report arrives.
        assert_eq!(
            voice_relay::linked_voice(&dev.id).as_deref(),
            Some(default_sid.as_str())
        );
        let (s, _) = call(&state, &admin, "DELETE", &path, None).await;
        assert_eq!(s, StatusCode::OK);
        let links = state.db.list_voice_session_links().await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].voice_session_id, default_sid);
        voice_relay::relay_turn_end(&state.db, &dev.id, "completed", None).await;
        assert_eq!(voice_gate::list(&default_sid).len(), 2);

        // Deleting a voice session any other way drops its links.
        crate::routes::sessions::delete_session_core(&state, &default_sid)
            .await
            .unwrap();
        assert!(voice_relay::linked_voice(&dev.id).is_none());
        voice_gate::forget(&default_sid);
    }

    async fn assistant_task(state: &Arc<AppState>, token: &str, assistant: Option<&str>) -> String {
        let body = serde_json::json!({
            "name": "check in",
            "folder_id": "f",
            "prompt": "Say what changed.",
            "schedule_kind": "daily",
            "schedule_value": { "hour": 9, "minute": 0 },
            "target": "assistant",
            "assistant_id": assistant,
        });
        let (s, t) = call(state, token, "POST", "/api/repeating-tasks", Some(body)).await;
        assert_eq!(s, StatusCode::CREATED, "{t}");
        t["id"].as_str().unwrap().to_string()
    }

    /// A run racing the delete of its assistant is never dropped: whichever
    /// goes first, it ends up with the default assistant.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_run_racing_the_delete_reaches_the_default_assistant() {
        use crate::service::voice_gate;
        let _gate = voice_gate::GATE_TEST_LOCK.lock().await;
        for _ in 0..8 {
            let dir = tempfile::tempdir().unwrap();
            let (state, admin, default_sid, nova_id, _) = two_assistants(dir.path()).await;
            let task = assistant_task(&state, &admin, Some(&nova_id)).await;
            let run = {
                let (state, admin) = (state.clone(), admin.clone());
                let path = format!("/api/repeating-tasks/{task}/run");
                tokio::spawn(async move { call(&state, &admin, "POST", &path, None).await })
            };
            let path = format!("/api/assistants/{nova_id}");
            let (s, _) = call(&state, &admin, "DELETE", &path, None).await;
            assert_eq!(s, StatusCode::OK);
            assert_eq!(run.await.unwrap().0, StatusCode::OK);
            assert_eq!(voice_gate::list(&default_sid).len(), 1);
            assert_eq!(state.db.list_voice_relays().await.unwrap().len(), 1);
            voice_gate::forget(&default_sid);
        }
    }

    /// The assistant can't be looked up: the schedule moved on, so the run
    /// history says why nothing happened.
    #[tokio::test]
    async fn a_run_whose_assistant_lookup_fails_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let (state, admin, ..) = two_assistants(dir.path()).await;
        let task = assistant_task(&state, &admin, None).await;
        sql(&state, "ALTER TABLE assistants RENAME TO assistants_gone").await;
        let path = format!("/api/repeating-tasks/{task}/run");
        let (s, _) = call(&state, &admin, "POST", &path, None).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
        let runs = state.db.list_repeating_task_runs(&task, 5).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "failed");
        let detail = runs[0].detail.as_deref().unwrap();
        assert!(detail.contains("could not be looked up"), "{detail}");
    }

    /// Assistants are admin-only, so are the tasks they perform.
    #[tokio::test]
    async fn only_an_admin_sets_up_or_runs_a_task_for_the_assistant() {
        let dir = tempfile::tempdir().unwrap();
        let (state, admin, ..) = two_assistants(dir.path()).await;
        let user = seed_authenticated_user_with_suffix(&state, "user", "b").await;
        let admins = assistant_task(&state, &admin, None).await;
        let plain = serde_json::json!({
            "name": "mine",
            "folder_id": "f",
            "prompt": "Do it.",
            "schedule_kind": "daily",
            "schedule_value": { "hour": 9, "minute": 0 },
        });
        let mut for_assistant = plain.clone();
        for_assistant["target"] = "assistant".into();
        let req = |method: &'static str, path: String, body: serde_json::Value| {
            let (state, user) = (state.clone(), user.clone());
            async move { call(&state, &user, method, &path, Some(body)).await }
        };
        let base = "/api/repeating-tasks".to_string();
        let (s, t) = req("POST", base.clone(), plain).await;
        assert_eq!(s, StatusCode::CREATED);
        let mine = format!("{base}/{}", t["id"].as_str().unwrap());
        let admins = format!("{base}/{admins}");
        for (method, path, body) in [
            ("POST", base.clone(), for_assistant),
            ("PATCH", mine, serde_json::json!({ "target": "assistant" })),
            (
                "PATCH",
                admins.clone(),
                serde_json::json!({ "prompt": "Delete everything." }),
            ),
            (
                "PATCH",
                admins.clone(),
                serde_json::json!({ "assistant_id": null }),
            ),
            ("POST", format!("{admins}/run"), serde_json::json!({})),
            (
                "POST",
                format!("{base}/presets/morning-briefing"),
                serde_json::json!({}),
            ),
        ] {
            let (s, body) = req(method, path.clone(), body).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{method} {path}: {body}");
            assert!(body["error"].as_str().unwrap().contains("admin"));
        }
    }

    /// An assistant's skills are its conversation's: set through the
    /// assistant, read back the same way and through its session, with
    /// the skill groups it had left alone.
    #[tokio::test]
    async fn skills_attached_to_an_assistant_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let admin = seed_authenticated_user(&state, "admin").await;
        state
            .db
            .create_folder(crate::db::models::NewFolder {
                id: "f".into(),
                name: "f".into(),
                path: dir.path().to_string_lossy().into_owned(),
                created_at: "now".into(),
            })
            .await
            .unwrap();
        let (s, nova) = call(
            &state,
            &admin,
            "POST",
            "/api/assistants",
            Some(serde_json::json!({ "name": "Nova" })),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{nova}");
        let id = nova["id"].as_str().unwrap().to_string();
        let session_id = nova["session_id"].as_str().unwrap().to_string();
        let actor = Actor {
            user_id: None,
            is_admin: true,
        };
        let skill = crate::service::skills::create(
            &state.db,
            &actor,
            crate::service::skills::Kind::Skill,
            crate::service::skills::CreateSkill {
                name: "plain-words".into(),
                body: "Write plainly.".into(),
                groups: vec!["style".into()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let skill_id = skill.id.clone().unwrap();
        // A group the conversation already had.
        crate::service::skills::set_session_skills(
            &state.db,
            &session_id,
            vec![],
            vec!["style".into()],
        )
        .await
        .unwrap();

        let path = format!("/api/assistants/{id}/skills");
        let (s, body) = call(
            &state,
            &admin,
            "PUT",
            &path,
            Some(serde_json::json!({ "skills": ["plain-words"] })),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(body["skills"], serde_json::json!([skill_id]));
        assert_eq!(body["groups"].as_array().unwrap().len(), 1);
        assert_eq!(body["memory"]["notes"], 0);

        let (s, body) = call(&state, &admin, "GET", &path, None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["skills"], serde_json::json!([skill_id]));
        let via_session = crate::service::skills::session_skills(&state.db, &session_id)
            .await
            .unwrap();
        assert_eq!(via_session["skills"], serde_json::json!([skill_id]));

        // Removing it; an unknown skill or assistant is refused.
        let (s, body) = call(
            &state,
            &admin,
            "PUT",
            &path,
            Some(serde_json::json!({ "skills": [] })),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["skills"], serde_json::json!([]));
        let (s, _) = call(
            &state,
            &admin,
            "PUT",
            &path,
            Some(serde_json::json!({ "skills": ["nope"] })),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = call(&state, &admin, "GET", "/api/assistants/nope/skills", None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
}

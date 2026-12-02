//! Session HTTP routes. This module holds the simple lifecycle handlers
//! (create/get/list/update/delete/clear/mark_read) plus the
//! `[session:id]` / `[report:folder/file]` reference resolver used by
//! both events and dispatch. Event ingest lives in [`events`] and the
//! send_message + lifecycle controls live in [`dispatch`].

mod dispatch;
mod events;

use crate::auth::middleware::{AuthUser, require_auth, require_session_access};
use crate::db::models::{NewSession, UpdateCard, UpdateSession};
use crate::routes::misc::explicit_null;
use crate::state::AppState;
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    response::IntoResponse,
    routing::{get, post},
};
pub(crate) use dispatch::{derive_status, dismiss_pending_questions, send_user_text};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
struct CreateSessionRequest {
    name: String,
    folder_id: String,
    model: Option<String>,
    effort: Option<String>,
    /// Cost-aware auto-switch opt-in. Omitted leaves the column NULL, which
    /// resolves to OFF for chat sessions.
    #[serde(default)]
    model_autoswitch: Option<bool>,
    /// Name of a library system prompt to attach. Non-empty resolves to a
    /// body stored in `system_prompt`; empty string clears both.
    #[serde(default)]
    system_prompt_name: Option<String>,
    /// Temporary session: deleted automatically when the last tab pointing
    /// at it is closed. Omitted/false creates a regular session.
    #[serde(default)]
    is_temp: bool,
    /// Skills to attach (`service::skills`), by id or name.
    #[serde(default)]
    skills: Vec<String>,
    /// Skill groups to attach, by id or slug.
    #[serde(default)]
    skill_groups: Vec<String>,
}

#[derive(Deserialize)]
struct ListSessionsQuery {
    folder_id: Option<String>,
    /// Cursor: `last_activity` of the last row from the previous page.
    /// Paired with `cursor_id` to break ties on rows that share a
    /// `last_activity`. Both must be supplied together to be honoured;
    /// passing just one is treated as "no cursor".
    cursor_la: Option<String>,
    cursor_id: Option<String>,
    /// Page size. Defaults to [`DEFAULT_SESSION_PAGE_SIZE`], capped at
    /// [`MAX_SESSION_PAGE_SIZE`] so a malicious client can't ask for the
    /// entire table by passing `?limit=99999999` and re-introduce the
    /// pre-pagination O(N) behaviour we just removed.
    limit: Option<i64>,
    /// Case-insensitive substring filter on session name. Composed with
    /// the keyset cursor (not a replacement for it) so search results
    /// stay paginated the same way an unfiltered list is.
    q: Option<String>,
}

/// Default page size for `GET /api/sessions`. Tuned for the sidebar UI:
/// ~100 rows is more than fits on a tall monitor's session list, so the
/// initial fetch covers the visible viewport without a follow-up page
/// fetch for most users.
const DEFAULT_SESSION_PAGE_SIZE: i64 = 100;

/// Hard ceiling on `?limit=`. Stops a buggy or malicious client from
/// asking for the whole table in one go. 500 leaves headroom for power
/// users with denser histories while still bounding the worst-case row
/// scan and JSON serialization cost.
const MAX_SESSION_PAGE_SIZE: i64 = 500;

#[derive(Deserialize)]
struct UpdateSessionRequest {
    name: Option<String>,
    model: Option<Option<String>>,
    /// Explicit `null` clears the effort override (see `explicit_null` —
    /// serde otherwise collapses it into "absent" and the clear is silently
    /// dropped). Absent leaves the stored effort alone. This is what lets a
    /// model switch to a ladder-less provider drop a stale effort in the
    /// same PATCH.
    #[serde(default, deserialize_with = "explicit_null")]
    effort: Option<Option<String>>,
    project_id: Option<Option<String>>,
    card_id: Option<Option<String>>,
    conversation_id: Option<Option<String>>,
    last_activity: Option<String>,
    system_prompt_name: Option<String>,
    model_autoswitch: Option<Option<bool>>,
    /// Set/clear the temp flag. `Some(false)` is the "Keep session" action —
    /// it converts a temp session into a regular one that outlives its tab.
    is_temp: Option<bool>,
    /// Cold-switch across a provider/account boundary without calling either
    /// model. Drops the resume link (`conversation_id` and any parked
    /// handover) so the incoming provider starts fresh. No-op when the
    /// requested model stays on the same continuity key — same-provider
    /// force must not kill `--resume`.
    #[serde(default)]
    force: bool,
}

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    // Routes scoped to a single session id get an extra ownership check:
    // admin, the session's owner, or (for a board-attached worker/expert
    // session) any logged-in user. See `require_session_access`.
    let id_scoped = Router::new()
        .route(
            "/api/sessions/{id}",
            get(get_session)
                .patch(update_session)
                .delete(delete_session),
        )
        .route(
            "/api/sessions/{id}/events",
            get(events::list_events).post(events::append_event),
        )
        .route(
            "/api/sessions/{id}/tool-permissions/{request_id}",
            post(events::decide_tool_permission),
        )
        .route("/api/sessions/{id}/children", get(list_children))
        .route("/api/sessions/{id}/todos", get(events::get_session_todos))
        .route("/api/sessions/{id}/read", post(mark_read))
        .route("/api/sessions/{id}/memories", get(list_memories))
        .route(
            "/api/sessions/{id}/memories/{memory_id}",
            axum::routing::delete(delete_memory),
        )
        .route("/api/sessions/{id}/clear", post(clear_session))
        .route("/api/sessions/{id}/compact", post(compact_session))
        .route("/api/sessions/{id}/recovery-preview", get(recovery_preview))
        .route("/api/sessions/{id}/recover", post(recover_session))
        .route("/api/sessions/{id}/message", post(dispatch::send_message))
        .route("/api/sessions/{id}/held", get(list_held))
        .route("/api/sessions/{id}/held/release", post(release_held))
        .route("/api/sessions/{id}/cancel", post(dispatch::cancel_session))
        .route(
            "/api/sessions/{id}/interrupt",
            post(dispatch::interrupt_session),
        )
        .route(
            "/api/sessions/{id}/terminate",
            post(dispatch::terminate_agent),
        )
        .route("/api/sessions/{id}/retry-auth", post(dispatch::retry_auth))
        .route(
            "/api/sessions/{id}/retry-limit",
            post(dispatch::retry_limit),
        )
        .route(
            "/api/sessions/{id}/prehatch-cancel",
            post(dispatch::cancel_pre_hatch),
        )
        .route(
            "/api/sessions/{id}/status",
            get(dispatch::get_session_status),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_session_access,
        ));

    Router::new()
        .route("/api/sessions", post(create_session).get(list_sessions))
        .merge(id_scoped)
        .route_layer(middleware::from_fn_with_state(state, require_auth))
}

/// POST /api/sessions
async fn create_session(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<CreateSessionRequest>,
) -> impl IntoResponse {
    tracing::info!(name = %body.name, folder_id = %body.folder_id, "Creating session");
    let now = chrono::Utc::now().to_rfc3339();
    let id = uuid::Uuid::new_v4().to_string();
    crate::routes::settings::check_model_or_400(body.model.as_deref())?;
    // The demo project's folder is only for the demo's scripted helpers: it
    // sits inside the data dir, which the agent sandbox blocks for real work.
    if let Ok(Some(folder)) = state.db.get_folder(&body.folder_id).await
        && crate::routes::demo_project::is_demo_folder(&state.config.data_dir, &folder.path)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "That folder belongs to the demo project. Pick another folder for your session."
            })),
        ));
    }

    // Resolve a selected library prompt into (name, body). Empty/None clears
    // both; an unknown name is a 400. Some => set both columns; None => leave
    // the NewSession defaults (both NULL).
    let resolved = state
        .db
        .resolve_system_prompt(body.system_prompt_name.as_deref())
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    let (system_prompt_name, system_prompt) = match resolved {
        Some((name, body)) => (Some(name), Some(body)),
        None => (None, None),
    };

    let session = state
        .db
        .create_session(NewSession {
            id,
            name: body.name,
            folder_id: body.folder_id,
            model: body.model,
            effort: body.effort,
            is_worker: false,
            project_id: None,
            card_id: None,
            conversation_id: None,
            created_at: now.clone(),
            last_activity: now,
            user_id: Some(user.user_id),
            model_autoswitch: body.model_autoswitch,
            system_prompt,
            system_prompt_name,
            is_temp: body.is_temp,
            ..Default::default()
        })
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    // Optional skills to attach (ids or names / group ids or slugs). A bad
    // reference rolls the just-created session back so the caller never
    // gets a half-configured one.
    if (!body.skills.is_empty() || !body.skill_groups.is_empty())
        && let Err(e) = crate::service::skills::set_session_skills(
            &state.db,
            &session.id,
            body.skills,
            body.skill_groups,
        )
        .await
    {
        let _ = delete_session_core(&state, &session.id).await;
        return Err((
            StatusCode::from_u16(e.status()).unwrap_or(StatusCode::BAD_REQUEST),
            Json(e.body()),
        ));
    }

    Ok::<_, (StatusCode, Json<serde_json::Value>)>((
        StatusCode::CREATED,
        Json(serde_json::json!(session)),
    ))
}

/// GET /api/sessions
///
/// Keyset-paginated. Default page size [`DEFAULT_SESSION_PAGE_SIZE`];
/// the caller can pass `?limit=` up to [`MAX_SESSION_PAGE_SIZE`].
///
/// Response shape:
/// ```json
/// {
///   "items": [Session, ...],
///   "next_cursor": { "last_activity": "...", "id": "..." } | null
/// }
/// ```
///
/// `next_cursor` is `null` when the current page returned fewer rows
/// than the requested limit (i.e. end of list); pass the returned
async fn list_sessions(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(params): Query<ListSessionsQuery>,
) -> impl IntoResponse {
    tracing::debug!(
        folder_id = ?params.folder_id,
        cursor = ?(params.cursor_la.as_deref(), params.cursor_id.as_deref()),
        limit = ?params.limit,
        "Listing sessions",
    );

    let limit = params
        .limit
        .unwrap_or(DEFAULT_SESSION_PAGE_SIZE)
        .clamp(1, MAX_SESSION_PAGE_SIZE);
    // The cursor is meaningless unless BOTH halves are present (they
    // share the keyset comparison). Pass only one and we treat it as
    // "no cursor" rather than half-applying it and producing a
    // surprising page.
    let cursor = match (params.cursor_la, params.cursor_id) {
        (Some(la), Some(id)) => Some((la, id)),
        _ => None,
    };

    // Plain (chat) sessions are per-user; a non-admin only ever sees
    // their own. Admins keep blanket access (`owner = None`).
    let owner = if user.is_admin() {
        None
    } else {
        Some(user.user_id.as_str())
    };

    // Empty/whitespace-only query is treated as "no filter" so a
    // cleared search box behaves identically to never having searched.
    let q = params.q.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let sessions = if let Some(folder_id) = params.folder_id {
        state
            .db
            .list_plain_sessions_by_folder_page(&folder_id, owner, q, cursor, limit)
            .await
    } else {
        state
            .db
            .list_plain_sessions_page(owner, q, cursor, limit)
            .await
    };

    let sessions = sessions.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    // If we got fewer than `limit` rows, the caller has reached the end
    // — emit `next_cursor: null` so the frontend can stop paginating.
    let next_cursor = if (sessions.len() as i64) < limit {
        serde_json::Value::Null
    } else {
        sessions
            .last()
            .map(|s| {
                serde_json::json!({
                    "last_activity": s.last_activity,
                    "id": s.id,
                })
            })
            .unwrap_or(serde_json::Value::Null)
    };

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(Json(serde_json::json!({
        "items": sessions,
        "next_cursor": next_cursor,
    })))
}

/// GET /api/sessions/:id/children — sessions spawned by this one
/// (`parent_session_id = id`), oldest first, in the same shape as the
/// session list items. Access is gated on the parent session.
async fn list_children(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    state
        .db
        .list_child_sessions(&id)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })
}
/// GET /api/sessions/:id
async fn get_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::debug!(session_id = %id, "Getting session");
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    match session {
        Some(s) => {
            // Ride the latest context-window occupancy along so the chat
            // toolbar can seed its context badge without a second request;
            // live updates then come from the streamed `agent-usage` events.
            let occupancy = state
                .db
                .latest_context_tokens(&id)
                .await
                .unwrap_or(None)
                .unwrap_or(0);
            let mut v = serde_json::json!(s);
            v["context_tokens"] = serde_json::json!(occupancy);
            Ok(Json(v))
        }
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session not found" })),
        )),
    }
}

/// PATCH /api/sessions/:id
async fn update_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateSessionRequest>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Updating session");
    crate::routes::settings::check_model_or_400(body.model.as_ref().and_then(|m| m.as_deref()))?;

    // Snapshot first: a force switch needs the current continuity key
    // without going through `maybe_handover_target` (which 409s workers).
    let requested_model = body.model.clone().flatten();
    let requested_effort = body.effort.clone();
    let prior = state.db.get_session(&id).await.ok().flatten();
    // A sealed session runs no agent again, so there is nothing to switch
    // or hand over; renaming it is still fine.
    if prior.as_ref().is_some_and(|s| s.sealed_at.is_some())
        && (body.model.is_some() || body.effort.is_some())
    {
        return Err(dispatch::sealed_conflict());
    }

    let app_default = crate::routes::settings::default_model_setting(&state).await;
    let current = effective_model(
        prior.as_ref().and_then(|s| s.model.as_deref()),
        &app_default,
    );
    // `force` is a no-op on same-provider switches — dropping
    // `conversation_id` there would needlessly kill `--resume`.
    let force_cold = body.force
        && requested_model
            .as_deref()
            .is_some_and(|m| crate::handover::needs_handover(current, m));

    // A model change that crosses a provider/account boundary needs a
    // handover: the outgoing model writes a context doc the incoming model
    // reads (see `crate::handover`). Decide that here, before applying the
    // patch, because a handover defers the actual `model` write until the
    // doc-generation turn completes. Force skips this — no provider call.
    let handover_target = if force_cold {
        None
    } else {
        maybe_handover_target(&state, &id, requested_model.as_deref()).await?
    };

    // When handing over, don't write the new `model` yet — the outgoing
    // provider must stay selected so its doc-generation turn routes to it.
    // `begin_handover` parks the target in `handover_to_model` and flips
    // `model` on completion.
    let model_update = if handover_target.is_some() {
        None
    } else {
        body.model
    };
    // Resolve a selected library prompt. Only touch the prompt columns when
    // the request carried `system_prompt_name` at all: Some(name) sets both
    // the resolved body and the reference; Some("") clears both; absent (None)
    // leaves them untouched. An unknown name is a 400.
    let (system_prompt_update, system_prompt_name_update) = match &body.system_prompt_name {
        None => (None, None),
        Some(name) => {
            let resolved = state
                .db
                .resolve_system_prompt(Some(name.as_str()))
                .await
                .map_err(|e| {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(serde_json::json!({ "error": e.to_string() })),
                    )
                })?;
            match resolved {
                Some((n, b)) => (Some(Some(b)), Some(Some(n))),
                None => (Some(None), Some(None)),
            }
        }
    };

    let update = UpdateSession {
        name: body.name,
        model: model_update,
        effort: body.effort,
        project_id: body.project_id,
        card_id: body.card_id,
        conversation_id: if force_cold {
            Some(None)
        } else {
            body.conversation_id
        },
        handover_to_model: if force_cold { Some(None) } else { None },
        pending_handover_doc: if force_cold { Some(None) } else { None },
        handover_run_id: if force_cold { Some(None) } else { None },
        model_autoswitch: body.model_autoswitch,
        last_activity: body.last_activity,
        system_prompt: system_prompt_update,
        system_prompt_name: system_prompt_name_update,
        is_temp: body.is_temp,
        ..Default::default()
    };

    // Stripping the model for a handover can leave an all-`None` changeset
    // (the common "switch model" PATCH carries only `model`). Diesel rejects
    // an empty changeset, so skip the write and just read the row back — the
    let has_updates = update.name.is_some()
        || update.model.is_some()
        || update.effort.is_some()
        || update.project_id.is_some()
        || update.card_id.is_some()
        || update.conversation_id.is_some()
        || update.last_activity.is_some()
        || update.model_autoswitch.is_some()
        || update.system_prompt.is_some()
        || update.system_prompt_name.is_some()
        || update.is_temp.is_some()
        || update.handover_to_model.is_some()
        || update.handover_run_id.is_some();

    let session = if has_updates {
        state.db.update_session(&id, update).await
    } else {
        state.db.get_session(&id).await
    }
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    let mut session = match session {
        Some(s) => s,
        None => {
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "session not found" })),
            ));
        }
    };

    // A plain model/effort switch leaves any live child process running with
    // the OLD spawn config — the CLI was started with the old `--model` and
    // the old account's credential env, so without this the session row (and
    // the UI label) say one model while replies keep coming from — and
    // billing keeps going to — another. Wind the child down after its
    // current turn (immediately when idle); the next message spawns fresh
    // with the new config. The handover path recycles its own child.
    if handover_target.is_none()
        && let Some(prior) = &prior
    {
        let model_changed = requested_model.is_some() && requested_model != prior.model;
        let effort_changed = matches!(&requested_effort, Some(e) if *e != prior.effort);
        if model_changed || effort_changed {
            if prior.is_worker || force_cold {
                // Workers: an in-flight turn can span the rest of the card,
                // so winding down after the turn would land only when the
                // work is essentially done. Force: the current model may be
                // dead (credits/quota), so waiting on it is the bug.
                // Hard-cancel; the completion listener treats the interrupted
                // run as a non-counting crash. Workers: the orchestrator
                // resumes this same session — without `--resume` after a
                // force drop of `conversation_id`, with it after a same-key
                // switch.
                state.session_manager.cancel(&id).await;
            } else {
                crate::provider::manager::shutdown_after_turn_via_registry(
                    &state.provider_registry,
                    &id,
                )
                .await;
            }
        }
    }

    if let Some(target) = handover_target {
        let from = session.model.clone().unwrap_or_default();
        if let Err(e) = crate::handover::begin_handover(&state, &id, &from, &target, None).await {
            tracing::error!(session_id = %id, "Failed to begin handover: {e}");
            // Fall back to a plain switch so the user isn't stuck: apply the
            // model directly and clear the parked target.
            let _ = state
                .db
                .update_session(
                    &id,
                    UpdateSession {
                        model: Some(Some(target.clone())),
                        handover_to_model: Some(None),
                        // The switch crossed the continuity boundary, so
                        // the incoming provider/account cannot resume the
                        // outgoing conversation — a later `--resume` under
                        // the new credentials would fail the spawn. Drop it
                        // and start cold (the doc turn failed; there is no
                        // context to carry either way).
                        conversation_id: Some(None),
                        ..Default::default()
                    },
                )
                .await;
        }
        // Re-read so the response reflects the parked target (or the
        // fallback switch).
        if let Ok(Some(s)) = state.db.get_session(&id).await {
            session = s;
        }
    }

    if force_cold {
        let from = prior
            .as_ref()
            .and_then(|s| s.model.clone())
            .unwrap_or_else(|| current.to_string());
        let to = requested_model.clone().unwrap_or_default();
        if let Ok(event) = state
            .db
            .append_event(
                &id,
                "model-switch",
                serde_json::json!({
                    "from": from,
                    "to": to,
                    "force": true,
                }),
            )
            .await
        {
            state
                .broadcaster
                .broadcast(crate::ws::broadcaster::WsEvent {
                    event_type: "event".into(),
                    session_id: id.clone(),
                    data: serde_json::json!({
                        "id": event.id,
                        "seq": event.seq,
                        "ts": event.ts,
                        "kind": event.kind,
                        "data": serde_json::from_str::<serde_json::Value>(&event.data)
                            .unwrap_or_default(),
                    }),
                });
        }
        if let Ok(event) = state
            .db
            .append_event(
                &id,
                "system",
                serde_json::json!({
                    "text": format!(
                        "Forced model switch from {from} to {to}. The new model starts with no memory of this conversation."
                    ),
                }),
            )
            .await
        {
            state.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
                event_type: "event".into(),
                session_id: id.clone(),
                data: serde_json::json!({
                    "id": event.id,
                    "seq": event.seq,
                    "ts": event.ts,
                    "kind": event.kind,
                    "data": serde_json::from_str::<serde_json::Value>(&event.data)
                        .unwrap_or_default(),
                }),
            });
        }
        // Keep the card's model in sync so a later spawn (resume severed)
        // does not revert to the old provider.
        if let Some(prior) = &prior
            && prior.is_worker
            && let (Some(card_id), Some(model)) =
                (prior.card_id.as_deref(), requested_model.as_deref())
        {
            let _ = state
                .db
                .update_card(
                    card_id,
                    UpdateCard {
                        model: Some(Some(model.to_string())),
                        updated_at: Some(chrono::Utc::now().to_rfc3339()),
                        ..Default::default()
                    },
                )
                .await;
        }
    }

    Ok(Json(serde_json::json!(session)))
}

/// GET /api/sessions/:id/held → `{count, items}`: messages other sessions
/// sent this chat while the user was talking to it (focus mode).
async fn list_held(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let items = state.db.list_chat_focus_items(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(
        serde_json::json!({ "count": items.len(), "items": items }),
    ))
}

/// POST /api/sessions/:id/held/release → `{released}`: "Show now" —
/// deliver the held messages at once, as one turn.
async fn release_held(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let released = crate::service::chat_focus::release(&state, &id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(serde_json::json!({ "released": released })))
}

/// Resolve the model a session actually dispatches on: its pinned model,
/// else the app-wide default, else the literal fallback `"default"` used
/// when nothing is configured. Mirrors the frontend's `modelDisplayName`
/// resolution so the continuity check sees what really runs.
fn effective_model<'a>(session_model: Option<&'a str>, app_default: &'a Option<String>) -> &'a str {
    session_model
        .or(app_default.as_deref())
        .unwrap_or("default")
}

/// Decide whether a requested model change should trigger a handover, and
/// return the target model id if so. `Ok(None)` means a plain switch: no
/// model change requested, the change stays within the same
/// provider+account, or the session has no conversation yet to hand over.
///
/// Rejects with 409 when the change can't be honoured right now:
/// - a handover is already in flight (a second switch would race the
///   finalize step's deferred `model` write and silently lose one of them);
/// - a cross-boundary switch while a turn is actively streaming (the
///   handover shuts the outgoing provider down after the NEXT result — see
///   `begin_handover` — which mid-turn would be the user's turn, not the
///   doc turn, so the doc would never be generated).
/// - any cross-boundary switch on a worker session (nothing would dispatch
///   the doc turn mid-card, and a silent plain switch would strand the
///   card's resume on a conversation the incoming provider can't open).
/// Pass `force: true` on the PATCH to skip this function and cold-switch.
async fn maybe_handover_target(
    state: &Arc<AppState>,
    session_id: &str,
    requested_model: Option<&str>,
) -> Result<Option<String>, (StatusCode, Json<serde_json::Value>)> {
    let Some(new_model) = requested_model else {
        return Ok(None);
    };
    let Some(session) = state.db.get_session(session_id).await.ok().flatten() else {
        return Ok(None); // route 404s on the main update path
    };

    if session.handover_to_model.is_some() {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "model handover in progress; wait for it to finish before switching again",
            })),
        ));
    }
    let app_default = crate::routes::settings::default_model_setting(state).await;
    let current = effective_model(session.model.as_deref(), &app_default);
    if !crate::handover::needs_handover(current, new_model) {
        return Ok(None);
    }
    // Workers never hand over. Nothing would dispatch the doc-generation
    // turn mid-card, and silently plain-switching across the continuity
    // boundary is worse: the incoming provider can't resume the outgoing
    // conversation, so the card's resume loop would crash straight into
    // auto-pause. Same-provider+account switches (above) go through as
    // plain switches — the PATCH handler interrupts and the orchestrator
    // resumes the session under the new settings.
    if session.is_worker {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "worker sessions can only switch models within the same provider and account; set the card or project model to move future workers elsewhere",
            })),
        ));
    }

    let events = state
        .db
        .events_tail(session_id, 100)
        .await
        .unwrap_or_default();

    // Nothing to hand over if the outgoing model never actually spoke.
    let has_history = events
        .iter()
        .any(|e| e.kind == "agent-text" || e.kind == "agent-start");
    if !has_history {
        return Ok(None);
    }

    if turn_in_flight(&events) {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "agent is mid-turn; wait for it to finish before switching provider or account",
            })),
        ));
    }

    Ok(Some(new_model.to_string()))
}

/// Is a turn actively streaming? True when the latest `agent-start` has no
/// `agent-end` after it — the same signal `derive_status` uses for the
/// toolbar indicator.
fn turn_in_flight(events: &[crate::db::models::Event]) -> bool {
    let last_start = events.iter().rposition(|e| e.kind == "agent-start");
    let last_end = events.iter().rposition(|e| e.kind == "agent-end");
    match (last_start, last_end) {
        (Some(s), Some(e)) => s > e,
        (Some(_), None) => true,
        _ => false,
    }
}

/// DELETE /api/sessions/:id
async fn delete_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Deleting session");
    // Worker sessions are owned by their card / project — their lifecycle
    // is driven by the orchestrator and they're cleaned up via the
    // card / project cascade. Letting a user delete one directly leaves
    // the parent card pointing at a vanished `worker_session_id` and
    // bypasses the orchestrator's bookkeeping. Refuse, and tell the
    // caller to delete the card or project instead.
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;
    if let Some(ref s) = session
        && s.is_worker
    {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "worker sessions are owned by their card; delete the card or project to remove this session",
            })),
        ));
    }

    let deleted = delete_session_core(&state, &id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    if !deleted {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session not found" })),
        ));
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Full session-delete cleanup, shared by DELETE /api/sessions/:id, the
/// temp-session last-tab-close hook in `routes::me::delete_tab`, and the
/// startup orphan sweep [`sweep_orphan_temp_sessions`]. Cancels the agent
/// (a running one keeps billing and emitting into a session row that is
/// about to vanish; an idle child survives between turns until the reaper),
/// then deletes the session's events, its attachments directory, its MCP
/// config + tokens, then the row itself (which also drops its `user_tabs`,
/// `todos`, and `queued_messages` entries), and broadcasts `session-deleted`
/// so every connected client closes the tab strip entry and unmounts
/// ChatView. Returns `Ok(false)` when the session row didn't exist. Policy
/// checks (e.g. the worker refusal above) are the caller's job.
pub async fn delete_session_core(state: &AppState, id: &str) -> anyhow::Result<bool> {
    // First: stop the agent. Unconditional, like `clear_session_core` —
    // `is_running` is only true mid-turn, but an idle child survives
    // between turns and would leak until the ~30-min idle reap. Doing this
    // before the row goes away also stops a live turn from appending
    // events against a session id whose FK is about to break.
    state.session_manager.cancel_and_wait(id).await;
    // Its background tasks die with it — silently: there is no session
    // left to report to.
    state.background.kill_session(id);

    // Delete associated events first
    state.db.delete_events_by_session(id).await?;
    // Provider plugins keep per-session conversation history in their data
    // store (e.g. ollama's "history" collection); drop it with the session
    // or the rows leak forever.
    {
        let db = state.db.clone();
        let sid = id.to_string();
        tokio::task::spawn_blocking(move || {
            for pid in crate::plugin::crates::provider_ids() {
                let _ = db.plugin_store_delete_blocking(pid, "history", &sid);
            }
        })
        .await
        .ok();
    }

    // Remove attachments directory for this session
    let attachments_dir = state.config.data_dir.join("attachments").join(id);
    if attachments_dir.exists()
        && let Err(e) = std::fs::remove_dir_all(&attachments_dir)
    {
        tracing::warn!(
            session_id = %id,
            dir = %attachments_dir.display(),
            "Failed to remove attachments dir during session delete: {e}"
        );
    }

    // Snapshots of files the agent shared into the chat.
    crate::service::shared_files::remove_session_dir(&state.config.data_dir, id);
    // Clean up MCP config and tokens
    crate::service::mcp_server::delete_mcp_config(&state.config.data_dir, id);
    // Relays held for a voice session die with it.
    crate::service::voice_gate::forget(id);
    state.mcp_tokens.revoke_by_session(id).await;

    let deleted = state.db.delete_session(id).await?;
    if !deleted {
        return Ok(false);
    }
    // A deleted voice session is reported to no more.
    crate::service::voice_relay::forget(id);

    // Tell every connected client the session is gone so other devices
    // (or other tabs on the same device) drop their tab strip entry,
    // wipe any cached events, and switch the body off the now-deleted
    // session if it was the active one. Without this the only cleanup
    // path is the focus-driven `/api/me/tabs` refetch, which closes the
    // tab but leaves ChatView mounted against a 404'd session id.
    state
        .broadcaster
        .broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "session-deleted".into(),
            session_id: id.to_string(),
            data: serde_json::json!({ "session_id": id }),
        });

    Ok(true)
}

/// Startup sweep: run the full delete cleanup over temp sessions that no
/// tab points at anymore — orphans left by a client that died between
/// creating the session and opening its tab, or by a last-tab-close whose
/// delete failed mid-way. Failures are logged and retried on the next boot.
pub async fn sweep_orphan_temp_sessions(state: &AppState) {
    let ids = match state.db.list_orphan_temp_session_ids().await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!("Temp-session sweep: listing orphans failed: {e}");
            return;
        }
    };
    for id in ids {
        match delete_session_core(state, &id).await {
            Ok(_) => {
                tracing::info!(session_id = %id, "Temp-session sweep: deleted orphaned temp session");
            }
            Err(e) => {
                tracing::warn!(session_id = %id, "Temp-session sweep: delete failed: {e}");
            }
        }
    }
}

/// POST /api/sessions/:id/read -- mark session as read
async fn mark_read(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::debug!(session_id = %id, "Marking session as read");
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    if session.is_none() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "session not found" })),
        ));
    }

    state
        .db
        .append_event(&id, "session-read", serde_json::json!({}))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(StatusCode::NO_CONTENT)
}

/// POST /api/sessions/:id/compact — manual context compaction, valid at any
/// occupancy (threshold-crossing compaction is dispatched automatically by
/// the completion listener). Dispatches the same-model handover doc turn and
/// returns 202; the conversation restarts fresh once the doc lands. Optional
/// body `{ model, effort }` picks the model that continues afterwards — it
/// must share the session's provider + account. 409 with a reason when the
/// session is ineligible (worker, handover already in flight, nothing to
/// compact, target crosses the continuity boundary).
async fn compact_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<CompactRequest>>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    let (model, effort) = body.map(|Json(b)| (b.model, b.effort)).unwrap_or_default();
    match crate::handover::begin_compaction(&state, &id, model.as_deref(), effort).await {
        Ok(()) => Ok(StatusCode::ACCEPTED),
        Err(e) => Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(Deserialize)]
struct CompactRequest {
    /// Model to continue on after compaction; absent = the current model.
    #[serde(default)]
    model: Option<String>,
    /// Same semantics as PATCH: explicit `null` clears a stale effort the
    /// target model doesn't offer; absent leaves the stored effort.
    #[serde(default, deserialize_with = "explicit_null")]
    effort: Option<Option<String>>,
}

#[derive(Deserialize)]
struct RecoveryPreviewQuery {
    model: String,
}

#[derive(Deserialize)]
struct RecoverRequest {
    model: String,
    /// Same semantics as PATCH: explicit `null` clears a stale effort the
    /// target provider doesn't offer; absent leaves the stored effort.
    #[serde(default, deserialize_with = "explicit_null")]
    effort: Option<Option<String>>,
}

fn recovery_error(e: crate::handover::RecoveryError) -> (StatusCode, Json<serde_json::Value>) {
    use crate::handover::RecoveryError::*;
    let status = match &e {
        NotFound => StatusCode::NOT_FOUND,
        SameContinuity | NoHistory | TooLarge { .. } => StatusCode::BAD_REQUEST,
        Worker | HandoverInFlight | MidTurn | Unavailable(_) => StatusCode::CONFLICT,
        Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(serde_json::json!({ "error": e.to_string() })))
}

/// GET /api/sessions/:id/recovery-preview?model=… — token count and input
/// cost of sending this session's transcript to `model` as a recovery
/// switch. Does not mutate anything. The dialog fetches this before the
/// user confirms, so they see the bill they are about to send.
async fn recovery_preview(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<RecoveryPreviewQuery>,
) -> Result<Json<crate::handover::RecoveryPreview>, (StatusCode, Json<serde_json::Value>)> {
    if q.model.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "model is required" })),
        ));
    }
    crate::handover::recovery_preview(&state, &id, q.model.trim())
        .await
        .map(Json)
        .map_err(recovery_error)
}

/// POST /api/sessions/:id/recover — switch provider/account by sending the
/// reconstructed transcript to the incoming model, without using the
/// outgoing agent. Used when the current account has hit a usage limit so
/// a summary handover cannot run. Returns the updated session row.
async fn recover_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<RecoverRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if body.model.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "model is required" })),
        ));
    }
    crate::handover::begin_recovery(&state, &id, body.model.trim(), body.effort)
        .await
        .map(|s| Json(serde_json::json!(s)))
        .map_err(recovery_error)
}

/// POST /api/sessions/:id/clear -- kill process (placeholder), delete events,
/// delete attachments directory, reset conversation_id. Returns 204.
async fn clear_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    tracing::info!(session_id = %id, "Clearing session");
    let session = state.db.get_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    let session = match session {
        Some(s) => s,
        None => {
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "session not found" })),
            ));
        }
    };

    // Worker sessions are owned by their card. Wiping their events would
    // strand the orchestrator (no transcript to resume against) and let a
    // user destroy the card's audit trail behind the worker's back.
    // Refuse — mirrors the DELETE guard above.
    if session.is_worker {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "worker sessions are owned by their card; their transcript cannot be cleared",
            })),
        ));
    }

    // Sessions kicked off by a repeating task are the task's run history.
    // Clearing one wipes the audit trail of that scheduled run without
    // removing the run itself, which is never what the user wants — the
    // schedule keeps firing and the cleared row becomes a confusing
    // empty stub. The card-owner asked that Clear simply not be offered
    // for these sessions ([[deleting-sessions]]); the route enforces it
    // so the UI menu hiding is defence-in-depth, not the load-bearing
    // guard.
    if session.repeating_task_id.is_some() {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "this session is a repeating task run; delete it instead of clearing",
            })),
        ));
    }

    // Do the actual wipe via the shared core (also used by the
    // session-control plugin's clear_session host function).
    clear_session_core(&state, &id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    Ok::<_, (StatusCode, Json<serde_json::Value>)>(StatusCode::NO_CONTENT)
}
/// GET /api/sessions/:id/memories → `{ "memories": [...] }`, oldest first.
/// Read side of the agent's durable memory pool for the Memory modal.
async fn list_memories(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.list_session_memories(&id).await {
        Ok(memories) => Ok(Json(serde_json::json!({ "memories": memories }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// DELETE /api/sessions/:id/memories/:memory_id → 204, or 404 when the
/// entry is not in this session's pool (an id from another session is
/// indistinguishable from an unknown one). Broadcasts `session-memory` so
/// other open Memory modals refresh.
async fn delete_memory(
    State(state): State<Arc<AppState>>,
    Path((id, memory_id)): Path<(String, String)>,
) -> impl IntoResponse {
    match state.db.remove_session_memories(&id, &[memory_id]).await {
        Ok(0) => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "memory not found" })),
        )),
        Ok(_) => {
            state
                .broadcaster
                .broadcast(crate::ws::broadcaster::WsEvent {
                    event_type: "session-memory".into(),
                    session_id: id.clone(),
                    data: serde_json::json!({ "session_id": id }),
                });
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// Wipe a session's transcript and reset it — the shared body behind both the
/// `/clear` route (after its worker/repeating-task guards) and the
/// session-control plugin's `clear_session`. No guards, no HTTP framing:
/// cancels any in-flight run (waiting for it to wind down so a stale
/// `agent-end` can't resurrect a cleared line), tears down any idle child
/// process (which still holds the old conversation in memory — reusing it
/// would resurrect the cleared context on the next turn), deletes events +
/// todos, drops the attachments dir, resets `conversation_id`, and stamps
/// `context_reset_ts` so the reported occupancy drops to 0.
pub(crate) async fn clear_session_core(state: &AppState, id: &str) -> anyhow::Result<()> {
    // A sealed session is kept for its card's history and never reused:
    // clearing it would both wipe that record and make it look runnable.
    crate::provider::manager::ensure_not_sealed(&state.db, id).await?;
    // The Assistant's pending automatic clear (if this is its session) is
    // moot once the session is cleared.
    crate::service::assistant_memory::lifecycle::cancel_pending(id);
    if state.session_manager.is_running(id).await {
        if let Ok(event) = state
            .db
            .append_event(
                id,
                "interrupt",
                serde_json::json!({ "reason": "session-clear" }),
            )
            .await
        {
            state.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
                event_type: "event".into(),
                session_id: id.to_string(),
                data: serde_json::json!({
                    "id": event.id,
                    "seq": event.seq,
                    "ts": event.ts,
                    "kind": event.kind,
                    "data": serde_json::from_str::<serde_json::Value>(&event.data).unwrap_or_default(),
                }),
            });
        }
    }
    // Outside the is_running guard: `is_running` is only true mid-turn, but
    // an IDLE child survives between turns holding the full pre-clear
    // conversation in-process. Kill it unconditionally so the next message
    // spawns fresh. No-op when nothing is tracked.
    state.session_manager.cancel_and_wait(id).await;

    state.db.delete_events_by_session(id).await?;
    state
        .db
        .replace_session_todos(id, crate::todo::TodoSnapshot::default())
        .await?;
    // Provider plugins keep per-session conversation history in their data
    // store (e.g. ollama's "history" collection). A clear must wipe that
    // too, or the next turn replays the full pre-clear transcript.
    {
        let db = state.db.clone();
        let sid = id.to_string();
        tokio::task::spawn_blocking(move || {
            for pid in crate::plugin::crates::provider_ids() {
                let _ = db.plugin_store_delete_blocking(pid, "history", &sid);
            }
        })
        .await
        .ok();
    }

    state
        .broadcaster
        .broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "session-cleared".into(),
            session_id: id.to_string(),
            data: serde_json::json!({ "session_id": id }),
        });

    let attachments_dir = state.config.data_dir.join("attachments").join(id);
    if attachments_dir.exists()
        && let Err(e) = tokio::fs::remove_dir_all(&attachments_dir).await
    {
        tracing::warn!(
            session_id = %id,
            dir = %attachments_dir.display(),
            "Failed to remove attachments dir during session clear: {e}"
        );
    }

    state
        .db
        .update_session(
            id,
            UpdateSession {
                conversation_id: Some(None),
                context_reset_ts: Some(Some(chrono::Utc::now().timestamp_millis())),
                // A handover parked here (dispatch never got a chance to
                // run, or crashed before any completion arrived) would
                // otherwise survive the clear and keep 409ing every send —
                // clearing is the escape hatch, so it must also clear this.
                handover_to_model: Some(None),
                handover_run_id: Some(None),
                ..Default::default()
            },
        )
        .await?;
    Ok(())
}

/// Resolve `[session:id]` and `[report:folder/file]` references in text.
///
/// `accessor`, when `Some((is_admin, user_id))`, gates each `[session:id]`
/// lookup through [`crate::auth::access::may_access_session`] so a user
/// can't use a chat message to probe another user's session name/card by
/// UUID once they can no longer open it directly. `None` skips the check
/// (internal/plugin-originated text where the caller is already trusted).
pub(crate) async fn resolve_references(
    text: &str,
    state: &Arc<AppState>,
    accessor: Option<(bool, &str)>,
) -> String {
    let mut result = text.to_string();

    // Resolve session references
    let session_re = regex::Regex::new(r"\[session:([a-f0-9\-]+)\]").unwrap();
    let mut session_replacements = Vec::new();
    for cap in session_re.captures_iter(&result) {
        let full_match = cap[0].to_string();
        let ref_session_id = cap[1].to_string();

        // Hook: session.reference.resolve
        let hook_result = state
            .plugins
            .dispatch(
                "session.reference.resolve",
                serde_json::json!({
                    "referencedSessionId": &ref_session_id,
                }),
            )
            .await;

        if let crate::plugin::hooks::HookResult::Allowed(modified) = &hook_result {
            if let Some(custom) = modified.get("replacement").and_then(|v| v.as_str()) {
                session_replacements.push((full_match, custom.to_string()));
                continue;
            }
        }

        let ref_session = match state.db.get_session(&ref_session_id).await {
            Ok(Some(s)) => {
                let allowed = accessor
                    .map(|(is_admin, uid)| {
                        crate::auth::access::may_access_session(
                            is_admin,
                            uid,
                            s.user_id.as_deref(),
                            s.project_id.as_deref(),
                        )
                    })
                    .unwrap_or(true);
                allowed.then_some(s)
            }
            _ => None,
        };
        if let Some(ref_session) = ref_session {
            let session_name = &ref_session.name;
            let card_info = if let Some(ref card_id) = ref_session.card_id {
                state
                    .db
                    .get_card(card_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|c| format!(" (card: \"{}\")", c.title))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            // A session that has never run a turn (or was cleared) has no
            // conversation_id — say so instead of fabricating a resume
            // instruction with a placeholder id the agent can't use.
            let replacement = match ref_session.conversation_id.as_deref() {
                Some(conv_id) => format!(
                    "[Referenced session \"{}\"{} — conversation_id: {}. \
                     To read this session's full history, you can resume it with \
                     conversation_id \"{}\". The session contains the work and \
                     context from that conversation.]",
                    session_name, card_info, conv_id, conv_id
                ),
                None => format!(
                    "[Referenced session \"{}\"{} — session_id: {}. This session \
                     has no conversation history yet (it has never run a turn, or \
                     its history was cleared), so there is no conversation_id to \
                     resume. If you need its events, use the peckboard session \
                     tools (e.g. read_worker_session / search_sessions) with the \
                     session_id.]",
                    session_name, card_info, ref_session.id
                ),
            };
            session_replacements.push((full_match, replacement));
        } else {
            session_replacements.push((
                full_match,
                format!("[session {} not found]", ref_session_id),
            ));
        }
    }
    for (from, to) in session_replacements {
        result = result.replace(&from, &to);
    }

    // Resolve report references. The folder/file segments come from
    // user-supplied chat text, so they must pass the same strict
    // alphanumeric/dash/underscore filter the REST report routes use.
    // Without this an attacker who can send chat messages can drop
    // `[report:../../etc/passwd]` to slurp arbitrary files into the
    // session transcript.
    fn safe_report_segment(s: &str) -> bool {
        if s.is_empty() || s.len() > 128 {
            return false;
        }
        let core = s.strip_suffix(".md").unwrap_or(s);
        if core.is_empty() {
            return false;
        }
        core.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    let report_re = regex::Regex::new(r"\[report:([^\]]+)\]").unwrap();
    let mut report_replacements = Vec::new();
    for cap in report_re.captures_iter(&result) {
        let full_match = cap[0].to_string();
        let report_path = cap[1].to_string();
        let parts: Vec<&str> = report_path.splitn(2, '/').collect();
        if parts.len() == 2 {
            let folder = parts[0];
            let file = parts[1];
            if !safe_report_segment(folder) || !safe_report_segment(file) {
                report_replacements.push((
                    full_match,
                    format!("[report {}/{} rejected: invalid path]", folder, file),
                ));
                continue;
            }
            let report_file = state
                .config
                .data_dir
                .join("reports")
                .join(folder)
                .join(file);
            if let Ok(content) = tokio::fs::read_to_string(&report_file).await {
                let body = if content.starts_with("---") {
                    content.splitn(3, "---").nth(2).unwrap_or(&content).trim()
                } else {
                    content.trim()
                };
                let truncated = truncate_on_char_boundary(body, 2000);
                report_replacements.push((
                    full_match,
                    format!(
                        "[Report: {}/{}]\n{}\n[End of report]",
                        folder, file, truncated
                    ),
                ));
            } else {
                report_replacements.push((
                    full_match,
                    format!("[report {}/{} not found]", folder, file),
                ));
            }
        }
    }
    for (from, to) in report_replacements {
        result = result.replace(&from, &to);
    }

    result
}

/// Truncate `s` to at most `max_bytes`, backing up to the nearest char
/// boundary so a multi-byte codepoint is never split (`&str` byte-slicing
/// panics otherwise). Appends a marker when anything was cut.
fn truncate_on_char_boundary(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}... (truncated)", &s[..end])
}

#[cfg(test)]
mod truncate_tests {
    use super::truncate_on_char_boundary;

    #[test]
    fn keeps_short_body_untouched() {
        assert_eq!(truncate_on_char_boundary("hello", 2000), "hello");
    }

    #[test]
    fn does_not_split_a_multi_byte_codepoint() {
        // Pad so that byte 2000 lands inside the em dash (3 bytes).
        let body = format!("{}\u{2014}{}", "a".repeat(1999), "b".repeat(100));
        assert!(!body.is_char_boundary(2000));
        let out = truncate_on_char_boundary(&body, 2000);
        assert_eq!(out, format!("{}... (truncated)", "a".repeat(1999)));
    }

    #[test]
    fn cuts_exactly_at_boundary_when_aligned() {
        let body = "a".repeat(2500);
        let out = truncate_on_char_boundary(&body, 2000);
        assert_eq!(out, format!("{}... (truncated)", "a".repeat(2000)));
    }
}

#[cfg(test)]
mod effective_model_tests {
    use super::effective_model;

    #[test]
    fn pinned_model_wins_over_default() {
        let default = Some("cursor:gpt-5@acct".to_string());
        assert_eq!(
            effective_model(Some("claude:opus"), &default),
            "claude:opus"
        );
    }

    #[test]
    fn unpinned_session_resolves_to_app_default() {
        let default = Some("cursor:gpt-5@acct".to_string());
        assert_eq!(effective_model(None, &default), "cursor:gpt-5@acct");
    }

    #[test]
    fn unpinned_session_with_no_default_falls_back_to_literal() {
        assert_eq!(effective_model(None, &None), "default");
    }
}

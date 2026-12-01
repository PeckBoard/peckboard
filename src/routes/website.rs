//! `/api/hub-web/*` for what the websites ask of this server: the combined
//! request list, the activity log, "Let the websites make changes
//! directly", and confirming or declining a held action. Admin only.

use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::auth::middleware::{AuthUser, require_auth};
use crate::service::skills::{install_requests, web_login};
use crate::service::website::{self, gate, requests, settings};
use crate::state::AppState;

/// Newest audit rows returned.
const ACTIVITY_LIMIT: i64 = 200;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/hub-web/requests", get(list_requests))
        .route("/api/hub-web/activity", get(activity))
        .route("/api/hub-web/settings", get(get_settings).put(put_settings))
        .route("/api/hub-web/live", get(live_status))
        .route("/api/hub-web/actions/{id}/confirm", post(confirm))
        .route("/api/hub-web/actions/{id}/decline", post(decline))
        .route_layer(middleware::from_fn_with_state(state, require_auth))
}

fn error(status: StatusCode, message: impl ToString) -> Response {
    (status, Json(json!({ "error": message.to_string() }))).into_response()
}

fn internal(e: impl std::fmt::Display) -> Response {
    tracing::warn!("hub-web: {e}");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Something went wrong on this server. Check its log.",
    )
}

// The error is the response itself.
#[allow(clippy::result_large_err)]
fn require_admin(user: &AuthUser) -> Result<(), Response> {
    if user.is_admin() {
        Ok(())
    } else {
        Err(error(
            StatusCode::FORBIDDEN,
            "Website requests are admin only",
        ))
    }
}

fn gate_error(e: gate::GateError) -> Response {
    error(
        StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        e.message,
    )
}
#[derive(Deserialize, Default)]
struct ListQuery {
    /// `true`: first read the join requests from the team service and the
    /// install requests from the hub (opening the Requests page).
    #[serde(default)]
    refresh: bool,
}

async fn list_requests(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Query(q): Query<ListQuery>,
) -> Result<Response, Response> {
    require_admin(&user)?;
    if q.refresh {
        let installs = install_requests::check(
            &state.db,
            &state.config.data_dir,
            Some(&state.broadcaster),
            Some(&state.push_service),
        );
        let ((), checked) = tokio::join!(requests::refresh_joins(&state), installs);
        // The hub being down is not an error here: the remembered list stays.
        if let Err(e) = checked {
            tracing::debug!("requests: install check: {e}");
        }
    }
    Ok(Json(requests::combined(&state).await).into_response())
}

async fn activity(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> Result<Response, Response> {
    require_admin(&user)?;
    let rows = state
        .db
        .list_website_actions(ACTIVITY_LIMIT)
        .await
        .map_err(internal)?;
    let items: Vec<_> = rows.iter().map(gate::activity_view).collect();
    Ok(Json(json!({ "items": items })).into_response())
}

async fn get_settings(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> Result<Response, Response> {
    require_admin(&user)?;
    let s = settings::load(&state.db).await.map_err(internal)?;
    Ok(Json(json!({
        "direct": s.direct,
        "allowed": s.allowed,
        "direct_kinds": settings::direct_kinds(),
    }))
    .into_response())
}

#[derive(Deserialize)]
struct SettingsBody {
    #[serde(default)]
    direct: Option<bool>,
    #[serde(default)]
    allowed: Option<Vec<String>>,
}

async fn put_settings(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<SettingsBody>,
) -> Result<Response, Response> {
    require_admin(&user)?;
    let s = settings::save(&state.db, body.direct, body.allowed)
        .await
        .map_err(|e| error(StatusCode::BAD_REQUEST, e))?;
    website::runtime(&state.config.data_dir).mark_dirty();
    Ok(Json(json!({
        "direct": s.direct,
        "allowed": s.allowed,
        "direct_kinds": settings::direct_kinds(),
    }))
    .into_response())
}

/// `{registered, connected}`: whether the live channel is up.
async fn live_status(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> Result<Response, Response> {
    require_admin(&user)?;
    let registered = web_login::local_identity(&state.db)
        .await
        .map_err(internal)?
        .is_some();
    let connected = website::runtime(&state.config.data_dir).connected();
    Ok(Json(json!({ "registered": registered, "connected": connected })).into_response())
}

async fn confirm(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    // The admin's choices, for an action with a dialog (assistant update).
    answers: Option<Json<serde_json::Value>>,
) -> Result<Response, Response> {
    require_admin(&user)?;
    let result = gate::confirm(&state, &id, &user.user_id, answers.map(|j| j.0))
        .await
        .map_err(gate_error)?;
    Ok(Json(result).into_response())
}

async fn decline(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Result<Response, Response> {
    require_admin(&user)?;
    gate::decline(&state, &id, &user.user_id)
        .await
        .map_err(gate_error)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

//! Memory items (`service::skills::memory_items`): notes an assistant starts
//! with, shared like skills. Admin-only, like the assistants they go into.
//!
//! - `GET    /api/memory-items` → `{items}`: this install's memory items
//! - `POST   /api/memory-items {name?, description, notes: [{category, text}]}`
//!   → 201 a new private item (export saves what the user kept with it)
//! - `GET    /api/memory-items/browse?q=&source_id=` → `{items, errors}`: the
//!   team and public catalogs
//! - `POST   /api/memory-items/add {source_id, name}` → 201: add a catalog item
//! - `GET    /api/memory-items/export-preview?assistant=<id>` →
//!   `{assistant: {id, name}, notes: [{from, category, text, flags, excerpts,
//!   include}]}`: everything the assistant remembers, screened; a flagged
//!   note comes with `include: false`
//! - `GET    /api/memory-items/{id}` → one item with its notes
//! - `DELETE /api/memory-items/{id}` → 204: deletes a private item, or takes a
//!   team / public one out of this install
//! - `POST   /api/memory-items/{id}/share {target_source_id}`: share it with a
//!   team source (the public registry refuses memory items for now)
//! - `POST   /api/memory-items/{id}/install {assistant_id}` → `{added, skipped,
//!   origin}`: add its notes to that assistant's own notes

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;

use crate::auth::middleware::{AuthUser, require_admin, require_auth};
use crate::routes::assistants::{assistant_ref, preset_actor, preset_err};
use crate::service::skills::memory_items;
use crate::state::AppState;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/memory-items", get(list).post(create))
        .route("/api/memory-items/browse", get(browse))
        .route("/api/memory-items/add", post(add))
        .route("/api/memory-items/export-preview", get(export_preview))
        .route("/api/memory-items/{id}", get(one).delete(remove))
        .route("/api/memory-items/{id}/share", post(share))
        .route("/api/memory-items/{id}/install", post(install))
        .route_layer(middleware::from_fn(require_admin))
        .route_layer(middleware::from_fn_with_state(state, require_auth))
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    match memory_items::installed(&state.db).await {
        Ok(items) => Json(serde_json::json!({ "items": items })).into_response(),
        Err(e) => preset_err(e),
    }
}

async fn create(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<memory_items::MemoryItemInput>,
) -> Response {
    match memory_items::create(&state.db, &preset_actor(&user), body).await {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(e) => preset_err(e),
    }
}

#[derive(Deserialize, Default)]
struct BrowseQuery {
    q: Option<String>,
    source_id: Option<String>,
}

async fn browse(State(state): State<Arc<AppState>>, Query(q): Query<BrowseQuery>) -> Response {
    match memory_items::browse(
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

async fn add(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<CatalogRef>,
) -> Response {
    match memory_items::add(
        &state.db,
        &state.config.data_dir,
        &preset_actor(&user),
        &body.source_id,
        &body.name,
    )
    .await
    {
        Ok(item) => (StatusCode::CREATED, Json(item)).into_response(),
        Err(e) => preset_err(e),
    }
}

#[derive(Deserialize)]
struct PreviewQuery {
    assistant: String,
}

async fn export_preview(
    State(state): State<Arc<AppState>>,
    Query(q): Query<PreviewQuery>,
) -> Response {
    let a = match assistant_ref(&state, &q.assistant).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match memory_items::export_preview(&state.db, &a).await {
        Ok(notes) => Json(serde_json::json!({
            "assistant": { "id": a.assistant().id, "name": a.assistant().name },
            "notes": notes,
        }))
        .into_response(),
        Err(e) => preset_err(e),
    }
}

async fn one(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match memory_items::get(&state.db, &id).await {
        Ok(item) => Json(item).into_response(),
        Err(e) => preset_err(e),
    }
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    match memory_items::remove(&state.db, &preset_actor(&user), &id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => preset_err(e),
    }
}

#[derive(Deserialize)]
struct ShareBody {
    target_source_id: String,
}

async fn share(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Json(body): Json<ShareBody>,
) -> Response {
    match memory_items::share(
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

#[derive(Deserialize)]
struct InstallBody {
    assistant_id: String,
}

async fn install(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<InstallBody>,
) -> Response {
    let a = match assistant_ref(&state, &body.assistant_id).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match memory_items::install_into(&state.db, &id, &a).await {
        Ok(r) => Json(r).into_response(),
        Err(e) => preset_err(e),
    }
}

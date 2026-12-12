//! `POST .../watch` and `DELETE .../watch/{lease_id}`: live-update leases.
//!
//! Stub from card 1: both answer 501 until card 3 replaces them.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

fn not_yet() -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({
            "error": "Live updates are not available yet",
            "code": "not_implemented",
        })),
    )
        .into_response()
}

/// POST /api/folders/{id}/files/watch
pub async fn create() -> Response {
    not_yet()
}

/// DELETE /api/folders/{id}/files/watch/{lease_id}
pub async fn remove() -> Response {
    not_yet()
}

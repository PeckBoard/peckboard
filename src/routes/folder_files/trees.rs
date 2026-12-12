//! `GET .../trees` (repos and worktrees) and `GET .../changes` (changed
//! files, or differences from a base tree).
//!
//! Stub from card 1: both answer 501 until card 2 replaces them.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

fn not_yet() -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({
            "error": "This part of the file browser is not available yet",
            "code": "not_implemented",
        })),
    )
        .into_response()
}

/// GET /api/folders/{id}/files/trees
pub async fn trees() -> Response {
    not_yet()
}

/// GET /api/folders/{id}/files/changes
pub async fn changes() -> Response {
    not_yet()
}

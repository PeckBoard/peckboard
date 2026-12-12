//! Read-only file browser routes (`service::folder_files`).
//!
//! - `/api/folders/{id}/files/...` — `require_auth` + admins only. Errors
//!   are `{error, code}` JSON.
//! - `GET /api/folder-files/raw/{grant}` — NO JWT: an opaque in-memory
//!   media grant (minted by `POST .../grants`) is the credential, so
//!   `<img>`, `<video>` and downloads work. Range support for seeking.
//!   `<img>`, `<video>` and downloads work. Range support for seeking.
//!
//! `trees` / `changes` are card 2 (`trees.rs`); the `watch` lease routes
//! are card 3 (`watch.rs`).

pub mod read;
pub mod trees;
pub mod watch;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::{
    Router,
    extract::Request,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};

use crate::auth::middleware::{AuthUser, require_auth};
use crate::service::folder_files::FilesError;
use crate::service::folder_files::grants::{RAW_PREFIX, RAW_ROUTE};
use crate::state::AppState;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let admin = Router::new()
        .route("/api/folders/{id}/files/list", get(read::list))
        .route("/api/folders/{id}/files/stat", get(read::stat))
        .route("/api/folders/{id}/files/text", get(read::text))
        .route("/api/folders/{id}/files/hex", get(read::hex))
        .route("/api/folders/{id}/files/archive", get(read::archive))
        .route("/api/folders/{id}/files/search", get(read::search))
        .route("/api/folders/{id}/files/grants", post(read::grants))
        .route("/api/folders/{id}/files/trees", get(trees::trees))
        .route("/api/folders/{id}/files/changes", get(trees::changes))
        .route("/api/folders/{id}/files/watch", post(watch::create))
        .route(
            "/api/folders/{id}/files/watch/{lease_id}",
            delete(watch::remove),
        )
        // Layers run outer-to-inner: `require_auth` (added last) puts
        // `AuthUser` into the extensions before `admins_only` reads it.
        .route_layer(middleware::from_fn(admins_only))
        .route_layer(middleware::from_fn_with_state(state, require_auth));
    Router::new().route(RAW_ROUTE, get(read::raw)).merge(admin)
}

/// `require_admin` with the file browser's `{error, code}` body. The
/// feature is admin-only: it reads anything in a folder, `.env` included.
async fn admins_only(request: Request, next: Next) -> Response {
    let is_admin = request
        .extensions()
        .get::<AuthUser>()
        .is_some_and(AuthUser::is_admin);
    if !is_admin {
        return FilesError::Forbidden("Admins only".into()).into_response();
    }
    next.run(request).await
}

/// Span maker for the server's HTTP `TraceLayer`: the same fields as
/// tower-http's default (`method`, `uri`, `version` at DEBUG), except that
/// a media-grant URL is recorded as its route template, so the grant id
/// (a bearer credential) never reaches logs.
#[derive(Clone, Copy, Debug, Default)]
pub struct RedactedSpan;

impl<B> tower_http::trace::MakeSpan<B> for RedactedSpan {
    fn make_span(&mut self, request: &axum::http::Request<B>) -> tracing::Span {
        let uri = redacted_uri(request.uri());
        tracing::debug_span!(
            "request",
            method = %request.method(),
            uri = %uri,
            version = ?request.version(),
        )
    }
}

/// The request URI as logs may show it.
pub fn redacted_uri(uri: &axum::http::Uri) -> String {
    if uri.path().starts_with(RAW_PREFIX) {
        RAW_ROUTE.to_string()
    } else {
        uri.to_string()
    }
}

/// The server's HTTP trace layer (see [`RedactedSpan`]).
pub fn http_trace_layer() -> tower_http::trace::TraceLayer<
    tower_http::classify::SharedClassifier<tower_http::classify::ServerErrorsAsFailures>,
    RedactedSpan,
> {
    tower_http::trace::TraceLayer::new_for_http().make_span_with(RedactedSpan)
}

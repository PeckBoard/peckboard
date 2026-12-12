//! `POST .../watch` and `DELETE .../watch/{lease_id}`: live-update leases
//! (`service::folder_files::watch`).

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::auth::middleware::AuthUser;
use crate::service::folder_files::watch::{LeaseRequest, MAX_LEASE_DIRS, Owner};
use crate::service::folder_files::{FilesError, discovery, jail};
use crate::state::AppState;

/// POST /api/folders/{id}/files/watch
///
/// Body `{lease_id?, epoch, tree, dirs:[≤ 64]}` → `{lease_id, epoch, seq,
/// mode, reason?, reset?}`. The lease belongs to the caller's auth session;
/// watches are registered before the reply is sent.
pub async fn create(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Extension(user): Extension<AuthUser>,
    body: Result<Json<LeaseRequest>, JsonRejection>,
) -> Response {
    let result = async {
        let Json(req) = body.map_err(|e| FilesError::BadRequest(e.body_text()))?;
        if req.dirs.len() > MAX_LEASE_DIRS {
            return Err(FilesError::BadRequest(format!(
                "At most {MAX_LEASE_DIRS} directories per lease"
            )));
        }
        for d in &req.dirs {
            // Malformed paths are refused; a reserved (`.git`) or missing
            // directory is simply not covered.
            if let Err(e @ FilesError::BadRequest(_)) = jail::parse_rel(d) {
                return Err(e);
            }
        }
        let tree = discovery::validate_tree(&state, &id, &req.tree).await?;
        let owner = Owner {
            user_id: user.user_id.clone(),
            auth_session_id: user.session_id.clone(),
        };
        let watch = state.folder_watch.clone();
        tokio::task::spawn_blocking(move || watch.lease(&owner, &req, tree))
            .await
            .map_err(|e| FilesError::Internal(e.to_string()))
    }
    .await;
    match result {
        Ok(reply) => Json(reply).into_response(),
        Err(e) => e.into_response(),
    }
}

/// DELETE /api/folders/{id}/files/watch/{lease_id} — always 204.
pub async fn remove(
    State(state): State<Arc<AppState>>,
    Path((_id, lease_id)): Path<(String, String)>,
    Extension(user): Extension<AuthUser>,
) -> Response {
    let watch = state.folder_watch.clone();
    let session = user.session_id.clone();
    let _ = tokio::task::spawn_blocking(move || watch.remove_lease(&lease_id, &session)).await;
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use axum::{
        Router,
        body::Body,
        http::{Method, Request, header},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;
    use crate::service::folder_files::git::test_support::Env;

    fn app(env: &Env) -> Router {
        super::super::router(env.state.clone()).with_state(env.state.clone())
    }

    async fn call(
        env: &Env,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", env.token));
        let body = match body {
            Some(v) => {
                b = b.header(header::CONTENT_TYPE, "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = app(env).oneshot(b.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn watch_url(env: &Env) -> String {
        format!("/api/folders/{}/files/watch", env.id)
    }

    #[tokio::test]
    async fn folder_files_watch_route_creates_and_deletes_leases() {
        let env = Env::new().await;
        std::fs::create_dir_all(env.folder.join("src")).unwrap();
        let (s, v) = call(
            &env,
            Method::POST,
            &watch_url(&env),
            Some(json!({"epoch": 1, "tree": "", "dirs": ["", "src"]})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["seq"], 0);
        assert_eq!(v["epoch"], 1);
        assert_eq!(v["reset"], true);
        let lease = v["lease_id"].as_str().unwrap().to_string();
        assert!(["live", "polling"].contains(&v["mode"].as_str().unwrap()));

        // Renewal with the same id: no reset.
        let (s, v) = call(
            &env,
            Method::POST,
            &watch_url(&env),
            Some(json!({"lease_id": lease, "epoch": 1, "tree": "", "dirs": [""]})),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(v["lease_id"], lease.as_str());
        assert!(v.get("reset").is_none(), "{v}");

        // DELETE twice → 204 both times.
        let del = format!("{}/{lease}", watch_url(&env));
        assert_eq!(
            call(&env, Method::DELETE, &del, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            call(&env, Method::DELETE, &del, None).await.0,
            StatusCode::NO_CONTENT
        );
        assert!(!env.state.folder_watch.has_lease(&lease));
    }

    #[tokio::test]
    async fn folder_files_watch_route_rejects_bad_input() {
        let env = Env::new().await;
        // Invalid tree → 404 invalid_tree.
        let (s, v) = call(
            &env,
            Method::POST,
            &watch_url(&env),
            Some(json!({"epoch": 1, "tree": "nope", "dirs": [""]})),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        assert_eq!(v["code"], "invalid_tree");
        // More than 64 directories → 400.
        let dirs: Vec<String> = (0..65).map(|i| format!("d{i}")).collect();
        let (s, _) = call(
            &env,
            Method::POST,
            &watch_url(&env),
            Some(json!({"epoch": 1, "tree": "", "dirs": dirs})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        // `../` → 400.
        let (s, _) = call(
            &env,
            Method::POST,
            &watch_url(&env),
            Some(json!({"epoch": 1, "tree": "", "dirs": ["../x"]})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
}

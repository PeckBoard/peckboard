//! HTTP-level tests for the plugin-owned HTTP surfaces: the public
//! `/plugin-api/*` prefix and the authenticated `/api/plugin-ui/*` prefix.
//! These drive the real `peckboard::routes::api_router` via
//! `tower::ServiceExt::oneshot` against `Db::in_memory()`.
//!
//! Generic plumbing:
//! - an unclaimed `/plugin-api/*` path returns 404 (no plugin declares a
//!   matching route),
//! - the `/plugin-api/*` prefix is reachable WITHOUT a session token (the
//!   serving plugin owns its own auth), and
//! - existing `/api/*` auth is unchanged.
//!
//! Round trip through a real component (the runtime crate's `echo` fixture,
//! `tests/common/echo_fixture.rs`): a declared public route is served only
//! once the plugin is granted; a declared authed route needs a login and the
//! `user-authority` capability, and the plugin sees the caller.

#[path = "common/echo_fixture.rs"]
mod echo_fixture;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use peckboard::auth::rate_limit::RateLimiter;
use peckboard::auth::token::{create_token, generate_jwt_secret, hash_token};
use peckboard::config::Config;
use peckboard::db::Db;
use peckboard::db::models::{NewAuthSession, NewUser};
use peckboard::plugin::manager::{GrantDecision, PluginManager};
use peckboard::provider::manager::SessionManager;
use peckboard::provider::registry::ProviderRegistry;
use peckboard::routes::api_router;
use peckboard::service::mcp_server::McpTokenRegistry;
use peckboard::service::push::PushService;
use peckboard::state::AppState;
use peckboard::ws::broadcaster::Broadcaster;
use peckboard_plugin_runtime::manifest::manifest::RouteDecl;
use peckboard_plugin_runtime::manifest::{Capability, Grant};
use serde_json::Value;
use tower::ServiceExt;

async fn build_state() -> Arc<AppState> {
    build_state_with_token().await.0
}

/// State with a plugin manager on a temp data dir (nothing installed) and a
/// logged-in admin `u1`; returns its bearer token.
async fn build_state_with_token() -> (Arc<AppState>, String) {
    let tmp = tempfile::tempdir().unwrap();
    let config = Config {
        port: 0,
        https_port: 0,
        host: "127.0.0.1".into(),
        data_dir: tmp.path().to_path_buf(),
        mdns: false,
        keep_alive_hours: 0,
        provider_send_timeout_secs: 300,
    };

    let db = Db::in_memory().unwrap();
    // Nothing is installed, which is exactly the "no plugin claims the
    // route" condition the generic tests assert 404s on.
    let plugins = Arc::new(PluginManager::new(&config.data_dir, db.clone()));
    let jwt_secret = generate_jwt_secret();
    db.create_user(NewUser {
        id: "u1".into(),
        username: "admin".into(),
        email: None,
        password_hash: "h".into(),
        role: "admin".into(),
        created_at: chrono::Utc::now().to_rfc3339(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    })
    .await
    .unwrap();
    let (token, _exp) = create_token(&jwt_secret, "u1", "admin", "as1").unwrap();
    db.create_auth_session(NewAuthSession {
        id: "as1".into(),
        user_id: "u1".into(),
        token_hash: hash_token(&token),
        created_at: 1_000_000,
        expires_at: 1_000_000 + 7 * 24 * 60 * 60,
        user_agent: None,
        ip_address: None,
    })
    .await
    .unwrap();
    let provider_registry = Arc::new(ProviderRegistry::new());
    let session_manager = SessionManager::new(provider_registry.clone());
    let push_service = PushService::new(&config.data_dir);

    let state = Arc::new(AppState {
        folder_watch: peckboard::service::folder_files::watch::FolderWatch::new(),
        background: Default::default(),
        plugin_ws_tickets: Default::default(),
        device_registry: Default::default(),
        env_unlock: Arc::new(peckboard::service::env_vars::EnvUnlockRegistry::new()),
        config,
        db,
        plugins,
        builtin_plugins: Arc::new(peckboard::plugin::builtin::BuiltinPluginRegistry::new()),
        jwt_secret,
        ssh_vault_key: vec![0u8; 32],
        mfa_vault_key: vec![0u8; 32],
        login_limiter: RateLimiter::new(60),
        password_change_limiter: RateLimiter::<String>::new(5),
        broadcaster: Broadcaster::new(),
        provider_registry,
        session_manager,
        repeating_task_manager: peckboard::repeating::RepeatingTaskManager::new(),
        run_auditor: peckboard::repeating::RunAuditor::new(),
        mcp_tokens: McpTokenRegistry::new(),
        push_service,
        remote_access: peckboard::service::remote_access::RemoteAccess::inert(),
        terminals: peckboard::terminal::TerminalManager::inert(),
        tls: Arc::new(peckboard::state::TlsState::new()),
    });

    std::mem::forget(tmp);
    (state, token)
}

/// An unclaimed `/plugin-api/*` path returns 404 with a JSON error — and
/// crucially NOT 401: the request reaches the dispatcher (proving the
/// prefix bypasses the `/api/*` auth middleware) and simply finds no
/// plugin route.
#[tokio::test]
async fn unclaimed_plugin_api_path_returns_404_not_401() {
    let state = build_state().await;

    let req = Request::builder()
        .method("GET")
        .uri("/plugin-api/v1/anything/here")
        .body(Body::empty())
        .unwrap();

    let resp = api_router(state.clone())
        .with_state(state)
        .oneshot(req)
        .await
        .unwrap();

    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "no plugin claims the route, and the prefix is not auth-gated, so it must be 404 (not 401)"
    );

    let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        json.get("error").is_some(),
        "404 body carries an error field"
    );
}

/// The bare `/plugin-api` prefix (no trailing path) is also handled by
/// the dispatcher rather than falling through to the SPA static handler
/// or an auth gate.
#[tokio::test]
async fn bare_plugin_api_prefix_is_handled() {
    let state = build_state().await;

    let req = Request::builder()
        .method("POST")
        .uri("/plugin-api")
        .body(Body::empty())
        .unwrap();

    let resp = api_router(state.clone())
        .with_state(state)
        .oneshot(req)
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// Guardrail: the new public prefix must not have weakened existing
/// `/api/*` protection. A known auth-gated route still 401s without a
/// token.
#[tokio::test]
async fn existing_api_routes_still_require_auth() {
    let state = build_state().await;

    let req = Request::builder()
        .method("GET")
        .uri("/api/plugins")
        .body(Body::empty())
        .unwrap();

    let resp = api_router(state.clone())
        .with_state(state)
        .oneshot(req)
        .await
        .unwrap();

    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "/api/* must still be auth-gated"
    );
}

/// Sanity: the same auth-gated route, hit with a junk bearer token, is
/// still rejected — the public-prefix change didn't open a bypass.
#[tokio::test]
async fn api_route_rejects_bad_token() {
    let state = build_state().await;

    let req = Request::builder()
        .method("GET")
        .uri("/api/plugins")
        .header(header::AUTHORIZATION, "Bearer not-a-real-token")
        .body(Body::empty())
        .unwrap();

    let resp = api_router(state.clone())
        .with_state(state)
        .oneshot(req)
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// Send `req` through the full API router; status and body (JSON or Null).
async fn send(state: &Arc<AppState>, req: Request<Body>) -> (StatusCode, Value) {
    let resp = api_router(state.clone())
        .with_state(state.clone())
        .oneshot(req)
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn get(uri: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method("GET").uri(uri);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

fn route(method: &str, path: &str) -> RouteDecl {
    RouteDecl {
        method: method.into(),
        path: path.into(),
    }
}

/// A declared public route is served by the plugin, without a session
/// token, once (and only while) the plugin is granted; its path parameters
/// and query reach the plugin.
#[tokio::test]
async fn granted_plugin_serves_its_public_route() {
    let (state, _token) = build_state_with_token().await;
    let wasm = echo_fixture::echo_with(|m| {
        m.hooks.push("http.request.before".into());
        m.routes.public = vec![route("GET", "/plugin-api/v1/echo/:name")];
    });
    echo_fixture::install(&state.plugins, &wasm).await;
    let uri = "/plugin-api/v1/echo/hello?q=1";

    // Pending: nothing serves the route.
    assert_eq!(send(&state, get(uri, None)).await.0, StatusCode::NOT_FOUND);

    state
        .plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::All)
        .await
        .unwrap();
    let (status, body) = send(&state, get(uri, None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["hook"], "http.request.before");
    assert_eq!(body["request"]["method"], "GET");
    assert_eq!(body["request"]["path"], "/plugin-api/v1/echo/hello");
    assert_eq!(body["request"]["query"], "q=1");
    assert_eq!(body["request"]["params"]["name"], "hello");

    // Another method or a deeper path is not the declared route.
    let post = Request::builder()
        .method("POST")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&state, post).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        send(&state, get("/plugin-api/v1/echo/a/b", None)).await.0,
        StatusCode::NOT_FOUND
    );
    // `..` segments and their encoded forms never reach the plugin (L7).
    for bad in [
        "/plugin-api/v1/echo/%2e%2e",
        "/plugin-api/v1/echo/.%2E",
        "/plugin-api/v1/echo/%252e%252e",
        "/plugin-api/v1/echo/a%2fb",
        "/plugin-api/v1/echo/a%5cb",
    ] {
        let (status, body) = send(&state, get(bad, None)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }

    // Denied: gone again.
    state
        .plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::Deny)
        .await
        .unwrap();
    assert_eq!(send(&state, get(uri, None)).await.0, StatusCode::NOT_FOUND);
}

/// A declared authed route needs a login, and is served only for a plugin
/// granted `user-authority`; the plugin sees the calling user.
#[tokio::test]
async fn authed_route_needs_login_and_user_authority() {
    let (state, token) = build_state_with_token().await;
    let wasm = echo_fixture::echo_with(|m| {
        m.hooks.push("http.request.authed".into());
        m.routes.authed = vec![route("GET", "/api/plugin-ui/echo-fixture/*rest")];
    });
    echo_fixture::install_granted(&state.plugins, &wasm).await;
    let uri = "/api/plugin-ui/echo-fixture/page/one";

    assert_eq!(
        send(&state, get(uri, None)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, body) = send(&state, get(uri, Some(&token))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["hook"], "http.request.authed");
    assert_eq!(body["request"]["user"]["id"], "u1");
    assert_eq!(body["request"]["params"]["rest"], "page/one");

    // Without `user-authority` the route is not served.
    let mut grant = Grant::full(&echo_fixture::echo_manifest());
    grant.capabilities.remove(&Capability::UserAuthority);
    let info = state
        .plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::Grant(Box::new(grant)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.status, "approved");
    assert_eq!(
        send(&state, get(uri, Some(&token))).await.0,
        StatusCode::NOT_FOUND
    );
}

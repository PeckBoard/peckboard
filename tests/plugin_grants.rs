//! HTTP-level tests for the plugin grant surface: an installed component
//! stays inert (`pending`) until an operator grants it capabilities through
//! `POST /api/plugins/{id}/grants`, which is `PluginManager::grant`.
//!
//! The plugin is the runtime crate's `echo` fixture component
//! (`tests/common/echo_fixture.rs`): install → pending → grant → approved
//! and running → deny, a grant beyond the request refused without stopping
//! the plugin, uninstall, the `plugin-ws` ticket only for an `approved`
//! plugin, plus the generic plumbing (catalog array, input validation,
//! repositories, auth).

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
use peckboard::plugin::builtin::BuiltinPluginRegistry;

use peckboard::plugin::manager::{GrantDecision, PluginManager};
use peckboard::provider::manager::SessionManager;
use peckboard::provider::registry::ProviderRegistry;
use peckboard::routes::plugins::router;
use peckboard::service::mcp_server::McpTokenRegistry;
use peckboard::service::push::PushService;
use peckboard::state::AppState;
use peckboard::ws::broadcaster::Broadcaster;
use peckboard_plugin_runtime::manifest::{Capability, Grant};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn build_state() -> (Arc<AppState>, String) {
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
    let plugins = Arc::new(PluginManager::new(&config.data_dir, db.clone()));
    let jwt_secret = generate_jwt_secret();
    let provider_registry = Arc::new(ProviderRegistry::new());
    let builtin_plugins = Arc::new(BuiltinPluginRegistry::new());

    let session_manager = SessionManager::new(provider_registry.clone());
    let push_service = PushService::new(&config.data_dir);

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

    let state = Arc::new(AppState {
        background: Default::default(),
        plugin_ws_tickets: Default::default(),
        device_registry: Default::default(),
        env_unlock: Arc::new(peckboard::service::env_vars::EnvUnlockRegistry::new()),
        config,
        db,
        plugins,
        builtin_plugins,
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
        folder_watch: peckboard::service::folder_files::watch::FolderWatch::new(),
        tls: Arc::new(peckboard::state::TlsState::new()),
    });
    std::mem::forget(tmp);
    (state, token)
}

#[tokio::test]
async fn catalog_always_carries_wasm_plugins_array() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    // No WASM plugins loaded here, but the field must always be a present
    // array — the approval prompt reads it unconditionally.
    assert!(
        json["wasm_plugins"].is_array(),
        "wasm_plugins must be an array, got {:?}",
        json["wasm_plugins"]
    );
    assert_eq!(json["wasm_plugins"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn grants_reject_bad_decision() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .method("POST")
        .uri("/api/plugins/api/grants")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "decision": "maybe" }).to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn grants_404_for_unknown_plugin() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    // Valid decision, but no plugin named `ghost` is installed.
    let req = Request::builder()
        .method("POST")
        .uri("/api/plugins/ghost/grants")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "decision": "grant" }).to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

/// Send `req` through the plugins router; status and JSON body.
async fn send(state: &Arc<AppState>, req: Request<Body>) -> (StatusCode, Value) {
    let app = router(state.clone()).with_state(state.clone());
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn post_grants(token: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/api/plugins/{}/grants", echo_fixture::ECHO_ID))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// The fixture's row in `GET /api/plugins` (`Null` when absent).
async fn catalog_entry(state: &Arc<AppState>, token: &str) -> Value {
    let req = Request::builder()
        .uri("/api/plugins")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let (status, json) = send(state, req).await;
    assert_eq!(status, StatusCode::OK);
    json["wasm_plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == echo_fixture::ECHO_ID)
        .cloned()
        .unwrap_or(Value::Null)
}

async fn invoke_echo(plugins: &PluginManager) -> Option<anyhow::Result<Value>> {
    plugins
        .invoke_mcp_tool("echo", json!({ "op": "echo", "x": 1 }), json!({}))
        .await
}

#[tokio::test]
async fn installed_plugin_is_pending_until_granted_through_the_route() {
    let (state, token) = build_state().await;
    let info = echo_fixture::install(&state.plugins, &echo_fixture::echo_bytes()).await;
    assert_eq!(info.status, "pending");

    let entry = catalog_entry(&state, &token).await;
    assert_eq!(entry["status"], "pending", "{entry}");
    assert_eq!(entry["granted"], json!([]));
    assert!(
        entry["permissions"]
            .as_array()
            .unwrap()
            .contains(&json!("sessions-control"))
    );
    assert!(
        invoke_echo(&state.plugins).await.is_none(),
        "a pending plugin serves no tool"
    );

    // Everything requested.
    let (status, json) = send(&state, post_grants(&token, json!({ "decision": "grant" }))).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["plugin"]["status"], "approved");
    assert_eq!(json["plugin"]["granted"], json["plugin"]["permissions"]);
    let out = invoke_echo(&state.plugins)
        .await
        .expect("approved plugin serves its tool")
        .expect("tool call succeeds");
    assert_eq!(out["payload"]["x"], 1, "{out}");
    let row = state
        .db
        .get_plugin_grant(echo_fixture::ECHO_ID)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "granted");

    // A grant beyond the request is refused and leaves the plugin running.
    let (status, json) = send(
        &state,
        post_grants(
            &token,
            json!({ "decision": "grant", "grant": { "capabilities": ["exec"], "exec_programs": ["rm"] } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    assert!(json["error"].as_str().unwrap().contains("rm"), "{json}");
    assert_eq!(catalog_entry(&state, &token).await["status"], "approved");
    assert!(matches!(invoke_echo(&state.plugins).await, Some(Ok(_))));

    // Deny stops it.
    let (status, json) = send(&state, post_grants(&token, json!({ "decision": "deny" }))).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["plugin"]["status"], "denied");
    assert!(invoke_echo(&state.plugins).await.is_none());
    let row = state
        .db
        .get_plugin_grant(echo_fixture::ECHO_ID)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "denied");
}

#[tokio::test]
async fn uninstall_removes_component_grant_and_settings() {
    let (state, token) = build_state().await;
    echo_fixture::install_granted(&state.plugins, &echo_fixture::echo_bytes()).await;
    state
        .db
        .set_plugin_setting(echo_fixture::ECHO_ID, "label", &json!("x"))
        .await
        .unwrap();
    let component = state
        .config
        .data_dir
        .join("plugins/components")
        .join(format!("{}.wasm", echo_fixture::ECHO_ID));
    assert!(component.is_file());

    let delete = || {
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/plugins/{}", echo_fixture::ECHO_ID))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    let (status, json) = send(&state, delete()).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["removed"], echo_fixture::ECHO_ID);
    assert!(catalog_entry(&state, &token).await.is_null());
    assert!(!component.exists());
    assert!(
        state
            .db
            .get_plugin_grant(echo_fixture::ECHO_ID)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        state
            .db
            .list_plugin_settings(echo_fixture::ECHO_ID)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(invoke_echo(&state.plugins).await.is_none());

    let (status, _) = send(&state, delete()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// `POST /api/plugin-ws/ticket`: issued for an `approved` plugin, refused
/// for `pending` and `update_pending` (and `denied`).
#[tokio::test]
async fn plugin_ws_ticket_only_for_approved_plugins() {
    let (state, token) = build_state().await;
    let ticket = |state: &Arc<AppState>| {
        let app = peckboard::routes::plugin_ws::router(state.clone()).with_state(state.clone());
        let req = Request::builder()
            .method("POST")
            .uri("/api/plugin-ws/ticket")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "plugin_id": echo_fixture::ECHO_ID }).to_string(),
            ))
            .unwrap();
        async move {
            let res = app.oneshot(req).await.unwrap();
            let status = res.status();
            let body = axum::body::to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null),
            )
        }
    };

    // Pending.
    let info = echo_fixture::install(&state.plugins, &echo_fixture::echo_bytes()).await;
    assert_eq!(info.status, "pending");
    assert_eq!(ticket(&state).await.0, StatusCode::NOT_FOUND);

    // Approved, under a grant without `ssh-keys`.
    let mut narrow = Grant::full(&echo_fixture::echo_manifest());
    narrow.capabilities.remove(&Capability::SshKeys);
    let info = state
        .plugins
        .grant(
            echo_fixture::ECHO_ID,
            GrantDecision::Grant(Box::new(narrow)),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.status, "approved");
    let (status, json) = ticket(&state).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert!(
        json["ticket"].as_str().is_some_and(|t| !t.is_empty()),
        "{json}"
    );

    // A new version requesting more than that grant: update_pending.
    let v2 = echo_fixture::echo_with(|m| m.version = "0.1.1".into());
    let info = echo_fixture::install(&state.plugins, &v2).await;
    assert_eq!(info.status, "update_pending");
    assert_eq!(ticket(&state).await.0, StatusCode::NOT_FOUND);

    // Accepting the difference approves it again; denying refuses.
    let info = state
        .plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.status, "approved");
    assert_eq!(ticket(&state).await.0, StatusCode::OK);
    state
        .plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::Deny)
        .await
        .unwrap();
    assert_eq!(ticket(&state).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn registry_install_rejects_missing_id() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    // `id` is validated before any registry fetch, so this is deterministic
    // and needs no network.
    let req = Request::builder()
        .method("POST")
        .uri("/api/plugins/registry/install")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({}).to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn repositories_add_list_remove() {
    let (state, token) = build_state().await;
    let app = router(state.clone());

    // Default seed is present.
    let req = Request::builder()
        .uri("/api/plugins/repositories")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app
        .clone()
        .with_state(state.clone())
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let repos = json["repositories"].as_array().unwrap();
    assert!(repos.iter().any(|r| r["label"] == "PeckBoard/plugins"));

    // Add by slug → resolves to the GitHub raw URL.
    let req = Request::builder()
        .method("POST")
        .uri("/api/plugins/repositories")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "repository": "octo/cat" }).to_string()))
        .unwrap();
    let res = app
        .clone()
        .with_state(state.clone())
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let url = json["repository"]["url"].as_str().unwrap().to_string();
    assert_eq!(
        url,
        "https://raw.githubusercontent.com/octo/cat/main/registry.json"
    );

    // Invalid input → 400.
    let req = Request::builder()
        .method("POST")
        .uri("/api/plugins/repositories")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "repository": "not a repo" }).to_string(),
        ))
        .unwrap();
    let res = app
        .clone()
        .with_state(state.clone())
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // Remove the added repo.
    let req = Request::builder()
        .method("DELETE")
        .uri("/api/plugins/repositories")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "url": url }).to_string()))
        .unwrap();
    let res = app
        .clone()
        .with_state(state.clone())
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Removing an unknown url → 404.
    let req = Request::builder()
        .method("DELETE")
        .uri("/api/plugins/repositories")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "url": "https://nope.example/r.json" }).to_string(),
        ))
        .unwrap();
    let res = app
        .clone()
        .with_state(state.clone())
        .oneshot(req)
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn install_unknown_repository_is_404() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    // A repository url that isn't configured → 404 before any network.
    let req = Request::builder()
        .method("POST")
        .uri("/api/plugins/registry/install")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({ "id": "api", "repository": "https://nope.example/r.json" }).to_string(),
        ))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn uninstall_unknown_plugin_is_404() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    // No WASM plugin named `ghost` is loaded, so DELETE 404s. (The full
    // load → uninstall round trip needs a real `.wasm` and is covered by the
    // Playwright e2e and the sibling plugin crate.)
    let req = Request::builder()
        .method("DELETE")
        .uri("/api/plugins/ghost")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn uninstall_rejects_unsafe_id() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    // An id outside `^[a-z0-9_-]+$` (here: a dot) is rejected before any
    // filesystem access → 400, not 404.
    let req = Request::builder()
        .method("DELETE")
        .uri("/api/plugins/a.b")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn uninstall_requires_auth() {
    let (state, _token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .method("DELETE")
        .uri("/api/plugins/api")
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn registry_endpoints_require_auth() {
    let (state, _token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins/registry")
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn grants_require_auth() {
    let (state, _token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .method("POST")
        .uri("/api/plugins/api/grants")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "decision": "grant" }).to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

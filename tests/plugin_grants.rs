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
        .body(Body::from(
            json!({ "decision": "grant", "sha256": "00".repeat(32) }).to_string(),
        ))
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

/// `POST /api/plugins/{echo}/grants` with `body`, bound to the reviewed
/// component `sha256`.
fn post_grants(token: &str, sha256: &str, mut body: Value) -> Request<Body> {
    body["sha256"] = json!(sha256);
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
    let sha = info.sha256.clone();
    let (status, json) = send(
        &state,
        post_grants(&token, &sha, json!({ "decision": "grant" })),
    )
    .await;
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
            &sha,
            json!({ "decision": "grant", "grant": { "capabilities": ["exec"], "exec_programs": ["rm"] } }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    assert!(json["error"].as_str().unwrap().contains("rm"), "{json}");
    assert_eq!(catalog_entry(&state, &token).await["status"], "approved");
    assert!(matches!(invoke_echo(&state.plugins).await, Some(Ok(_))));

    // The catalog reports the instance pool next to the call counters.
    let stats = catalog_entry(&state, &token).await["stats"].clone();
    assert!(stats["calls"].as_u64().unwrap() >= 2, "{stats}");
    assert!(stats["pool_size"].as_u64().unwrap() >= 1, "{stats}");
    assert!(stats["instances_created"].as_u64().unwrap() >= 1, "{stats}");
    assert!(
        stats["instances_live"].as_u64().unwrap() <= stats["pool_size"].as_u64().unwrap(),
        "{stats}"
    );
    assert_eq!(stats["instances_busy"], 0, "{stats}");
    assert!(stats["component_bytes"].as_u64().unwrap() > 0, "{stats}");
    assert!(stats.get("wasm_bytes").is_none(), "{stats}");

    // Deny stops it.
    let (status, json) = send(
        &state,
        post_grants(&token, &sha, json!({ "decision": "deny" })),
    )
    .await;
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

/// H2: the route binds a decision to the reviewed component: no `sha256`
/// is a 400, another component's is a 409 that names the installed one,
/// and neither changes anything.
#[tokio::test]
async fn grant_route_is_bound_to_the_reviewed_component() {
    let (state, token) = build_state().await;
    let info = echo_fixture::install(&state.plugins, &echo_fixture::echo_bytes()).await;

    let mut no_sha = post_grants(&token, "", json!({ "decision": "grant" }));
    *no_sha.body_mut() = Body::from(json!({ "decision": "grant" }).to_string());
    let (status, json) = send(&state, no_sha).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");
    assert!(json["error"].as_str().unwrap().contains("sha256"), "{json}");

    let (status, json) = send(
        &state,
        post_grants(&token, &"ab".repeat(32), json!({ "decision": "grant" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{json}");
    assert_eq!(json["changed"], true);
    assert_eq!(json["sha256"], info.sha256);
    assert_eq!(json["version"], info.version);
    assert_eq!(catalog_entry(&state, &token).await["status"], "pending");
    assert!(
        state
            .db
            .get_plugin_grant(echo_fixture::ECHO_ID)
            .await
            .unwrap()
            .is_none()
    );

    // The catalog's `sha256` is the one to send.
    let shown = catalog_entry(&state, &token).await["sha256"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, json) = send(
        &state,
        post_grants(&token, &shown, json!({ "decision": "grant" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["plugin"]["status"], "approved");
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

    // A new version of a grant holding broad items (`exec.any`, …):
    // update_pending (broad items are never carried over to new bytes).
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

/// A `plugin-ws` ticket is re-checked when redeemed (C1b): a ticket minted
/// while the plugin was approved is refused after a deny, after its auth
/// session is revoked, and when it names another user than the auth
/// session's; a valid one redeems once.
#[tokio::test]
async fn plugin_ws_ticket_is_rechecked_when_redeemed() {
    use peckboard::ws::plugin_ui::redeem_checked;
    let (state, _token) = build_state().await;
    echo_fixture::install(&state.plugins, &echo_fixture::echo_bytes()).await;
    let approve = || async {
        let info = state
            .plugins
            .grant(echo_fixture::ECHO_ID, GrantDecision::All)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(info.status, "approved");
    };
    approve().await;
    let mint = |user: &str| {
        state
            .plugin_ws_tickets
            .issue(echo_fixture::ECHO_ID, "as1", user)
            .unwrap()
    };

    // Valid: redeems once, with its scope.
    let t = mint("u1");
    let scope = redeem_checked(&state, &t).await.expect("valid ticket");
    assert_eq!(scope.plugin_id, echo_fixture::ECHO_ID);
    assert_eq!(scope.user_id, "u1");
    assert!(redeem_checked(&state, &t).await.is_none(), "single use");

    // Another user than the auth session's: refused.
    let t = mint("u2");
    assert!(redeem_checked(&state, &t).await.is_none(), "user mismatch");

    // Minted while approved, redeemed after a deny: refused.
    let t = mint("u1");
    state
        .plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::Deny)
        .await
        .unwrap();
    assert!(redeem_checked(&state, &t).await.is_none(), "denied plugin");

    // Approved again, but the auth session was revoked: refused.
    approve().await;
    let t = mint("u1");
    assert!(state.db.delete_auth_session("as1").await.unwrap());
    assert!(
        redeem_checked(&state, &t).await.is_none(),
        "revoked session"
    );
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
        "https://raw.githubusercontent.com/octo/cat/main/registry-v2.json"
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

// ── A7: update rules, catalog, audit, origin settings ────────────────────

async fn api(
    state: &Arc<AppState>,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let app = router(state.clone()).with_state(state.clone());
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = match body {
        Some(b) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let res = app.oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn entry_of(catalog: &Value, id: &str) -> Value {
    catalog["wasm_plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == id)
        .cloned()
        .unwrap_or_else(|| panic!("{id} in the catalog: {catalog}"))
}

/// Run one import through the fixture's `echo` tool.
async fn call_import(
    plugins: &PluginManager,
    iface: &str,
    func: &str,
    input: Value,
) -> anyhow::Result<Value> {
    plugins
        .invoke_mcp_tool(
            "echo",
            json!({ "op": "call", "iface": iface, "func": func, "input": input.to_string() }),
            json!({}),
        )
        .await
        .expect("fixture serves tool 'echo'")
}

/// The update rules. A new version asking for a capability the grant lacks
/// is `update_pending` (disabled, previous grant shown) until the operator
/// accepts it, also across a restart; one within the grant keeps running;
/// bytes changed outside an operator install load `pending`.
#[tokio::test]
async fn an_update_that_adds_a_capability_is_disabled_until_accepted() {
    let (state, token) = build_state().await;
    let data_dir = state.config.data_dir.clone();
    // v1 does not request `user-authority` (no import needs it).
    let v1 = echo_fixture::echo_with(|m| {
        m.capabilities.remove(&Capability::UserAuthority);
    });
    echo_fixture::install_granted(&state.plugins, &v1).await;
    let ok = state
        .plugins
        .invoke_mcp_tool("echo", json!({ "op": "echo", "v": 1 }), json!({}))
        .await;
    assert!(matches!(ok, Some(Ok(_))), "{ok:?}");

    // v2 adds `user-authority`: disabled until accepted.
    let v2 = echo_fixture::echo_with(|m| m.version = "0.2.0".into());
    let info = state
        .plugins
        .install(echo_fixture::ECHO_ID, &v2)
        .await
        .unwrap();
    assert_eq!(info.status, "update_pending");
    let (_, catalog) = api(&state, &token, "GET", "/api/plugins", None).await;
    let e = entry_of(&catalog, echo_fixture::ECHO_ID);
    assert_eq!(e["status"], "update_pending");
    assert_eq!(e["granted"], json!([]));
    assert!(
        e["request"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("user-authority"))
    );
    let previous = e["previous_grant"]["capabilities"].as_array().unwrap();
    assert!(!previous.contains(&json!("user-authority")), "{e}");
    assert!(previous.contains(&json!("store")), "{e}");
    // H2: the difference view compares with the previous REQUEST.
    let previous_request = e["previous_request"]["capabilities"].as_array().unwrap();
    assert!(!previous_request.contains(&json!("user-authority")), "{e}");
    assert!(previous_request.contains(&json!("store")), "{e}");
    assert!(e["previous_declarations"].is_object(), "{e}");
    assert!(
        state
            .plugins
            .invoke_mcp_tool("echo", json!({ "op": "echo" }), json!({}))
            .await
            .is_none(),
        "an update_pending plugin serves no tool"
    );

    // Still update_pending after a restart (an operator install).
    state.plugins.shutdown().await;
    let restarted = PluginManager::new(&data_dir, state.db.clone());
    restarted.load_all().await.unwrap();
    let info = restarted
        .wasm_plugins()
        .await
        .into_iter()
        .find(|p| p.name == echo_fixture::ECHO_ID)
        .unwrap();
    assert_eq!(info.status, "update_pending");
    assert!(info.previous_grant.is_some());

    // The operator accepts the difference: running again, with it.
    let info = restarted
        .grant(echo_fixture::ECHO_ID, GrantDecision::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.status, "approved");
    assert!(info.granted.contains(&"user-authority".to_string()));
    assert!(info.previous_grant.is_none());

    // A later version within the grant does not keep running silently here:
    // the grant holds broad items (`exec.any`, everything the fixture asks
    // for), which are never carried over to new bytes (L6).
    let v3 = echo_fixture::echo_with(|m| m.version = "0.3.0".into());
    let info = restarted.install(echo_fixture::ECHO_ID, &v3).await.unwrap();
    assert_eq!(info.status, "update_pending");
    assert!(
        info.previous_grant
            .as_ref()
            .is_some_and(|g| g.has(Capability::ExecAny))
    );
    restarted.shutdown().await;

    // Bytes changed outside an operator install: pending, whatever the grant.
    let mut tampered = v3.clone();
    tampered.extend_from_slice(&[0, 4, 3, b'p', b'a', b'd']);
    std::fs::write(
        data_dir.join("plugins/components/echo-fixture.wasm"),
        &tampered,
    )
    .unwrap();
    let rebooted = PluginManager::new(&data_dir, state.db.clone());
    rebooted.load_all().await.unwrap();
    let info = rebooted
        .wasm_plugins()
        .await
        .into_iter()
        .find(|p| p.name == echo_fixture::ECHO_ID)
        .unwrap();
    assert_eq!(info.status, "pending");
    rebooted.shutdown().await;
}

/// The catalog lists old-runtime files moved aside at boot as `legacy`, and
/// for a plugin that runs programs, what this system does not enforce.
#[tokio::test]
async fn the_catalog_lists_legacy_files_and_enforcement_gaps() {
    let (state, token) = build_state().await;
    let plugins_dir = state.config.data_dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    std::fs::write(plugins_dir.join("old-notes.wasm"), b"\0asm\x01\0\0\0").unwrap();
    state.plugins.load_all().await.unwrap();
    echo_fixture::install(&state.plugins, &echo_fixture::echo_bytes()).await;

    let (status, catalog) = api(&state, &token, "GET", "/api/plugins", None).await;
    assert_eq!(status, StatusCode::OK);
    let legacy = entry_of(&catalog, "old-notes");
    assert_eq!(legacy["status"], "legacy");
    assert!(plugins_dir.join("legacy/old-notes.wasm").is_file());

    let echo = entry_of(&catalog, echo_fixture::ECHO_ID);
    assert_eq!(echo["status"], "pending");
    assert_eq!(echo["embedded"], false);
    let enforcement = &echo["enforcement"];
    let e = peckboard::sandbox::plugin_exec::enforcement();
    assert_eq!(enforcement["sandbox"], e.sandbox, "{enforcement}");
    // The fixture requests `exec-network`: network parts do not count.
    let expected: Vec<Value> = e
        .not_enforced_for(true)
        .into_iter()
        .map(|p| serde_json::to_value(p).unwrap())
        .collect();
    let got: Vec<Value> = enforcement["not_enforced"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["part"].clone())
        .collect();
    assert_eq!(got, expected);
    // Accepted limits (sandbox review findings 11, 12) in plain words: the
    // process list always, the whole home directory with exec-home-read.
    let manifest =
        peckboard_plugin_runtime::manifest::read_manifest(&echo_fixture::echo_bytes()).unwrap();
    let home_read = manifest.requests(peckboard_plugin_runtime::manifest::Capability::ExecHomeRead);
    let limits: Vec<Value> = enforcement["limits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["limit"].clone())
        .collect();
    let mut want = vec![json!("process-list")];
    if home_read {
        want.push(json!("home-read"));
    }
    assert_eq!(limits, want, "{enforcement}");
    assert!(
        enforcement["limits"][0]["description"]
            .as_str()
            .unwrap()
            .contains("command line"),
        "{enforcement}"
    );
    assert_eq!(echo["declarations"]["mcp_tools"], json!(["echo"]));
    assert_eq!(echo["declarations"]["ui_popups"], false);
}

/// A denied call is written to `plugin_audit` (off the call path) and read
/// back through `GET /api/plugins/{id}/audit`, newest first, paged.
#[tokio::test]
async fn a_denied_call_is_audited_and_paged_by_the_audit_api() {
    let (state, token) = build_state().await;
    let wasm = echo_fixture::echo_bytes();
    echo_fixture::install(&state.plugins, &wasm).await;
    let mut grant = Grant::full(&echo_fixture::echo_manifest());
    grant.capabilities.remove(&Capability::Store);
    state
        .plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::Grant(Box::new(grant)))
        .await
        .unwrap()
        .unwrap();

    // Three different imports: identical denials are collapsed into one
    // record with a count (A13), distinct ones are each recorded.
    for func in ["store-put", "store-get", "store-delete"] {
        let r = call_import(
            &state.plugins,
            "store",
            func,
            json!({ "collection": "c", "key": "k", "value": {} }),
        )
        .await;
        assert!(r.is_err(), "store is not granted: {r:?}");
    }

    let uri = format!("/api/plugins/{}/audit", echo_fixture::ECHO_ID);
    let (status, page) = api(&state, &token, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let entries = page["entries"].as_array().unwrap();
    let denials: Vec<&Value> = entries
        .iter()
        .filter(|e| e["outcome"] == "denied" && e["capability"] == "store")
        .collect();
    assert_eq!(denials.len(), 3, "{page}");
    assert_eq!(denials[0]["capability"], "store");
    assert_eq!(denials[0]["hook"], "mcp.tool.invoke");
    assert!(
        denials[0]["detail"]
            .as_str()
            .unwrap()
            .contains("not granted")
    );
    assert!(
        entries
            .windows(2)
            .all(|w| w[0]["id"].as_i64() > w[1]["id"].as_i64())
    );

    // Paging and the outcome filter.
    let (_, first) = api(
        &state,
        &token,
        "GET",
        &format!("{uri}?limit=2&outcome=denied"),
        None,
    )
    .await;
    assert_eq!(first["entries"].as_array().unwrap().len(), 2);
    let before = first["next_before"].as_i64().expect("a next page");
    let (_, second) = api(
        &state,
        &token,
        "GET",
        &format!("{uri}?limit=2&outcome=denied&before={before}"),
        None,
    )
    .await;
    assert_eq!(second["entries"].as_array().unwrap().len(), 1);
    assert!(second["next_before"].is_null());

    let (status, _) = api(&state, &token, "GET", &format!("{uri}?outcome=maybe"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api(&state, &token, "GET", "/api/plugins/nope/audit", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A local HTTP server answering every request with 200 `{"ok":true}`.
async fn ok_server() -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"ok\":true}",
                    )
                    .await;
            });
        }
    });
    port
}

/// A plugin cannot move its network origin: its write to `base_url` (named
/// by its network grant) is refused and audited, and the next request to
/// the host it wanted is denied. The operator's change through the admin
/// settings API takes effect at once and is audited.
#[tokio::test]
async fn a_plugin_write_to_its_origin_setting_is_refused_and_the_new_host_stays_denied() {
    let (state, token) = build_state().await;
    let port_a = ok_server().await;
    let port_b = ok_server().await;
    // Network only through the origin in `base_url` (loopback allowed).
    let wasm = echo_fixture::echo_with(|m| {
        m.network.hosts.clear();
        m.network.lan = false;
    });
    echo_fixture::install_granted(&state.plugins, &wasm).await;
    let origin_a = format!("http://127.0.0.1:{port_a}");
    // Another origin: same host, another port (origins match on scheme,
    // host and port).
    let origin_b = format!("http://127.0.0.1:{port_b}");
    let settings_uri = format!("/api/plugins/{}/settings", echo_fixture::ECHO_ID);
    let (status, body) = api(
        &state,
        &token,
        "PUT",
        &settings_uri,
        Some(json!({ "updates": { "base_url": origin_a } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let get = |url: String| {
        let plugins = state.plugins.clone();
        async move {
            call_import(
                &plugins,
                "http",
                "http-request",
                json!({ "url": url, "method": "GET" }),
            )
            .await
        }
    };
    let r = get(format!("{origin_a}/x"))
        .await
        .expect("origin A allowed");
    assert_eq!(r["status"], 200, "{r}");

    // The plugin tries to point `base_url` at another host: refused.
    let w = call_import(
        &state.plugins,
        "settings",
        "set-plugin-setting",
        json!({ "key": "base_url", "value": origin_b }),
    )
    .await;
    assert!(w.is_err(), "origin write refused: {w:?}");
    let (_, stored) = api(&state, &token, "GET", &settings_uri, None).await;
    assert!(stored.to_string().contains(&origin_a), "{stored}");
    // …and the next request to that host is denied.
    assert!(get(format!("{origin_b}/x")).await.is_err());

    // The operator changes it: in force for the very next request.
    let (status, body) = api(
        &state,
        &token,
        "PUT",
        &settings_uri,
        Some(json!({ "updates": { "base_url": origin_b } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r = get(format!("{origin_b}/y"))
        .await
        .expect("origin B allowed");
    assert_eq!(r["status"], 200, "{r}");
    assert!(get(format!("{origin_a}/x")).await.is_err());

    let (_, page) = api(
        &state,
        &token,
        "GET",
        &format!("/api/plugins/{}/audit", echo_fixture::ECHO_ID),
        None,
    )
    .await;
    let entries = page["entries"].as_array().unwrap();
    let has = |pred: &dyn Fn(&Value) -> bool| entries.iter().any(pred);
    assert!(
        has(&|e| e["outcome"] == "denied"
            && e["import"] == "settings#set-plugin-setting"
            && e["detail"].as_str().unwrap().contains("admin settings API")),
        "{page}"
    );
    assert!(
        has(&|e| e["outcome"] == "denied" && e["import"] == "http#http-request"),
        "{page}"
    );
    assert!(
        has(&|e| e["outcome"] == "allowed" && e["import"] == "http#http-request"),
        "{page}"
    );
    assert!(
        has(&|e| e["hook"] == "operator"
            && e["import"] == "settings#admin-write"
            && e["detail"]
                .as_str()
                .unwrap()
                .contains(&format!("origin setting 'base_url' set to {origin_b}"))),
        "{page}"
    );
}

/// A10 item 1: a network grant from a list setting. The origins the
/// operator lists in `printers` (a `string_list`) are allowed, others are
/// not; the plugin cannot change the list (refused, audited); the
/// operator's change takes effect at once and is audited.
#[tokio::test]
async fn origins_listed_in_a_list_setting_are_granted_and_operator_only() {
    let (state, token) = build_state().await;
    let port_a = ok_server().await;
    let port_b = ok_server().await;
    let wasm = echo_fixture::echo_with(|m| {
        m.network.hosts.clear();
        m.network.lan = false;
        m.settings.push(
            serde_json::from_value::<peckboard_plugin_runtime::manifest::manifest::SettingDef>(
                json!({ "id": "printers", "type": "string_list" }),
            )
            .unwrap(),
        );
        m.network.origin_list_settings.push("printers".into());
    });
    echo_fixture::install_granted(&state.plugins, &wasm).await;
    let origin_a = format!("http://127.0.0.1:{port_a}");
    let origin_b = format!("http://127.0.0.1:{port_b}");
    let settings_uri = format!("/api/plugins/{}/settings", echo_fixture::ECHO_ID);
    let (status, body) = api(
        &state,
        &token,
        "PUT",
        &settings_uri,
        Some(json!({ "updates": { "printers": [origin_a] } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let get = |url: String| {
        let plugins = state.plugins.clone();
        async move {
            call_import(
                &plugins,
                "http",
                "http-request",
                json!({ "url": url, "method": "GET" }),
            )
            .await
        }
    };
    let r = get(format!("{origin_a}/x")).await.expect("listed origin");
    assert_eq!(r["status"], 200, "{r}");
    let denied = get(format!("{origin_b}/x")).await;
    assert!(
        format!("{denied:?}").contains("not in the network grant"),
        "{denied:?}"
    );

    let w = call_import(
        &state.plugins,
        "settings",
        "set-plugin-setting",
        json!({ "key": "printers", "value": [origin_a, origin_b] }),
    )
    .await;
    assert!(
        format!("{w:?}").contains("admin settings API"),
        "list write refused: {w:?}"
    );
    assert!(get(format!("{origin_b}/x")).await.is_err());

    let (status, body) = api(
        &state,
        &token,
        "PUT",
        &settings_uri,
        Some(json!({ "updates": { "printers": [origin_a, origin_b] } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let r = get(format!("{origin_b}/y"))
        .await
        .expect("operator added it");
    assert_eq!(r["status"], 200, "{r}");

    let (_, page) = api(
        &state,
        &token,
        "GET",
        &format!("/api/plugins/{}/audit", echo_fixture::ECHO_ID),
        None,
    )
    .await;
    let entries = page["entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| e["outcome"] == "denied"
            && e["import"] == "settings#set-plugin-setting"
            && e["detail"].as_str().unwrap().contains("printers")),
        "{page}"
    );
    assert!(
        entries.iter().any(|e| e["import"] == "settings#admin-write"
            && e["detail"]
                .as_str()
                .unwrap()
                .contains("origin setting 'printers' set to")),
        "{page}"
    );
}

/// The operator's two limits (Settings → Plugins): by default every plugin
/// handles at least 5 calls at once and gives a call at least 120 s; the
/// operator may set either above or below what the plugin asks for through
/// `PUT /api/plugins/{id}/limits`, the pool restarts with the new size, the
/// values are reported in `GET /api/plugins`, and `null` goes back to the
/// default. A value out of range is refused and changes nothing.
#[tokio::test]
async fn the_operator_sets_calls_at_once_and_the_call_time_limit() {
    let (state, token) = build_state().await;
    let info = echo_fixture::install(&state.plugins, &echo_fixture::echo_bytes()).await;
    let uri = format!("/api/plugins/{}/limits", echo_fixture::ECHO_ID);

    // Not allowed yet: nothing runs, so there is nothing to limit.
    let (status, json) = api(
        &state,
        &token,
        "PUT",
        &uri,
        Some(json!({ "calls_at_once": 8, "call_deadline_secs": null })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{json}");

    let (status, json) = send(
        &state,
        post_grants(&token, &info.sha256, json!({ "decision": "grant" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    let limits = catalog_entry(&state, &token).await["limits"].clone();
    let asked = limits["plugin_calls_at_once"].as_u64().unwrap();
    let asked_secs = limits["plugin_call_deadline_secs"].as_u64().unwrap();
    assert_eq!(limits["calls_at_once"], json!(asked.max(5)), "{limits}");
    assert_eq!(limits["call_deadline_secs"], json!(asked_secs.max(120)));
    assert_eq!(limits["set_calls_at_once"], Value::Null);
    assert_eq!(
        state.plugins.pool_size(echo_fixture::ECHO_ID),
        Some(asked.max(5) as usize)
    );

    // Above what the plugin asks for, and a shorter time limit.
    let (status, json) = api(
        &state,
        &token,
        "PUT",
        &uri,
        Some(json!({ "calls_at_once": 8, "call_deadline_secs": 45 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["plugin"]["status"], "approved");
    assert_eq!(json["plugin"]["limits"]["calls_at_once"], 8);
    assert_eq!(json["plugin"]["limits"]["call_deadline_secs"], 45);
    assert_eq!(json["plugin"]["limits"]["set_calls_at_once"], 8);
    assert_eq!(state.plugins.pool_size(echo_fixture::ECHO_ID), Some(8));
    assert!(
        invoke_echo(&state.plugins)
            .await
            .expect("still serves its tool")
            .is_ok(),
        "the plugin keeps its grant"
    );
    // Stored with the grant, so it survives a restart and an update.
    let row = state
        .db
        .get_plugin_grant(echo_fixture::ECHO_ID)
        .await
        .unwrap()
        .unwrap();
    assert!(
        row.grant_json.contains("\"concurrency\":8"),
        "{}",
        row.grant_json
    );
    assert!(
        row.grant_json.contains("\"deadline_secs\":45"),
        "{}",
        row.grant_json
    );

    // Out of range: refused, nothing changes.
    for bad in [
        json!({ "calls_at_once": 0, "call_deadline_secs": null }),
        json!({ "calls_at_once": 17, "call_deadline_secs": null }),
        json!({ "calls_at_once": null, "call_deadline_secs": 611 }),
    ] {
        let (status, json) = api(&state, &token, "PUT", &uri, Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} -> {json}");
    }
    assert_eq!(state.plugins.pool_size(echo_fixture::ECHO_ID), Some(8));

    // Back to the default.
    let (status, json) = api(
        &state,
        &token,
        "PUT",
        &uri,
        Some(json!({ "calls_at_once": null, "call_deadline_secs": null })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["plugin"]["limits"]["set_calls_at_once"], Value::Null);
    assert_eq!(
        json["plugin"]["limits"]["calls_at_once"],
        json!(asked.max(5))
    );
    assert_eq!(
        state.plugins.pool_size(echo_fixture::ECHO_ID),
        Some(asked.max(5) as usize)
    );
}

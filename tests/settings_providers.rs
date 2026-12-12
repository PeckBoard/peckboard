//! Tests for per-provider hidden-flag settings endpoints and catalog filtering.
//!
//! Covers:
//! - GET /api/settings/providers — default: all visible
//! - PUT /api/settings/providers/{id} — unknown id → 404; round-trip
//! - GET /api/models — hidden providers filtered from providers + models arrays
//! - registry.list_providers() — unaffected by the hidden flag

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use peckboard::auth::rate_limit::RateLimiter;
use peckboard::auth::token::{create_token, generate_jwt_secret, hash_token};
use peckboard::config::Config;
use peckboard::db::Db;
use peckboard::db::models::{NewAuthSession, NewUser};
use peckboard::plugin::builtin::BuiltinPluginRegistry;
use peckboard::plugin::manager::PluginManager;
use peckboard::provider::manager::SessionManager;
use peckboard::provider::registry::{ProviderInfo, ProviderRegistry};
use peckboard::provider::stream::ModelInfo;
use peckboard::provider::test_double::NoopProvider;
use peckboard::routes::misc::router as misc_router;
use peckboard::routes::settings::router as settings_router;
use peckboard::service::mcp_server::McpTokenRegistry;
use peckboard::service::push::PushService;
use peckboard::state::AppState;
use peckboard::ws::broadcaster::Broadcaster;
use serde_json::Value;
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

    provider_registry
        .register(
            Arc::new(NoopProvider::new()),
            ProviderInfo {
                id: "mock".into(),
                display_name: "Mock".into(),
                models: vec![ModelInfo {
                    id: "happy-path".into(),
                    display_name: "Happy Path".into(),
                    capabilities: vec![],
                    tier: 0,
                }],
                effort_levels: vec![],
                capabilities: Default::default(),
            },
        )
        .await;

    let session_manager = SessionManager::new(provider_registry.clone());
    let push_service = PushService::new(&config.data_dir);

    let now_secs = 1_000_000i64;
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
        created_at: now_secs,
        expires_at: now_secs + 7 * 24 * 60 * 60,
        user_agent: None,
        ip_address: None,
    })
    .await
    .unwrap();

    let state = Arc::new(AppState {
        folder_watch: peckboard::service::folder_files::watch::FolderWatch::new(),
        background: Default::default(),
        plugin_ws_tickets: Default::default(),
        device_registry: Default::default(),
        env_unlock: Arc::new(peckboard::service::env_vars::EnvUnlockRegistry::new()),
        config,
        db,
        plugins,
        builtin_plugins: Arc::new(BuiltinPluginRegistry::new()),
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

fn make_router(state: Arc<AppState>) -> axum::Router {
    settings_router(state.clone())
        .merge(misc_router(state.clone()))
        .with_state(state)
}

async fn get_json(state: Arc<AppState>, token: &str, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = make_router(state).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn put_json(state: Arc<AppState>, token: &str, uri: &str, body: Value) -> StatusCode {
    let req = Request::builder()
        .method(Method::PUT)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = make_router(state).oneshot(req).await.unwrap();
    resp.status()
}

#[tokio::test]
async fn providers_list_default_all_visible() {
    let (state, token) = build_state().await;
    let (status, body) = get_json(state, &token, "/api/settings/providers").await;
    assert_eq!(status, StatusCode::OK);
    let providers = body["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["id"], "mock");
    assert_eq!(providers[0]["hidden"], false);
}

#[tokio::test]
async fn providers_put_unknown_id_returns_404() {
    let (state, token) = build_state().await;
    let status = put_json(
        state,
        &token,
        "/api/settings/providers/nonexistent",
        serde_json::json!({ "hidden": true }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn providers_put_hidden_round_trips() {
    let (state, token) = build_state().await;

    // Hide.
    let st = put_json(
        state.clone(),
        &token,
        "/api/settings/providers/mock",
        serde_json::json!({ "hidden": true }),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (_, body) = get_json(state.clone(), &token, "/api/settings/providers").await;
    let p = &body["providers"].as_array().unwrap()[0];
    assert_eq!(p["id"], "mock");
    assert_eq!(p["hidden"], true, "provider should be hidden after PUT");

    // Un-hide.
    let st2 = put_json(
        state.clone(),
        &token,
        "/api/settings/providers/mock",
        serde_json::json!({ "hidden": false }),
    )
    .await;
    assert_eq!(st2, StatusCode::NO_CONTENT);

    let (_, body2) = get_json(state, &token, "/api/settings/providers").await;
    let p2 = &body2["providers"].as_array().unwrap()[0];
    assert_eq!(
        p2["hidden"], false,
        "provider should be visible again after un-hiding"
    );
}

#[tokio::test]
async fn hidden_provider_filtered_from_models_not_from_registry() {
    let (state, token) = build_state().await;

    // Before: mock present in /api/models.
    let (_, before) = get_json(state.clone(), &token, "/api/models").await;
    assert!(
        before["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "mock"),
        "mock should appear in /api/models before hiding"
    );
    assert!(
        before["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"].as_str().unwrap_or("").starts_with("mock:")),
        "mock models should appear in /api/models before hiding"
    );

    // Hide mock.
    let st = put_json(
        state.clone(),
        &token,
        "/api/settings/providers/mock",
        serde_json::json!({ "hidden": true }),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // After: mock absent from /api/models.
    let (_, after) = get_json(state.clone(), &token, "/api/models").await;
    assert!(
        !after["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "mock"),
        "mock should be absent from /api/models providers after hiding"
    );
    assert!(
        !after["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"].as_str().unwrap_or("").starts_with("mock:")),
        "mock models should be absent from /api/models after hiding"
    );

    // Registry unaffected.
    let registry_list = state.provider_registry.list_providers().await;
    assert!(
        registry_list.iter().any(|p| p.id == "mock"),
        "registry.list_providers() must still contain mock regardless of hidden flag"
    );
}

#[tokio::test]
async fn provider_tiers_round_trip_validate_and_reach_the_catalog() {
    let (state, token) = build_state().await;
    let uri = "/api/settings/provider-tiers/mock";
    let body = |tier: i32, models: &[&str]| serde_json::json!({ "tiers": [{ "tier": tier, "models": models }] });

    let (status, view) = get_json(state.clone(), &token, uri).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["tiers"].as_array().unwrap().len(), 4);
    assert_eq!(view["catalog"][0]["id"], "happy-path");
    assert_eq!(view["catalog"][0]["default_tier"], 0);

    // Bad input is refused and changes nothing.
    let st = put_json(state.clone(), &token, uri, body(9, &["happy-path"])).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let st = put_json(
        state.clone(),
        &token,
        "/api/settings/provider-tiers/nonexistent",
        body(1, &["happy-path"]),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let st = put_json(state.clone(), &token, uri, body(3, &["happy-path"])).await;
    assert_eq!(st, StatusCode::OK);
    let (_, models) = get_json(state.clone(), &token, "/api/models").await;
    assert_eq!(models["models"][0]["tier"], 3);
    // Survives a restart: what boot would load matches what was saved.
    let loaded = peckboard::provider::tiers::load(&state.db).await;
    assert_eq!(loaded["mock"].models_in(3), ["happy-path".to_string()]);
    // The settings view keeps the provider's own tier as the default.
    let (_, view) = get_json(state.clone(), &token, uri).await;
    assert_eq!(view["catalog"][0]["default_tier"], 0);
    assert_eq!(view["tiers"][2]["models"][0], "happy-path");

    // No models at all resets to the catalog's own tiers.
    let st = put_json(
        state.clone(),
        &token,
        uri,
        serde_json::json!({ "tiers": [] }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, models) = get_json(state.clone(), &token, "/api/models").await;
    assert_eq!(models["models"][0]["tier"], 0);
    assert!(
        peckboard::provider::tiers::load(&state.db)
            .await
            .get("mock")
            .is_none()
    );
}

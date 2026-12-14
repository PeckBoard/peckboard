//! A11 (branch review 2, M3 and M4): the plugin audit log stays bounded and
//! free of secrets. A plugin repeating one refused call gets one counted
//! row; an operator's setting change is written before the settings request
//! is answered, with the origin as `scheme://host:port/path` only.

#[path = "common/echo_fixture.rs"]
mod echo_fixture;

use std::sync::Arc;
use std::time::Duration;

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
use peckboard_plugin_runtime::guard::DENIAL_WINDOW;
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
        session_manager: SessionManager::new(provider_registry.clone()),
        push_service: PushService::new(&config.data_dir),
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
        repeating_task_manager: peckboard::repeating::RepeatingTaskManager::new(),
        run_auditor: peckboard::repeating::RunAuditor::new(),
        mcp_tokens: McpTokenRegistry::new(),
        remote_access: peckboard::service::remote_access::RemoteAccess::inert(),
        terminals: peckboard::terminal::TerminalManager::inert(),
        folder_watch: peckboard::service::folder_files::watch::FolderWatch::new(),
        tls: Arc::new(peckboard::state::TlsState::new()),
    });
    std::mem::forget(tmp);
    (state, token)
}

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

/// M4: a plugin repeating one refused call, across the guard's denial
/// windows, gets ONE audit row whose `count` covers every attempt and whose
/// `last_at_ms` moves on; the audit API returns both fields.
#[tokio::test]
async fn a_repeated_denial_is_one_counted_row_in_the_audit_api() {
    let (state, token) = build_state().await;
    echo_fixture::install(&state.plugins, &echo_fixture::echo_bytes()).await;
    let mut grant = Grant::full(&echo_fixture::echo_manifest());
    grant.capabilities.remove(&Capability::Store);
    state
        .plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::Grant(Box::new(grant)))
        .await
        .unwrap()
        .unwrap();
    let put = || {
        call_import(
            &state.plugins,
            "store",
            "store-put",
            json!({ "collection": "c", "key": "k", "value": {} }),
        )
    };
    for _ in 0..50 {
        assert!(put().await.is_err());
    }
    // The next attempt after the guard's window ends writes the window's
    // summary (49 repeats) and is itself recorded: all fold into one row.
    tokio::time::sleep(DENIAL_WINDOW + Duration::from_millis(200)).await;
    assert!(put().await.is_err());

    let uri = format!(
        "/api/plugins/{}/audit?outcome=denied",
        echo_fixture::ECHO_ID
    );
    let (status, page) = api(&state, &token, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let rows: Vec<&Value> = page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["import"] == "store#store-put")
        .collect();
    assert_eq!(rows.len(), 1, "{page}");
    assert_eq!(rows[0]["count"], 51, "{page}");
    assert!(
        rows[0]["last_at_ms"].as_i64().unwrap() > rows[0]["at_ms"].as_i64().unwrap(),
        "{page}"
    );
    assert!(!rows[0]["detail"].as_str().unwrap().contains("repeated"));
}

/// M3 + M4 (c): the operator's write to an origin setting is in
/// `plugin_audit` when the settings request returns (no flush), and records
/// the origin without user information, query string or fragment.
#[tokio::test]
async fn an_origin_setting_change_is_audited_before_the_reply_without_secrets() {
    let (state, token) = build_state().await;
    let wasm = echo_fixture::echo_with(|m| {
        m.network.hosts.clear();
        m.network.lan = false;
    });
    echo_fixture::install_granted(&state.plugins, &wasm).await;
    let (status, body) = api(
        &state,
        &token,
        "PUT",
        &format!("/api/plugins/{}/settings", echo_fixture::ECHO_ID),
        Some(json!({ "updates": {
            "base_url": "http://admin:SECRET@127.0.0.1:9/api?key=SECRET#SECRET"
        } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Straight from the table: no flush of the audit writer.
    let rows = state
        .db
        .list_plugin_audit(echo_fixture::ECHO_ID, None, None, 50)
        .await
        .unwrap();
    let op = rows
        .iter()
        .find(|r| r.hook == "operator")
        .unwrap_or_else(|| panic!("operator row written before the reply: {rows:?}"));
    assert_eq!(
        op.detail,
        "origin setting 'base_url' set to http://127.0.0.1:9/api by operator u1"
    );
    assert!(
        rows.iter().all(|r| !r.detail.contains("SECRET")),
        "{rows:?}"
    );
}

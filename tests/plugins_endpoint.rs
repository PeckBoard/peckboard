//! HTTP-level test for `GET /api/plugins`.
//!
//! Locks in the wire shape the Settings page consumes — id, display name,
//! permissions array, status enum — and asserts crate plugins registered by
//! `plugin::crates::register_all` show up with the permissions they declared.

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

use peckboard::plugin::manager::PluginManager;
use peckboard::provider::manager::SessionManager;
use peckboard::provider::registry::ProviderRegistry;
use peckboard::routes::plugins::router;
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
    let builtin_plugins = Arc::new(BuiltinPluginRegistry::new());
    let installed = peckboard::plugin::crates::all_ids();
    peckboard::plugin::crates::write_installed(&db, &installed).await;
    peckboard::plugin::crates::register_all(
        &builtin_plugins,
        provider_registry.clone(),
        &db,
        plugins.clone(),
        &installed,
    )
    .await;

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
        folder_watch: peckboard::service::folder_files::watch::FolderWatch::new(),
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
        tls: Arc::new(peckboard::state::TlsState::new()),
    });
    std::mem::forget(tmp);
    (state, token)
}

#[tokio::test]
async fn list_plugins_lists_crate_catalog() {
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
    let plugins = json["plugins"].as_array().expect("plugins array");
    let ids: Vec<&str> = plugins.iter().filter_map(|p| p["id"].as_str()).collect();
    for id in peckboard::plugin::crates::CRATE_PLUGIN_IDS {
        assert!(ids.contains(id), "missing crate plugin {id} in {ids:?}");
    }
    let claude = plugins
        .iter()
        .find(|p| p["id"] == "claude")
        .expect("claude crate plugin");
    assert_eq!(claude["built_in"], true);
    assert_eq!(claude["display_name"], "Claude");

    // The catalog also carries the plugin-contributed UI panels (from
    // loaded WASM plugins). None are loaded here, so the field is present
    // and empty — the UI relies on it always being an array.
    let panels = json["ui_panels"]
        .as_array()
        .expect("ui_panels array present in catalog");
    assert!(panels.is_empty(), "no WASM plugins loaded; got {panels:?}");
}

/// A crate plugin uninstalls (provider unregisters, row leaves the catalog)
/// and reinstalls through the registry install route (reactivates) — no
/// download either way, and a second uninstall of the same id 404s.
#[tokio::test]
async fn crate_plugin_uninstall_and_reinstall_round_trip() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    assert!(state.provider_registry.get_info("kimi").await.is_some());

    let req = Request::builder()
        .method("DELETE")
        .uri("/api/plugins/kimi")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        state.provider_registry.get_info("kimi").await.is_none(),
        "uninstall must unregister the provider"
    );

    let req = Request::builder()
        .uri("/api/plugins")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let ids: Vec<&str> = json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(
        !ids.contains(&"kimi"),
        "uninstalled crate plugin must leave the catalog: {ids:?}"
    );

    // Double-uninstall: not installed → 404.
    let req = Request::builder()
        .method("DELETE")
        .uri("/api/plugins/kimi")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // Reinstall through the registry route: no repository, no download.
    let req = Request::builder()
        .method("POST")
        .uri("/api/plugins/registry/install")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"id":"kimi"}"#))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        state.provider_registry.get_info("kimi").await.is_some(),
        "reinstall must re-register the provider"
    );
}
#[tokio::test]
async fn list_plugins_requires_auth() {
    let (state, _token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins")
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

/// Ollama settings schema comes from the crate plugin's manifest.
#[tokio::test]
async fn list_plugins_includes_ollama_settings_schema() {
    let (state, token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins/ollama/settings")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let fields = json["schema"]["fields"]
        .as_array()
        .expect("settings schema fields");
    let keys: Vec<&str> = fields.iter().map(|f| f["key"].as_str().unwrap()).collect();
    assert!(keys.contains(&"base_url"));
    assert!(keys.contains(&"default_model"));
    assert!(keys.contains(&"additional_headers"));

    let headers = fields
        .iter()
        .find(|f| f["key"] == "additional_headers")
        .unwrap();
    assert_eq!(headers["type"], "key_value_list");
    assert_eq!(headers["secret_values"], true);
}
#[tokio::test]
async fn put_settings_round_trips_and_masks_secret_values() {
    let (state, token) = build_state().await;
    state.plugins.load_all().await.unwrap();
    let app = router(state.clone()).with_state(state.clone());

    // Save a base URL change AND an additional Authorization header.
    let put_req = Request::builder()
        .uri("/api/plugins/ollama/settings")
        .method("PUT")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "updates": {
                    "base_url": "https://ollama.example.com",
                    "additional_headers": [
                        {"key": "Authorization", "value": "Bearer SECRET_TOKEN"},
                        {"key": "X-Tenant", "value": "team-a"}
                    ]
                }
            })
            .to_string(),
        ))
        .unwrap();
    let put_res = app.clone().oneshot(put_req).await.unwrap();
    assert_eq!(put_res.status(), StatusCode::OK);
    let put_body = axum::body::to_bytes(put_res.into_body(), usize::MAX)
        .await
        .unwrap();
    let put_json: Value = serde_json::from_slice(&put_body).unwrap();
    let put_settings = put_json["settings"].as_array().unwrap();
    let base_url = put_settings
        .iter()
        .find(|s| s["key"] == "base_url")
        .unwrap();
    assert_eq!(base_url["value"], "https://ollama.example.com");
    let headers = put_settings
        .iter()
        .find(|s| s["key"] == "additional_headers")
        .unwrap();
    // The wire payload must mask the secret values — keys are visible
    // but values are gone. This is the only thing standing between a
    // browser session and a leaked Authorization header.
    assert_eq!(headers["masked"], true);
    let entries = headers["value"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["key"], "Authorization");
    assert!(entries[0]["value"].is_null());

    // GET returns the same masked shape on a fresh request.
    let get_req = Request::builder()
        .uri("/api/plugins/ollama/settings")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let get_res = app.oneshot(get_req).await.unwrap();
    assert_eq!(get_res.status(), StatusCode::OK);
    let get_body = axum::body::to_bytes(get_res.into_body(), usize::MAX)
        .await
        .unwrap();
    let get_json: Value = serde_json::from_slice(&get_body).unwrap();
    let get_headers = get_json["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "additional_headers")
        .unwrap();
    let entries = get_headers["value"].as_array().unwrap();
    assert!(
        entries[0]["value"].is_null(),
        "secret value must stay masked on GET"
    );
    assert_eq!(entries[0]["key"], "Authorization");

    // Bonus: the raw DB row holds the real value — proves the masking
    // is purely a wire-format concern and the provider can still read
    // the secret at request time.
    let raw = state.db.list_plugin_settings("ollama").await.unwrap();
    let raw_headers = raw.get("additional_headers").unwrap();
    let raw_arr = raw_headers.as_array().unwrap();
    assert_eq!(raw_arr[0]["value"], "Bearer SECRET_TOKEN");
}

/// A component plugin's manifest-declared settings ride the exact same routes
/// as a built-in plugin's: schema from the manifest (hidden settings left
/// out), values validated + stored in `plugin_settings`, secrets masked on
/// the wire. The plugin is only installed (pending): settings are the
/// operator's to fill before granting.
#[tokio::test]
async fn component_plugin_settings_round_trip_via_routes() {
    let (state, token) = build_state().await;
    let info = echo_fixture::install(&state.plugins, &echo_fixture::echo_bytes()).await;
    assert_eq!(info.status, "pending");
    let app = router(state.clone()).with_state(state.clone());
    let uri = format!("/api/plugins/{}/settings", echo_fixture::ECHO_ID);

    // GET: the manifest-declared schema, no values yet. `state` is hidden.
    let req = Request::builder()
        .uri(&uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let fields = json["schema"]["fields"].as_array().unwrap();
    let keys: Vec<&str> = fields.iter().filter_map(|f| f["key"].as_str()).collect();
    assert_eq!(
        keys,
        ["api_key", "base_url", "note", "label"],
        "schema: {json}"
    );
    assert_eq!(fields[0]["secret"], true);
    assert_eq!(fields[1]["type"], "url");

    // PUT url + secret; the secret comes back masked but is stored raw.
    let req = Request::builder()
        .uri(&uri)
        .method("PUT")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "updates": {
                    "base_url": "http://192.168.1.10:81",
                    "api_key": "fixture_super_secret_key"
                }
            })
            .to_string(),
        ))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let settings = json["settings"].as_array().unwrap();
    let base_url = settings.iter().find(|s| s["key"] == "base_url").unwrap();
    assert_eq!(base_url["value"], "http://192.168.1.10:81");
    let api_key = settings.iter().find(|s| s["key"] == "api_key").unwrap();
    assert_eq!(api_key["masked"], true);
    assert!(
        api_key["value"].is_null(),
        "secret must not echo: {api_key}"
    );
    assert_eq!(api_key["has_value"], true);

    // A bad URL is rejected by the shared validator.
    let req = Request::builder()
        .uri(&uri)
        .method("PUT")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({ "updates": { "base_url": "file:///etc/passwd" } }).to_string(),
        ))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // The stored row holds the raw key, which is what the plugin's
    // `get-plugin-setting` reads once it is granted `secrets`.
    let raw = state
        .db
        .list_plugin_settings(echo_fixture::ECHO_ID)
        .await
        .unwrap();
    assert_eq!(raw.get("api_key").unwrap(), "fixture_super_secret_key");
}
#[tokio::test]
async fn put_settings_rejects_invalid_url() {
    let (state, token) = build_state().await;
    state.plugins.load_all().await.unwrap();
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins/ollama/settings")
        .method("PUT")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "updates": { "base_url": "file:///etc/passwd" }
            })
            .to_string(),
        ))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["field"], "base_url");
}

#[tokio::test]
async fn put_settings_rejects_header_with_crlf() {
    let (state, token) = build_state().await;
    state.plugins.load_all().await.unwrap();
    let app = router(state.clone()).with_state(state.clone());

    // CRLF in a header value is the classic response-splitting vector;
    // the validator must drop it before the value ever hits reqwest.
    let req = Request::builder()
        .uri("/api/plugins/ollama/settings")
        .method("PUT")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "updates": {
                    "additional_headers": [
                        {"key": "X-Smuggle", "value": "ok\r\nInjected: yes"}
                    ]
                }
            })
            .to_string(),
        ))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn put_settings_rejects_unknown_field() {
    let (state, token) = build_state().await;
    state.plugins.load_all().await.unwrap();
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins/ollama/settings")
        .method("PUT")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({ "updates": { "not_a_field": "x" } }).to_string(),
        ))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn put_settings_requires_auth() {
    let (state, _token) = build_state().await;
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins/ollama/settings")
        .method("PUT")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"updates":{}}"#))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

// ── Plugin upgrade / compatibility ────────────────────────────────────

/// A stub registry server: replies to any request with `body` and loops so a
/// fresh connection per fetch is fine. Returns its `registry-v2.json` URL.
async fn spawn_stub_registry(body: &'static str) -> String {
    spawn_stub_registry_at(body, "registry-v2.json").await
}

async fn spawn_stub_registry_at(body: &'static str, file: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 2048];
            // Drain the request line/headers (a GET has no body).
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    format!("http://{addr}/{file}")
}

/// Registry index with one entry that needs a far-future Peckboard
/// (`min_peckboard: 99.0.0` → incompatible) and one with no floor (compatible).
const STUB_INDEX: &str = r#"{
  "schema_version": 2,
  "plugins": [
    {"id":"futuristic","name":"Futuristic","description":"needs a newer host",
     "author":"a","version":"9.9.9","hooks":["mcp.tool.invoke"],
     "url":"https://example.invalid/futuristic.wasm","sha256":"00","min_peckboard":"99.0.0"},
    {"id":"compatible","name":"Compatible","description":"works anywhere",
     "author":"a","version":"1.0.0","hooks":["mcp.tool.invoke"],
     "url":"https://example.invalid/compatible.wasm","sha256":"00"}
  ]
}"#;

#[tokio::test]
async fn registry_endpoint_reports_compatibility_and_version() {
    let (state, token) = build_state().await;
    let url = spawn_stub_registry(STUB_INDEX).await;
    state.db.add_plugin_repository(&url, "stub").await.unwrap();
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins/registry")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    // The running Peckboard version is surfaced so the UI can show "needs …".
    assert!(
        json["peckboard_version"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        "peckboard_version present: {json}"
    );

    let plugins = json["plugins"].as_array().expect("plugins array");
    let by_id = |id: &str| plugins.iter().find(|p| p["id"] == id).cloned().unwrap();

    let fut = by_id("futuristic");
    assert_eq!(fut["compatible"], false, "99.0.0 floor → incompatible");
    assert_eq!(fut["installed"], false);
    assert_eq!(
        fut["upgrade_available"], false,
        "not installed → no upgrade"
    );
    assert_eq!(fut["min_peckboard"], "99.0.0");

    let compat = by_id("compatible");
    assert_eq!(compat["compatible"], true, "no floor → compatible");
    assert!(compat["min_peckboard"].is_null());
}

/// Registry index with one MCP server template carrying `oauth` and
/// `url_options` — the fields the settings editor needs verbatim.
const STUB_MCP_INDEX: &str = r#"{
  "schema_version": 2,
  "mcp_servers": [
    {"id":"datadog","name":"Datadog","description":"d","transport":"http",
     "url":"https://mcp.datadoghq.com/v1/mcp",
     "url_options":[{"label":"US1","url":"https://mcp.datadoghq.com/v1/mcp"},
                    {"label":"EU","url":"https://mcp.datadoghq.eu/v1/mcp"}],
     "oauth":{"scopes":"openid"},
     "tags":["observability"]}
  ]
}"#;

/// Regression: the registry route assembles its JSON by hand, and once
/// dropped `oauth`/`url_options` — the editor then showed no Region
/// dropdown and no OAuth sign-in for registry-added servers.
#[tokio::test]
async fn registry_endpoint_carries_mcp_oauth_and_url_options() {
    let (state, token) = build_state().await;
    let url = spawn_stub_registry(STUB_MCP_INDEX).await;
    state.db.add_plugin_repository(&url, "stub").await.unwrap();
    let app = router(state.clone()).with_state(state.clone());

    let req = Request::builder()
        .uri("/api/plugins/registry")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();

    let servers = json["mcp_servers"].as_array().expect("mcp_servers array");
    let dd = servers
        .iter()
        .find(|s| s["id"] == "datadog")
        .expect("datadog entry");
    let opts = dd["url_options"].as_array().expect("url_options array");
    assert_eq!(opts.len(), 2);
    assert_eq!(opts[1]["label"], "EU");
    assert_eq!(opts[1]["url"], "https://mcp.datadoghq.eu/v1/mcp");
    assert_eq!(
        dd["oauth"]["scopes"], "openid",
        "oauth carried through: {dd}"
    );
}

#[tokio::test]
async fn install_refuses_incompatible_but_passes_compatible_gate() {
    let (state, token) = build_state().await;
    let url = spawn_stub_registry(STUB_INDEX).await;
    state.db.add_plugin_repository(&url, "stub").await.unwrap();

    // Incompatible (min_peckboard 99.0.0) → refused at the compatibility gate,
    // before any download, with 409 Conflict.
    let app = router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .uri("/api/plugins/registry/install")
        .method("POST")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(r#"{"id":"futuristic"}"#))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert!(
        json["error"]
            .as_str()
            .unwrap()
            .contains("requires Peckboard"),
        "clear incompatibility error: {json}"
    );

    // Compatible (no floor) → passes the gate and proceeds to download, which
    // fails against the bogus example.invalid URL (502). Proves the gate did
    // NOT block a compatible plugin.
    let app = router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .uri("/api/plugins/registry/install")
        .method("POST")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(r#"{"id":"compatible"}"#))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::BAD_GATEWAY,
        "compatible plugin passes the gate and fails only at download"
    );
}

/// A repository still serving the old `schema_version` 1 index (plugins for
/// the retired runtime, MCP server rows).
const STUB_V1_INDEX: &str = r#"{
  "schema_version": 1,
  "plugins": [
    {"id":"compatible","name":"Compatible","description":"old runtime build",
     "author":"a","version":"1.0.0","hooks":["mcp.tool.invoke"],
     "url":"https://example.invalid/compatible.wasm","sha256":"00"}
  ],
  "mcp_servers": [
    {"id":"datadog","name":"Datadog","description":"d","transport":"http",
     "url":"https://mcp.datadoghq.com/v1/mcp","tags":[]}
  ]
}"#;

/// A stored repository that serves only a v1 index is reported "old
/// format": its plugins are not offered or installable and its MCP server
/// rows are not read (they come from v2 files only).
#[tokio::test]
async fn an_old_format_repository_is_reported_and_offers_nothing() {
    let (state, token) = build_state().await;
    let url = spawn_stub_registry_at(STUB_V1_INDEX, "registry.json").await;
    state.db.add_plugin_repository(&url, "old").await.unwrap();

    let app = router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .uri("/api/plugins/registry")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    let repo = json["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["url"] == url.as_str())
        .cloned()
        .expect("the old repository is listed");
    assert_eq!(repo["ok"], false, "{repo}");
    assert_eq!(repo["old_format"], true, "{repo}");
    assert!(
        repo["error"]
            .as_str()
            .is_some_and(|e| e.contains("old registry format")),
        "{repo}"
    );
    assert!(
        json["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != "compatible"),
        "no plugin from an old index: {json}"
    );
    assert!(
        json["mcp_servers"]
            .as_array()
            .unwrap()
            .iter()
            // Online, the built-in repository lists its own rows.
            .all(|s| s["repository"] != url.as_str()),
        "no MCP row from an old index"
    );

    let app = router(state.clone()).with_state(state.clone());
    let req = Request::builder()
        .uri("/api/plugins/registry/install")
        .method("POST")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(format!(
            r#"{{"id":"compatible","repository":"{url}"}}"#
        )))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

//! Grouped hub MCP tools through the real JSON-RPC and confirmation routes.
//!
//! One test on purpose: the hub URLs are process-wide environment variables.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey};
use peckboard::auth::token::create_token;
use peckboard::config::Config as PeckboardConfig;
use peckboard::db::Db;
use peckboard::db::models::{NewAuthSession, NewFolder, NewSession, NewUser};
use peckboard::plugin::builtin::BuiltinPluginRegistry;
use peckboard::plugin::manager::PluginManager;
use peckboard::provider::manager::SessionManager;
use peckboard::provider::registry::ProviderRegistry;
use peckboard::repeating::{RepeatingTaskManager, RunAuditor};
use peckboard::service::mcp_server::McpTokenRegistry;
use peckboard::service::skills::{Kind, sources};
use peckboard::service::voice_actions;
use peckboard::state::{AppState, TlsState};
use peckboard::ws::broadcaster::Broadcaster;
use peckboard_skills_hub::{Config as HubConfig, Hub, api, auth};
use serde_json::{Value, json};
use tower::ServiceExt;

struct RunningHub {
    url: String,
    app: Router,
    _hub: Arc<Hub>,
    _dir: tempfile::TempDir,
}

async fn start_hub() -> RunningHub {
    let dir = tempfile::tempdir().unwrap();
    let mut config = HubConfig::new("skills.test", dir.path().to_path_buf());
    config.new_key_pow_bits = 4;
    let hub = Hub::open(config).unwrap();
    let app = api::router(hub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let served = app.clone();
    tokio::spawn(async move {
        axum::serve(listener, served).await.unwrap();
    });
    RunningHub {
        url: format!("http://{address}"),
        app,
        _hub: hub,
        _dir: dir,
    }
}

async fn hub_request(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&body)
            .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&body).into_owned() })),
    )
}

async fn publish(app: &Router, key: &SigningKey, document: &str) {
    let public_key = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let challenge = Request::get(format!("/api/challenge?public_key={public_key}"))
        .body(Body::empty())
        .unwrap();
    let (status, challenge) = hub_request(app, challenge).await;
    assert_eq!(status, StatusCode::OK, "{challenge}");
    let nonce = challenge["nonce"].as_str().unwrap();
    let difficulty = challenge["pow_difficulty"].as_u64().unwrap() as u32;
    let proof = auth::solve_pow(nonce, difficulty);
    let signature = key.sign(auth::publish_message(nonce, document).as_bytes());
    let body = json!({
        "skill_md": document,
        "public_key": STANDARD.encode(key.verifying_key().to_bytes()),
        "nonce": nonce,
        "pow": proof,
        "signature": STANDARD.encode(signature.to_bytes()),
    });
    let request = Request::post("/api/publish")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (status, response) = hub_request(app, request).await;
    assert_eq!(status, StatusCode::CREATED, "{response}");
}

fn test_state(dir: &std::path::Path) -> Arc<AppState> {
    let db = Db::in_memory().unwrap();
    let remote_access = peckboard::service::remote_access::RemoteAccess::new(
        db.clone(),
        vec![0; 32],
        dir,
        Arc::new(peckboard::service::remote_access::relay::RelayBackend),
    );
    let provider_registry = Arc::new(ProviderRegistry::new());
    let broadcaster = Broadcaster::new();
    let plugins = Arc::new(PluginManager::empty());
    let terminals = peckboard::terminal::TerminalManager::new(
        db.clone(),
        dir.to_path_buf(),
        Arc::new(peckboard::terminal::PluginHostResolver::new(
            plugins.clone(),
        )),
    );
    Arc::new(AppState {
        terminals,
        background: Default::default(),
        plugin_ws_tickets: Default::default(),
        device_registry: Default::default(),
        config: PeckboardConfig {
            port: 0,
            https_port: 0,
            host: "127.0.0.1".into(),
            data_dir: dir.to_path_buf(),
            mdns: false,
            keep_alive_hours: 0,
            provider_send_timeout_secs: 300,
        },
        db,
        plugins,
        builtin_plugins: Arc::new(BuiltinPluginRegistry::new()),
        jwt_secret: vec![7; 64],
        ssh_vault_key: vec![0; 32],
        mfa_vault_key: vec![0; 32],
        login_limiter: peckboard::auth::rate_limit::RateLimiter::new(100),
        password_change_limiter: peckboard::auth::rate_limit::RateLimiter::new(100),
        broadcaster,
        provider_registry: provider_registry.clone(),
        session_manager: SessionManager::new(provider_registry),
        repeating_task_manager: RepeatingTaskManager::new(),
        run_auditor: RunAuditor::new(),
        mcp_tokens: McpTokenRegistry::new(),
        env_unlock: Arc::new(peckboard::service::env_vars::EnvUnlockRegistry::new()),
        push_service: peckboard::service::push::PushService::new(dir),
        remote_access,
        tls: Arc::new(TlsState::new()),
        folder_watch: peckboard::service::folder_files::watch::FolderWatch::new(),
    })
}

async fn seed_folder(state: &Arc<AppState>) {
    let now = chrono::Utc::now().to_rfc3339();
    state
        .db
        .create_folder(NewFolder {
            id: "folder".into(),
            name: "folder".into(),
            path: state.config.data_dir.display().to_string(),
            created_at: now,
        })
        .await
        .unwrap();
}

async fn seed_user_session(
    state: &Arc<AppState>,
    user_id: &str,
    role: &str,
    session_id: &str,
    is_worker: bool,
) -> (String, String) {
    let now = chrono::Utc::now().to_rfc3339();
    state
        .db
        .create_user(NewUser {
            id: user_id.into(),
            username: user_id.into(),
            email: None,
            password_hash: "test".into(),
            role: role.into(),
            created_at: now.clone(),
            updated_at: now.clone(),
        })
        .await
        .unwrap();
    let auth_id = format!("auth-{user_id}");
    state
        .db
        .create_auth_session(NewAuthSession {
            id: auth_id.clone(),
            user_id: user_id.into(),
            token_hash: format!("hash-{user_id}"),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64,
            expires_at: i64::MAX,
            user_agent: None,
            ip_address: None,
        })
        .await
        .unwrap();
    state
        .db
        .create_session(NewSession {
            id: session_id.into(),
            name: session_id.into(),
            folder_id: "folder".into(),
            created_at: now.clone(),
            last_activity: now,
            is_worker,
            user_id: Some(user_id.into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let jwt = create_token(&state.jwt_secret, user_id, role, &auth_id)
        .unwrap()
        .0;
    let mcp = state.mcp_tokens.issue_token(session_id.into(), None).await;
    (jwt, mcp)
}

fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .merge(peckboard::routes::mcp::router(state.clone()))
        .merge(peckboard::routes::voice_actions::router(state.clone()))
        .with_state(state)
}

async fn json_request(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let mut request = builder
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:43123".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

async fn mcp_call(app: &Router, token: &str, tool: &str, arguments: Value) -> Value {
    let (status, response) = json_request(
        app,
        "POST",
        "/mcp",
        token,
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    response
}

fn tool_value(response: &Value) -> Value {
    assert!(response.get("error").is_none(), "{response}");
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("MCP text result");
    serde_json::from_str(text).unwrap()
}

async fn confirm(app: &Router, jwt: &str, action_id: &str) -> (StatusCode, Value) {
    json_request(
        app,
        "POST",
        &format!("/api/voice/actions/{action_id}/confirm"),
        jwt,
        None,
    )
    .await
}

fn parked(response: &Value) -> String {
    let result = tool_value(response);
    assert_eq!(result["status"], "awaiting_confirmation", "{result}");
    result["action_id"].as_str().unwrap().to_string()
}

fn contains_name(value: &Value, name: &str) -> bool {
    value.to_string().contains(&format!("\"{name}\""))
}

#[tokio::test(flavor = "multi_thread")]
async fn grouped_hubs_run_through_mcp_and_confirmation_once() {
    let hub = start_hub().await;
    // SAFETY: this integration-test binary has one test, and sets both values
    // before starting any Peckboard work that reads them.
    unsafe {
        std::env::set_var(sources::INDEX_URL_ENV, format!("{}/index.json", hub.url));
        std::env::set_var("PECKBOARD_TEAM_HUB_URL", &hub.url);
    }

    let key = SigningKey::from_bytes(&rand::random::<[u8; 32]>());
    publish(
        &hub.app,
        &key,
        "---\nname: scene-builder\ndescription: Builds safe home scenes\nversion: 1.0.0\ntags: [home]\ngroups: []\ncategory: devops\nworks_with: [codex]\n---\nBuild the requested scene.\n",
    )
    .await;
    publish(
        &hub.app,
        &key,
        "---\nname: home-concierge\ndescription: Runs the house\nversion: 1.0.0\ntags: []\ngroups: []\nkind: assistant\n---\n---\ntitle: Home Concierge\nassistant_name: Home\ncolor: \"#22c55e\"\nrequires: []\n---\nHandle safe HomeKit actions.\n",
    )
    .await;
    publish(
        &hub.app,
        &key,
        "---\nname: house-rules\ndescription: Shared house conventions\nversion: 1.0.0\ntags: []\ngroups: []\nkind: memory\n---\n- fact: The hallway lights are dim after sunset.\n- convention: Ask before changing alarm settings.\n",
    )
    .await;

    let data_dir = tempfile::tempdir().unwrap();
    let state = test_state(data_dir.path());
    seed_folder(&state).await;
    let (admin_jwt, admin_mcp) =
        seed_user_session(&state, "admin", "admin", "chat-admin", false).await;
    let (_worker_jwt, worker_mcp) =
        seed_user_session(&state, "worker-owner", "admin", "worker", true).await;
    let (member_jwt, member_mcp) =
        seed_user_session(&state, "member", "user", "chat-member", false).await;
    let application = app(state.clone());

    // HTTP-admin hub surfaces stay admin-only over MCP too.
    for tool in ["assistant_hub", "memory_hub", "team_hub"] {
        let response = mcp_call(
            &application,
            &member_mcp,
            tool,
            json!({ "action": "list", "params": {} }),
        )
        .await;
        assert!(
            response["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("admin"),
            "{tool}: {response}"
        );
    }

    let worker_response = mcp_call(
        &application,
        &worker_mcp,
        "skills_hub",
        json!({ "action": "list", "params": {} }),
    )
    .await;
    assert!(
        worker_response["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("owned voice or ordinary chat"),
        "{worker_response}"
    );
    // Public browse honors the catalog facets, then install parks without
    // mutating and runs once only after its owner confirms.
    let browsed = tool_value(
        &mcp_call(
            &application,
            &admin_mcp,
            "skills_hub",
            json!({
                "action": "browse",
                "params": {
                    "kind": "skill",
                    "category": "devops",
                    "works_with": "codex"
                }
            }),
        )
        .await,
    );
    assert!(contains_name(&browsed, "scene-builder"), "{browsed}");
    let wrong_facet = tool_value(
        &mcp_call(
            &application,
            &admin_mcp,
            "skills_hub",
            json!({
                "action": "browse",
                "params": {
                    "kind": "skill",
                    "category": "writing",
                    "works_with": "codex"
                }
            }),
        )
        .await,
    );
    assert!(
        !contains_name(&wrong_facet, "scene-builder"),
        "{wrong_facet}"
    );

    let install_skill = parked(
        &mcp_call(
            &application,
            &admin_mcp,
            "skills_hub",
            json!({
                "action": "install",
                "params": { "source_id": "public", "name": "scene-builder" }
            }),
        )
        .await,
    );
    assert!(
        state.db.list_skills(Kind::Skill).await.unwrap().is_empty(),
        "skill changed before confirmation"
    );
    assert_ne!(
        confirm(&application, &member_jwt, &install_skill).await.0,
        StatusCode::OK,
        "another user confirmed the action"
    );
    let (status, body) = confirm(&application, &admin_jwt, &install_skill).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert!(
        state
            .db
            .list_skills(Kind::Skill)
            .await
            .unwrap()
            .iter()
            .any(|row| row.name == "scene-builder")
    );
    assert_eq!(
        confirm(&application, &admin_jwt, &install_skill).await.0,
        StatusCode::CONFLICT,
        "confirmed action ran twice"
    );

    // Assistant bundle browse/install uses the same real hub and marker path.
    let assistants = tool_value(
        &mcp_call(
            &application,
            &admin_mcp,
            "assistant_hub",
            json!({ "action": "browse", "params": { "q": "Home" } }),
        )
        .await,
    );
    assert!(contains_name(&assistants, "home-concierge"), "{assistants}");
    let install_assistant = parked(
        &mcp_call(
            &application,
            &admin_mcp,
            "assistant_hub",
            json!({
                "action": "install",
                "params": {
                    "source_id": "public",
                    "name": "home-concierge",
                    "assistant_name": "Home"
                }
            }),
        )
        .await,
    );
    assert!(
        !state
            .db
            .list_assistants()
            .await
            .unwrap()
            .iter()
            .any(|row| row.name == "Home"),
        "assistant changed before confirmation"
    );
    let (status, body) = confirm(&application, &admin_jwt, &install_assistant).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert!(
        state
            .db
            .list_assistants()
            .await
            .unwrap()
            .iter()
            .any(|row| row.name == "Home")
    );

    assert_eq!(
        confirm(&application, &admin_jwt, &install_assistant)
            .await
            .0,
        StatusCode::CONFLICT,
        "assistant install confirmation ran twice"
    );
    // Reusable memory browse/add likewise stays absent until confirmation.
    let memories = tool_value(
        &mcp_call(
            &application,
            &admin_mcp,
            "memory_hub",
            json!({ "action": "browse", "params": { "q": "house" } }),
        )
        .await,
    );
    assert!(contains_name(&memories, "house-rules"), "{memories}");
    let add_memory = parked(
        &mcp_call(
            &application,
            &admin_mcp,
            "memory_hub",
            json!({
                "action": "add",
                "params": { "source_id": "public", "name": "house-rules" }
            }),
        )
        .await,
    );
    assert!(
        state.db.list_skills(Kind::Memory).await.unwrap().is_empty(),
        "memory item changed before confirmation"
    );
    let (status, body) = confirm(&application, &admin_jwt, &add_memory).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert!(
        state
            .db
            .list_skills(Kind::Memory)
            .await
            .unwrap()
            .iter()
            .any(|row| row.name == "house-rules")
    );

    assert_eq!(
        confirm(&application, &admin_jwt, &add_memory).await.0,
        StatusCode::CONFLICT,
        "memory add confirmation ran twice"
    );
    // Team creation and invite hit the real team hub. Revocation is
    // confirmation-class and must leave the invite intact until confirmed.
    let created = tool_value(
        &mcp_call(
            &application,
            &admin_mcp,
            "team_hub",
            json!({
                "action": "create",
                "params": { "name": "Home Operators", "label": "test server" }
            }),
        )
        .await,
    );
    let team_id = created["id"].as_str().expect("created team id");
    let invite = tool_value(
        &mcp_call(
            &application,
            &admin_mcp,
            "team_hub",
            json!({ "action": "invite", "params": { "team": team_id } }),
        )
        .await,
    );
    let invite_id = invite["invite_id"].as_str().unwrap();
    let revoke = parked(
        &mcp_call(
            &application,
            &admin_mcp,
            "team_hub",
            json!({
                "action": "revoke_invite",
                "params": { "team": team_id, "invite": invite_id }
            }),
        )
        .await,
    );
    let open = tool_value(
        &mcp_call(
            &application,
            &admin_mcp,
            "team_hub",
            json!({ "action": "list_invites", "params": { "team": team_id } }),
        )
        .await,
    );
    assert_eq!(
        open["invites"].as_array().unwrap().len(),
        1,
        "team invite changed before confirmation"
    );
    let (status, body) = confirm(&application, &admin_jwt, &revoke).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let open = tool_value(
        &mcp_call(
            &application,
            &admin_mcp,
            "team_hub",
            json!({ "action": "list_invites", "params": { "team": team_id } }),
        )
        .await,
    );
    assert_eq!(open["invites"], json!([]));

    assert_eq!(
        confirm(&application, &admin_jwt, &revoke).await.0,
        StatusCode::CONFLICT,
        "invite revocation confirmation ran twice"
    );
    assert!(
        voice_actions::list_open(&state.db, "admin")
            .await
            .unwrap()
            .is_empty(),
        "successful confirmations left open actions"
    );
}

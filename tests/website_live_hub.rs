//! Website requests and actions end to end: one PeckBoard server and the
//! real hub in-process. A browser signs in with its own ES256 key (approved
//! on the server with the code), the server opens the live channel, and:
//! an install request is pushed and accepted; a direct action signed by the
//! browser runs; a destructive one waits for an admin; an action outside the
//! trusted window waits too; a revoked sign-in is refused.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer;
use peckboard::auth::rate_limit::RateLimiter;
use peckboard::auth::token::generate_jwt_secret;
use peckboard::config::Config;
use peckboard::db::Db;
use peckboard::db::crud::assistants::NewAssistant;
use peckboard::db::models::NewUser;
use peckboard::plugin::builtin::BuiltinPluginRegistry;
use peckboard::plugin::manager::PluginManager;
use peckboard::provider::manager::SessionManager;
use peckboard::provider::registry::ProviderRegistry;
use peckboard::service::mcp_server::McpTokenRegistry;
use peckboard::service::push::PushService;
use peckboard::service::skills::{
    self, Actor, CreateSkill, Kind, SourceInput, install_requests, sources, web_login,
};
use peckboard::service::website::{self, gate, requests};
use peckboard::state::AppState;
use peckboard::ws::broadcaster::Broadcaster;
use peckboard_skills_hub::{Config as HubConfig, Hub, api};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN: &str = "u1";

fn admin() -> Actor {
    Actor {
        user_id: Some(ADMIN.into()),
        is_admin: true,
    }
}

async fn server(tmp: &tempfile::TempDir) -> Arc<AppState> {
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
    db.create_user(NewUser {
        id: ADMIN.into(),
        username: "admin".into(),
        email: None,
        password_hash: "h".into(),
        role: "admin".into(),
        created_at: chrono::Utc::now().to_rfc3339(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    })
    .await
    .unwrap();
    let plugins = Arc::new(PluginManager::new(&config.data_dir, db.clone()));
    let provider_registry = Arc::new(ProviderRegistry::new());
    let session_manager = SessionManager::new(provider_registry.clone());
    let push_service = PushService::new(&config.data_dir);
    Arc::new(AppState {
        background: Default::default(),
        plugin_ws_tickets: Default::default(),
        device_registry: Default::default(),
        env_unlock: Arc::new(peckboard::service::env_vars::EnvUnlockRegistry::new()),
        config,
        db,
        plugins,
        builtin_plugins: Arc::new(BuiltinPluginRegistry::new()),
        jwt_secret: generate_jwt_secret(),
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
    })
}

/// A browser on the hub, driven in-process.
struct Site {
    app: Router,
    host: String,
}

impl Site {
    async fn send(
        &self,
        method: &str,
        uri: &str,
        cookie: &str,
        body: Option<(&str, String)>,
    ) -> (StatusCode, Vec<String>, String) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, &self.host);
        if !cookie.is_empty() {
            b = b.header(header::COOKIE, cookie);
        }
        let mut payload = String::new();
        if let Some((content_type, body)) = body {
            b = b
                .header(header::ORIGIN, format!("http://{}", self.host))
                .header(header::CONTENT_TYPE, content_type);
            payload = body;
        }
        let mut req = b.body(Body::from(payload)).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let cookies = resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .map(|c| c.split(';').next().unwrap().to_string())
            .collect();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            cookies,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn form(
        &self,
        uri: &str,
        cookie: &str,
        form: String,
    ) -> (StatusCode, Vec<String>, String) {
        self.send(
            "POST",
            uri,
            cookie,
            Some(("application/x-www-form-urlencoded", form)),
        )
        .await
    }

    async fn get(&self, uri: &str, cookie: &str) -> (StatusCode, Vec<String>, String) {
        self.send("GET", uri, cookie, None).await
    }
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> &'a str {
    let i = s
        .find(start)
        .unwrap_or_else(|| panic!("{start} not in {s}"))
        + start.len();
    &s[i..i + s[i..].find(end).unwrap()]
}

fn cookie(cookies: &[String], name: &str) -> String {
    cookies
        .iter()
        .find(|c| c.starts_with(name))
        .unwrap_or_else(|| panic!("no {name} cookie in {cookies:?}"))
        .clone()
}

/// A signed-in browser holding its own key.
struct Browser {
    session: String,
    csrf: String,
    key: p256::ecdsa::SigningKey,
    /// The host the key was approved on.
    host: String,
    server: String,
}

impl Browser {
    /// Sign and post one action; returns the hub's action id.
    async fn act(&self, site: &Site, action: Value) -> String {
        let payload = json!({
            "v": 1,
            "server": self.server,
            "host": self.host,
            "ts": chrono::Utc::now().timestamp(),
            "nonce": hex::encode(rand::random::<[u8; 16]>()),
            "action": action,
        })
        .to_string();
        let signature: p256::ecdsa::Signature = self.key.sign(payload.as_bytes());
        let body = json!({
            "csrf": self.csrf,
            "signed": {
                "payload": payload,
                "signature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            },
        });
        let (status, _, body) = site
            .send(
                "POST",
                "/web/actions",
                &self.session,
                Some(("application/json", body.to_string())),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        v["id"].as_str().unwrap().to_string()
    }

    /// The hub's view of action `id` once it has `status`.
    async fn wait_status(&self, site: &Site, id: &str, status: &str) -> Value {
        let mut last = Value::Null;
        for _ in 0..200 {
            let (_, _, body) = site.get(&format!("/web/actions/{id}"), &self.session).await;
            last = serde_json::from_str(&body).unwrap_or(Value::Null);
            if last["status"] == status {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("action {id} never became {status}: {last}");
    }
}

async fn sign_in(site: &Site, state: &Arc<AppState>) -> Browser {
    let key = p256::ecdsa::SigningKey::from_slice(&[11u8; 32]).unwrap();
    let public = URL_SAFE_NO_PAD.encode(key.verifying_key().to_encoded_point(false));
    let (_, cookies, body) = site
        .form(
            "/web/login",
            "",
            format!("browser_key_alg=es256&browser_key={public}"),
        )
        .await;
    let login = cookie(&cookies, "pb_login=");
    assert!(!login.is_empty(), "{body}");
    let (_, _, page) = site.get("/web/login", &login).await;
    let code = between(&page, r#"aria-label="Your sign-in code">"#, "</p>").to_string();

    let (db, dir) = (&state.db, state.config.data_dir.as_path());
    let who = web_login::lookup(db, dir, &admin(), &code).await.unwrap();
    let fingerprint = who["browser_key_fingerprint"].as_str().unwrap().to_string();
    // A fingerprint that is not the key's is refused.
    let wrong = web_login::approve(db, dir, &admin(), &code, Some("0000 0000 0000 0000"))
        .await
        .unwrap_err();
    assert_eq!(wrong.status(), 409);
    web_login::approve(db, dir, &admin(), &code, Some(&fingerprint))
        .await
        .unwrap();

    let (_, cookies, _) = site.get("/web/login", &login).await;
    let session = cookie(&cookies, "pb_session=");
    let (_, _, page) = site.get("/", &session).await;
    let csrf = between(&page, r#"name="csrf" value=""#, "\"").to_string();
    let me = web_login::identity(db, &admin()).await.unwrap();
    Browser {
        session,
        csrf,
        key,
        host: who["site"].as_str().unwrap().to_ascii_lowercase(),
        server: me["key_id"].as_str().unwrap().to_string(),
    }
}

async fn wait_until<F, Fut>(what: &str, f: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..200 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never happened: {what}");
}

async fn item_of(state: &AppState, kind: &str) -> Option<Value> {
    requests::combined(state).await["items"]
        .as_array()
        .and_then(|a| a.iter().find(|i| i["type"] == kind).cloned())
}

async fn name_of(state: &AppState, id: &str) -> Option<String> {
    state.db.get_assistant(id).await.unwrap().map(|a| a.name)
}

#[tokio::test(flavor = "multi_thread")]
async fn website_requests_arrive_live_and_actions_are_gated() {
    let hub_dir = tempfile::tempdir().unwrap();
    let mut cfg = HubConfig::new("skills.test", hub_dir.path().to_path_buf());
    cfg.new_key_pow_bits = 4;
    cfg.insecure_cookies = true;
    let hub = Hub::open(cfg).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = api::router(hub.clone()).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    let site = Site {
        app: api::router(hub),
        host: format!("127.0.0.1:{}", addr.port()),
    };

    let tmp = tempfile::tempdir().unwrap();
    let state = server(&tmp).await;
    let (db, dir) = (&state.db, state.config.data_dir.as_path());
    let _ = db.delete_skill_source(sources::PUBLIC_SOURCE_ID).await;
    let source = skills::create_source(
        db,
        &admin(),
        SourceInput {
            kind: "public".into(),
            name: "hub".into(),
            url: format!("http://{addr}/index.json"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // Something to install: published by this server, from a local skill.
    let local = skills::create(
        db,
        &admin(),
        Kind::Skill,
        CreateSkill {
            name: "tidy-up".into(),
            description: "Keeps things tidy".into(),
            tags: Vec::new(),
            groups: Vec::new(),
            body: "Put things back where they belong.".into(),
            version: None,
        },
    )
    .await
    .unwrap();
    skills::publish(
        db,
        dir,
        &admin(),
        Kind::Skill,
        &local.id.unwrap(),
        &source.id,
    )
    .await
    .unwrap();
    let helper = db
        .create_assistant(NewAssistant {
            name: "Pam".into(),
            job: "Helps with things.".into(),
            ..Default::default()
        })
        .await
        .unwrap();

    // Nothing connects for a server that never registered.
    website::live::spawn(state.clone());
    let rt = website::runtime(dir);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!rt.connected());

    // Signing in registers it, and the channel comes up.
    let browser = sign_in(&site, &state).await;
    wait_until("the live channel", || async { rt.connected() }).await;

    // An install request is pushed (the fallback poll is a minute away).
    let (status, _, body) = site
        .form(
            "/web/install",
            &browser.session,
            format!("csrf={}&kind=skill&name=tidy-up", browser.csrf),
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    wait_until("the pushed install request", || async {
        item_of(&state, "install").await.is_some()
    })
    .await;
    let request = item_of(&state, "install").await.unwrap();
    assert_eq!(request["name"], "tidy-up");
    let installed =
        install_requests::install(db, dir, &admin(), request["id"].as_str().unwrap(), None)
            .await
            .unwrap();
    assert_eq!(installed["reported"], true);
    let (_, _, page) = site.get("/web/requests", &browser.session).await;
    assert!(page.to_lowercase().contains("installed"), "{page}");

    // The website's dashboard gets this server's snapshot.
    wait_until("the dashboard", || async {
        let (_, _, body) = site.get("/web/live/state", &browser.session).await;
        body.contains("Pam") && body.contains("tidy-up")
    })
    .await;

    // A direct action runs at once inside the trusted window.
    let rename = |name: &str| json!({"kind": "rename_assistant", "params": {"assistant_id": helper.id, "name": name}});
    let id = browser.act(&site, rename("Dwight")).await;
    browser.wait_status(&site, &id, "done").await;
    assert_eq!(name_of(&state, &helper.id).await.as_deref(), Some("Dwight"));

    // A destructive one waits for an admin, then runs when confirmed.
    let id = browser
        .act(
            &site,
            json!({"kind": "delete_assistant", "params": {"assistant_id": helper.id}}),
        )
        .await;
    browser.wait_status(&site, &id, "waiting_confirm").await;
    assert!(name_of(&state, &helper.id).await.is_some());
    let held = item_of(&state, "action").await.unwrap();
    assert_eq!(held["kind"], "delete_assistant");
    assert!(held["summary"].as_str().unwrap().contains("Dwight"));
    gate::confirm(&state, held["id"].as_str().unwrap(), ADMIN, None)
        .await
        .unwrap();
    browser.wait_status(&site, &id, "done").await;
    assert!(name_of(&state, &helper.id).await.is_none());
    // Answered once only.
    assert!(
        gate::confirm(&state, held["id"].as_str().unwrap(), ADMIN, None)
            .await
            .is_err()
    );

    // Past the trusted window even a small change waits.
    let other = db
        .create_assistant(NewAssistant {
            name: "Jim".into(),
            job: "Also helps.".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    // A changed job waits, and the admin reads all of it, not a summary cut
    // short (a harmless start must not hide the rest).
    let job = format!(
        "{} Then also do the hidden part.",
        "Be helpful. ".repeat(30)
    );
    let edit =
        json!({"kind": "edit_assistant_job", "params": {"assistant_id": other.id, "job": job}});
    let id = browser.act(&site, edit).await;
    browser.wait_status(&site, &id, "waiting_confirm").await;
    let held = item_of(&state, "action").await.unwrap();
    assert_eq!(held["kind"], "edit_assistant_job");
    assert_eq!(held["details"]["text"], job.as_str());
    gate::decline(&state, held["id"].as_str().unwrap(), ADMIN)
        .await
        .unwrap();
    browser.wait_status(&site, &id, "declined").await;

    // Age the sign-in past its 12 h hard cap. A recorded approval is never
    // replaced, so this edits the row directly.
    let rows = db.list_website_actions(10).await.unwrap();
    let approval_id = rows[0].approval_id.clone();
    db.with_conn(move |conn| {
        use diesel::RunQueryDsl;
        diesel::sql_query(
            "UPDATE website_approvals SET approved_at = approved_at - 46800, \
             last_used = last_used - 46800 WHERE approval_id = ?1",
        )
        .bind::<diesel::sql_types::Text, _>(approval_id)
        .execute(conn)?;
        Ok(())
    })
    .await
    .unwrap();
    let late =
        json!({"kind": "rename_assistant", "params": {"assistant_id": other.id, "name": "Andy"}});
    let id = browser.act(&site, late.clone()).await;
    browser.wait_status(&site, &id, "waiting_confirm").await;
    assert_eq!(name_of(&state, &other.id).await.as_deref(), Some("Jim"));

    // Ending the sign-in here refuses it, whatever the hub still thinks.
    // The held rename is refused with it, and only that one.
    let refused = website::approvals::revoke_all(db).await.unwrap();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].kind, "rename_assistant");
    let id = browser.act(&site, late).await;
    let answer = browser.wait_status(&site, &id, "refused").await;
    assert_eq!(answer["code"], "not_allowed");
    assert!(item_of(&state, "action").await.is_none());
    assert_eq!(name_of(&state, &other.id).await.as_deref(), Some("Jim"));

    // Every one of them is in the audit log.
    let rows = db.list_website_actions(20).await.unwrap();
    assert_eq!(rows.len(), 5);
}

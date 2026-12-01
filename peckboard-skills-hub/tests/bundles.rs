//! Memory items, preset bundles and version pages over the real router.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use http_body_util::BodyExt;
use peckboard_skills_hub::{Config, Hub, api, auth};
use serde_json::{Value, json};
use tower::ServiceExt;

const TEAM: &str = "0123456789abcdef0123456789abcdef";

struct T {
    app: Router,
    _hub: Arc<Hub>,
    _dir: tempfile::TempDir,
}

fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new("skills.test", dir.path().to_path_buf());
    cfg.new_key_pow_bits = 6;
    let hub = Hub::open(cfg).unwrap();
    let app = api::router(hub.clone());
    T {
        app,
        _hub: hub,
        _dir: dir,
    }
}

async fn call(app: &Router, req: Request<Body>) -> (StatusCode, String) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

async fn get(app: &Router, uri: &str) -> (StatusCode, String) {
    call(app, Request::get(uri).body(Body::empty()).unwrap()).await
}

async fn publish(app: &Router, sk: &SigningKey, md: &str) -> (StatusCode, Value) {
    let key =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sk.verifying_key().to_bytes());
    let (_, c) = get(app, &format!("/api/challenge?public_key={key}")).await;
    let c: Value = serde_json::from_str(&c).unwrap();
    let nonce = c["nonce"].as_str().unwrap();
    let pow = auth::solve_pow(nonce, c["pow_difficulty"].as_u64().unwrap() as u32);
    let sig = sk.sign(auth::publish_message(nonce, md).as_bytes());
    let body = json!({
        "skill_md": md,
        "public_key": STANDARD.encode(sk.verifying_key().to_bytes()),
        "nonce": nonce,
        "pow": pow,
        "signature": STANDARD.encode(sig.to_bytes()),
    });
    let req = Request::post("/api/publish")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (s, b) = call(app, req).await;
    (s, serde_json::from_str(&b).unwrap_or(Value::Null))
}

async fn yank(app: &Router, sk: &SigningKey, name: &str, version: &str) {
    let key =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sk.verifying_key().to_bytes());
    let (_, c) = get(app, &format!("/api/challenge?public_key={key}")).await;
    let c: Value = serde_json::from_str(&c).unwrap();
    let nonce = c["nonce"].as_str().unwrap();
    let sig = sk.sign(auth::yank_message(nonce, name, version).as_bytes());
    let body = json!({
        "name": name, "version": version,
        "public_key": STANDARD.encode(sk.verifying_key().to_bytes()),
        "nonce": nonce, "signature": STANDARD.encode(sig.to_bytes()),
    });
    let req = Request::post("/api/yank")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    assert_eq!(call(app, req).await.0, StatusCode::OK);
}

fn new_key() -> SigningKey {
    SigningKey::from_bytes(&rand::random::<[u8; 32]>())
}

fn memory(name: &str, version: &str, notes: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: How the house is set up\nversion: {version}\ntags: []\ngroups: []\nkind: memory\n---\n{notes}\n"
    )
}

fn skill(name: &str, version: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: Builds scenes\nversion: {version}\ntags: []\ngroups: []\n---\nDo it.\n"
    )
}

fn preset(name: &str, version: &str, extra: &str, requires: &str, job: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: Runs the house\nversion: {version}\ntags: []\ngroups: []\nkind: assistant\n{extra}---\n---\ntitle: Home Concierge\nassistant_name: Home\ncolor: \"#22c55e\"\n{requires}---\n{job}\n"
    )
}

fn code(v: &Value) -> &str {
    v["code"].as_str().unwrap_or("")
}

#[tokio::test]
async fn memory_items_are_screened_listed_and_served_apart() {
    let t = setup();
    let sk = new_key();
    let md = memory(
        "home-notes",
        "1.0.0",
        "- fact: Living room lights are three bulbs.\n- convention: Ask before turning <b> off.",
    );
    let (s, v) = publish(&t.app, &sk, &md).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(
        v["url"],
        "https://skills.test/memory/home-notes/1.0.0/MEMORY.md"
    );

    // A phone number is a personal detail: refused.
    let (s, v) = publish(
        &t.app,
        &sk,
        &memory(
            "phones",
            "1.0.0",
            "- fact: Dana's phone is +44 7700 900123.",
        ),
    )
    .await;
    assert_eq!(
        (s, code(&v)),
        (StatusCode::UNPROCESSABLE_ENTITY, "content_findings"),
        "{v}"
    );
    let (s, v) = publish(&t.app, &sk, &memory("empty", "1.0.0", "not a note")).await;
    assert_eq!(
        (s, code(&v)),
        (StatusCode::BAD_REQUEST, "invalid_memory"),
        "{v}"
    );

    let (s, idx) = get(&t.app, "/memory/index.json").await;
    assert_eq!(s, StatusCode::OK);
    let idx: Value = serde_json::from_str(&idx).unwrap();
    assert_eq!(idx["skills"][0]["name"], "home-notes");
    assert_eq!(idx["skills"][0]["notes"], 2);
    let (s, body) = get(&t.app, "/memory/home-notes/1.0.0/MEMORY.md").await;
    assert_eq!((s, body), (StatusCode::OK, md));
    // Never at another kind's URL or in another catalog.
    assert_eq!(
        get(&t.app, "/skills/home-notes/1.0.0/SKILL.md").await.0,
        StatusCode::NOT_FOUND
    );
    assert!(!get(&t.app, "/index.json").await.1.contains("home-notes"));

    let (s, page) = get(&t.app, "/m/home-notes").await;
    assert_eq!(s, StatusCode::OK);
    assert!(page.contains("All 2 notes"), "{page}");
    assert!(page.contains("Living room lights"));
    assert!(page.contains("Ask before turning &lt;b&gt; off"), "{page}");
    let (_, market) = get(&t.app, "/?type=memory").await;
    assert!(market.contains("/m/home-notes"), "{market}");
    // The new routes keep the same protections as the old ones.
    for uri in [
        "/m/home-notes",
        "/memory/index.json",
        "/memory/home-notes/1.0.0/MEMORY.md",
    ] {
        let req = Request::get(uri).body(Body::empty()).unwrap();
        let resp = t.app.clone().oneshot(req).await.unwrap();
        let h = resp.headers();
        assert_eq!(h["x-content-type-options"], "nosniff", "{uri}");
        assert!(!h["content-type"].to_str().unwrap().contains("script"));
        if uri.starts_with("/m/") {
            let csp = h["content-security-policy"].to_str().unwrap();
            assert!(csp.contains("default-src 'none'"), "{csp}");
        }
    }
}

#[tokio::test]
async fn bundles_resolve_hub_parts_and_hide_team_parts() {
    let t = setup();
    let sk = new_key();
    let requires = |extra: &str| {
        format!(
            "requires:\n  - skill home-scenes 1.0.0 hub\n  - memory home-notes 1.0.0 team:{TEAM}\n{extra}"
        )
    };
    let md = preset("home", "1.0.0", "", &requires(""), "Run the house.");
    // The hub part isn't listed yet.
    let (s, v) = publish(&t.app, &sk, &md).await;
    assert_eq!(
        (s, code(&v)),
        (StatusCode::BAD_REQUEST, "unresolved_dependency"),
        "{v}"
    );
    // A `local` part never leaves a server.
    let local = preset(
        "home",
        "1.0.0",
        "",
        "requires:\n  - skill mine 1.0.0 local\n",
        "Run the house.",
    );
    let (s, v) = publish(&t.app, &sk, &local).await;
    assert_eq!(
        (s, code(&v)),
        (StatusCode::BAD_REQUEST, "invalid_preset"),
        "{v}"
    );

    let (s, v) = publish(&t.app, &sk, &skill("home-scenes", "1.0.0")).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, v) = publish(&t.app, &sk, &md).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");

    let (_, idx) = get(&t.app, "/assistants/index.json").await;
    let idx: Value = serde_json::from_str(&idx).unwrap();
    assert_eq!(idx["skills"][0]["requires"][0]["name"], "home-scenes");

    let (s, page) = get(&t.app, "/a/home").await;
    assert_eq!(s, StatusCode::OK);
    assert!(page.contains("Comes with"), "{page}");
    assert!(page.contains("Builds scenes"));
    assert!(page.contains("Team members only"), "{page}");
    assert!(page.contains("/assistants/home/versions"));
}

#[tokio::test]
async fn versions_page_shows_changes_and_drops_unpublished_ones() {
    let t = setup();
    let sk = new_key();
    for v in ["1.0.0", "1.0.1"] {
        assert_eq!(
            publish(&t.app, &sk, &skill("home-scenes", v)).await.0,
            StatusCode::CREATED
        );
    }
    let req = |v: &str| format!("requires:\n  - skill home-scenes {v} hub\n");
    let (s, v) = publish(
        &t.app,
        &sk,
        &preset("home", "1.0.0", "", &req("1.0.0"), "Run the house."),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, v) = publish(
        &t.app,
        &sk,
        &preset(
            "home",
            "1.1.0",
            "changes:\n  - \"Quieter <at> night\"\n",
            &req("1.0.1"),
            "Run the house quietly.",
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    // Over the changelog bound.
    let long = format!("changes:\n  - {}\n", "x".repeat(201));
    let (s, _) = publish(
        &t.app,
        &sk,
        &preset("home", "1.2.0", &long, &req("1.0.1"), "Run."),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (s, page) = get(&t.app, "/assistants/home/versions").await;
    assert_eq!(s, StatusCode::OK);
    assert!(page.contains("Quieter &lt;at&gt; night"), "{page}");
    assert!(page.contains("Skill home-scenes 1.0.0 → 1.0.1"), "{page}");
    assert!(page.contains("New job text"));
    assert!(page.contains("First version"));

    yank(&t.app, &sk, "home", "1.0.0").await;
    let (_, page) = get(&t.app, "/assistants/home/versions").await;
    assert!(!page.contains("<strong>1.0.0</strong>"), "{page}");
    assert!(!page.contains("First version"), "{page}");
    // A pinned version is still served.
    assert_eq!(
        get(&t.app, "/assistants/home/1.0.0/ASSISTANT.md").await.0,
        StatusCode::OK
    );
    assert_eq!(
        get(&t.app, "/assistants/nope/versions").await.0,
        StatusCode::NOT_FOUND
    );
}

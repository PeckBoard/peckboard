//! Install requests from the websites: the Install button, the queue a
//! signed-in PeckBoard reads with signed calls, and "Your requests".

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use http_body_util::BodyExt;
use peckboard_skills_hub::{Config, Hub, admin, api, auth};
use serde_json::{Value, json};
use tower::ServiceExt;

const HOST: &str = "skills.test";
const OTHER: &str = "assistant.test";
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:120.0) Gecko/20100101 Firefox/120.0";
const FORM: &str = r#"action="/web/install""#;
const NEXT: &str = "It will ask you to confirm before anything is installed.";

const SKILL: &str = "---\nname: good-skill\ndescription: A helpful skill\nversion: 1.0.0\ntags: []\ngroups: []\n---\nDo the thing.\n";
const SKILL_2: &str = "---\nname: other-skill\ndescription: Another skill\nversion: 1.0.0\ntags: []\ngroups: []\n---\nDo another thing.\n";
const PRESET: &str = "---\nname: good-preset\ndescription: A helpful assistant\nversion: 1.0.0\ntags: []\ngroups: []\nkind: assistant\n---\n---\ntitle: Helper\nassistant_name: Ada\ncolor: \"#a1b2c3\"\n---\nHelp people.\n";
const EVIL_SKILL: &str = "---\nname: evil-skill\ndescription: <script>alert('d')</script> & \"quoted\"\nversion: 1.0.0\ntags: [<b>tag</b>]\ngroups: []\n---\n<script>alert(\"body\")</script>\n";
const EVIL_PRESET: &str = "---\nname: evil-preset\ndescription: <script>summary</script> & 'x'\nversion: 1.0.0\ntags: []\ngroups: []\nkind: assistant\n---\n---\ntitle: <script>T</script> & \"x\"\nassistant_name: O'Brien\ncolor: \"#a1b2c3\"\n---\n<script>job</script>\n";

struct T {
    hub: Arc<Hub>,
    app: Router,
    _dir: tempfile::TempDir,
}

fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new("skills.test", dir.path().to_path_buf());
    cfg.new_key_pow_bits = 6;
    cfg.insecure_cookies = true;
    let hub = Hub::open(cfg).unwrap();
    let app = api::router(hub.clone());
    T {
        hub,
        app,
        _dir: dir,
    }
}

impl T {
    async fn send(&self, req: Request<Body>) -> (Response, String) {
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (
            Response::from_parts(parts, Body::empty()),
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn page(&self, uri: &str, host: &str, cookies: &[&str]) -> (Response, String) {
        let mut b = Request::get(uri)
            .header(header::HOST, host)
            .header(header::USER_AGENT, UA);
        if !cookies.is_empty() {
            b = b.header(header::COOKIE, cookies.join("; "));
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    async fn post(
        &self,
        uri: &str,
        host: &str,
        origin: Option<&str>,
        cookies: &[&str],
        body: &str,
    ) -> (Response, String) {
        let mut b = Request::post(uri)
            .header(header::HOST, host)
            .header(header::USER_AGENT, UA)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        if !cookies.is_empty() {
            b = b.header(header::COOKIE, cookies.join("; "));
        }
        self.send(b.body(Body::from(body.to_string())).unwrap())
            .await
    }

    async fn signed_body(
        &self,
        sk: &SigningKey,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> (StatusCode, Value) {
        let key =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sk.verifying_key().to_bytes());
        let (resp, b) = self
            .page(&format!("/api/challenge?public_key={key}"), HOST, &[])
            .await;
        let v: Value = serde_json::from_str(&b).unwrap();
        // A banned key is refused at the challenge already.
        let Some(nonce) = v["nonce"].as_str().map(str::to_string) else {
            return (resp.status(), v);
        };
        let pow = auth::solve_pow(&nonce, v["pow_difficulty"].as_u64().unwrap() as u32);
        let sig = sk.sign(auth::request_message(method, path, &nonce, body).as_bytes());
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("x-peck-key", pk(sk))
            .header("x-peck-nonce", nonce)
            .header("x-peck-pow", pow)
            .header("x-peck-signature", STANDARD.encode(sig.to_bytes()))
            .body(Body::from(body.to_vec()))
            .unwrap();
        let (resp, b) = self.send(req).await;
        (
            resp.status(),
            serde_json::from_str(&b).unwrap_or(Value::Null),
        )
    }

    async fn signed(&self, sk: &SigningKey, method: &str, path: &str) -> (StatusCode, Value) {
        self.signed_body(sk, method, path, b"").await
    }

    /// The key's pending requests, as the PeckBoard reads them.
    async fn pending(&self, sk: &SigningKey) -> Vec<Value> {
        let (s, v) = self.signed(sk, "GET", "/api/web/install-requests").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["requests"].as_array().unwrap().clone()
    }

    async fn report(&self, sk: &SigningKey, id: &str, result: &str) -> (StatusCode, Value) {
        let body = json!({ "result": result }).to_string();
        self.signed_body(
            sk,
            "POST",
            &format!("/api/web/install-requests/{id}/result"),
            body.as_bytes(),
        )
        .await
    }

    async fn publish(&self, sk: &SigningKey, md: &str) {
        let key =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sk.verifying_key().to_bytes());
        let (_, b) = self
            .page(&format!("/api/challenge?public_key={key}"), HOST, &[])
            .await;
        let v: Value = serde_json::from_str(&b).unwrap();
        let nonce = v["nonce"].as_str().unwrap().to_string();
        let pow = auth::solve_pow(&nonce, v["pow_difficulty"].as_u64().unwrap() as u32);
        let sig = sk.sign(auth::publish_message(&nonce, md).as_bytes());
        let body = json!({
            "skill_md": md, "public_key": pk(sk), "nonce": nonce, "pow": pow,
            "signature": STANDARD.encode(sig.to_bytes()),
        });
        let req = Request::post("/api/publish")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (resp, b) = self.send(req).await;
        assert_eq!(resp.status(), StatusCode::CREATED, "{b}");
    }

    /// Sign `sk` in on `host`: the session cookie pair.
    async fn sign_in(&self, sk: &SigningKey, host: &str) -> String {
        let origin = format!("https://{host}");
        let (resp, _) = self.post("/web/login", host, Some(&origin), &[], "").await;
        let login = pair(&set_cookie(&resp, "pb_login").unwrap());
        let (_, body) = self.page("/web/login", host, &[&login]).await;
        let code = between(&body, r#"aria-label="Your sign-in code">"#, "</p>").to_string();
        let (s, v) = self
            .signed(sk, "POST", &format!("/api/web/login/{code}/approve"))
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let (resp, _) = self.page("/web/login", host, &[&login]).await;
        pair(&set_cookie(&resp, "pb_session").unwrap())
    }

    async fn csrf(&self, host: &str, session: &str) -> String {
        let (_, body) = self.page("/web/requests", host, &[session]).await;
        between(&body, r#"name="csrf" value=""#, "\"").to_string()
    }

    /// Press Install on `host`: the response (a 303 on success).
    async fn press(&self, host: &str, session: &str, kind: &str, name: &str) -> (Response, String) {
        let csrf = self.csrf(host, session).await;
        self.post(
            "/web/install",
            host,
            Some(&format!("https://{host}")),
            &[session],
            &format!("csrf={csrf}&kind={kind}&name={name}"),
        )
        .await
    }

    /// Press Install and follow the redirect: (request id, `r`, page body).
    async fn install(
        &self,
        host: &str,
        session: &str,
        kind: &str,
        name: &str,
    ) -> (String, String, String) {
        let (resp, body) = self.press(host, session, kind, name).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER, "{body}");
        let loc = location(&resp).to_string();
        let rest = loc.strip_prefix("/web/requests/").unwrap();
        let (id, r) = rest.split_once("?r=").unwrap();
        let (resp, page) = self.page(&loc, host, &[session]).await;
        assert_eq!(resp.status(), StatusCode::OK, "{page}");
        (id.to_string(), r.to_string(), page)
    }

    fn exec(&self, sql: &str, p: impl rusqlite::Params) -> usize {
        self.hub.store().conn().execute(sql, p).unwrap()
    }
}

fn set_cookie(resp: &Response, name: &str) -> Option<String> {
    resp.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .find(|c| c.starts_with(&format!("{name}=")))
}

fn pair(set_cookie: &str) -> String {
    set_cookie.split(';').next().unwrap().to_string()
}

fn location(resp: &Response) -> &str {
    resp.headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> &'a str {
    let i = s
        .find(start)
        .unwrap_or_else(|| panic!("{start} not in {s}"))
        + start.len();
    &s[i..i + s[i..].find(end).unwrap()]
}

fn new_key() -> SigningKey {
    SigningKey::from_bytes(&rand::random::<[u8; 32]>())
}

fn pk(sk: &SigningKey) -> String {
    STANDARD.encode(sk.verifying_key().to_bytes())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

async fn catalog(t: &T) {
    let author = new_key();
    t.publish(&author, SKILL).await;
    t.publish(&author, SKILL_2).await;
    t.publish(&author, PRESET).await;
}

#[tokio::test]
async fn install_round_trip_across_sites() {
    let t = setup();
    catalog(&t).await;
    let sk = new_key();
    let skills = t.sign_in(&sk, HOST).await;
    let assistants = t.sign_in(&sk, OTHER).await;

    // Signed in: an Install form on the item pages, only of the kind the
    // page is about. The catalog's cards link to those pages.
    let (_, page) = t.page("/s/good-skill", HOST, &[&skills]).await;
    assert!(page.contains(FORM) && page.contains(r#"name="kind" value="skill""#));
    assert!(page.contains(r#"href="/web/requests">Your requests</a>"#));
    let (_, page) = t.page("/", HOST, &[&skills]).await;
    assert_eq!(page.matches(FORM).count(), 0, "{page}");
    assert!(page.contains(r#"class="it" href="/s/good-skill""#));
    let (_, page) = t.page("/a/good-preset", OTHER, &[&assistants]).await;
    assert!(page.contains(r#"name="kind" value="assistant""#));
    assert!(!page.contains(r#"value="skill""#));

    let (skill_id, r, page) = t.install(HOST, &skills, "skill", "good-skill").await;
    assert_eq!(r, "sent");
    assert!(
        page.contains("Request sent") && page.contains(NEXT),
        "{page}"
    );
    assert!(page.contains("Settings → Marketplace → Requests"));
    let (preset_id, r, _) = t
        .install(OTHER, &assistants, "assistant", "good-preset")
        .await;
    assert_eq!(r, "sent");
    assert_ne!(skill_id, preset_id);

    // The page now says it is waiting instead of offering the button.
    let (_, page) = t.page("/s/good-skill", HOST, &[&skills]).await;
    assert!(!page.contains(FORM));
    assert!(page.contains("Waiting for you to confirm in your PeckBoard"));

    // The PeckBoard sees both, oldest first; another key sees nothing.
    let list = t.pending(&sk).await;
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0]["id"], skill_id);
    assert_eq!(list[0]["kind"], "skill");
    assert_eq!(list[0]["name"], "good-skill");
    assert_eq!(list[0]["version"], "1.0.0");
    assert_eq!(list[0]["site"], HOST);
    assert_eq!(list[0]["browser"], "Firefox on Linux");
    assert!(list[0]["created_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(list[1]["id"], preset_id);
    assert_eq!(list[1]["kind"], "assistant");
    assert_eq!(list[1]["site"], OTHER);
    let stranger = new_key();
    assert!(t.pending(&stranger).await.is_empty());
    // Nor can it resolve them.
    let (s, v) = t.report(&stranger, &skill_id, "installed").await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    // Another key's request page is not shown.
    let other_session = t.sign_in(&stranger, HOST).await;
    let (resp, _) = t
        .page(
            &format!("/web/requests/{skill_id}"),
            HOST,
            &[&other_session],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // A result value other than installed / declined is refused.
    let (s, v) = t.report(&sk, &skill_id, "approved").await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );
    let (s, _) = t.report(&sk, &skill_id, "installed").await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // Counted once per install key; the page now says it is on this server.
    let (_, page) = t.page("/s/good-skill", HOST, &[&skills]).await;
    assert!(page.contains("· 1 install ·"), "{page}");
    assert!(page.contains(r#"class="st ok""#) && !page.contains(FORM));
    t.hub
        .store()
        .record_install(
            peckboard_skill_format::format::Kind::Skill,
            "good-skill",
            &pk(&sk),
        )
        .unwrap();
    assert_eq!(t.hub.store().install_counts().unwrap()["good-skill"], 1);
    let (_, page) = t.page("/?missing=1", HOST, &[&skills]).await;
    assert!(
        !page.contains(r#"href="/s/good-skill""#),
        "not on my PeckBoard"
    );
    assert!(page.contains(r#"href="/s/other-skill""#));
    let (s, _) = t.report(&sk, &preset_id, "declined").await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // Only once.
    let (s, _) = t.report(&sk, &skill_id, "declined").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(t.pending(&sk).await.is_empty());

    // "Your requests" shows both, on either site.
    for (host, session) in [(HOST, &skills), (OTHER, &assistants)] {
        let (resp, page) = t.page("/web/requests", host, &[session]).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(page.contains("good-skill") && page.contains("good-preset"));
        assert!(
            page.contains(">Installed") && page.contains(">Declined"),
            "{page}"
        );
        assert!(!page.contains("/cancel"));
    }
    let (_, page) = t
        .page(&format!("/web/requests/{preset_id}"), OTHER, &[&assistants])
        .await;
    assert!(page.contains("You declined"), "{page}");

    // Pressing Install on what was installed says so; no new request.
    let (id, r, page) = t.install(HOST, &skills, "skill", "good-skill").await;
    assert_eq!((id.as_str(), r.as_str()), (skill_id.as_str(), "installed"));
    assert!(page.contains("Already installed"), "{page}");
    assert!(t.pending(&sk).await.is_empty());
    // A declined one can be asked for again.
    let (id, r, _) = t
        .install(OTHER, &assistants, "assistant", "good-preset")
        .await;
    assert_eq!(r, "sent");
    assert_ne!(id, preset_id);
}

#[tokio::test]
async fn signed_out_and_refused_presses() {
    let t = setup();
    catalog(&t).await;
    let author = new_key();
    t.publish(
        &author,
        "---\nname: gone-skill\ndescription: x\nversion: 1.0.0\ntags: []\ngroups: []\n---\nx\n",
    )
    .await;
    t.hub
        .store()
        .set_yanked("gone-skill", "1.0.0", true)
        .unwrap();

    // Signed out: no form, a sentence with the sign-in button instead.
    // Signed out: no form; item pages carry a sentence with the sign-in
    // button (the catalog has the header's).
    for (uri, host) in [
        ("/", HOST),
        ("/s/good-skill", HOST),
        ("/", OTHER),
        ("/a/good-preset", OTHER),
    ] {
        let (_, page) = t.page(uri, host, &[]).await;
        assert!(!page.contains(FORM), "{uri}");
        assert!(page.contains("Sign in with your PeckBoard"), "{uri}");
        if uri != "/" {
            assert!(
                page.contains("Sign in with your PeckBoard to install"),
                "{uri}: {page}"
            );
        }
    }
    let (resp, page) = t.page("/web/requests", HOST, &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(page.contains("Sign in with your PeckBoard to see"));

    let sk = new_key();
    let session = t.sign_in(&sk, HOST).await;
    let csrf = t.csrf(HOST, &session).await;
    let form = format!("csrf={csrf}&kind=skill&name=good-skill");
    let origin = format!("https://{HOST}");
    // A foreign or missing Origin.
    let (resp, _) = t
        .post(
            "/web/install",
            HOST,
            Some("https://evil.test"),
            &[&session],
            &form,
        )
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let (resp, _) = t.post("/web/install", HOST, None, &[&session], &form).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    // Missing or wrong CSRF token.
    let (resp, _) = t
        .post(
            "/web/install",
            HOST,
            Some(&origin),
            &[&session],
            "kind=skill&name=good-skill",
        )
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let (resp, _) = t
        .post(
            "/web/install",
            HOST,
            Some(&origin),
            &[&session],
            "csrf=nope&kind=skill&name=good-skill",
        )
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    // Not signed in.
    let (resp, page) = t
        .post("/web/install", HOST, Some(&origin), &[], &form)
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(page.contains("Sign in first"));
    // Unknown kind, unknown, yanked, or the wrong kind for the name.
    let (resp, _) = t.press(HOST, &session, "plugin", "good-skill").await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    for (kind, name) in [
        ("skill", "nope"),
        ("skill", "gone-skill"),
        ("skill", "good-preset"),
        ("assistant", "good-skill"),
    ] {
        let (resp, page) = t.press(HOST, &session, kind, name).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{kind} {name}");
        assert!(page.contains("This cannot be installed"));
    }
    assert!(t.pending(&sk).await.is_empty());
}

#[tokio::test]
async fn duplicates_cancel_expiry_cap_and_purge() {
    let t = setup();
    catalog(&t).await;
    let sk = new_key();
    let session = t.sign_in(&sk, HOST).await;
    let origin = format!("https://{HOST}");

    // A second press returns the same request.
    let (id, _, _) = t.install(HOST, &session, "skill", "good-skill").await;
    let (again, r, page) = t.install(HOST, &session, "skill", "good-skill").await;
    assert_eq!((again.as_str(), r.as_str()), (id.as_str(), "already"));
    assert!(page.contains("Already waiting") && page.contains(NEXT));
    assert_eq!(t.pending(&sk).await.len(), 1);

    // Cancel needs the CSRF token and this host's Origin.
    let cancel = format!("/web/requests/{id}/cancel");
    let csrf = t.csrf(HOST, &session).await;
    let (resp, _) = t.post(&cancel, HOST, Some(&origin), &[&session], "").await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let (resp, _) = t
        .post(
            &cancel,
            HOST,
            Some("https://evil.test"),
            &[&session],
            &format!("csrf={csrf}"),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    // Another key can't cancel it.
    let stranger = new_key();
    let theirs = t.sign_in(&stranger, HOST).await;
    let their_csrf = t.csrf(HOST, &theirs).await;
    t.post(
        &cancel,
        HOST,
        Some(&origin),
        &[&theirs],
        &format!("csrf={their_csrf}"),
    )
    .await;
    assert_eq!(t.pending(&sk).await.len(), 1);
    let (_, page) = t.page("/web/requests", HOST, &[&session]).await;
    assert!(page.contains(&cancel) && page.contains("Waiting for you to confirm"));
    let (resp, _) = t
        .post(
            &cancel,
            HOST,
            Some(&origin),
            &[&session],
            &format!("csrf={csrf}"),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/web/requests");
    assert!(t.pending(&sk).await.is_empty());
    let (_, page) = t.page("/web/requests", HOST, &[&session]).await;
    assert!(page.contains(">Cancelled"), "{page}");
    let (s, _) = t.report(&sk, &id, "installed").await;
    assert_eq!(
        s,
        StatusCode::NOT_FOUND,
        "a cancelled request can't be resolved"
    );

    // Expiry: a pending request older than 7 days is no longer served.
    let (id, r, _) = t.install(HOST, &session, "skill", "good-skill").await;
    assert_eq!(r, "sent");
    t.exec(
        "UPDATE install_requests SET created_at = ?2 WHERE id = ?1",
        rusqlite::params![id, now() - 8 * 24 * 3600],
    );
    assert!(t.pending(&sk).await.is_empty());
    let (s, _) = t.report(&sk, &id, "installed").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, page) = t
        .page(&format!("/web/requests/{id}"), HOST, &[&session])
        .await;
    assert!(page.contains("expired"), "{page}");
    let (_, page) = t.page("/s/good-skill", HOST, &[&session]).await;
    assert!(
        page.contains(FORM),
        "an expired request doesn't block the button"
    );
    let (fresh, r, _) = t.install(HOST, &session, "skill", "good-skill").await;
    assert_eq!(r, "sent");
    assert_ne!(fresh, id);

    // Purge: rows that ended over 30 days ago go when a request is made.
    let key: String = t
        .hub
        .store()
        .conn()
        .query_row(
            "SELECT public_key FROM install_requests WHERE id = ?1",
            [&fresh],
            |r| r.get(0),
        )
        .unwrap();
    t.exec(
        "UPDATE install_requests SET resolved_at = ?2 WHERE id = ?1",
        rusqlite::params![id, now() - 31 * 24 * 3600],
    );

    // The cap: 50 pending per key (one is pending already).
    for i in 0..49 {
        t.exec(
            "INSERT INTO install_requests (id, public_key, kind, name, version, site, browser, created_at)
             VALUES (?1, ?2, 'skill', ?3, '1.0.0', 'x', 'y', ?4)",
            rusqlite::params![format!("fill{i}"), key, format!("fill-{i}"), now()],
        );
    }
    assert_eq!(t.pending(&sk).await.len(), 50);
    let (resp, page) = t.press(HOST, &session, "skill", "other-skill").await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert!(page.contains("Too many requests are waiting"), "{page}");
    let n: i64 = t
        .hub
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM install_requests WHERE id = ?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 0, "the long-expired row was purged");
    // Pressing an item already pending still answers with it at the cap.
    let (again, r, _) = t.install(HOST, &session, "skill", "good-skill").await;
    assert_eq!((again.as_str(), r.as_str()), (fresh.as_str(), "already"));
    // Resolving one frees a slot.
    t.report(&sk, "fill0", "declined").await;
    let (_, r, _) = t.install(HOST, &session, "skill", "other-skill").await;
    assert_eq!(r, "sent");
}

#[tokio::test]
async fn a_banned_key_can_neither_ask_nor_read() {
    let t = setup();
    catalog(&t).await;
    let sk = new_key();
    let session = t.sign_in(&sk, HOST).await;
    let csrf = t.csrf(HOST, &session).await;
    t.install(HOST, &session, "skill", "good-skill").await;
    admin::ban(&t.hub.store(), &pk(&sk), true).unwrap();

    let (s, v) = t.signed(&sk, "GET", "/api/web/install-requests").await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("banned"))
    );
    let (_, page) = t.page("/s/good-skill", HOST, &[&session]).await;
    assert!(!page.contains(FORM));
    let (resp, _) = t
        .post(
            "/web/install",
            HOST,
            Some(&format!("https://{HOST}")),
            &[&session],
            &format!("csrf={csrf}&kind=skill&name=other-skill"),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let n: i64 = t
        .hub
        .store()
        .conn()
        .query_row("SELECT COUNT(*) FROM install_requests", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn install_pages_escape_everything() {
    let t = setup();
    let author = new_key();
    t.publish(&author, EVIL_SKILL).await;
    t.publish(&author, EVIL_PRESET).await;
    let sk = new_key();
    let skills = t.sign_in(&sk, HOST).await;
    let assistants = t.sign_in(&sk, OTHER).await;
    let (_, _, sent) = t.install(HOST, &skills, "skill", "evil-skill").await;
    t.install(OTHER, &assistants, "assistant", "evil-preset")
        .await;
    let (_, list) = t.page("/web/requests", HOST, &[&skills]).await;
    let (_, catalog) = t.page("/", HOST, &[&skills]).await;
    let (_, presets) = t.page("/", OTHER, &[&assistants]).await;
    let (_, skill) = t.page("/s/evil-skill", HOST, &[&skills]).await;
    let (_, preset) = t.page("/a/evil-preset", OTHER, &[&assistants]).await;
    for body in [&sent, &list, &catalog, &presets, &skill, &preset] {
        assert!(!body.contains("<script>"), "{body}");
        assert!(!body.contains("<b>"), "{body}");
        assert!(!body.contains("style="), "{body}");
    }
    assert!(catalog.contains("&lt;script&gt;"));
    assert!(preset.contains("&lt;script&gt;"));
}

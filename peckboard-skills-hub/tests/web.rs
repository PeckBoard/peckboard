//! Website sign-in from a PeckBoard, the handoff between hub sites,
//! registration, and the read-only pages, against an in-process router with
//! real Ed25519 signing.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use http_body_util::BodyExt;
use peckboard_skills_hub::{Config, Hub, api, auth, store};
use serde_json::{Value, json};
use tower::ServiceExt;

const HOST: &str = "skills.test";
const OTHER: &str = "assistant.test";
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:120.0) Gecko/20100101 Firefox/120.0";
const EXPIRED: &str = "That link has expired. Sign in again.";

struct T {
    hub: Arc<Hub>,
    app: Router,
    _dir: tempfile::TempDir,
}

fn setup_with(f: impl FnOnce(&mut Config)) -> T {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new("skills.test", dir.path().to_path_buf());
    cfg.new_key_pow_bits = 6;
    f(&mut cfg);
    let hub = Hub::open(cfg).unwrap();
    let app = api::router(hub.clone());
    T {
        hub,
        app,
        _dir: dir,
    }
}

fn setup() -> T {
    setup_with(|_| {})
}

/// Two hub hosts on the allow-list.
fn setup_hosts() -> T {
    setup_with(|c| c.hosts = vec![HOST.into(), OTHER.into()])
}

impl T {
    /// The cookie name actually sent for `base`.
    fn name(&self, base: &str) -> String {
        if self.hub.cfg.insecure_cookies {
            base.to_string()
        } else {
            format!("__Host-{base}")
        }
    }

    /// Every response: never an HSTS header (the load balancer sends it).
    async fn send(&self, req: Request<Body>) -> (Response, String) {
        let resp = self.app.clone().oneshot(req).await.unwrap();
        assert!(
            resp.headers()
                .get(header::STRICT_TRANSPORT_SECURITY)
                .is_none()
        );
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

    /// A form POST from a browser, with the given `Origin` (or none).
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

    async fn challenge(&self, sk: &SigningKey) -> (String, u32) {
        let key =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sk.verifying_key().to_bytes());
        let (_, b) = self
            .page(&format!("/api/challenge?public_key={key}"), HOST, &[])
            .await;
        let v: Value = serde_json::from_str(&b).unwrap();
        (
            v["nonce"].as_str().unwrap().to_string(),
            v["pow_difficulty"].as_u64().unwrap() as u32,
        )
    }

    async fn signed_with(
        &self,
        sk: &SigningKey,
        (nonce, bits): (String, u32),
        method: &str,
        path: &str,
    ) -> (StatusCode, Value) {
        let pow = auth::solve_pow(&nonce, bits);
        let sig = sk.sign(auth::request_message(method, path, &nonce, b"").as_bytes());
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("x-peck-key", pk(sk))
            .header("x-peck-nonce", nonce)
            .header("x-peck-pow", pow)
            .header("x-peck-signature", STANDARD.encode(sig.to_bytes()))
            .body(Body::empty())
            .unwrap();
        let (resp, b) = self.send(req).await;
        (
            resp.status(),
            serde_json::from_str(&b).unwrap_or(Value::Null),
        )
    }

    async fn signed(&self, sk: &SigningKey, method: &str, path: &str) -> (StatusCode, Value) {
        let c = self.challenge(sk).await;
        self.signed_with(sk, c, method, path).await
    }

    async fn publish(&self, sk: &SigningKey, md: &str) {
        let (nonce, bits) = self.challenge(sk).await;
        let pow = auth::solve_pow(&nonce, bits);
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

    /// Start a login in a browser on `host`: its login cookie pair and code.
    async fn start(&self, host: &str) -> (String, String) {
        let origin = format!("https://{host}");
        let (resp, body) = self.post("/web/login", host, Some(&origin), &[], "").await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER, "{body}");
        assert_eq!(location(&resp), "/web/login");
        let login = pair(&set_cookie(&resp, &self.name("pb_login")).unwrap());
        let (resp, body) = self.page("/web/login", host, &[&login]).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let code = between(&body, r#"aria-label="Your sign-in code">"#, "</p>").to_string();
        (login, code)
    }

    /// Start, approve with `sk`, claim on `host`: the session cookie pair.
    async fn sign_in(&self, sk: &SigningKey, host: &str) -> String {
        let (login, code) = self.start(host).await;
        let (s, v) = self
            .signed(sk, "POST", &format!("/api/web/login/{code}/approve"))
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let (resp, _) = self.page("/web/login", host, &[&login]).await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        pair(&set_cookie(&resp, &self.name("pb_session")).unwrap())
    }

    /// Handoff from `from` (signed in with `session`) to `to`: B's state
    /// cookie pair, the token, and every Location seen on the way.
    async fn handoff_token(
        &self,
        from: &str,
        to: &str,
        session: &str,
    ) -> (String, String, Vec<String>) {
        let (resp, _) = self
            .page(&format!("/web/handoff/start?from={from}"), to, &[])
            .await;
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(resp.headers()[header::REFERRER_POLICY], "no-referrer");
        let start_loc = location(&resp).to_string();
        let state = pair(&set_cookie(&resp, &self.name("pb_handoff")).unwrap());
        let path = match start_loc.strip_prefix(&format!("https://{from}")) {
            Some(p) => p.to_string(),
            None => start_loc.clone(),
        };
        let (resp, body) = self.page(&path, from, &[session]).await;
        assert_eq!(resp.status(), StatusCode::OK, "{body}");
        let token = between(&body, r#"name="token" value=""#, "\"").to_string();
        (state, token, vec![start_loc])
    }
}

fn set_cookies(resp: &Response) -> Vec<String> {
    resp.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect()
}

/// The whole `Set-Cookie` line for `name`.
fn set_cookie(resp: &Response, name: &str) -> Option<String> {
    set_cookies(resp)
        .into_iter()
        .find(|c| c.starts_with(&format!("{name}=")))
}

/// `name=value` from a `Set-Cookie` line, ready for a `Cookie` header.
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

#[tokio::test]
async fn sign_in_round_trip_list_and_revoke() {
    let t = setup();
    let sk = new_key();

    let (login, code) = t.start(HOST).await;
    assert_eq!(code.len(), 9, "{code}");
    assert_eq!(&code[4..5], "-");
    let (_, body) = t.page("/web/login", HOST, &[&login]).await;
    assert!(
        body.contains("Settings → Marketplace → Website account"),
        "{body}"
    );
    assert!(body.contains("Only approve a code that you see in your own browser."));
    assert!(body.contains(r#"<meta http-equiv="refresh" content="3">"#));
    // The only script is the hub's own, and none is inline.
    assert_eq!(body.matches("<script").count(), 1);
    assert!(body.contains(r#"<script src="/static/live."#), "{body}");

    // Lookup ignores case and the dash.
    let typed = code.replace('-', "").to_lowercase();
    let (s, v) = t
        .signed(&sk, "GET", &format!("/api/web/login/{typed}"))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["code"], code.as_str());
    assert_eq!(v["site"], HOST);
    assert_eq!(v["browser"], "Firefox on Linux");
    assert!(v["started_at"].as_str().unwrap().ends_with('Z'));
    assert!(v["expires_at"].as_str().is_some());

    // A second browser starts its own login; it can't claim the first one.
    let (other_login, other_code) = t.start(HOST).await;
    assert_ne!(other_code, code);

    let (s, v) = t
        .signed(&sk, "POST", &format!("/api/web/login/{code}/approve"))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["expires_at"].as_str().unwrap().ends_with('Z'));
    let key_id = auth::key_id(&pk(&sk));
    let handle = store::default_handle(&pk(&sk));
    assert_eq!(v["key_id"], key_id.as_str());
    assert_eq!(v["handle"], handle.as_str());
    // Approved: no longer offered for lookup, a second approve conflicts.
    let (s, _) = t
        .signed(&sk, "GET", &format!("/api/web/login/{code}"))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, v) = t
        .signed(&sk, "POST", &format!("/api/web/login/{code}/approve"))
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("already_used"))
    );

    let (resp, body) = t.page("/web/login", HOST, &[&other_login]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(set_cookie(&resp, "__Host-pb_session").is_none());
    assert!(body.contains(&other_code));
    // A made-up login secret gets nothing either.
    let (resp, body) = t
        .page("/web/login", HOST, &["__Host-pb_login=forged"])
        .await;
    assert!(set_cookie(&resp, "__Host-pb_session").is_none());
    assert!(body.contains("No sign-in is in progress"));
    // The plain name (which a sibling subdomain could plant) is ignored.
    let plain = login.replace("__Host-", "");
    let (resp, _) = t.page("/web/login", HOST, &[&plain]).await;
    assert!(set_cookies(&resp).iter().all(|c| !c.contains("pb_session")));

    // The browser that started it claims the session on its next load.
    let (resp, _) = t.page("/web/login", HOST, &[&login]).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/");
    let session = pair(&set_cookie(&resp, "__Host-pb_session").unwrap());
    assert!(
        set_cookie(&resp, "__Host-pb_login")
            .unwrap()
            .contains("Max-Age=0")
    );
    // Claimed: the code is gone, and the old login cookie claims nothing.
    let (s, _) = t
        .signed(&sk, "GET", &format!("/api/web/login/{code}"))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (resp, _) = t.page("/web/login", HOST, &[&login]).await;
    assert!(set_cookie(&resp, "__Host-pb_session").is_none());

    let (_, body) = t.page("/", HOST, &[&session]).await;
    assert!(
        body.contains(&format!(
            r#"<span class="txt">Signed in as</span> <strong>{handle}</strong> <small class="keyid">{key_id}</small>"#
        )),
        "{body}"
    );
    // The same token under the plain name is not a session.
    let (_, body) = t.page("/", HOST, &[&session.replace("__Host-", "")]).await;
    assert!(!body.contains("Signed in as"));

    let (s, v) = t.signed(&sk, "GET", "/api/web/sessions").await;
    assert_eq!(s, StatusCode::OK);
    let list = v["sessions"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{v}");
    assert_eq!(list[0]["site"], HOST);
    assert_eq!(list[0]["browser"], "Firefox on Linux");
    for f in ["created_at", "last_seen_at", "expires_at"] {
        assert!(list[0][f].as_str().is_some(), "{f}");
    }
    let id = list[0]["id"].as_str().unwrap().to_string();
    assert!(!session.contains(&id), "the id is not the token");

    // Another key neither sees nor revokes it.
    let stranger = new_key();
    let (_, v) = t.signed(&stranger, "GET", "/api/web/sessions").await;
    assert_eq!(v["sessions"], json!([]));
    let (s, v) = t
        .signed(&stranger, "DELETE", &format!("/api/web/sessions/{id}"))
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    let (_, body) = t.page("/", HOST, &[&session]).await;
    assert!(body.contains("Signed in as"));

    let (s, _) = t
        .signed(&sk, "DELETE", &format!("/api/web/sessions/{id}"))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, body) = t.page("/", HOST, &[&session]).await;
    assert!(!body.contains("Signed in as"));
    assert!(body.contains("Sign in with your PeckBoard"));
    let (s, _) = t
        .signed(&sk, "DELETE", &format!("/api/web/sessions/{id}"))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Unknown codes.
    let (s, v) = t.signed(&sk, "GET", "/api/web/login/AAAA-AAAA").await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    let (s, _) = t
        .signed(&sk, "POST", "/api/web/login/not-a-code/approve")
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn revoking_all_ends_every_session_of_the_key() {
    let t = setup();
    let sk = new_key();
    let a = t.sign_in(&sk, HOST).await;
    let b = t.sign_in(&sk, HOST).await;
    let other = new_key();
    let c = t.sign_in(&other, HOST).await;
    let (_, v) = t.signed(&sk, "GET", "/api/web/sessions").await;
    assert_eq!(v["sessions"].as_array().unwrap().len(), 2);
    let (s, _) = t.signed(&sk, "DELETE", "/api/web/sessions").await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    for session in [&a, &b] {
        let (_, body) = t.page("/", HOST, &[session]).await;
        assert!(!body.contains("Signed in as"));
    }
    let (_, body) = t.page("/", HOST, &[&c]).await;
    assert!(body.contains("Signed in as"), "another key's session stays");
}

#[tokio::test]
async fn expired_codes_are_refused_and_say_so() {
    let t = setup();
    let sk = new_key();
    let (login, code) = t.start(HOST).await;
    let (approved_login, approved_code) = t.start(HOST).await;
    let (s, _) = t
        .signed(
            &sk,
            "POST",
            &format!("/api/web/login/{approved_code}/approve"),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    t.hub
        .store()
        .conn()
        .execute("UPDATE web_logins SET expires_at = 0", [])
        .unwrap();

    let (s, _) = t
        .signed(&sk, "GET", &format!("/api/web/login/{code}"))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t
        .signed(&sk, "POST", &format!("/api/web/login/{code}/approve"))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for l in [&login, &approved_login] {
        let (resp, body) = t.page("/web/login", HOST, &[l]).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(set_cookie(&resp, "__Host-pb_session").is_none());
        assert!(body.contains("This code has expired"), "{body}");
        assert!(body.contains(r#"action="/web/login""#) && body.contains("Start again"));
    }
}

#[tokio::test]
async fn state_changing_posts_check_origin() {
    let t = setup();
    // Starting a login: missing, null and foreign origins are refused.
    for origin in [None, Some("null"), Some("https://evil.test")] {
        let (resp, body) = t.post("/web/login", HOST, origin, &[], "").await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{origin:?}");
        assert!(set_cookies(&resp).is_empty());
        assert!(body.contains("did not come from a PeckBoard site page"));
    }
    // With an allow-list: only https hub origins.
    let t = setup_hosts();
    for origin in ["http://skills.test", "https://evil.test"] {
        let (resp, _) = t.post("/web/login", HOST, Some(origin), &[], "").await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{origin}");
    }
    let (resp, _) = t
        .post("/web/login", HOST, Some("https://assistant.test"), &[], "")
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn logout_needs_its_own_origin_and_the_csrf_token() {
    let t = setup();
    let sk = new_key();
    let session = t.sign_in(&sk, HOST).await;
    let (_, body) = t.page("/", HOST, &[&session]).await;
    let csrf = between(&body, r#"name="csrf" value=""#, "\"").to_string();
    let form = format!("csrf={csrf}");
    let own = format!("https://{HOST}");

    for origin in [None, Some("null"), Some("https://evil.test")] {
        let (resp, _) = t
            .post("/web/logout", HOST, origin, &[&session], &form)
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{origin:?}");
    }
    for bad in ["", "csrf=wrong"] {
        let (resp, _) = t
            .post("/web/logout", HOST, Some(&own), &[&session], bad)
            .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{bad}");
    }
    let (_, body) = t.page("/", HOST, &[&session]).await;
    assert!(body.contains("Signed in as"));

    let (resp, _) = t
        .post("/web/logout", HOST, Some(&own), &[&session], &form)
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert!(
        set_cookie(&resp, "__Host-pb_session")
            .unwrap()
            .contains("Max-Age=0")
    );
    let (_, body) = t.page("/", HOST, &[&session]).await;
    assert!(!body.contains("Signed in as"));
    let (_, v) = t.signed(&sk, "GET", "/api/web/sessions").await;
    assert_eq!(v["sessions"], json!([]));
}

#[tokio::test]
async fn cookie_attributes() {
    let t = setup();
    let (resp, _) = t
        .post("/web/login", HOST, Some("https://skills.test"), &[], "")
        .await;
    let login = set_cookie(&resp, "__Host-pb_login").unwrap();
    for part in [
        "Path=/",
        "Max-Age=600",
        "HttpOnly",
        "SameSite=Lax",
        "Secure",
    ] {
        assert!(login.contains(part), "{part} in {login}");
    }
    let session_line = {
        let sk = new_key();
        let (login, code) = t.start(HOST).await;
        t.signed(&sk, "POST", &format!("/api/web/login/{code}/approve"))
            .await;
        let (resp, _) = t.page("/web/login", HOST, &[&login]).await;
        set_cookie(&resp, "__Host-pb_session").unwrap()
    };
    for part in ["Path=/", "HttpOnly", "SameSite=Lax", "Secure"] {
        assert!(session_line.contains(part), "{part} in {session_line}");
    }
    let max_age: i64 = between(&session_line, "Max-Age=", ";").parse().unwrap();
    assert!(
        (30 * 86400 - 60..=30 * 86400).contains(&max_age),
        "{max_age}"
    );
    let token = between(&session_line, "__Host-pb_session=", ";");
    assert_eq!(token.len(), 43, "32 bytes, base64url");
    for line in [&login, &session_line] {
        assert!(!line.to_ascii_lowercase().contains("domain"), "{line}");
    }

    // The explicit insecure test mode: plain names, no Secure, no Domain.
    let t = setup_with(|c| c.insecure_cookies = true);
    let (resp, _) = t
        .post("/web/login", HOST, Some("http://skills.test"), &[], "")
        .await;
    let login = set_cookie(&resp, "pb_login").unwrap();
    assert!(login.contains("Path=/") && login.contains("HttpOnly"));
    assert!(
        !login.contains("Secure") && !login.contains("Domain"),
        "{login}"
    );
    let session = t.sign_in(&new_key(), HOST).await;
    assert!(session.starts_with("pb_session="));
}

#[tokio::test]
async fn unknown_hosts_get_421_for_pages_only() {
    let t = setup_hosts();
    for (method, uri) in [
        ("GET", "/"),
        ("GET", "/s/x"),
        ("GET", "/web/login"),
        ("GET", "/web/site.css"),
        ("GET", "/web/handoff/start?from=skills.test"),
        ("POST", "/web/login"),
        ("POST", "/web/handoff"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "evil.test")
            .header(header::ORIGIN, "https://skills.test")
            .body(Body::empty())
            .unwrap();
        let (resp, body) = t.send(req).await;
        assert_eq!(resp.status(), StatusCode::MISDIRECTED_REQUEST, "{uri}");
        assert!(
            resp.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/plain")
        );
        assert_eq!(body.lines().count(), 1);
    }
    let (resp, _) = t.page("/", HOST, &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    // Machine routes answer on any host.
    let (resp, _) = t.page("/index.json", "evil.test", &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (resp, _) = t.page("/assistants/index.json", "evil.test", &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (s, _) = t.signed(&new_key(), "GET", "/api/web/sessions").await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn a_listed_host_without_a_site_shows_a_neutral_page() {
    let t = setup_with(|c| c.hosts = vec![HOST.into(), OTHER.into(), "memory.test".into()]);
    let (resp, body) = t.page("/", "memory.test", &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("default-src 'none'")
    );
    assert!(body.contains("Nothing to see here"));
    assert!(body.contains(r#"href="https://skills.test/""#));
    assert!(body.contains(r#"href="https://assistant.test/""#));
    // Not the skills catalog, and no way to sign in here.
    assert!(!body.contains("/web/login"));
    assert!(!body.contains("<form"));
    // `?site=` does not pick another site's catalog here.
    let (resp, body) = t.page("/?site=skills", "memory.test", &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(body.contains("Nothing to see here"));
    assert!(!body.contains("/web/login"));
    // Every other page, sign-in included: the same page, as a 404.
    for uri in ["/s/x", "/a/x", "/t/x", "/web/login", "/web/requests"] {
        let (resp, body) = t.page(uri, "memory.test", &[]).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri}");
        assert!(body.contains("Nothing to see here"), "{uri}");
    }
    let (resp, body) = t
        .post(
            "/web/login",
            "memory.test",
            Some("https://memory.test"),
            &[],
            "",
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert!(body.contains("Nothing to see here"));
    assert!(resp.headers().get(header::SET_COOKIE).is_none());
    // The stylesheet and the machine routes still answer there.
    let (resp, _) = t.page("/web/site.css", "memory.test", &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (resp, _) = t.page("/index.json", "memory.test", &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    // A site's own host is unchanged.
    let (resp, body) = t.page("/", HOST, &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(body.contains("/web/login"));
}

#[tokio::test]
async fn handoff_between_two_hosts() {
    let t = setup_hosts();
    let sk = new_key();
    let handle = store::default_handle(&pk(&sk));
    let session = t.sign_in(&sk, HOST).await;

    // Signed in: the link to the other site goes through the handoff.
    let (_, body) = t.page("/", HOST, &[&session]).await;
    assert!(
        body.contains(r#"href="https://assistant.test/web/handoff/start?from=skills.test""#),
        "{body}"
    );
    let (_, body) = t.page("/", HOST, &[]).await;
    assert!(body.contains(r#"href="https://assistant.test/""#), "{body}");

    // B/start: state cookie + redirect to A/authorize with the state hash.
    let (resp, _) = t
        .page("/web/handoff/start?from=skills.test", OTHER, &[])
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let loc = location(&resp).to_string();
    let prefix = "https://skills.test/web/handoff/authorize?to=assistant.test&state=";
    assert!(loc.starts_with(prefix), "{loc}");
    assert_eq!(loc[prefix.len()..].len(), 64);
    let state_line = set_cookie(&resp, "__Host-pb_handoff").unwrap();
    for part in [
        "Path=/",
        "Max-Age=120",
        "HttpOnly",
        "SameSite=Lax",
        "Secure",
    ] {
        assert!(state_line.contains(part), "{part} in {state_line}");
    }
    assert!(!state_line.contains("Domain"));
    let state = pair(&state_line);
    assert_eq!(
        loc[prefix.len()..],
        auth::sha256_hex(state.split_once('=').unwrap().1.as_bytes())
    );

    // A/authorize: the Continue page.
    let (resp, body) = t
        .page(
            loc.strip_prefix("https://skills.test").unwrap(),
            HOST,
            &[&session],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK, "{body}");
    let h = resp.headers();
    assert_eq!(h[header::REFERRER_POLICY], "strict-origin");
    let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    assert!(
        csp.contains("form-action 'self' https://skills.test https://assistant.test"),
        "{csp}"
    );
    assert!(body.contains(&format!("Continue to assistant.test as {handle}")));
    assert!(body.contains(r#"action="https://assistant.test/web/handoff""#));
    // Its CSP has no `script-src`, so the page carries no script at all.
    assert!(!csp.contains("script-src"), "{csp}");
    assert!(!body.contains("<script"), "{body}");
    let token = between(&body, r#"name="token" value=""#, "\"").to_string();
    assert_eq!(token.len(), 43);

    // B/handoff: the POST from A.
    let (resp, _) = t
        .post(
            "/web/handoff",
            OTHER,
            Some("https://skills.test"),
            &[&state],
            &format!("token={token}"),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "/");
    assert_eq!(resp.headers()[header::REFERRER_POLICY], "no-referrer");
    assert!(
        set_cookie(&resp, "__Host-pb_handoff")
            .unwrap()
            .contains("Max-Age=0")
    );
    let other_session = pair(&set_cookie(&resp, "__Host-pb_session").unwrap());
    assert_ne!(other_session, session);
    assert!(!loc.contains(&token), "the token is never in a URL");

    let (_, body) = t.page("/", OTHER, &[&other_session]).await;
    assert!(body.contains(&format!("Signed in as</span> <strong>{handle}</strong>")));
    // Already signed in on B: start just goes home.
    let (resp, _) = t
        .page(
            "/web/handoff/start?from=skills.test",
            OTHER,
            &[&other_session],
        )
        .await;
    assert_eq!(location(&resp), "/");

    // One session per site; revoking one leaves the other.
    let (_, v) = t.signed(&sk, "GET", "/api/web/sessions").await;
    let list = v["sessions"].as_array().unwrap();
    let mut sites: Vec<&str> = list.iter().map(|s| s["site"].as_str().unwrap()).collect();
    sites.sort();
    assert_eq!(sites, [OTHER, HOST]);
    let b_id = list.iter().find(|s| s["site"] == OTHER).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    t.signed(&sk, "DELETE", &format!("/api/web/sessions/{b_id}"))
        .await;
    let (_, body) = t.page("/", OTHER, &[&other_session]).await;
    assert!(!body.contains("Signed in as"));
    let (_, body) = t.page("/", HOST, &[&session]).await;
    assert!(body.contains("Signed in as"));

    // `from` must be another listed host.
    for from in ["evil.test", OTHER] {
        let (resp, _) = t
            .page(&format!("/web/handoff/start?from={from}"), OTHER, &[])
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{from}");
        assert!(set_cookie(&resp, "__Host-pb_handoff").is_none());
    }
}

#[tokio::test]
async fn authorize_when_signed_out_creates_no_token() {
    let t = setup_hosts();
    let state = "a".repeat(64);
    let (resp, _) = t
        .page(
            &format!("/web/handoff/authorize?to=assistant.test&state={state}"),
            HOST,
            &[],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(location(&resp), "https://assistant.test/");
    assert_eq!(resp.headers()[header::REFERRER_POLICY], "no-referrer");
    let n: i64 = t
        .hub
        .store()
        .conn()
        .query_row("SELECT COUNT(*) FROM web_handoffs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    // A target that isn't another listed host is refused outright.
    let session = t.sign_in(&new_key(), HOST).await;
    let (resp, _) = t
        .page(
            &format!("/web/handoff/authorize?to=evil.test&state={state}"),
            HOST,
            &[&session],
        )
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn handoff_refusals_burn_the_token() {
    let t = setup_hosts();
    let sk = new_key();
    let session = t.sign_in(&sk, HOST).await;
    let from_a = Some("https://skills.test");

    /// One refused POST, then the correct one: refused too (burned).
    async fn refused_then_burned(
        t: &T,
        token: &str,
        state: &str,
        host: &str,
        origin: Option<&str>,
        cookies: &[&str],
        case: &str,
    ) {
        let form = format!("token={token}");
        let (resp, body) = t.post("/web/handoff", host, origin, cookies, &form).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{case}");
        assert!(body.contains(EXPIRED), "{case}: {body}");
        assert!(set_cookie(&resp, "__Host-pb_session").is_none(), "{case}");
        assert_eq!(resp.headers()[header::REFERRER_POLICY], "no-referrer");
        let (resp, body) = t
            .post(
                "/web/handoff",
                OTHER,
                Some("https://skills.test"),
                &[state],
                &form,
            )
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{case}: not burned");
        assert!(body.contains(EXPIRED));
    }

    let cases: [(&str, &str, Option<&str>, bool); 5] = [
        ("no Origin", OTHER, None, true),
        ("Origin null", OTHER, Some("null"), true),
        ("non-hub Origin", OTHER, Some("https://evil.test"), true),
        (
            "own-host Origin",
            OTHER,
            Some("https://assistant.test"),
            true,
        ),
        // Posted to A instead of B (Origin B is a valid other hub there).
        (
            "wrong target host",
            HOST,
            Some("https://assistant.test"),
            true,
        ),
    ];
    for (case, host, origin, with_state) in cases {
        let (state, token, _) = t.handoff_token(HOST, OTHER, &session).await;
        let cookies: Vec<&str> = if with_state { vec![&state] } else { vec![] };
        refused_then_burned(&t, &token, &state, host, origin, &cookies, case).await;
    }

    let (state, token, _) = t.handoff_token(HOST, OTHER, &session).await;
    refused_then_burned(&t, &token, &state, OTHER, from_a, &[], "no state cookie").await;

    let (state, token, _) = t.handoff_token(HOST, OTHER, &session).await;
    let (other_state, _, _) = t.handoff_token(HOST, OTHER, &session).await;
    refused_then_burned(
        &t,
        &token,
        &state,
        OTHER,
        from_a,
        &[&other_state],
        "another browser's state cookie",
    )
    .await;

    // Second use.
    let (state, token, _) = t.handoff_token(HOST, OTHER, &session).await;
    let form = format!("token={token}");
    let (resp, _) = t
        .post("/web/handoff", OTHER, from_a, &[&state], &form)
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let (resp, body) = t
        .post("/web/handoff", OTHER, from_a, &[&state], &form)
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body.contains(EXPIRED));

    // Expired.
    let (state, token, _) = t.handoff_token(HOST, OTHER, &session).await;
    t.hub
        .store()
        .conn()
        .execute("UPDATE web_handoffs SET expires_at = 0", [])
        .unwrap();
    let (resp, body) = t
        .post(
            "/web/handoff",
            OTHER,
            from_a,
            &[&state],
            &format!("token={token}"),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body.contains(EXPIRED));

    // Every refusal above left only the one successful session on B.
    let (_, v) = t.signed(&sk, "GET", "/api/web/sessions").await;
    let on_b = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["site"] == OTHER)
        .count();
    assert_eq!(on_b, 1);
}

#[tokio::test]
async fn single_host_handoff_in_test_mode() {
    let t = setup_with(|c| c.insecure_cookies = true);
    let sk = new_key();
    let session = t.sign_in(&sk, HOST).await;
    assert!(session.starts_with("pb_session="));

    let (resp, _) = t
        .page("/web/handoff/start?from=skills.test", HOST, &[])
        .await;
    let loc = location(&resp).to_string();
    assert!(
        loc.starts_with("/web/handoff/authorize?to=skills.test&state="),
        "{loc}"
    );
    let state_line = set_cookie(&resp, "pb_handoff").unwrap();
    assert!(!state_line.contains("Secure") && state_line.contains("SameSite=Lax"));
    let state = pair(&state_line);

    let (resp, body) = t.page(&loc, HOST, &[&session]).await;
    assert_eq!(resp.headers()[header::REFERRER_POLICY], "strict-origin");
    assert!(body.contains(r#"action="/web/handoff""#), "{body}");
    let token = between(&body, r#"name="token" value=""#, "\"").to_string();

    // Missing or null Origin is refused even here.
    for origin in [None, Some("null")] {
        let (state, token, _) = t.handoff_token(HOST, HOST, &session).await;
        let (resp, _) = t
            .post(
                "/web/handoff",
                HOST,
                origin,
                &[&state],
                &format!("token={token}"),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{origin:?}");
    }

    let (resp, _) = t
        .post(
            "/web/handoff",
            HOST,
            Some("http://skills.test"),
            &[&state],
            &format!("token={token}"),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let new_session = pair(&set_cookie(&resp, "pb_session").unwrap());
    let (_, body) = t.page("/", HOST, &[&new_session]).await;
    assert!(body.contains("Signed in as"));
}

#[tokio::test]
async fn register_is_idempotent_and_refuses_banned_keys() {
    let t = setup();
    let sk = new_key();
    let (s, first) = t.signed(&sk, "POST", "/api/register").await;
    assert_eq!(s, StatusCode::OK, "{first}");
    let key_id = auth::key_id(&pk(&sk));
    assert_eq!(key_id.len(), 16);
    assert!(key_id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(first["key_id"], key_id.as_str());
    assert_eq!(first["handle"], store::default_handle(&pk(&sk)).as_str());
    assert_eq!(first["banned"], false);
    assert!(first["registered_at"].as_str().unwrap().ends_with('Z'));
    let (s, second) = t.signed(&sk, "POST", "/api/register").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(first, second);
    let rows: i64 = t
        .hub
        .store()
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM publishers WHERE public_key = ?1",
            [pk(&sk)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
    assert_eq!(auth::key_id(&pk(&sk)), key_id, "stable");

    // Banned between challenge and request: refused like every signed route.
    let c = t.challenge(&sk).await;
    t.hub.store().set_banned(&pk(&sk), true).unwrap();
    let (s, v) = t.signed_with(&sk, c, "POST", "/api/register").await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("banned"))
    );
}

const EVIL_SKILL: &str = "---\nname: evil-skill\ndescription: <script>alert('d')</script> & \"quoted\"\nversion: 1.0.0\ntags: [<b>tag</b>]\ngroups: []\n---\n<script>alert(\"body\")</script> & <img src=x onerror=alert(1)>\n";

const EVIL_PRESET: &str = "---\nname: evil-preset\ndescription: <script>summary</script> & 'x'\nversion: 1.0.0\ntags: []\ngroups: []\nkind: assistant\n---\n---\ntitle: <script>T</script> & \"x\"\nassistant_name: O'Brien\ncolor: \"#a1b2c3\"\n---\n<script>job</script> & \"j\" <b>bold</b>\n";

#[tokio::test]
async fn pages_escape_everything_they_show() {
    let t = setup();
    let sk = new_key();
    t.publish(&sk, EVIL_SKILL).await;
    t.publish(&sk, EVIL_PRESET).await;

    for (uri, host) in [
        ("/", HOST),
        ("/?q=evil", HOST),
        ("/?q=%3Cscript%3E%22%27", HOST),
        ("/s/evil-skill", HOST),
        ("/", "assistant.example"),
        ("/a/evil-preset", HOST),
    ] {
        let (resp, body) = t.page(uri, host, &[]).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert!(!body.contains("<script>"), "{uri}: {body}");
        assert!(!body.contains("<b>"), "{uri}: {body}");
        assert!(!body.contains("<img src=x"), "{uri}: {body}");
        assert!(!body.contains("style="), "{uri}: no inline styles");
        assert!(body.contains("&lt;script&gt;"), "{uri}: {body}");
    }
    let (_, body) = t.page("/s/evil-skill", HOST, &[]).await;
    assert!(body.contains("&amp; &quot;quoted&quot;"), "{body}");
    assert!(body.contains("&lt;script&gt;alert(&quot;body&quot;)&lt;/script&gt;"));
    let (_, body) = t.page("/a/evil-preset", HOST, &[]).await;
    assert!(body.contains("O&#39;Brien"), "{body}");
    assert!(body.contains("&lt;script&gt;job&lt;/script&gt; &amp; &quot;j&quot;"));
    // The colour dot: an SVG data URI in an <img>, no inline style.
    assert!(
        body.contains(r#"<img class="dot" src="data:image/svg+xml,"#)
            && body.contains("fill=&#39;%23a1b2c3&#39;"),
        "{body}"
    );
    // The search box echoes the query escaped, in an attribute.
    let (_, body) = t.page("/?q=%22%3E%3Cscript%3E", HOST, &[]).await;
    assert!(
        body.contains(r#"value="&quot;&gt;&lt;script&gt;""#),
        "{body}"
    );
    // Unknown names are a page, not an error.
    let (resp, _) = t.page("/s/nope", HOST, &[]).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let (resp, _) = t.page("/a/evil-skill", HOST, &[]).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "a skill isn't a preset"
    );
}

#[tokio::test]
async fn host_picks_the_page_and_machine_routes_are_unchanged() {
    let t = setup();
    let sk = new_key();
    t.publish(&sk, EVIL_SKILL).await;
    t.publish(&sk, EVIL_PRESET).await;

    let (resp, body) = t.page("/", "assistant.example", &[]).await;
    let h = resp.headers();
    // The one script is pinned by its exact URL; nothing else may run.
    let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(
        csp.starts_with("default-src 'none'; script-src https://assistant.example/static/live."),
        "{csp}"
    );
    assert!(!csp.contains("unsafe"), "{csp}");
    assert!(
        csp.contains("form-action 'self'; base-uri 'none';"),
        "{csp}"
    );
    assert_eq!(h.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(h.get(header::REFERRER_POLICY).unwrap(), "same-origin");
    assert!(
        body.contains(r#"aria-current="true">Assistants</a>"#),
        "{body}"
    );
    assert!(body.contains(r#"href="/a/evil-preset""#));
    assert!(!body.contains("evil-skill"));
    // No allow-list: relative site links.
    assert!(body.contains(r#"href="/?site=team""#));

    // The skills site shows both kinds; the assistant site starts on presets.
    let (_, body) = t.page("/", "skills.example", &[]).await;
    assert!(
        body.contains(r#"aria-current="true">All</a>"#)
            && body.contains(r#"href="/s/evil-skill""#)
            && body.contains(r#"href="/a/evil-preset""#)
    );
    let (_, body) = t.page("/", "10.0.0.1:8080", &[]).await;
    assert!(body.contains("Instructions your agents can install."));
    let (_, body) = t.page("/?site=team", "skills.example", &[]).await;
    assert!(
        body.contains("<h1>Teams</h1>") && body.contains("private unless an owner lists them"),
        "{body}"
    );
    let (_, body) = t.page("/", "team.example", &[]).await;
    assert!(body.contains("<h1>Teams</h1>"));

    let (resp, css) = t.page("/web/site.css", HOST, &[]).await;
    assert!(
        resp.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/css")
    );
    assert!(css.contains("--acc: #d4ff3a"), "the A1 theme");

    // JSON and documents are the same on every host.
    for host in ["assistant.example", "team.peckboard.com", HOST] {
        let (resp, body) = t.page("/index.json", host, &[]).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["skills"][0]["name"], "evil-skill");
        let (_, body) = t.page("/assistants/index.json", host, &[]).await;
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["skills"][0]["name"], "evil-preset");
        let (resp, _) = t.page("/skills/evil-skill/1.0.0/SKILL.md", host, &[]).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }
}

const DEVOPS_SKILL: &str = "---\nname: docker-doctor\ndescription: Finds out why a container will not start\nversion: 1.2.0\ntags: [docker]\ngroups: []\ncategory: devops\nworks_with: [claude, codex]\n---\nRead the logs first.\n";
const PLAIN_SKILL: &str = "---\nname: plain-words\ndescription: Rewrites docs for people\nversion: 0.3.0\ntags: []\ngroups: []\n---\nShort sentences.\n";
const HOME_PRESET: &str = "---\nname: home-concierge\ndescription: Runs the lights\nversion: 1.0.0\ntags: []\ngroups: []\nkind: assistant\ncategory: home\n---\n---\ntitle: Home Concierge\nassistant_name: Hearth\ncolor: \"#22aa55\"\n---\nTurn the lights on and off when asked.\n";

/// Where `needle` first appears in `body` (for order checks).
fn at(body: &str, needle: &str) -> usize {
    body.find(needle)
        .unwrap_or_else(|| panic!("{needle} not in {body}"))
}

#[tokio::test]
async fn marketplace_filters_detail_and_dashboard() {
    let t = setup();
    let author = new_key();
    t.publish(&author, DEVOPS_SKILL).await;
    t.publish(&author, PLAIN_SKILL).await;
    t.publish(&author, HOME_PRESET).await;
    let handle = store::default_handle(&pk(&author));
    let (doctor, plain, home) = (
        r#"href="/s/docker-doctor""#,
        r#"href="/s/plain-words""#,
        r#"href="/a/home-concierge""#,
    );

    // The index carries the item metadata (defaults filled in).
    let (_, body) = t.page("/index.json", HOST, &[]).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    let entry = |name: &str| {
        v["skills"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .cloned()
            .unwrap()
    };
    assert_eq!(entry("docker-doctor")["category"], "devops");
    assert_eq!(
        entry("docker-doctor")["works_with"],
        serde_json::json!(["claude", "codex"])
    );
    assert_eq!(entry("plain-words")["category"], "other");
    assert_eq!(
        entry("plain-words")["works_with"],
        serde_json::json!(["any"])
    );
    assert!(
        entry("plain-words")["published_at"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );

    // One marketplace for both kinds; filters are query parameters.
    let (_, body) = t.page("/", HOST, &[]).await;
    assert!(body.contains(doctor) && body.contains(plain) && body.contains(home));
    assert!(body.contains("3 results"));
    let (_, body) = t.page("/?cat=devops", HOST, &[]).await;
    assert!(body.contains(doctor) && !body.contains(plain) && !body.contains(home));
    assert!(
        body.contains(r#"<span class="fchip">DevOps<a href="/" "#),
        "{body}"
    );
    assert!(body.contains(r#"<a class="clear" href="/">Clear all</a>"#));
    assert!(
        body.contains(
            r#"aria-checked="true" href="/"><i aria-hidden="true"></i>DevOps<small>1</small>"#
        ),
        "{body}"
    );
    let (_, body) = t.page("/?works=codex", HOST, &[]).await;
    assert!(body.contains(doctor) && !body.contains(plain));
    let (_, body) = t.page("/?type=assistant", HOST, &[]).await;
    assert!(body.contains(home) && !body.contains(doctor));
    let (_, body) = t.page("/?cat=home&cat=devops", HOST, &[]).await;
    assert!(body.contains(doctor) && body.contains(home) && !body.contains(plain));
    let (_, body) = t
        .page(&format!("/?by={handle}&q=rewrites"), HOST, &[])
        .await;
    assert!(body.contains(plain) && !body.contains(doctor), "{body}");
    let (_, body) = t.page("/?by=nobody", HOST, &[]).await;
    assert!(body.contains("Nothing matches.") && body.contains("Clear the filters"));
    // Malformed values are dropped, never echoed into a link.
    let (_, body) = t
        .page("/?cat=bogus&works=Bad!&sort=evil&page=x", HOST, &[])
        .await;
    assert!(body.contains("3 results") && !body.contains("fchip"));
    assert!(!body.contains("bogus") && !body.contains("Bad!"));
    // Sorting.
    let (_, body) = t.page("/?sort=name", HOST, &[]).await;
    assert!(at(&body, doctor) < at(&body, home) && at(&body, home) < at(&body, plain));
    // The assistant site starts on presets; `type=all` widens it.
    let (_, body) = t.page("/", "assistant.example", &[]).await;
    assert!(body.contains(home) && !body.contains(doctor));
    let (_, body) = t.page("/?type=all", "assistant.example", &[]).await;
    assert!(body.contains(home) && body.contains(doctor));

    // The item page: metadata, versions, the install panel.
    let (_, body) = t.page("/s/docker-doctor", HOST, &[]).await;
    assert!(
        body.contains("skill · @") && body.contains("· v1.2.0 · 0 installs ·"),
        "{body}"
    );
    assert!(body.contains("<p>Claude, Codex.</p>"));
    assert!(body.contains(r#"<ul class="vers"><li><span>1.2.0</span>"#));
    assert!(body.contains(r#"href="/?cat=devops">DevOps</a>"#), "{body}");
    assert!(body.contains("Sign in with your PeckBoard to install this."));

    // Signed in: Send to <server>, a live status hook, My PeckBoard.
    let sk = new_key();
    let me = store::default_handle(&pk(&sk));
    let session = t.sign_in(&sk, HOST).await;
    let (_, body) = t.page("/s/docker-doctor", HOST, &[&session]).await;
    assert!(body.contains(&format!(">Send to {me}</button>")), "{body}");
    assert!(body.contains(
        r#"data-live-topic="install_request" data-live-kind="skill" data-live-name="docker-doctor""#
    ));
    assert!(body.contains(r#"<a href="/web/me">My PeckBoard</a>"#));

    // The dashboard: signed out a prompt, signed in a shell for its own key.
    let (resp, body) = t.page("/web/me", HOST, &[]).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(body.contains("Sign in with your PeckBoard to see"));
    let author_session = t.sign_in(&author, HOST).await;
    for part in [
        "",
        "/skills",
        "/assistants",
        "/teams",
        "/published",
        "/activity",
    ] {
        let (resp, body) = t
            .page(&format!("/web/me{part}"), HOST, &[&author_session])
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "{part}");
        assert!(body.contains(r#"data-live-topic="dashboard""#), "{part}");
        assert!(
            body.contains(r#"aria-current="page">My PeckBoard</a>"#),
            "{part}"
        );
    }
    let (_, body) = t.page("/web/me/published", HOST, &[&author_session]).await;
    assert!(body.contains(doctor) && body.contains(home), "{body}");
    assert!(body.contains(r#"data-live-action="unpublish" data-live-class="confirm""#));
    assert!(body.contains(r#"<input type="hidden" name="item_kind" value="skill"><input type="hidden" name="name" value="docker-doctor">"#));
    let (_, body) = t.page("/web/me/published", HOST, &[&session]).await;
    assert!(body.contains("Nothing published yet.") && !body.contains(doctor));
    let (resp, _) = t.page("/web/me/nope", HOST, &[&session]).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // Without script a form post is refused in words; nothing is sent.
    let (resp, body) = t
        .post(
            "/web/me/act",
            HOST,
            Some("https://skills.test"),
            &[&session],
            "csrf=x",
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    assert!(body.contains("Nothing was sent."));
}

//! The live channels (`API.md`, "Live Updates", "Server Live Channel" and
//! "Website Actions"): who may open them, the caps, and the relay between a
//! page and a PeckBoard server, over real sockets with a fake server.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use peckboard_skill_format::live::{self as wire};
use peckboard_skills_hub::{Config, Hub, api, auth};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite};
use tower::ServiceExt;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct T {
    hub: Arc<Hub>,
    app: Router,
    addr: SocketAddr,
    _dir: tempfile::TempDir,
}

async fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new("skills.test", dir.path().to_path_buf());
    cfg.new_key_pow_bits = 6;
    cfg.insecure_cookies = true;
    let hub = Hub::open(cfg).unwrap();
    let app = api::router(hub.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = app
        .clone()
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });
    T {
        hub,
        app,
        addr,
        _dir: dir,
    }
}

fn key(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

fn pk(sk: &SigningKey) -> String {
    STANDARD.encode(sk.verifying_key().to_bytes())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// A browser's cookies after signing in.
struct Browser {
    session: String,
    csrf: String,
}

impl T {
    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.addr.port())
    }

    fn origin(&self) -> String {
        format!("http://{}", self.host())
    }

    async fn send(&self, mut req: Request<Body>) -> (StatusCode, HeaderMap, String) {
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
        req.headers_mut()
            .insert(header::HOST, HeaderValue::from_str(&self.host()).unwrap());
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn get(&self, uri: &str, cookie: &str) -> (StatusCode, HeaderMap, String) {
        let mut b = Request::get(uri);
        if !cookie.is_empty() {
            b = b.header(header::COOKIE, cookie);
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    async fn post(
        &self,
        uri: &str,
        content_type: &str,
        cookie: &str,
        body: String,
    ) -> (StatusCode, HeaderMap, String) {
        let mut b = Request::post(uri)
            .header(header::ORIGIN, self.origin())
            .header(header::CONTENT_TYPE, content_type);
        if !cookie.is_empty() {
            b = b.header(header::COOKIE, cookie);
        }
        self.send(b.body(Body::from(body)).unwrap()).await
    }

    async fn signed(
        &self,
        sk: &SigningKey,
        method: &str,
        path: &str,
        body: &str,
    ) -> (StatusCode, Value) {
        let key = URL_SAFE_NO_PAD.encode(sk.verifying_key().to_bytes());
        let (_, _, b) = self
            .get(&format!("/api/challenge?public_key={key}"), "")
            .await;
        let c: Value = serde_json::from_str(&b).unwrap();
        let nonce = c["nonce"].as_str().unwrap();
        let pow = auth::solve_pow(nonce, c["pow_difficulty"].as_u64().unwrap() as u32);
        let sig = sk.sign(auth::request_message(method, path, nonce, body.as_bytes()).as_bytes());
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("x-peck-key", pk(sk))
            .header("x-peck-nonce", nonce)
            .header("x-peck-pow", pow)
            .header("x-peck-signature", STANDARD.encode(sig.to_bytes()))
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, _, b) = self.send(req).await;
        (status, serde_json::from_str(&b).unwrap_or(Value::Null))
    }

    async fn register(&self, sk: &SigningKey) {
        let (s, v) = self.signed(sk, "POST", "/api/register", "").await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    /// Sign in a browser for `sk`, with a browser key when `with_key`.
    async fn sign_in(&self, sk: &SigningKey, with_key: bool) -> Browser {
        let form = if with_key {
            format!(
                "browser_key_alg=ed25519&browser_key={}",
                URL_SAFE_NO_PAD.encode([7u8; 32])
            )
        } else {
            String::new()
        };
        let (s, headers, b) = self
            .post("/web/login", "application/x-www-form-urlencoded", "", form)
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{b}");
        let login = cookie_pair(&headers, "pb_login");
        let (_, _, page) = self.get("/web/login", &login).await;
        let code = between(&page, r#"aria-label="Your sign-in code">"#, "</p>");
        let path = format!("/api/web/login/{code}");
        let (s, looked) = self.signed(sk, "GET", &path, "").await;
        assert_eq!(s, StatusCode::OK, "{looked}");
        assert_eq!(looked["browser_key"].is_object(), with_key);
        let body = json!({ "browser_key_fingerprint": looked["browser_key_fingerprint"] });
        let (s, approved) = self
            .signed(sk, "POST", &format!("{path}/approve"), &body.to_string())
            .await;
        assert_eq!(s, StatusCode::OK, "{approved}");
        assert_eq!(approved["approval_id"].as_str().unwrap().len(), 24);
        let (s, headers, b) = self.get("/web/login", &login).await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{b}");
        let session = cookie_pair(&headers, "pb_session");
        let (_, _, page) = self.get("/", &session).await;
        let csrf = between(&page, r#"name="csrf" value=""#, "\"");
        Browser { session, csrf }
    }

    async fn browser_socket(
        &self,
        origin: Option<&str>,
        cookie: Option<&str>,
    ) -> Result<Socket, StatusCode> {
        let mut req = format!("ws://{}/web/live", self.host())
            .into_client_request()
            .unwrap();
        if let Some(o) = origin {
            req.headers_mut()
                .insert("origin", HeaderValue::from_str(o).unwrap());
        }
        if let Some(c) = cookie {
            req.headers_mut()
                .insert("cookie", HeaderValue::from_str(c).unwrap());
        }
        open(req).await.map_err(|(status, _)| status)
    }

    /// `/api/live` with a handshake signed at `time` with `nonce`.
    async fn server_socket_with(
        &self,
        sk: &SigningKey,
        signer: &SigningKey,
        time: i64,
        nonce: &str,
    ) -> Result<Socket, (StatusCode, String)> {
        let message = wire::handshake_message(&self.host(), wire::LIVE_PATH, time, nonce, &pk(sk));
        let mut req = format!("ws://{}/api/live", self.host())
            .into_client_request()
            .unwrap();
        let h = req.headers_mut();
        h.insert("x-peck-key", HeaderValue::from_str(&pk(sk)).unwrap());
        h.insert(
            "x-peck-live-time",
            HeaderValue::from_str(&time.to_string()).unwrap(),
        );
        h.insert("x-peck-live-nonce", HeaderValue::from_str(nonce).unwrap());
        h.insert(
            "x-peck-signature",
            HeaderValue::from_str(&STANDARD.encode(signer.sign(message.as_bytes()).to_bytes()))
                .unwrap(),
        );
        open(req).await
    }

    /// A connected fake server that has read its `hello`.
    async fn server_socket(&self, sk: &SigningKey) -> Socket {
        let nonce = hex::encode(rand::random::<[u8; 16]>());
        let mut ws = self
            .server_socket_with(sk, sk, now(), &nonce)
            .await
            .unwrap_or_else(|e| panic!("handshake refused: {e:?}"));
        assert_eq!(next_json(&mut ws).await["type"], "hello");
        ws
    }
}

async fn open(
    req: tungstenite::handshake::client::Request,
) -> Result<Socket, (StatusCode, String)> {
    match connect_async(req).await {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::Error::Http(resp)) => Err((
            StatusCode::from_u16(resp.status().as_u16()).unwrap(),
            resp.body()
                .as_ref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default(),
        )),
        Err(e) => panic!("{e}"),
    }
}

async fn next(ws: &mut Socket) -> Message {
    tokio::time::timeout(Duration::from_secs(10), ws.next())
        .await
        .expect("no frame in time")
        .expect("socket ended")
        .expect("socket error")
}

async fn next_json(ws: &mut Socket) -> Value {
    loop {
        match next(ws).await {
            Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("unexpected frame: {other:?}"),
        }
    }
}

/// The next frame `pick` accepts.
async fn wait_for(ws: &mut Socket, pick: impl Fn(&Value) -> bool) -> Value {
    loop {
        let v = next_json(ws).await;
        if pick(&v) {
            return v;
        }
    }
}

/// The close code the hub ends the socket with.
async fn close_code(ws: &mut Socket) -> u16 {
    loop {
        match next(ws).await {
            Message::Close(Some(frame)) => return frame.code.into(),
            Message::Close(None) => panic!("closed without a code"),
            _ => {}
        }
    }
}

async fn say(ws: &mut Socket, value: Value) {
    use futures_util::SinkExt;
    ws.send(Message::text(value.to_string())).await.unwrap();
}

fn cookie_pair(headers: &HeaderMap, name: &str) -> String {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{name}=")))
        .and_then(|v| v.split(';').next())
        .unwrap()
        .to_string()
}

fn between(s: &str, start: &str, end: &str) -> String {
    let from = s.find(start).unwrap_or_else(|| panic!("no {start} in {s}")) + start.len();
    let to = s[from..].find(end).unwrap() + from;
    s[from..to].to_string()
}

/// A `POST /web/actions` body renaming an assistant. The hub does not check
/// the signature, only its shape.
fn rename_action(t: &T, sk: &SigningKey, csrf: &str) -> String {
    let payload = json!({
        "v": 1,
        "server": auth::key_id(&pk(sk)),
        "host": "127.0.0.1",
        "ts": now(),
        "nonce": "0123456789abcdef0123456789abcdef",
        "action": {"kind": "rename_assistant", "params": {"assistant_id": "a1", "name": "Pam"}},
    });
    let _ = t;
    json!({
        "csrf": csrf,
        "signed": {
            "payload": payload.to_string(),
            "signature": URL_SAFE_NO_PAD.encode([1u8; 64]),
        },
    })
    .to_string()
}

/// A `POST /web/actions` body approving a join request as admin.
fn admin_approve_action(sk: &SigningKey, csrf: &str) -> String {
    let payload = json!({
        "v": 1,
        "server": auth::key_id(&pk(sk)),
        "host": "127.0.0.1",
        "ts": now(),
        "nonce": "fedcba9876543210fedcba9876543210",
        "action": {"kind": "approve_join", "params": {
            "team_id": "0123456789abcdef0123456789abcdef",
            "request_id": "r1",
            "role": "admin",
        }},
    });
    json!({
        "csrf": csrf,
        "signed": {
            "payload": payload.to_string(),
            "signature": URL_SAFE_NO_PAD.encode([1u8; 64]),
        },
    })
    .to_string()
}
#[tokio::test]
async fn the_browser_socket_needs_this_sites_origin_and_a_cookie() {
    let t = setup().await;
    let sk = key(1);
    let browser = t.sign_in(&sk, false).await;
    let cookie = browser.session.as_str();
    for origin in [None, Some("null"), Some("http://evil.test")] {
        let err = t.browser_socket(origin, Some(cookie)).await.err();
        assert_eq!(err, Some(StatusCode::FORBIDDEN), "{origin:?}");
    }
    let origin = t.origin();
    let err = t.browser_socket(Some(&origin), None).await.err();
    assert_eq!(err, Some(StatusCode::FORBIDDEN));
    let mut ws = t.browser_socket(Some(&origin), Some(cookie)).await.unwrap();
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["signed_in"], true);
    // Push only: a data frame from the page ends the socket.
    say(&mut ws, json!({"type": "subscribe"})).await;
    assert_eq!(close_code(&mut ws).await, wire::close::BAD_FRAME);
    // The poll fallback takes the same cookies and no foreign origin.
    let (s, _, body) = t.get("/web/live/state", cookie).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains(r#""topic":"dashboard""#), "{body}");
    let (s, _, _) = t.get("/web/live/state", "").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn sockets_are_capped_per_session_and_closed_on_sign_out() {
    let t = setup().await;
    let browser = t.sign_in(&key(1), false).await;
    let origin = t.origin();
    let mut open = Vec::new();
    for _ in 0..wire::MAX_SOCKETS_PER_SESSION {
        let mut ws = t
            .browser_socket(Some(&origin), Some(&browser.session))
            .await
            .unwrap();
        assert_eq!(next_json(&mut ws).await["type"], "hello");
        open.push(ws);
    }
    let mut extra = t
        .browser_socket(Some(&origin), Some(&browser.session))
        .await
        .unwrap();
    assert_eq!(close_code(&mut extra).await, wire::close::TOO_MANY);
    let (s, _, _) = t
        .post(
            "/web/logout",
            "application/x-www-form-urlencoded",
            &browser.session,
            format!("csrf={}", browser.csrf),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(close_code(&mut open[0]).await, wire::close::SIGNED_OUT);
}

#[tokio::test]
async fn the_server_handshake_refuses_forgery_staleness_and_replay() {
    let t = setup().await;
    let (sk, other) = (key(2), key(3));
    let nonce = "00112233445566778899aabbccddeeff";
    let code = |r: Result<Socket, (StatusCode, String)>| {
        let (status, body) = r.expect_err("refused");
        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        (status, v["code"].as_str().unwrap_or("").to_string())
    };
    let got = code(t.server_socket_with(&sk, &sk, now(), nonce).await);
    assert_eq!(got, (StatusCode::FORBIDDEN, "not_registered".into()));
    t.register(&sk).await;
    // The refused nonce was not remembered (an unregistered key must not
    // fill the cache): the same handshake now works.
    let first = t.server_socket_with(&sk, &sk, now(), nonce).await;
    assert!(first.is_ok(), "{:?}", first.err());
    let n2 = "10112233445566778899aabbccddeeff";
    let got = code(t.server_socket_with(&sk, &other, now(), n2).await);
    assert_eq!(got, (StatusCode::UNAUTHORIZED, "bad_signature".into()));
    let got = code(t.server_socket_with(&sk, &sk, now() - 600, n2).await);
    assert_eq!(got, (StatusCode::UNAUTHORIZED, "stale_handshake".into()));
    // A good handshake once; the same one again is a replay.
    let n3 = "20112233445566778899aabbccddeeff";
    let time = now();
    let _ws = t.server_socket_with(&sk, &sk, time, n3).await.unwrap();
    let got = code(t.server_socket_with(&sk, &sk, time, n3).await);
    assert_eq!(got, (StatusCode::UNAUTHORIZED, "nonce_invalid".into()));
    // Enough failures and the address is turned away before any check.
    for i in 0..wire::MAX_FAILED_HANDSHAKES_PER_ADDRESS {
        let nonce = format!("{i:032x}");
        let _ = t.server_socket_with(&sk, &other, now(), &nonce).await;
    }
    let n4 = "30112233445566778899aabbccddeeff";
    let got = code(t.server_socket_with(&sk, &sk, now(), n4).await);
    assert_eq!(got, (StatusCode::TOO_MANY_REQUESTS, "rate_limited".into()));
}

#[tokio::test]
async fn a_website_install_request_is_pushed_to_the_server_and_its_end_to_the_page() {
    let t = setup().await;
    let sk = key(8);
    let md = "---\nname: good-skill\ndescription: A helpful skill\nversion: 1.0.0\ntags: []\ngroups: []\n---\nDo the thing.\n";
    let challenge = URL_SAFE_NO_PAD.encode(sk.verifying_key().to_bytes());
    let (_, _, b) = t
        .get(&format!("/api/challenge?public_key={challenge}"), "")
        .await;
    let c: Value = serde_json::from_str(&b).unwrap();
    let nonce = c["nonce"].as_str().unwrap();
    let pow = auth::solve_pow(nonce, c["pow_difficulty"].as_u64().unwrap() as u32);
    let sig = sk.sign(auth::publish_message(nonce, md).as_bytes());
    let body = json!({
        "skill_md": md, "public_key": pk(&sk), "nonce": nonce, "pow": pow,
        "signature": STANDARD.encode(sig.to_bytes()),
    });
    let (s, _, b) = t
        .post("/api/publish", "application/json", "", body.to_string())
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");

    let browser = t.sign_in(&sk, false).await;
    let mut server = t.server_socket(&sk).await;
    let origin = t.origin();
    let mut page = t
        .browser_socket(Some(&origin), Some(&browser.session))
        .await
        .unwrap();
    assert_eq!(next_json(&mut page).await["type"], "hello");
    let (s, headers, b) = t
        .post(
            "/web/install",
            "application/x-www-form-urlencoded",
            &browser.session,
            format!("csrf={}&kind=skill&name=good-skill", browser.csrf),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{b}");
    let pushed = wait_for(&mut server, |v| v["type"] == "install_request").await;
    assert_eq!(pushed["request"]["name"], "good-skill");
    let id = pushed["request"]["id"].as_str().unwrap().to_string();
    assert!(headers[header::LOCATION].to_str().unwrap().contains(&id));
    let (s, v) = t
        .signed(
            &sk,
            "POST",
            &format!("/api/web/install-requests/{id}/result"),
            r#"{"result":"declined"}"#,
        )
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    wait_for(&mut page, |v| {
        v["event"]["topic"] == "install_request" && v["event"]["state"] == "declined"
    })
    .await;
}

#[tokio::test]
async fn one_socket_per_key_the_newest_wins() {
    let t = setup().await;
    let sk = key(4);
    t.register(&sk).await;
    let mut first = t.server_socket(&sk).await;
    let _second = t.server_socket(&sk).await;
    assert_eq!(close_code(&mut first).await, wire::close::REPLACED);
    assert!(t.hub.live.is_online(&pk(&sk)));
}

#[tokio::test]
async fn an_action_goes_to_the_server_and_its_result_comes_back() {
    let t = setup().await;
    let sk = key(5);
    let browser = t.sign_in(&sk, true).await;
    let json_type = "application/json";

    // Nothing is queued for a server that is not connected.
    let (s, _, body) = t
        .post(
            "/web/actions",
            json_type,
            &browser.session,
            rename_action(&t, &sk, &browser.csrf),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("server_offline"), "{body}");

    let mut server = t.server_socket(&sk).await;
    let origin = t.origin();
    let mut page = t
        .browser_socket(Some(&origin), Some(&browser.session))
        .await
        .unwrap();
    assert_eq!(next_json(&mut page).await["type"], "hello");
    // The server is asked for its dashboard and what it sends reaches the page.
    wait_for(&mut server, |v| v["type"] == "want_dashboard").await;
    say(
        &mut server,
        json!({"type": "dashboard", "snapshot": {
            "generated_at": "2026-12-01T10:00:00Z", "server_label": "Home box",
            "version": "0.1.180", "items": [], "assistants": [], "teams": [],
            "pending_confirmations": 0,
        }}),
    )
    .await;
    wait_for(&mut page, |v| {
        v["event"]["topic"] == "dashboard" && v["event"]["snapshot"]["server_label"] == "Home box"
    })
    .await;

    // A wrong CSRF token, and a plain form post without script.
    let (s, _, _) = t
        .post(
            "/web/actions",
            json_type,
            &browser.session,
            rename_action(&t, &sk, "wrong"),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, headers, page_body) = t
        .post(
            "/web/actions",
            "application/x-www-form-urlencoded",
            &browser.session,
            "csrf=x".into(),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(page_body.contains("needs JavaScript"), "{page_body}");
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );

    // An admin-role join approval is never relayed: it is made in PeckBoard.
    let (s, _, body) = t
        .post(
            "/web/actions",
            json_type,
            &browser.session,
            admin_approve_action(&sk, &browser.csrf),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("admin_in_peckboard"), "{body}");

    let (s, _, body) = t
        .post(
            "/web/actions",
            json_type,
            &browser.session,
            rename_action(&t, &sk, &browser.csrf),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    let accepted: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(accepted["class"], "direct");
    let id = accepted["id"].as_str().unwrap().to_string();
    let (_, _, body) = t.get(&format!("/web/actions/{id}"), &browser.session).await;
    assert!(body.contains(r#""status":"sent""#), "{body}");

    let action = wait_for(&mut server, |v| v["type"] == "action").await;
    assert_eq!(action["request"]["id"], id.as_str());
    assert_eq!(action["request"]["approval_id"].as_str().unwrap().len(), 24);
    // Another server cannot answer for this one.
    let stranger = key(6);
    t.register(&stranger).await;
    let mut wrong = t.server_socket(&stranger).await;
    say(
        &mut wrong,
        json!({"type": "action_result", "result": {"id": id, "status": "failed"}}),
    )
    .await;
    say(
        &mut server,
        json!({"type": "action_result", "result": {"id": id, "status": "done"}}),
    )
    .await;
    let event = wait_for(&mut page, |v| v["event"]["topic"] == "action").await;
    assert_eq!(event["event"]["result"]["status"], "done");
    let (_, _, body) = t.get(&format!("/web/actions/{id}"), &browser.session).await;
    assert!(body.contains(r#""status":"done""#), "{body}");
    // Another session does not see it.
    let other = t.sign_in(&sk, true).await;
    let (s, _, _) = t.get(&format!("/web/actions/{id}"), &other.session).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // A session without a browser key cannot act.
    let keyless = t.sign_in(&sk, false).await;
    let (s, _, body) = t
        .post(
            "/web/actions",
            json_type,
            &keyless.session,
            rename_action(&t, &sk, &keyless.csrf),
        )
        .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("no_browser_key"), "{body}");
}

#[tokio::test]
async fn pages_pin_the_script_and_nothing_else_is_script() {
    let t = setup().await;
    let (_, headers, page) = t.get("/", "").await;
    let src = between(&page, r#"<script src=""#, "\"");
    assert!(
        src.starts_with("/static/live.") && src.ends_with(".js"),
        "{src}"
    );
    assert!(page.contains("integrity=\"sha256-"));
    let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(
        csp.contains(&format!("script-src http://{}{src};", t.host())),
        "{csp}"
    );
    assert!(
        csp.contains(&format!("connect-src 'self' ws://{}", t.host())),
        "{csp}"
    );
    assert!(csp.contains("trusted-types 'none'"), "{csp}");
    let (s, headers, script) = t.get(&src, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    assert!(!script.contains("innerHTML"));
    for uri in ["/index.json", "/static/live.0000.js", "/nope"] {
        let (_, headers, _) = t.get(uri, "").await;
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{uri}");
    }
}

#[tokio::test]
async fn website_actions_show_in_the_activity_pane_with_escaped_server_text() {
    let t = setup().await;
    let sk = key(8);
    let browser = t.sign_in(&sk, true).await;
    let mut server = t.server_socket(&sk).await;
    let (s, _, body) = t
        .post(
            "/web/actions",
            "application/json",
            &browser.session,
            rename_action(&t, &sk, &browser.csrf),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, _, page) = t.get("/web/me/activity", &browser.session).await;
    assert!(
        page.contains("Asked to rename an assistant; sent, no answer yet"),
        "{page}"
    );
    wait_for(&mut server, |v| v["type"] == "action").await;
    let origin = t.origin();
    let mut activity_events = t
        .browser_socket(Some(&origin), Some(&browser.session))
        .await
        .unwrap();
    assert_eq!(next_json(&mut activity_events).await["type"], "hello");
    say(
        &mut server,
        json!({"type": "action_result", "result": {
            "id": id, "status": "failed", "code": "internal",
            "message": "<script>alert(1)</script>",
        }}),
    )
    .await;
    // The hub records the activity before publishing the action result.
    wait_for(&mut activity_events, |event| {
        event["event"]["topic"] == "action" && event["event"]["result"]["id"] == id.as_str()
    })
    .await;
    let (_, _, page) = t.get("/web/me/activity", &browser.session).await;
    assert!(page.contains("Could not rename an assistant"), "{page}");
    assert!(
        page.contains(&format!(
            r#"data-live-action-states="{{&quot;{id}&quot;:&quot;failed&quot;}}""#
        )),
        "{page}"
    );
    assert!(page.contains("&lt;script&gt;alert(1)"), "{page}");
    assert!(!page.contains("<script>alert(1)"), "{page}");
    assert!(!page.contains("sent, no answer yet"), "{page}");
}

#[tokio::test]
async fn one_address_cannot_flood_sign_ins_or_page_sockets() {
    let t = setup().await;
    // 20 sign-ins per address per ten minutes (`live::MAX_LOGINS_PER_ADDRESS`),
    // then 429; the codes already waiting are untouched.
    for i in 0..20 {
        let (s, _, b) = t
            .post(
                "/web/login",
                "application/x-www-form-urlencoded",
                "",
                String::new(),
            )
            .await;
        assert_eq!(s, StatusCode::SEE_OTHER, "{i}: {b}");
    }
    let (s, _, b) = t
        .post(
            "/web/login",
            "application/x-www-form-urlencoded",
            "",
            String::new(),
        )
        .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{b}");
    assert!(b.contains("rate_limited"), "{b}");

    // 60 `/web/live` attempts per address per minute, then 429.
    let origin = t.origin();
    for _ in 0..60 {
        let err = t.browser_socket(Some(&origin), None).await.err();
        assert_eq!(err, Some(StatusCode::FORBIDDEN));
    }
    let err = t.browser_socket(Some(&origin), None).await.err();
    assert_eq!(err, Some(StatusCode::TOO_MANY_REQUESTS));
}

#[tokio::test]
async fn a_page_that_floods_pings_is_cut_off() {
    use futures_util::SinkExt;
    let t = setup().await;
    let browser = t.sign_in(&key(9), false).await;
    let origin = t.origin();
    let mut ws = t
        .browser_socket(Some(&origin), Some(&browser.session))
        .await
        .unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
    for _ in 0..40 {
        let _ = ws.send(Message::Ping(Default::default())).await;
    }
    assert_eq!(close_code(&mut ws).await, wire::close::BAD_FRAME);
}

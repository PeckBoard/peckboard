//! Browser sign-in, the handoff between hub sites, the read-only web
//! pages and install requests (see `API.md`, "Website Sign-In", "Web
//! Pages" and "Install Requests"; requests live in [`install`]).
//!
//! There are no accounts: a browser session belongs to an install key. The
//! website cannot reach the user's PeckBoard (it sits on a home network),
//! so sign-in works like a TV device code. The browser starts a pending
//! login and shows a short code; the user types it into their own PeckBoard,
//! which approves it with a signed request ([`crate::api::verify_signed`]);
//! the browser's next page load turns the approved login into a session.
//! The session is only ever issued to the browser holding the login's
//! `pb_login` secret, so a code shown to someone else can't hand them (or
//! fixate on them) a session.
//!
//! Cookies are host-only (`__Host-` prefix, no `Domain`): other things live
//! under peckboard.com that the hub does not run. Each hub site therefore
//! has its own session; signing in on one carries over to another through
//! the handoff (`/web/handoff*`), whose token travels only in a POST body
//! and is bound to the browser that asked (a state cookie) and the target
//! host.
//!
//! Every state-changing browser request checks `Origin` ([`origin_ok`]):
//! SameSite keeps other sites out, but not sibling subdomains. Nothing here
//! reads `X-Forwarded-*` (the proxy passes client-supplied values on).
//!
//! Only hashes of the login secret, the session token and the handoff token
//! are stored.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{Extensions, HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::api::{ApiError, ApiResult, read_body, verify_signed};
use crate::{Config, Hub, auth, rfc3339_at};
use peckboard_skill_format::actions::BrowserKey;
use peckboard_skill_format::live::{BrowserEvent, HubToServer, LoginState};

pub mod dashboard;
pub mod install;
pub mod live;
pub mod market;
pub mod pages;
pub mod teams;
pub mod versions;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS web_logins (
    code TEXT PRIMARY KEY,
    secret_hash TEXT NOT NULL,
    site TEXT NOT NULL,
    browser TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    approved_key TEXT,
    session_expires_at INTEGER
);
CREATE INDEX IF NOT EXISTS web_logins_secret ON web_logins(secret_hash);
CREATE INDEX IF NOT EXISTS web_logins_started ON web_logins(started_at);
CREATE TABLE IF NOT EXISTS web_sessions (
    id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    public_key TEXT NOT NULL,
    site TEXT NOT NULL,
    browser TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS web_sessions_key ON web_sessions(public_key, created_at);
CREATE INDEX IF NOT EXISTS web_sessions_expires ON web_sessions(expires_at);
CREATE TABLE IF NOT EXISTS web_handoffs (
    token_hash TEXT PRIMARY KEY,
    public_key TEXT NOT NULL,
    target_host TEXT NOT NULL,
    state_hash TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    session_expires_at INTEGER NOT NULL
);
"#;

/// Cookie base names; see [`cookie_name`] for what is actually sent.
pub const LOGIN_COOKIE: &str = "pb_login";
pub const SESSION_COOKIE: &str = "pb_session";
pub const HANDOFF_COOKIE: &str = "pb_handoff";
/// How long a code can be approved and claimed.
const LOGIN_TTL: i64 = 10 * 60;
const SESSION_TTL: i64 = 30 * 24 * 3600;
/// The handoff state cookie, and the one-time token it is checked against.
const HANDOFF_STATE_TTL: i64 = 120;
const HANDOFF_TOKEN_TTL: i64 = 60;
/// Live pending logins kept at once. A full table refuses new sign-ins
/// (429) instead of evicting others' codes; one address may start at most
/// `live::MAX_LOGINS_PER_ADDRESS` per ten minutes.
const MAX_PENDING: i64 = 10_000;
const MAX_SESSIONS_PER_KEY: i64 = 20;
/// `last_seen_at` is written at most this often (seconds), so page views
/// don't each cost a write.
const SEEN_EVERY: i64 = 60;
/// No 0/O, 1/I/L: the code is read off one screen and typed into another.
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const MAX_SIGNED_BODY: usize = 16 * 1024;
const MAX_FORM_BODY: usize = 4 * 1024;

pub fn routes(r: Router<Arc<Hub>>, hub: &Arc<Hub>) -> Router<Arc<Hub>> {
    // Pages and `/web/*` answer only on known hosts; the machine routes
    // keep answering on any host.
    let site = Router::new()
        .route("/", get(pages::home))
        .route("/s/{name}", get(market::skill_page))
        .route("/a/{name}", get(market::preset_page))
        .route("/m/{name}", get(market::memory_page))
        .route("/assistants/{name}/versions", get(versions::versions_page))
        .route("/web/me", get(dashboard::overview))
        .route("/web/me/act", post(dashboard::act_without_script))
        .route("/web/me/{part}", get(dashboard::part))
        .route("/t/{team}", get(teams::team_page))
        .route("/web/teams/{id}/join", post(teams::join))
        .route("/web/site.css", get(pages::css))
        .route("/web/login", get(login_page).post(start_login))
        .route("/web/logout", post(logout))
        .route("/web/handoff/start", get(handoff_start))
        .route("/web/handoff/authorize", get(handoff_authorize))
        .route("/web/handoff", post(handoff_finish))
        .route("/web/install", post(install::install))
        .route("/web/requests", get(install::requests_page))
        .route("/web/requests/{id}", get(install::request_page))
        .route("/web/requests/{id}/cancel", post(install::cancel))
        .route("/web/live", get(live::socket))
        .route("/web/live/state", get(live::state))
        .route("/web/actions", post(live::post_action))
        .route("/web/actions/{id}", get(live::action_status))
        .route("/static/{file}", get(live::script))
        .route_layer(axum::middleware::from_fn_with_state(
            hub.clone(),
            known_host,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            hub.clone(),
            live::page_security,
        ));
    r.route("/api/web/login/{code}", get(lookup))
        .route("/api/web/login/{code}/approve", post(approve))
        .route("/api/web/sessions", get(list_sessions).delete(revoke_all))
        .route("/api/web/sessions/{id}", delete(revoke))
        .route("/api/web/install-requests", get(install::list_pending))
        .route(
            "/api/web/install-requests/{id}/result",
            post(install::report_result),
        )
        .merge(site)
}

/// 421 for a page or `/web/*` request on a host outside
/// `PECKBOARD_HUB_HOSTS` (when that is set). A listed host with no site of
/// its own (`memory.…`) gets a neutral page instead of another site's, and
/// offers no sign-in (only the stylesheet is served there).
async fn known_host(State(hub): State<Arc<Hub>>, req: Request, next: Next) -> Response {
    let host = pages::request_host(req.headers(), req.uri());
    if hub.cfg.host_allowed(&host) {
        if !hub.cfg.hosts.is_empty()
            && pages::site_of_host(&host).is_none()
            && req.uri().path() != "/web/site.css"
        {
            let front = req.method() == axum::http::Method::GET && req.uri().path() == "/";
            return pages::no_site(&hub.cfg.hosts, front);
        }
        return next.run(req).await;
    }
    (
        StatusCode::MISDIRECTED_REQUEST,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "This PeckBoard site is not served on this host name.\n",
    )
        .into_response()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

fn hash(secret: &str) -> String {
    auth::sha256_hex(secret.as_bytes())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ── cookies ─────────────────────────────────────────────────────────────

/// `__Host-<base>`: the browser only accepts it Secure, host-only and on
/// `Path=/`, so a sibling subdomain can neither plant nor shadow it. The
/// explicit insecure test mode (plain HTTP) can't use the prefix and sends
/// the plain name.
fn cookie_name(cfg: &Config, base: &str) -> String {
    if cfg.insecure_cookies {
        base.to_string()
    } else {
        format!("__Host-{base}")
    }
}

/// The first value of cookie `name` in the request.
pub(crate) fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty() && v.len() <= 128)
}

fn get_cookie(cfg: &Config, headers: &HeaderMap, base: &str) -> Option<String> {
    cookie_value(headers, &cookie_name(cfg, base))
}

/// A `Set-Cookie` value: host-only (never a `Domain`), `Path=/`, HttpOnly,
/// SameSite=Lax, and Secure outside the test mode.
fn set_cookie(cfg: &Config, base: &str, value: &str, max_age: i64) -> HeaderValue {
    let mut c = format!(
        "{}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Lax",
        cookie_name(cfg, base)
    );
    if !cfg.insecure_cookies {
        c.push_str("; Secure");
    }
    HeaderValue::from_str(&c).unwrap_or_else(|_| HeaderValue::from_static("x=; Max-Age=0"))
}

fn see_other(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_string())]).into_response()
}

fn no_referrer(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

// ── origin check ────────────────────────────────────────────────────────

/// Which origins a state-changing browser request may come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OriginRule {
    /// This host only (logout).
    SameHost,
    /// Any hub host (starting a login).
    AnyHub,
    /// Another hub host (the handoff's cross-site POST).
    OtherHub,
}

/// The `Origin` check every state-changing browser request makes. It must
/// be `https://<a host in PECKBOARD_HUB_HOSTS>` allowed by `rule`; with no
/// list (tests, local runs) its host must be the request's own host, over
/// http or https. A missing or `null` Origin is refused.
fn origin_ok(cfg: &Config, headers: &HeaderMap, host: &str, rule: OriginRule) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    if authority.is_empty() || authority.contains(['/', '@', '?', '#']) {
        return false;
    }
    let origin_host = pages::strip_port(authority).to_ascii_lowercase();
    if cfg.hosts.is_empty() {
        return matches!(scheme, "http" | "https") && origin_host == host;
    }
    scheme == "https"
        && cfg.host_allowed(&origin_host)
        && match rule {
            OriginRule::SameHost => origin_host == host,
            OriginRule::AnyHub => true,
            OriginRule::OtherHub => origin_host != host,
        }
}

// ── sessions ────────────────────────────────────────────────────────────

/// The signed-in browser's session on this host.
pub struct WebSession {
    pub id: String,
    /// The install key the session belongs to.
    pub public_key: String,
    pub expires_at: i64,
    token: String,
}

impl WebSession {
    /// The CSRF token every same-site state-changing form carries. Derived
    /// from the session token, which only this browser's cookie holds: a
    /// page elsewhere can't read it, and the token can't be turned back
    /// into the session.
    pub fn csrf(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(format!(
            "peckboard-hub-csrf-v1\n{}",
            self.token
        )))
    }

    pub fn check_csrf(&self, given: &str) -> bool {
        ct_eq(self.csrf().as_bytes(), given.as_bytes())
    }
}

/// The request's live session on this host, if its key isn't banned.
pub fn current_session(hub: &Hub, headers: &HeaderMap) -> ApiResult<Option<WebSession>> {
    let Some(token) = get_cookie(&hub.cfg, headers, SESSION_COOKIE) else {
        return Ok(None);
    };
    let now = now();
    let store = hub.store();
    let row: Option<(String, String, i64, i64)> = store
        .conn()
        .query_row(
            "SELECT s.id, s.public_key, s.last_seen_at, s.expires_at FROM web_sessions s
             WHERE s.token_hash = ?1 AND s.expires_at > ?2
               AND NOT EXISTS (SELECT 1 FROM publishers p
                               WHERE p.public_key = s.public_key AND p.banned = 1)",
            params![hash(&token), now],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((id, public_key, seen, expires_at)) = row else {
        return Ok(None);
    };
    if now - seen >= SEEN_EVERY {
        store.conn().execute(
            "UPDATE web_sessions SET last_seen_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
    }
    Ok(Some(WebSession {
        id,
        public_key,
        expires_at,
        token,
    }))
}

/// A new session row for `key` on `site`, keeping the key's newest
/// [`MAX_SESSIONS_PER_KEY`]. Returns the cookie token.
fn create_session(
    conn: &Connection,
    key: &str,
    site: &str,
    browser: &str,
    now: i64,
    expires: i64,
) -> rusqlite::Result<String> {
    let token = random_token();
    let id = hex::encode(rand::random::<[u8; 12]>());
    conn.execute(
        "INSERT INTO web_sessions
           (id, token_hash, public_key, site, browser, created_at, last_seen_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)",
        params![id, hash(&token), key, site, browser, now, expires],
    )?;
    conn.execute(
        "DELETE FROM web_sessions WHERE public_key = ?1 AND id NOT IN
           (SELECT id FROM web_sessions WHERE public_key = ?1
            ORDER BY created_at DESC, rowid DESC LIMIT ?2)",
        params![key, MAX_SESSIONS_PER_KEY],
    )?;
    Ok(token)
}

/// 303 to `/` with a new session cookie.
fn signed_in_redirect(cfg: &Config, token: &str, max_age: i64) -> Response {
    let mut resp = see_other("/");
    resp.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(cfg, SESSION_COOKIE, token, max_age),
    );
    resp
}

fn purge(conn: &Connection, now: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM web_logins WHERE expires_at <= ?1", [now])?;
    conn.execute("DELETE FROM web_sessions WHERE expires_at <= ?1", [now])?;
    conn.execute("DELETE FROM web_handoffs WHERE expires_at <= ?1", [now])?;
    Ok(())
}

// ── codes and labels ────────────────────────────────────────────────────

fn new_code() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| CODE_ALPHABET[rng.gen_range(0..CODE_ALPHABET.len())] as char)
        .collect()
}

/// `XXXX-XXXX`.
fn display_code(code: &str) -> String {
    format!("{}-{}", &code[..4], &code[4..])
}

/// The stored form of a typed code: case and the dash don't matter.
fn normalize_code(s: &str) -> Option<String> {
    let c: String = s
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (c.len() == 8 && c.bytes().all(|b| CODE_ALPHABET.contains(&b))).then_some(c)
}

/// "Firefox on Linux" from a User-Agent: a fixed vocabulary, so nothing
/// the browser sends is ever shown back verbatim.
pub fn browser_label(ua: &str) -> String {
    let browser = [
        ("Edg/", "Edge"),
        ("OPR/", "Opera"),
        ("Firefox/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ]
    .iter()
    .find(|(needle, _)| ua.contains(needle))
    .map(|(_, name)| *name);
    let os = [
        ("Windows", "Windows"),
        ("Android", "Android"),
        ("iPhone", "iOS"),
        ("iPad", "iOS"),
        ("CrOS", "ChromeOS"),
        ("Mac OS X", "macOS"),
        ("Linux", "Linux"),
    ]
    .iter()
    .find(|(needle, _)| ua.contains(needle))
    .map(|(_, name)| *name);
    match (browser, os) {
        (Some(b), Some(o)) => format!("{b} on {o}"),
        (Some(b), None) => b.to_string(),
        (None, Some(o)) => format!("a browser on {o}"),
        (None, None) => "a browser".to_string(),
    }
}

fn request_browser(headers: &HeaderMap) -> String {
    browser_label(
        headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
    )
}

/// A field of an urlencoded form body. Only for values with no escapes
/// (tokens are base64url); anything else simply won't match.
fn form_field<'a>(body: &'a str, name: &str) -> &'a str {
    body.split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == name)
        .map_or("", |(_, v)| v)
}

// ── sign-in (browser side) ──────────────────────────────────────────────

/// `POST /web/login`: start a pending login and send the browser to the
/// page that shows its code.
async fn start_login(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    extensions: Extensions,
    body: Body,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    if !origin_ok(&hub.cfg, &headers, &host, OriginRule::AnyHub) {
        let ctx = pages::ctx(&hub, &headers, &uri, None)?;
        return Ok(pages::bad_origin(&ctx));
    }
    // A cap per address (counted like the live sockets: the proxy's
    // `X-Real-IP`, else the peer), so one address cannot fill the table.
    if !hub
        .live
        .login_start_allowed(&crate::live::client_address(&headers, &extensions))
    {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many sign-ins started from this address. Wait a few minutes.",
        ));
    }
    // Both fields are optional: the browser key its script made, and the
    // handle of the server to tell about this sign-in.
    let body = read_body(body, MAX_FORM_BODY).await?;
    let form = std::str::from_utf8(&body).unwrap_or("");
    let key = browser_key(
        &install::form_param(form, "browser_key_alg"),
        install::form_param(form, "browser_key"),
    );
    let handle = install::form_param(form, "handle");
    let site = if host.is_empty() {
        "an unknown site".to_string()
    } else {
        host
    };
    let browser = request_browser(&headers);
    let secret = random_token();
    let now = now();
    let store = hub.store();
    let conn = store.conn();
    purge(conn, now)?;
    let live: i64 = conn.query_row("SELECT COUNT(*) FROM web_logins", [], |r| r.get(0))?;
    if live >= MAX_PENDING {
        // Never push out other people's pending codes to make room.
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many sign-ins are waiting right now. Try again in a few minutes.",
        ));
    }
    let mut inserted = false;
    for _ in 0..8 {
        let n = conn.execute(
            "INSERT OR IGNORE INTO web_logins
               (code, secret_hash, site, browser, started_at, expires_at,
                browser_key_alg, browser_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                new_code(),
                hash(&secret),
                site,
                browser,
                now,
                now + LOGIN_TTL,
                key.as_ref().map(|k| k.alg.as_str()),
                key.as_ref().map(|k| k.public_key.as_str()),
            ],
        )?;
        if n == 1 {
            inserted = true;
            break;
        }
    }
    if !inserted {
        return Err(ApiError::internal(anyhow::anyhow!("no free sign-in code")));
    }
    // Tell the named server, if it is connected. No code goes with it: the
    // user still types the one their own browser shows.
    if !handle.is_empty() {
        // Anyone can post this, so it costs a lookup or two, not one per
        // connected server: the chosen handle, else a default one.
        let chosen: Option<String> = conn
            .query_row(
                "SELECT public_key FROM publishers WHERE handle = ?1",
                [&handle],
                |r| r.get(0),
            )
            .optional()?;
        let server = chosen.or_else(|| {
            hub.live
                .online_keys()
                .into_iter()
                .find(|k| crate::store::default_handle(k) == handle)
        });
        // A key that chose another handle no longer answers to its default.
        if let Some(server) = server
            && store.handle(&server)? == handle
        {
            hub.live.push_login_pending(
                &server,
                &HubToServer::LoginPending {
                    site: site.clone(),
                    browser: browser.clone(),
                    expires_at: rfc3339_at(now + LOGIN_TTL),
                },
            );
        }
    }
    let mut resp = see_other("/web/login");
    resp.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(&hub.cfg, LOGIN_COOKIE, &secret, LOGIN_TTL),
    );
    Ok(resp)
}

/// `(code, site, browser, expires_at, approved_key, session_expires_at)`.
type LoginRow = (String, String, String, i64, Option<String>, Option<i64>);

/// `GET /web/login`: the code while it waits, the session once approved.
async fn login_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    let ctx = pages::ctx(&hub, &headers, &uri, None)?;
    let clear_login = set_cookie(&hub.cfg, LOGIN_COOKIE, "", 0);
    let Some(secret) = get_cookie(&hub.cfg, &headers, LOGIN_COOKIE) else {
        if ctx.signed_in.is_some() {
            return Ok(see_other("/"));
        }
        return Ok(pages::login_none(&ctx));
    };
    let now = now();
    let mut store = hub.store();
    let row: Option<LoginRow> = store
        .conn()
        .query_row(
            "SELECT code, site, browser, expires_at, approved_key, session_expires_at
             FROM web_logins WHERE secret_hash = ?1",
            [hash(&secret)],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let mut resp = match row {
        None => pages::login_none(&ctx),
        // An expired row reads as expired, approved or not.
        Some((code, _, _, expires_at, ..)) if now >= expires_at => {
            store
                .conn()
                .execute("DELETE FROM web_logins WHERE code = ?1", [&code])?;
            pages::login_expired(&ctx)
        }
        Some((code, site, browser, _, Some(key), session_expires)) => {
            let expires = session_expires.unwrap_or(now + SESSION_TTL);
            let tx = store.conn_mut().transaction()?;
            let token = create_session(&tx, &key, &site, &browser, now, expires)?;
            // The browser key PeckBoard approved goes with the session.
            tx.execute(
                "UPDATE web_sessions SET approval_id =
                   (SELECT approval_id FROM web_logins WHERE code = ?1)
                 WHERE token_hash = ?2",
                params![code, hash(&token)],
            )?;
            tx.execute("DELETE FROM web_logins WHERE code = ?1", [&code])?;
            tx.commit()?;
            signed_in_redirect(&hub.cfg, &token, expires - now)
        }
        Some((code, _, _, expires_at, None, _)) => {
            let key = login_browser_key(store.conn(), &code)?;
            return Ok(pages::login_pending(
                &ctx,
                &display_code(&code),
                expires_at - now,
                key.as_ref().map(BrowserKey::fingerprint).as_deref(),
            ));
        }
    };
    resp.headers_mut().append(header::SET_COOKIE, clear_login);
    Ok(resp)
}

/// `POST /web/logout` (same-host Origin and the CSRF token).
async fn logout(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    if !origin_ok(&hub.cfg, &headers, &host, OriginRule::SameHost) {
        let ctx = pages::ctx(&hub, &headers, &uri, None)?;
        return Ok(pages::bad_origin(&ctx));
    }
    // The router disables axum's body limit, so cap the form here.
    let body = read_body(body, MAX_FORM_BODY).await?;
    let csrf = form_field(std::str::from_utf8(&body).unwrap_or(""), "csrf");
    if let Some(session) = current_session(&hub, &headers)? {
        if !session.check_csrf(csrf) {
            let ctx = pages::ctx(&hub, &headers, &uri, None)?;
            return Ok(pages::form_expired(&ctx));
        }
        hub.store()
            .conn()
            .execute("DELETE FROM web_sessions WHERE id = ?1", [&session.id])?;
        hub.live.close_session(&session.id);
    }
    let mut resp = see_other("/");
    resp.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(&hub.cfg, SESSION_COOKIE, "", 0),
    );
    Ok(resp)
}

// ── handoff between hub sites ───────────────────────────────────────────
//
// A = the site the user is signed in on, B = the one they go to.
// B/start sets a state cookie and sends the browser to A/authorize with the
// state's hash; A (signed in) mints a one-time token bound to the key, B
// and that hash, and shows a "Continue" button that POSTs the token to B;
// B checks Origin, the token and the state cookie, and creates its own
// session. The token never appears in a URL (the proxy logs query strings).

#[derive(Deserialize)]
struct HandoffQuery {
    from: Option<String>,
    to: Option<String>,
    state: Option<String>,
}

/// Whether `other` may be the other end of a handoff with `host`: another
/// listed host, or, with no list (tests, local runs), this same host.
fn handoff_peer(cfg: &Config, host: &str, other: &str) -> bool {
    if cfg.hosts.is_empty() {
        other == host
    } else {
        other != host && cfg.host_allowed(other)
    }
}

/// `https://<host><path>`, or just the path on a single-host setup.
fn url_on(cfg: &Config, host: &str, path: &str) -> String {
    if cfg.hosts.is_empty() {
        path.to_string()
    } else {
        format!("https://{host}{path}")
    }
}

/// `GET B/web/handoff/start?from=A`.
async fn handoff_start(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<HandoffQuery>,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    let ctx = pages::ctx(&hub, &headers, &uri, None)?;
    if ctx.signed_in.is_some() {
        return Ok(no_referrer(see_other("/")));
    }
    let from = q.from.unwrap_or_default().to_ascii_lowercase();
    if !handoff_peer(&hub.cfg, &host, &from) {
        return Ok(no_referrer(pages::bad_request(&ctx)));
    }
    let state = random_token();
    let path = format!("/web/handoff/authorize?to={host}&state={}", hash(&state));
    let mut resp = see_other(&url_on(&hub.cfg, &from, &path));
    resp.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(&hub.cfg, HANDOFF_COOKIE, &state, HANDOFF_STATE_TTL),
    );
    Ok(no_referrer(resp))
}

/// `GET A/web/handoff/authorize?to=B&state=<hash>`: the Continue page.
async fn handoff_authorize(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<HandoffQuery>,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    let ctx = pages::ctx(&hub, &headers, &uri, None)?;
    let to = q.to.unwrap_or_default().to_ascii_lowercase();
    let state_hash = q.state.unwrap_or_default().to_ascii_lowercase();
    if !handoff_peer(&hub.cfg, &host, &to)
        || state_hash.len() != 64
        || !state_hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Ok(no_referrer(pages::bad_request(&ctx)));
    }
    let Some(session) = current_session(&hub, &headers)? else {
        // Not signed in here: nothing to carry over.
        return Ok(no_referrer(see_other(&url_on(&hub.cfg, &to, "/"))));
    };
    let token = random_token();
    let now = now();
    {
        let store = hub.store();
        purge(store.conn(), now)?;
        // The new session ends when this one does: a handoff never extends
        // a sign-in.
        store.conn().execute(
            "INSERT INTO web_handoffs
               (token_hash, public_key, target_host, state_hash, expires_at, session_expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                hash(&token),
                session.public_key,
                to,
                state_hash,
                now + HANDOFF_TOKEN_TTL,
                session.expires_at
            ],
        )?;
    }
    let action = url_on(&hub.cfg, &to, "/web/handoff");
    let form_targets: Vec<String> = hub
        .cfg
        .hosts
        .iter()
        .map(|h| format!("https://{h}"))
        .collect();
    Ok(pages::handoff_continue(
        &ctx,
        &to,
        &action,
        &token,
        &form_targets,
    ))
}

/// `POST B/web/handoff` (form field `token`).
async fn handoff_finish(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    let ctx = pages::ctx(&hub, &headers, &uri, None)?;
    let body = read_body(body, MAX_FORM_BODY).await?;
    let token = form_field(std::str::from_utf8(&body).unwrap_or(""), "token");
    let state = get_cookie(&hub.cfg, &headers, HANDOFF_COOKIE);
    let now = now();
    let store = hub.store();
    // Burned first: whatever is wrong below, a presented token is spent.
    let row: Option<(String, String, String, i64, i64)> = if token.is_empty() {
        None
    } else {
        store
            .conn()
            .query_row(
                "DELETE FROM web_handoffs WHERE token_hash = ?1
                 RETURNING public_key, target_host, state_hash, expires_at, session_expires_at",
                [hash(token)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?
    };
    let origin = origin_ok(&hub.cfg, &headers, &host, OriginRule::OtherHub);
    let mut resp = match (row, state) {
        (Some((key, target, state_hash, expires, session_expires)), Some(state))
            if origin
                && target == host
                && now < expires
                && session_expires > now
                && ct_eq(hash(&state).as_bytes(), state_hash.as_bytes()) =>
        {
            let token = create_session(
                store.conn(),
                &key,
                &host,
                &request_browser(&headers),
                now,
                session_expires,
            )?;
            signed_in_redirect(&hub.cfg, &token, session_expires - now)
        }
        _ => pages::handoff_expired(&ctx),
    };
    resp.headers_mut().append(
        header::SET_COOKIE,
        set_cookie(&hub.cfg, HANDOFF_COOKIE, "", 0),
    );
    Ok(no_referrer(resp))
}

// ── PeckBoard side (signed) ─────────────────────────────────────────────

struct Pending {
    code: String,
    site: String,
    browser: String,
    started_at: i64,
    expires_at: i64,
    approved: bool,
}

fn pending(conn: &Connection, code: &str, now: i64) -> ApiResult<Pending> {
    let gone = || ApiError::not_found("Sign-in code");
    let code = normalize_code(code).ok_or_else(gone)?;
    conn.query_row(
        "SELECT code, site, browser, started_at, expires_at, approved_key IS NOT NULL
         FROM web_logins WHERE code = ?1 AND expires_at > ?2",
        params![code, now],
        |r| {
            Ok(Pending {
                code: r.get(0)?,
                site: r.get(1)?,
                browser: r.get(2)?,
                started_at: r.get(3)?,
                expires_at: r.get(4)?,
                approved: r.get(5)?,
            })
        },
    )
    .optional()?
    .ok_or_else(gone)
}

/// The browser key a pending login carries, if its page made one.
fn login_browser_key(conn: &Connection, code: &str) -> rusqlite::Result<Option<BrowserKey>> {
    let (alg, public_key): (Option<String>, Option<String>) = conn.query_row(
        "SELECT browser_key_alg, browser_key FROM web_logins WHERE code = ?1",
        [code],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(alg
        .zip(public_key)
        .and_then(|(alg, public_key)| browser_key(&alg, public_key)))
}

/// A well-formed browser key from its algorithm name and public half.
fn browser_key(alg: &str, public_key: String) -> Option<BrowserKey> {
    let alg = serde_json::from_value(serde_json::Value::String(alg.to_string())).ok()?;
    let key = BrowserKey { alg, public_key };
    key.validate().is_ok().then_some(key)
}

/// `GET /api/web/login/{code}` (signed): what the user is about to approve.
async fn lookup(
    State(hub): State<Arc<Hub>>,
    Path(code): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    verify_signed(&hub, &method, &uri, &headers, b"")?;
    let store = hub.store();
    let p = pending(store.conn(), &code, now())?;
    if p.approved {
        return Err(ApiError::not_found("Sign-in code"));
    }
    let browser_key = login_browser_key(store.conn(), &p.code)?;
    let fingerprint = browser_key.as_ref().map(BrowserKey::fingerprint);
    Ok(Json(serde_json::json!({
        "code": display_code(&p.code),
        "site": p.site,
        "browser": p.browser,
        "started_at": rfc3339_at(p.started_at),
        "expires_at": rfc3339_at(p.expires_at),
        "browser_key": browser_key,
        "browser_key_fingerprint": fingerprint,
    }))
    .into_response())
}

/// `POST /api/web/login/{code}/approve` (signed): bind the login to the
/// signing key, and to the browser key whose fingerprint the user was shown.
/// The browser claims the session on its next page load.
async fn approve(
    State(hub): State<Arc<Hub>>,
    Path(code): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let body = read_body(body, MAX_SIGNED_BODY).await?;
    let key = verify_signed(&hub, &method, &uri, &headers, &body)?;
    // `Some` only for a server that says which key it showed. One that
    // does not (an older PeckBoard) signs the browser in without actions.
    let shown: Option<Option<String>> = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("browser_key_fingerprint")
                .map(|f| f.as_str().map(str::to_string))
        });
    let now = now();
    let store = hub.store();
    let p = pending(store.conn(), &code, now)?;
    if p.approved {
        return Err(ApiError::conflict(
            "already_used",
            "This code has already been approved.",
        ));
    }
    let browser_key = login_browser_key(store.conn(), &p.code)?;
    if let Some(shown) = &shown
        && *shown != browser_key.as_ref().map(BrowserKey::fingerprint)
    {
        return Err(ApiError::conflict(
            "key_mismatch",
            "The browser's key is not the one that was shown. Look the code up again.",
        ));
    }
    let approval_id = shown
        .is_some()
        .then(|| hex::encode(rand::random::<[u8; 12]>()));
    // Stored only with a key: without one there is nothing to act with.
    let bound = approval_id.clone().filter(|_| browser_key.is_some());
    let session_expires = now + SESSION_TTL;
    store.conn().execute(
        "UPDATE web_logins SET approved_key = ?2, session_expires_at = ?3, approval_id = ?4
         WHERE code = ?1 AND approved_key IS NULL",
        params![p.code, key, session_expires, bound],
    )?;
    store.audit(
        "web_login",
        Some(&key),
        &format!("{} ({})", p.site, p.browser),
    );
    hub.live.push_login(
        &p.code,
        BrowserEvent::Login {
            state: LoginState::Approved,
        },
    );
    let mut answer = serde_json::json!({
        "expires_at": rfc3339_at(session_expires),
        "key_id": auth::key_id(&key),
        "handle": store.handle(&key)?,
    });
    if let Some(id) = approval_id {
        answer["approval_id"] = serde_json::Value::String(id);
    }
    Ok(Json(answer).into_response())
}

/// `GET /api/web/sessions` (signed): the signing key's browser sessions,
/// one per site visited.
async fn list_sessions(
    State(hub): State<Arc<Hub>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let key = verify_signed(&hub, &method, &uri, &headers, b"")?;
    let store = hub.store();
    let mut stmt = store.conn().prepare(
        "SELECT id, site, browser, created_at, last_seen_at, expires_at FROM web_sessions
         WHERE public_key = ?1 AND expires_at > ?2 ORDER BY created_at DESC, rowid DESC",
    )?;
    let sessions = stmt
        .query_map(params![key, now()], |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, String>(0)?,
                "site": r.get::<_, String>(1)?,
                "browser": r.get::<_, String>(2)?,
                "created_at": rfc3339_at(r.get(3)?),
                "last_seen_at": rfc3339_at(r.get(4)?),
                "expires_at": rfc3339_at(r.get(5)?),
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(serde_json::json!({ "sessions": sessions })).into_response())
}

/// `DELETE /api/web/sessions/{id}` (signed): sign one browser out of one
/// site.
async fn revoke(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let key = verify_signed(&hub, &method, &uri, &headers, b"")?;
    let n = hub.store().conn().execute(
        "DELETE FROM web_sessions WHERE id = ?1 AND public_key = ?2",
        params![id, key],
    )?;
    if n == 0 {
        return Err(ApiError::not_found("Session"));
    }
    hub.live.close_session(&id);
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// `DELETE /api/web/sessions` (signed): end every website session of this
/// install, on every site.
async fn revoke_all(
    State(hub): State<Arc<Hub>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let key = verify_signed(&hub, &method, &uri, &headers, b"")?;
    let store = hub.store();
    store
        .conn()
        .execute("DELETE FROM web_sessions WHERE public_key = ?1", [&key])?;
    store
        .conn()
        .execute("DELETE FROM web_handoffs WHERE public_key = ?1", [&key])?;
    hub.live.close_key(&key);
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_ignore_case_and_dash() {
        let c = new_code();
        assert_eq!(normalize_code(&display_code(&c).to_lowercase()), Some(c));
        assert_eq!(normalize_code("ABCD-EFG0"), None);
        assert_eq!(normalize_code("ABCD"), None);
    }

    #[test]
    fn browser_labels() {
        let ff = "Mozilla/5.0 (X11; Linux x86_64; rv:120.0) Gecko/20100101 Firefox/120.0";
        assert_eq!(browser_label(ff), "Firefox on Linux");
        let chrome = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36";
        assert_eq!(browser_label(chrome), "Chrome on Windows");
        assert_eq!(browser_label("<script>"), "a browser");
    }

    #[test]
    fn origins() {
        let mut cfg = Config::new("x", std::path::PathBuf::new());
        let h = |o: &str| {
            let mut m = HeaderMap::new();
            m.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
            m
        };
        // No list: own host only, http or https.
        assert!(origin_ok(
            &cfg,
            &h("http://a.test:8080"),
            "a.test",
            OriginRule::OtherHub
        ));
        assert!(!origin_ok(
            &cfg,
            &h("https://b.test"),
            "a.test",
            OriginRule::AnyHub
        ));
        assert!(!origin_ok(&cfg, &h("null"), "a.test", OriginRule::SameHost));
        assert!(!origin_ok(
            &cfg,
            &HeaderMap::new(),
            "a.test",
            OriginRule::SameHost
        ));
        cfg.hosts = vec!["a.test".into(), "b.test".into()];
        assert!(origin_ok(
            &cfg,
            &h("https://b.test"),
            "a.test",
            OriginRule::OtherHub
        ));
        assert!(!origin_ok(
            &cfg,
            &h("https://a.test"),
            "a.test",
            OriginRule::OtherHub
        ));
        assert!(!origin_ok(
            &cfg,
            &h("http://b.test"),
            "a.test",
            OriginRule::AnyHub
        ));
        assert!(!origin_ok(
            &cfg,
            &h("https://c.test"),
            "a.test",
            OriginRule::AnyHub
        ));
        assert!(origin_ok(
            &cfg,
            &h("https://a.test"),
            "a.test",
            OriginRule::SameHost
        ));
        assert!(!origin_ok(
            &cfg,
            &h("https://b.test"),
            "a.test",
            OriginRule::SameHost
        ));
    }
}

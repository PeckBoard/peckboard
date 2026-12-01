//! The browser side of the live channels (`API.md`, "Page Security", "Live
//! Updates", "Website Actions" and "Live Hooks"):
//!
//! - the one first-party script (`/static/live.<hash>.js`) and the page
//!   security headers that pin it;
//! - `GET /web/live`, a push-only WebSocket, and its JSON poll fallback
//!   `GET /web/live/state`;
//! - `POST /web/actions` and `GET /web/actions/{id}`: relay a
//!   browser-signed action to the session's own server.
//!
//! The hub never makes, changes or approves an action; the server verifies
//! the browser's signature and decides.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request, State};
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use peckboard_skill_format::actions::{ActionClass, ActionRequest, SignedAction, WebAction};
use peckboard_skill_format::format::Kind;
use peckboard_skill_format::live::{
    self as wire, BrowserEvent, HubToBrowser, InstallState, JoinState, LoginState, close,
};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{LOGIN_COOKIE, OriginRule, current_session, get_cookie, hash, now, origin_ok, pages};
use crate::api::{ApiError, ApiResult, read_body};
use crate::live::{
    FrameRate, Out, RelayError, Slot, Viewer, client_address, limited, send, send_close,
};
use crate::{Config, Hub, auth};

/// Frames (pings, pongs, anything) a page may send per window; it should
/// send none but the pong to each ping.
const MAX_BROWSER_FRAMES: u32 = 20;
/// Most a `POST /web/actions` body may be (the signed payload, escaped).
const MAX_ACTION_BODY: usize = 64 * 1024;
/// Resolved install requests stay in the state this long, so a poll sees
/// the change.
const RECENT_SECS: i64 = 10 * 60;

// ── the script and the page headers ─────────────────────────────────────

const SCRIPT: &str = include_str!("../../static/live.js");

struct Asset {
    path: String,
    integrity: String,
}

fn asset() -> &'static Asset {
    static ASSET: OnceLock<Asset> = OnceLock::new();
    ASSET.get_or_init(|| {
        let digest = Sha256::digest(SCRIPT.as_bytes());
        Asset {
            path: format!("/static/live.{}.js", &hex::encode(digest)[..16]),
            integrity: format!("sha256-{}", STANDARD.encode(digest)),
        }
    })
}

/// The script's path (content-hashed).
pub fn script_path() -> &'static str {
    &asset().path
}

/// What a page puts before `</body>`: for a signed-in page, whom it signs
/// actions for (`(key_id, handle)`), then the script.
pub fn page_scripts(host: &str, server: Option<(&str, &str)>) -> String {
    let config = match server {
        Some((id, name)) => format!(
            r#"<div hidden data-live-config data-live-host="{}" data-live-server-id="{}" data-live-server-name="{}"></div>"#,
            pages::esc(host),
            pages::esc(id),
            pages::esc(name)
        ),
        None => String::new(),
    };
    let a = asset();
    format!(
        r#"{config}<script src="{}" integrity="{}" defer></script>"#,
        a.path, a.integrity
    )
}
/// The request's `host[:port]` with only host characters, so nothing from
/// the request can add a CSP directive.
fn authority(headers: &HeaderMap, uri: &Uri) -> String {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()))
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        .take(110)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// The CSP of a page that loads the script. `authority` is the host as the
/// browser addressed it (port included).
pub fn page_csp(cfg: &Config, authority: &str) -> String {
    let (http, ws) = if cfg.insecure_cookies {
        ("http", "ws")
    } else {
        ("https", "wss")
    };
    let mut form_action = String::from("'self'");
    for h in &cfg.hosts {
        if h != pages::strip_port(authority) {
            form_action.push_str(&format!(" https://{h}/web/handoff"));
        }
    }
    format!(
        "default-src 'none'; script-src {http}://{authority}{path}; style-src 'self'; \
         img-src 'self' data:; connect-src 'self' {ws}://{authority}; \
         form-action {form_action}; base-uri 'none'; object-src 'none'; \
         frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types 'none'",
        path = script_path()
    )
}

/// Give every HTML page the script's CSP. The handoff pages keep their own
/// stricter one.
pub async fn page_security(State(hub): State<Arc<Hub>>, req: Request, next: Next) -> Response {
    let handoff = req.uri().path().starts_with("/web/handoff");
    let authority = authority(req.headers(), req.uri());
    let mut resp = next.run(req).await;
    let html = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html"));
    if html
        && !handoff
        && !authority.is_empty()
        && let Ok(v) = HeaderValue::from_str(&page_csp(&hub.cfg, &authority))
    {
        resp.headers_mut()
            .insert(header::CONTENT_SECURITY_POLICY, v);
    }
    resp
}

/// `X-Content-Type-Options: nosniff` on every response, so nothing carrying
/// user text can be loaded as a script.
pub async fn nosniff(mut resp: Response) -> Response {
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

/// `GET /static/live.<hash>.js`.
pub async fn script(Path(file): Path<String>) -> Response {
    if script_path().strip_prefix("/static/") != Some(file.as_str()) {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "Not found.\n",
        )
            .into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        SCRIPT,
    )
        .into_response()
}

// ── who is looking ──────────────────────────────────────────────────────

/// The session and/or pending login behind the request's cookies.
fn viewer(hub: &Hub, headers: &HeaderMap) -> ApiResult<Option<Viewer>> {
    let session = current_session(hub, headers)?.map(|s| (s.id, s.public_key));
    let login = match get_cookie(&hub.cfg, headers, LOGIN_COOKIE) {
        Some(secret) => hub
            .store()
            .conn()
            .query_row(
                "SELECT code FROM web_logins WHERE secret_hash = ?1 AND expires_at > ?2",
                params![hash(&secret), now()],
                |r| r.get::<_, String>(0),
            )
            .optional()?,
        None => None,
    };
    Ok((session.is_some() || login.is_some()).then_some(Viewer { session, login }))
}

/// Whether the viewer's sign-in still holds.
fn still_signed_in(hub: &Hub, viewer: &Viewer) -> bool {
    let store = hub.store();
    let check = |sql: &str, id: &str| {
        store
            .conn()
            .query_row(sql, params![id, now()], |r| r.get::<_, bool>(0))
            .unwrap_or(false)
    };
    match (&viewer.session, &viewer.login) {
        (Some((id, _)), _) => check(
            "SELECT COUNT(*) > 0 FROM web_sessions s WHERE s.id = ?1 AND s.expires_at > ?2
               AND NOT EXISTS (SELECT 1 FROM publishers p
                               WHERE p.public_key = s.public_key AND p.banned = 1)",
            id,
        ),
        (None, Some(code)) => check(
            "SELECT COUNT(*) > 0 FROM web_logins WHERE code = ?1 AND expires_at > ?2",
            code,
        ),
        (None, None) => false,
    }
}

fn login_state(hub: &Hub, code: &str) -> ApiResult<LoginState> {
    let row: Option<(bool, i64)> = hub
        .store()
        .conn()
        .query_row(
            "SELECT approved_key IS NOT NULL, expires_at FROM web_logins WHERE code = ?1",
            [code],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((_, expires)) if expires <= now() => LoginState::Expired,
        Some((true, _)) => LoginState::Approved,
        Some((false, _)) => LoginState::Pending,
        None => LoginState::Expired,
    })
}

fn state_of<T: serde::de::DeserializeOwned>(state: String) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(state)).ok()
}

/// Everything the viewer gets events about, as it stands now.
fn state_events(hub: &Hub, viewer: &Viewer) -> ApiResult<Vec<BrowserEvent>> {
    let mut events = Vec::new();
    if let Some(code) = &viewer.login {
        events.push(BrowserEvent::Login {
            state: login_state(hub, code)?,
        });
    }
    let Some((session_id, key)) = &viewer.session else {
        return Ok(events);
    };
    {
        let store = hub.store();
        let t = now();
        let mut stmt = store.conn().prepare(
            "SELECT id, state FROM install_requests WHERE public_key = ?1
               AND ((state = 'pending' AND created_at > ?2) OR resolved_at > ?3)
             ORDER BY created_at DESC LIMIT ?4",
        )?;
        let installs = stmt
            .query_map(
                params![
                    key,
                    t - super::install::PENDING_TTL,
                    t - RECENT_SECS,
                    wire::MAX_TRACKED_REQUESTS as i64
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        for (id, state) in installs {
            if let Some(state) = state_of::<InstallState>(state) {
                events.push(BrowserEvent::InstallRequest { id, state });
            }
        }
        let mut stmt = store.conn().prepare(
            "SELECT team_id, id, state FROM team_join_requests WHERE public_key = ?1
             ORDER BY created_at DESC LIMIT ?2",
        )?;
        let joins = stmt
            .query_map(params![key, wire::MAX_TRACKED_REQUESTS as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (team_id, request_id, state) in joins {
            if let Some(state) = state_of::<JoinState>(state) {
                events.push(BrowserEvent::JoinRequest {
                    team_id,
                    request_id,
                    state,
                });
            }
        }
    }
    events.push(hub.live.dashboard(key));
    for result in hub.live.session_results(session_id) {
        events.push(BrowserEvent::Action { result });
    }
    Ok(events)
}

// ── `GET /web/live` ─────────────────────────────────────────────────────

fn forbidden(why: &'static str) -> Response {
    (
        StatusCode::FORBIDDEN,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        why,
    )
        .into_response()
}

/// `GET /web/live`: the push-only socket of a page.
pub async fn socket(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    extensions: Extensions,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> ApiResult<Response> {
    if uri.query().is_some() {
        return Err(ApiError::bad_request("No query string here."));
    }
    let host = pages::request_host(&headers, &uri);
    if !origin_ok(&hub.cfg, &headers, &host, OriginRule::SameHost) {
        return Ok(forbidden("This socket is only for this site's pages.\n"));
    }
    let address = client_address(&headers, &extensions);
    if !hub.live.browser_connect_allowed(&address) {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "Too many connections from this address. Wait a minute.\n",
        )
            .into_response());
    }
    let Some(viewer) = viewer(&hub, &headers)? else {
        return Ok(forbidden("Sign in first.\n"));
    };
    let ws = match ws {
        Ok(ws) => limited(ws, wire::MAX_BROWSER_MESSAGE_BYTES),
        Err(rejection) => return Ok(rejection.into_response()),
    };
    let slot = hub.live.slot();
    Ok(ws.on_upgrade(move |socket| browser_socket(hub, viewer, address, slot, socket)))
}

async fn send_frame(socket: &mut WebSocket, frame: &HubToBrowser) -> bool {
    match serde_json::to_string(frame) {
        Ok(text) => send(socket, Message::Text(text.into())).await,
        Err(_) => false,
    }
}

async fn browser_socket(
    hub: Arc<Hub>,
    viewer: Viewer,
    address: String,
    slot: Option<Slot>,
    mut socket: WebSocket,
) {
    // Past any cap: refused, and the page polls instead.
    let registered = slot.and_then(|slot| {
        hub.live
            .add_browser(viewer.clone(), &address)
            .map(|(id, rx)| (slot, id, rx))
    });
    let Some((_slot, id, mut rx)) = registered else {
        send_close(&mut socket, close::TOO_MANY, "too many").await;
        return;
    };
    let ping_secs = hub.cfg.live_ping_secs.max(1);
    // Registered before the state is read, so nothing changes unseen.
    let mut alive = send_frame(
        &mut socket,
        &HubToBrowser::Hello {
            server_time: now(),
            ping_secs,
            signed_in: viewer.session.is_some(),
        },
    )
    .await;
    match state_events(&hub, &viewer) {
        Ok(events) => {
            for event in events {
                alive = alive && send_frame(&mut socket, &HubToBrowser::Event { event }).await;
            }
        }
        Err(_) => alive = false,
    }
    if let Some((_, key)) = &viewer.session {
        hub.live.want_dashboard(key);
    }

    let mut ping = tokio::time::interval(Duration::from_secs(ping_secs));
    ping.tick().await;
    let lifetime = tokio::time::sleep(Duration::from_secs(wire::BROWSER_MAX_LIFETIME_SECS));
    tokio::pin!(lifetime);
    let mut missed = 0;
    let mut flood = FrameRate::new(MAX_BROWSER_FRAMES);
    let mut closing = None;
    while alive {
        tokio::select! {
            message = socket.recv() => {
                // Even a ping or pong costs a wakeup: a page that floods them
                // is cut off.
                if flood.hit() {
                    closing = Some((close::BAD_FRAME, "too many frames"));
                    break;
                }
                match message {
                    // Push only: any data frame from the page ends the socket,
                    // and so does one too large to read.
                    Some(Ok(Message::Text(_))) | Some(Ok(Message::Binary(_))) | Some(Err(_)) => {
                        closing = Some((close::BAD_FRAME, "push only"));
                        break;
                    }
                    Some(Ok(Message::Pong(_))) => missed = 0,
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break,
                }
            },
            out = rx.recv() => match out {
                Some(Out::Text(text)) => alive = send(&mut socket, Message::Text(text)).await,
                Some(Out::Close(code, reason)) => {
                    closing = Some((code, reason));
                    break;
                }
                // Dropped for falling behind.
                None => {
                    closing = Some((close::RECONNECT, "reconnect"));
                    break;
                }
            },
            _ = ping.tick() => {
                if missed >= wire::MAX_MISSED_PONGS {
                    closing = Some((close::IDLE, "pongs missing"));
                    break;
                }
                if !still_signed_in(&hub, &viewer) {
                    closing = Some((close::SIGNED_OUT, "signed out"));
                    break;
                }
                missed += 1;
                alive = send(&mut socket, Message::Ping(Default::default())).await;
            }
            _ = &mut lifetime => {
                closing = Some((close::RECONNECT, "reconnect"));
                break;
            }
        }
    }
    if let Some((code, reason)) = closing {
        send_close(&mut socket, code, reason).await;
    }
    hub.live.remove_browser(id);
}

// ── `GET /web/live/state` ───────────────────────────────────────────────

/// The poll fallback. A same-origin `GET` carries no `Origin`, so only a
/// foreign one (or a cross-site fetch) is refused.
pub async fn state(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    if uri.query().is_some() {
        return Err(ApiError::bad_request("No query string here."));
    }
    let host = pages::request_host(&headers, &uri);
    let foreign_origin = headers.contains_key(header::ORIGIN)
        && !origin_ok(&hub.cfg, &headers, &host, OriginRule::SameHost);
    let cross_site = headers
        .get("sec-fetch-site")
        .is_some_and(|v| v != "same-origin" && v != "none");
    if foreign_origin || cross_site {
        return Ok(forbidden("Only this site's pages may read this.\n"));
    }
    let Some(viewer) = viewer(&hub, &headers)? else {
        return Ok(forbidden("Sign in first.\n"));
    };
    if let Some((_, key)) = &viewer.session {
        hub.live.want_dashboard(key);
    }
    let events = state_events(&hub, &viewer)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "server_time": now(), "events": events })),
    )
        .into_response())
}

// ── `POST /web/actions` ─────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionBody {
    csrf: String,
    signed: SignedAction,
}

fn refused(status: StatusCode, code: &'static str, error: &str) -> ApiError {
    ApiError::new(status, code, error)
}

/// A plain form post: the page's script did not run, so nothing was signed.
fn needs_script(hub: &Hub, headers: &HeaderMap, uri: &Uri) -> ApiResult<Response> {
    let ctx = pages::ctx(hub, headers, uri, None)?;
    Ok(pages::render(
        &ctx,
        StatusCode::BAD_REQUEST,
        "JavaScript needed",
        "<h1>This needs JavaScript</h1><p>Changes made from this website are signed by your browser, which needs JavaScript. Turn it on, or make the change in your PeckBoard.</p>",
        false,
    ))
}

/// `POST /web/actions`: `{csrf, signed}` from a signed-in page, relayed to
/// the session's server.
pub async fn post_action(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    if !origin_ok(&hub.cfg, &headers, &host, OriginRule::SameHost) {
        return Err(refused(
            StatusCode::BAD_REQUEST,
            "bad_origin",
            "This request did not come from a page of this site.",
        ));
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !content_type.starts_with("application/json") {
        return needs_script(&hub, &headers, &uri);
    }
    let Some(session) = current_session(&hub, &headers)? else {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "signed_out",
            "Sign in with your PeckBoard first.",
        ));
    };
    let body = read_body(body, MAX_ACTION_BODY).await?;
    let req: ActionBody = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("Expected JSON {csrf, signed}."))?;
    if !session.check_csrf(&req.csrf) {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "bad_csrf",
            "The page is out of date. Reload and try again.",
        ));
    }
    let (approval_id, browser): (Option<String>, String) = hub.store().conn().query_row(
        "SELECT approval_id, browser FROM web_sessions WHERE id = ?1",
        [&session.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let Some(approval_id) = approval_id else {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "no_browser_key",
            "Sign in on this site to act here.",
        ));
    };
    req.signed.validate_shape().map_err(ApiError::bad_request)?;
    // Read, not trusted: the server checks the signature first and then
    // these same fields.
    let payload = req
        .signed
        .open()
        .map_err(|_| ApiError::bad_request("The action is malformed."))?;
    payload.action.validate().map_err(ApiError::bad_request)?;
    if payload.server != auth::key_id(&session.public_key) || payload.host != host {
        return Err(ApiError::bad_request(
            "The action was made for another server or site.",
        ));
    }
    // The website only ever offers member approvals. An admin approval is
    // made in PeckBoard: servers before 0.1.181 would run one directly, so
    // the hub never relays it, whatever page or script asked.
    if let WebAction::ApproveJoin(p) = &payload.action
        && p.role != peckboard_skill_format::actions::JoinRole::Member
    {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "admin_in_peckboard",
            "Approving someone as an admin is done in your PeckBoard, not on this website.",
        ));
    }
    let install: Option<(Kind, String)> = match &payload.action {
        WebAction::Install(item) => Some((item.item_kind, item.name.clone())),
        _ => None,
    };
    let class = match payload.action.class() {
        ActionClass::Direct => "direct",
        ActionClass::Confirm => "confirm",
    };
    let id = hex::encode(rand::random::<[u8; 12]>());
    let request = ActionRequest {
        id: id.clone(),
        approval_id,
        site: host,
        browser,
        signed: req.signed,
    };
    match hub.live.relay(
        &session.id,
        &session.public_key,
        request,
        payload.action.kind(),
        install,
    ) {
        Ok(()) => {}
        Err(RelayError::Offline) => {
            return Err(refused(
                StatusCode::CONFLICT,
                "server_offline",
                "Your PeckBoard is not connected right now. Try again when it is.",
            ));
        }
        Err(RelayError::RateLimited) => {
            return Err(refused(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many changes at once. Wait a few minutes.",
            ));
        }
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "id": id, "class": class })),
    )
        .into_response())
}

/// `GET /web/actions/{id}`: where this session's action stands.
pub async fn action_status(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let Some(session) = current_session(&hub, &headers)? else {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "signed_out",
            "Sign in with your PeckBoard first.",
        ));
    };
    let Some(result) = hub.live.action(&session.id, &id) else {
        return Err(ApiError::not_found("Action"));
    };
    let body = match result {
        Some(r) => serde_json::json!({
            "id": id, "status": r.status, "code": r.code, "message": r.message,
        }),
        None => serde_json::json!({ "id": id, "status": "sent", "code": null, "message": null }),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

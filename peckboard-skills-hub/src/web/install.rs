//! Install requests from the websites (see `API.md`, "Install Requests").
//!
//! A signed-in visitor presses Install on a skill or an assistant preset.
//! The site can't reach their PeckBoard, so the hub only queues a request
//! for the install key of that web session. The PeckBoard fetches its
//! pending requests with a signed call, asks its admin to confirm inside
//! PeckBoard, and reports the outcome back. The hub never installs anything
//! and never treats a request as approved: `installed` / `declined` only
//! ever come from the key's own signed report.
//!
//! A request is only created by a live web session (never by a signed
//! call), and only resolved by the key it belongs to. A banned key has no
//! web session ([`super::current_session`]) and every signed route refuses
//! it, so it can neither ask nor read.

use std::collections::HashSet;
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;

use super::pages::{self, Ctx, esc, render};
use super::{
    MAX_FORM_BODY, MAX_SIGNED_BODY, OriginRule, current_session, now, origin_ok, request_browser,
    see_other,
};
use crate::api::{ApiError, ApiResult, read_body, verify_signed};
use crate::{Hub, rfc3339_at};
use peckboard_skill_format::format::Kind;
use peckboard_skill_format::live::{BrowserEvent, HubToServer, InstallRequestInfo, InstallState};

/// Pending requests one install key may have at once.
pub const MAX_PENDING_PER_KEY: i64 = 50;
/// A pending request nobody confirmed becomes `expired` after this.
pub const PENDING_TTL: i64 = 7 * 24 * 3600;
/// Resolved and expired rows are purged this long after they ended.
const KEEP_RESOLVED: i64 = 30 * 24 * 3600;
/// Rows shown on "Your requests".
const LIST_LIMIT: i64 = 100;

/// What a request asks for. Each kind is listed in its own index, so an
/// item is only installable as the kind it was published as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Skill,
    Assistant,
    Memory,
}

impl ItemKind {
    pub(super) fn parse(s: &str) -> Option<ItemKind> {
        match s {
            "skill" => Some(ItemKind::Skill),
            "assistant" => Some(ItemKind::Assistant),
            "memory" => Some(ItemKind::Memory),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ItemKind::Skill => "skill",
            ItemKind::Assistant => "assistant",
            ItemKind::Memory => "memory",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            ItemKind::Skill => "Skill",
            ItemKind::Assistant => "Assistant",
            ItemKind::Memory => "Memory",
        }
    }

    /// The item's page (every route answers on every hub host).
    pub(super) fn page(self, name: &str) -> String {
        match self {
            ItemKind::Skill => format!("/s/{name}"),
            ItemKind::Assistant => format!("/a/{name}"),
            ItemKind::Memory => format!("/m/{name}"),
        }
    }

    pub(super) fn format_kind(self) -> Kind {
        match self {
            ItemKind::Skill => Kind::Skill,
            ItemKind::Assistant => Kind::Assistant,
            ItemKind::Memory => Kind::Memory,
        }
    }
}

// ── storage ─────────────────────────────────────────────────────────────

/// Mark `key`'s pending requests older than [`PENDING_TTL`] expired (they
/// expired at `created_at + PENDING_TTL`).
fn expire_for_key(conn: &Connection, key: &str, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE install_requests SET state = 'expired', resolved_at = created_at + ?3
         WHERE public_key = ?1 AND state = 'pending' AND created_at <= ?2",
        params![key, now - PENDING_TTL, PENDING_TTL],
    )?;
    Ok(())
}

/// Expire every key's stale requests and purge rows that ended more than
/// [`KEEP_RESOLVED`] ago. Run when a request is created.
fn housekeeping(conn: &Connection, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE install_requests SET state = 'expired', resolved_at = created_at + ?2
         WHERE state = 'pending' AND created_at <= ?1",
        params![now - PENDING_TTL, PENDING_TTL],
    )?;
    conn.execute(
        "DELETE FROM install_requests WHERE state != 'pending' AND resolved_at <= ?1",
        [now - KEEP_RESOLVED],
    )?;
    Ok(())
}

/// The newest listed (neither yanked nor removed) version of `name` as
/// `kind`, or `None` when it isn't listed as that kind.
fn listed_version(hub: &Hub, kind: ItemKind, name: &str) -> ApiResult<Option<String>> {
    Ok(match kind {
        ItemKind::Skill => hub
            .index()?
            .skills
            .into_iter()
            .find(|s| s.name == name)
            .and_then(|s| s.latest),
        ItemKind::Assistant => hub
            .assistants_index()?
            .skills
            .into_iter()
            .find(|a| a.skill.name == name)
            .and_then(|a| a.skill.latest),
        ItemKind::Memory => hub
            .memory_index()?
            .skills
            .into_iter()
            .find(|m| m.skill.name == name)
            .and_then(|m| m.skill.latest),
    })
}

/// Names of `kind` the signed-in key has a live pending request for
/// (empty when signed out). Read-only: stale rows are filtered, not
/// rewritten, so a page view costs no write.
pub(super) fn pending_names(hub: &Hub, ctx: &Ctx, kind: ItemKind) -> ApiResult<HashSet<String>> {
    let Some(s) = &ctx.signed_in else {
        return Ok(HashSet::new());
    };
    let store = hub.store();
    let mut st = store.conn().prepare(
        "SELECT name FROM install_requests
         WHERE public_key = ?1 AND state = 'pending' AND kind = ?2 AND created_at > ?3",
    )?;
    let names = st
        .query_map(
            params![s.public_key, kind.as_str(), now() - PENDING_TTL],
            |r| r.get::<_, String>(0),
        )?
        .collect::<Result<_, _>>()?;
    Ok(names)
}

/// The id of `key`'s live pending request for one item, if any.
pub(super) fn pending_id(
    hub: &Hub,
    key: &str,
    kind: ItemKind,
    name: &str,
) -> ApiResult<Option<String>> {
    Ok(hub
        .store()
        .conn()
        .query_row(
            "SELECT id FROM install_requests
             WHERE public_key = ?1 AND kind = ?2 AND name = ?3 AND state = 'pending'
               AND created_at > ?4
             ORDER BY created_at DESC LIMIT 1",
            params![key, kind.as_str(), name, now() - PENDING_TTL],
            |r| r.get(0),
        )
        .optional()?)
}
struct Row {
    id: String,
    kind: ItemKind,
    name: String,
    version: String,
    site: String,
    browser: String,
    created_at: i64,
    state: String,
    resolved_at: Option<i64>,
}

const ROW_COLS: &str = "id, kind, name, version, site, browser, created_at, state, resolved_at";

fn row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        kind: ItemKind::parse(&r.get::<_, String>(1)?).unwrap_or(ItemKind::Skill),
        name: r.get(2)?,
        version: r.get(3)?,
        site: r.get(4)?,
        browser: r.get(5)?,
        created_at: r.get(6)?,
        state: r.get(7)?,
        resolved_at: r.get(8)?,
    })
}

// ── forms ───────────────────────────────────────────────────────────────

/// A field of an urlencoded form body, percent-decoded (`+` is a space).
pub(super) fn form_param(body: &str, name: &str) -> String {
    let Some((_, raw)) = body
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == name)
    else {
        return String::new();
    };
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn signed_out_block(sentence: &str) -> String {
    format!(
        r#"<div class="install"><p>{}</p><form method="post" action="/web/login"><button type="submit">Sign in with your PeckBoard</button></form></div>"#,
        esc(sentence)
    )
}

const NEXT_STEP: &str = "<p>Open your PeckBoard → <strong>Settings → Marketplace → Requests</strong>. It will ask you to confirm before anything is installed.</p>";

fn date(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .unwrap_or_default()
        .format("%-d %b %Y")
        .to_string()
}

fn state_words(state: &str) -> &'static str {
    match state {
        "pending" => "Waiting for you to confirm in your PeckBoard",
        "installed" => "Installed",
        "declined" => "Declined",
        "cancelled" => "Cancelled",
        _ => "Expired",
    }
}

/// "the skill <a>name</a> (version 1.0.0)".
fn item_phrase(r: &Row) -> String {
    format!(
        r#"the {} <a href="{}">{}</a> (version {})"#,
        r.kind.as_str(),
        esc(&r.kind.page(&r.name)),
        esc(&r.name),
        esc(&r.version)
    )
}

fn sign_in_to_see(ctx: &Ctx) -> Response {
    let body = format!(
        "<h1>Your requests</h1>{}",
        signed_out_block("Sign in with your PeckBoard to see what you asked to install.")
    );
    render(ctx, StatusCode::OK, "Your requests", &body, false)
}

fn request_gone(ctx: &Ctx) -> Response {
    render(
        ctx,
        StatusCode::NOT_FOUND,
        "Not found",
        r#"<h1>Not found</h1><p>There is no such request for this PeckBoard. Old requests are removed after 30 days.</p><p><a href="/web/requests">Your requests</a></p>"#,
        false,
    )
}

fn cannot_install(ctx: &Ctx, kind: ItemKind) -> Response {
    render(
        ctx,
        StatusCode::NOT_FOUND,
        "Not available",
        &format!(
            r#"<h1>This cannot be installed</h1><p>There is no {} with that name to install. It may have been removed.</p><p><a href="/">See them all</a></p>"#,
            kind.as_str()
        ),
        false,
    )
}

fn too_many(ctx: &Ctx) -> Response {
    render(
        ctx,
        StatusCode::CONFLICT,
        "Too many requests",
        &format!(
            r#"<h1>Too many requests are waiting</h1><p>Your PeckBoard already has {MAX_PENDING_PER_KEY} requests waiting to be confirmed. Confirm, decline or cancel some first.</p><p><a href="/web/requests">Your requests</a></p>"#
        ),
        false,
    )
}

// ── browser routes ──────────────────────────────────────────────────────

/// `POST /web/install` (form `csrf`, `kind`, `name`; same-host Origin).
pub async fn install(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    let ctx = pages::ctx(&hub, &headers, &uri, None)?;
    if !origin_ok(&hub.cfg, &headers, &host, OriginRule::SameHost) {
        return Ok(pages::bad_origin(&ctx));
    }
    let body = read_body(body, MAX_FORM_BODY).await?;
    let form = std::str::from_utf8(&body).unwrap_or("");
    let Some(session) = current_session(&hub, &headers)? else {
        let body = format!(
            "<h1>Sign in first</h1>{}",
            signed_out_block("Sign in with your PeckBoard to install this.")
        );
        return Ok(render(&ctx, StatusCode::FORBIDDEN, "Sign in", &body, false));
    };
    if !session.check_csrf(&form_param(form, "csrf")) {
        return Ok(pages::form_expired(&ctx));
    }
    let Some(kind) = ItemKind::parse(&form_param(form, "kind")) else {
        return Ok(pages::bad_request(&ctx));
    };
    let name = form_param(form, "name");
    let Some(version) = listed_version(&hub, kind, &name)? else {
        return Ok(cannot_install(&ctx, kind));
    };
    let key = session.public_key;
    let now = now();
    let store = hub.store();
    let conn = store.conn();
    housekeeping(conn, now)?;
    let existing = |state: &str, version: Option<&str>| -> rusqlite::Result<Option<String>> {
        conn.query_row(
            "SELECT id FROM install_requests
             WHERE public_key = ?1 AND kind = ?2 AND name = ?3 AND state = ?4
               AND (?5 IS NULL OR version = ?5)
             ORDER BY created_at DESC, rowid DESC LIMIT 1",
            params![key, kind.as_str(), name, state, version],
            |r| r.get(0),
        )
        .optional()
    };
    if let Some(id) = existing("pending", None)? {
        return Ok(see_other(&format!("/web/requests/{id}?r=already")));
    }
    if let Some(id) = existing("installed", Some(&version))? {
        return Ok(see_other(&format!("/web/requests/{id}?r=installed")));
    }
    let pending: i64 = conn.query_row(
        "SELECT COUNT(*) FROM install_requests WHERE public_key = ?1 AND state = 'pending'",
        [&key],
        |r| r.get(0),
    )?;
    if pending >= MAX_PENDING_PER_KEY {
        drop(store);
        return Ok(too_many(&ctx));
    }
    let id = hex::encode(rand::random::<[u8; 12]>());
    let site = if host.is_empty() {
        "an unknown site".to_string()
    } else {
        host
    };
    let browser = request_browser(&headers);
    conn.execute(
        "INSERT INTO install_requests
           (id, public_key, kind, name, version, site, browser, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, key, kind.as_str(), name, version, site, browser, now],
    )?;
    store.audit(
        "install_request",
        Some(&key),
        &format!("{} {name} {version}", kind.as_str()),
    );
    hub.live.push_key_browsers(
        &key,
        BrowserEvent::InstallRequest {
            id: id.clone(),
            state: InstallState::Pending,
        },
    );
    // A hint: the server still reads its requests through the signed route.
    hub.live.push_server(
        &key,
        &HubToServer::InstallRequest {
            request: InstallRequestInfo {
                id: id.clone(),
                kind: kind.format_kind(),
                name: name.clone(),
                version,
                site,
                browser,
                created_at: rfc3339_at(now),
            },
        },
    );
    Ok(see_other(&format!("/web/requests/{id}?r=sent")))
}

#[derive(Deserialize)]
pub struct RequestQuery {
    r: Option<String>,
}

/// `GET /web/requests/{id}`: one of the signed-in key's requests, with
/// what to do next. `?r=` says how the visitor got here (`sent`,
/// `already`, `installed`).
pub async fn request_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    Query(q): Query<RequestQuery>,
) -> ApiResult<Response> {
    let ctx = pages::ctx(&hub, &headers, &uri, None)?;
    let Some(s) = &ctx.signed_in else {
        return Ok(sign_in_to_see(&ctx));
    };
    let row = {
        let store = hub.store();
        expire_for_key(store.conn(), &s.public_key, now())?;
        store
            .conn()
            .query_row(
                &format!(
                    "SELECT {ROW_COLS} FROM install_requests WHERE id = ?1 AND public_key = ?2"
                ),
                params![id, s.public_key],
                row_from,
            )
            .optional()?
    };
    let Some(r) = row else {
        return Ok(request_gone(&ctx));
    };
    let item = item_phrase(&r);
    let (title, text) = match (r.state.as_str(), q.r.as_deref()) {
        ("pending", Some("already")) => (
            "Already waiting",
            format!(
                "<p>You already asked for {item}. It is waiting for you to confirm in your PeckBoard.</p>{NEXT_STEP}"
            ),
        ),
        ("pending", _) => (
            "Request sent",
            format!("<p>Your PeckBoard was asked to install {item}.</p>{NEXT_STEP}"),
        ),
        ("installed", Some("installed")) => (
            "Already installed",
            format!(
                "<p>Your PeckBoard already installed {item}. To add it again, use your PeckBoard.</p>"
            ),
        ),
        ("installed", _) => (
            "Installed",
            format!("<p>Your PeckBoard installed {item}.</p>"),
        ),
        ("declined", _) => (
            "Declined",
            format!("<p>You declined {item} in your PeckBoard. Nothing was installed.</p>"),
        ),
        ("cancelled", _) => (
            "Cancelled",
            format!("<p>You cancelled the request for {item}. Nothing was installed.</p>"),
        ),
        _ => (
            "Expired",
            format!(
                "<p>The request for {item} waited 7 days without being confirmed, so it expired. Nothing was installed. Ask again from its page if you still want it.</p>"
            ),
        ),
    };
    let cancel = if r.state == "pending" {
        cancel_form(&ctx, &r.id)
    } else {
        String::new()
    };
    let body = format!(
        r#"<h1>{title}</h1><div class="notice" data-live-topic="install_request" data-live-request="{id}" data-live-state="{state}">{text}</div>{cancel}<p><a href="/web/requests">See all your requests</a></p>"#,
        id = esc(&r.id),
        state = esc(&r.state)
    );
    Ok(render(&ctx, StatusCode::OK, title, &body, false))
}

fn cancel_form(ctx: &Ctx, id: &str) -> String {
    let csrf = ctx
        .signed_in
        .as_ref()
        .map(|s| s.csrf.as_str())
        .unwrap_or("");
    format!(
        r#"<form method="post" action="/web/requests/{id}/cancel"><input type="hidden" name="csrf" value="{csrf}"><button type="submit">Cancel</button></form>"#,
        id = esc(id),
        csrf = esc(csrf),
    )
}

/// `GET /web/requests`: the signed-in key's requests, newest first.
pub async fn requests_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    let ctx = pages::ctx(&hub, &headers, &uri, None)?;
    let Some(s) = &ctx.signed_in else {
        return Ok(sign_in_to_see(&ctx));
    };
    let rows = {
        let store = hub.store();
        expire_for_key(store.conn(), &s.public_key, now())?;
        let mut st = store.conn().prepare(&format!(
            "SELECT {ROW_COLS} FROM install_requests WHERE public_key = ?1
             ORDER BY created_at DESC, rowid DESC LIMIT ?2"
        ))?;
        st.query_map(params![s.public_key, LIST_LIMIT], row_from)?
            .collect::<Result<Vec<_>, _>>()?
    };
    let lead = "<p class=\"lead\">What you asked to install from the PeckBoard sites. Your PeckBoard asks you to confirm each one under <strong>Settings → Marketplace → Requests</strong>; nothing is installed before that.</p>";
    let list = if rows.is_empty() {
        r#"<p class="muted">You have not asked to install anything yet. Open a skill or an assistant and press <strong>Install to my PeckBoard</strong>.</p>"#.to_string()
    } else {
        let items: String = rows
            .iter()
            .map(|r| {
                let when = match (r.state.as_str(), r.resolved_at) {
                    ("pending", _) | (_, None) => String::new(),
                    (_, Some(t)) => format!(" · {}", esc(&date(t))),
                };
                format!(
                    r#"<li class="card" data-live-topic="install_request" data-live-request="{id}" data-live-state="{state}"><h2><a href="{href}">{name}</a></h2><p class="meta">{kind} · version {ver} · asked {asked} on {site} ({browser})</p><p class="state state-{state_class}">{words}{when}</p>{cancel}</li>"#,
                    id = esc(&r.id),
                    state = esc(&r.state),
                    href = esc(&r.kind.page(&r.name)),
                    name = esc(&r.name),
                    kind = r.kind.label(),
                    ver = esc(&r.version),
                    asked = esc(&date(r.created_at)),
                    site = esc(&r.site),
                    browser = esc(&r.browser),
                    state_class = if r.state == "pending" { "pending" } else { "done" },
                    words = state_words(&r.state),
                    cancel = if r.state == "pending" {
                        cancel_form(&ctx, &r.id)
                    } else {
                        String::new()
                    },
                )
            })
            .collect();
        format!(r#"<ul class="cards">{items}</ul>"#)
    };
    let body = format!("<h1>Your requests</h1>{lead}{list}");
    Ok(render(&ctx, StatusCode::OK, "Your requests", &body, false))
}

/// `POST /web/requests/{id}/cancel` (form `csrf`; same-host Origin).
pub async fn cancel(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Body,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    if !origin_ok(&hub.cfg, &headers, &host, OriginRule::SameHost) {
        let ctx = pages::ctx(&hub, &headers, &uri, None)?;
        return Ok(pages::bad_origin(&ctx));
    }
    let body = read_body(body, MAX_FORM_BODY).await?;
    let form = std::str::from_utf8(&body).unwrap_or("");
    let Some(session) = current_session(&hub, &headers)? else {
        let ctx = pages::ctx(&hub, &headers, &uri, None)?;
        return Ok(sign_in_to_see(&ctx));
    };
    if !session.check_csrf(&form_param(form, "csrf")) {
        let ctx = pages::ctx(&hub, &headers, &uri, None)?;
        return Ok(pages::form_expired(&ctx));
    }
    let now = now();
    let store = hub.store();
    expire_for_key(store.conn(), &session.public_key, now)?;
    let cancelled = store.conn().execute(
        "UPDATE install_requests SET state = 'cancelled', resolved_at = ?3
         WHERE id = ?1 AND public_key = ?2 AND state = 'pending'",
        params![id, session.public_key, now],
    )?;
    if cancelled > 0 {
        hub.live.push_server(
            &session.public_key,
            &HubToServer::InstallRequestClosed {
                id: id.clone(),
                state: InstallState::Cancelled,
            },
        );
        hub.live.push_key_browsers(
            &session.public_key,
            BrowserEvent::InstallRequest {
                id,
                state: InstallState::Cancelled,
            },
        );
    }
    // Whatever happened (already resolved, not ours), the list shows the
    // real state.
    Ok(see_other("/web/requests"))
}

// ── PeckBoard side (signed) ─────────────────────────────────────────────

/// `GET /api/web/install-requests` (signed): the key's pending requests,
/// oldest first.
pub async fn list_pending(
    State(hub): State<Arc<Hub>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let key = verify_signed(&hub, &method, &uri, &headers, b"")?;
    let store = hub.store();
    expire_for_key(store.conn(), &key, now())?;
    let mut st = store.conn().prepare(&format!(
        "SELECT {ROW_COLS} FROM install_requests WHERE public_key = ?1 AND state = 'pending'
         ORDER BY created_at, rowid"
    ))?;
    let requests = st
        .query_map([&key], row_from)?
        .map(|r| {
            r.map(|r| {
                serde_json::json!({
                    "id": r.id,
                    "kind": r.kind.as_str(),
                    "name": r.name,
                    "version": r.version,
                    "site": r.site,
                    "browser": r.browser,
                    "created_at": rfc3339_at(r.created_at),
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(serde_json::json!({ "requests": requests })).into_response())
}

#[derive(Deserialize)]
struct ResultBody {
    result: String,
}

/// `POST /api/web/install-requests/{id}/result` (signed): what the user
/// decided in PeckBoard.
pub async fn report_result(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let body = read_body(body, MAX_SIGNED_BODY).await?;
    let key = verify_signed(&hub, &method, &uri, &headers, &body)?;
    let bad = || ApiError::bad_request(r#"Expected JSON {"result": "installed" | "declined"}."#);
    let req: ResultBody = serde_json::from_slice(&body).map_err(|_| bad())?;
    if !matches!(req.result.as_str(), "installed" | "declined") {
        return Err(bad());
    }
    let now = now();
    let store = hub.store();
    expire_for_key(store.conn(), &key, now)?;
    let n = store.conn().execute(
        "UPDATE install_requests SET state = ?3, resolved_at = ?4
         WHERE id = ?1 AND public_key = ?2 AND state = 'pending'",
        params![id, key, req.result, now],
    )?;
    if n == 0 {
        return Err(ApiError::not_found("Install request"));
    }
    if req.result == "installed" {
        let (kind, name): (String, String) = store.conn().query_row(
            "SELECT kind, name FROM install_requests WHERE id = ?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let kind = ItemKind::parse(&kind)
            .unwrap_or(ItemKind::Skill)
            .format_kind();
        store.record_install(kind, &name, &key)?;
    }
    let state = if req.result == "installed" {
        InstallState::Installed
    } else {
        InstallState::Declined
    };
    hub.live
        .push_key_browsers(&key, BrowserEvent::InstallRequest { id, state });
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_params_decode() {
        let body = "csrf=a-b_c&kind=skill&name=my%2Dskill+x&bad=%zz%4";
        assert_eq!(form_param(body, "csrf"), "a-b_c");
        assert_eq!(form_param(body, "name"), "my-skill x");
        assert_eq!(form_param(body, "bad"), "%zz%4");
        assert_eq!(form_param(body, "missing"), "");
    }
}

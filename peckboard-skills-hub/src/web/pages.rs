//! The hub websites' shell (A1 theme): the layout every page shares, the
//! sign-in and error pages, and helpers the page modules use. The
//! marketplace lives in [`super::market`], the dashboard in
//! [`super::dashboard`], the Teams pages in [`super::teams`]. The site is
//! picked by the Host's first label (`?site=` overrides it).
//!
//! Everything shown is attacker-controlled (names, descriptions, bodies,
//! handles, tags, preset fields), so every interpolated value goes through
//! [`esc`], attribute values included.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use peckboard_skill_format::format;

use super::current_session;
use crate::Hub;
use crate::api::ApiResult;

const CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self' data:; \
                   form-action 'self'; base-uri 'none'; frame-ancestors 'none'";

/// HTML-escape text or an attribute value.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    Skills,
    Assistant,
    Team,
}

impl Site {
    fn parse(s: &str) -> Option<Site> {
        match s {
            "skills" => Some(Site::Skills),
            "assistant" => Some(Site::Assistant),
            "team" => Some(Site::Team),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Site::Skills => "skills",
            Site::Assistant => "assistant",
            Site::Team => "team",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Site::Skills => "Skills",
            Site::Assistant => "Assistants",
            Site::Team => "Teams",
        }
    }
}

/// `host[:port]` → `host` (brackets dropped from an IPv6 literal).
pub(crate) fn strip_port(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        raw.split(':').next().unwrap_or("")
    }
}

/// The request's host (the `Host` header, never `X-Forwarded-*`), lower
/// case, without the port; only host characters survive (it is shown to
/// the user in their PeckBoard and put into redirect URLs).
pub fn request_host(headers: &HeaderMap, uri: &Uri) -> String {
    let raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.host())
        .unwrap_or("");
    strip_port(raw)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
        .take(100)
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Who is signed in on this host.
pub struct SignedIn {
    pub(super) session_id: String,
    pub handle: String,
    pub key_id: String,
    pub csrf: String,
    /// The install key (not shown; for queries).
    pub public_key: String,
}

/// The header's sections; the one a page belongs to is marked current.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Marketplace,
    Teams,
    Mine,
    /// Sign-in, requests, errors: nothing marked.
    None,
}

/// What every page needs: which site it is and who is signed in.
pub struct Ctx {
    pub site: Site,
    host: String,
    /// `PECKBOARD_HUB_HOSTS` (empty: single-host links with `?site=`).
    hosts: Vec<String>,
    pub signed_in: Option<SignedIn>,
    /// Which header section is current (from the site; pages override).
    pub nav: Nav,
    /// Whether pages carry the live script: not under `/web/handoff`, whose
    /// pages hold a one-time token and keep a CSP with no `script-src`.
    scripts: bool,
}

impl Ctx {
    /// Link to the front page of `site`: its own host when one is listed
    /// (through the handoff when signed in here, so the sign-in carries
    /// over), else `?site=` on this host.
    pub(super) fn link(&self, site: Site) -> String {
        match self
            .hosts
            .iter()
            .find(|h| h.split('.').next() == Some(site.as_str()))
        {
            Some(h) if *h == self.host => "/".to_string(),
            Some(h) if self.signed_in.is_some() => {
                format!("https://{h}/web/handoff/start?from={}", self.host)
            }
            Some(h) => format!("https://{h}/"),
            // No allow-list: this host already shows `site` when its first
            // label says so, else `?site=` picks it.
            None if site_of_host(&self.host) == Some(site) => "/".to_string(),
            None => format!("/?site={}", site.as_str()),
        }
    }

    /// The hidden field that keeps `?site=` across the search form.
    pub(super) fn site_field(&self) -> String {
        if self.link(self.site).starts_with("/?") {
            format!(
                r#"<input type="hidden" name="site" value="{}">"#,
                self.site.as_str()
            )
        } else {
            String::new()
        }
    }

    /// The `site=` pair to keep in a same-host link (`None` when the host
    /// already says which site it is).
    pub(super) fn site_param(&self) -> Option<(&'static str, String)> {
        self.link(self.site)
            .starts_with("/?")
            .then(|| ("site", self.site.as_str().to_string()))
    }

    /// The marketplace front page: this host's own when it is the skills
    /// or assistant site, else the skills site.
    pub(super) fn marketplace_link(&self) -> String {
        match self.site {
            Site::Skills | Site::Assistant => self.link(self.site),
            Site::Team => self.link(Site::Skills),
        }
    }

    /// The name the header and buttons use for the signed-in PeckBoard.
    pub(super) fn server_name(&self) -> &str {
        self.signed_in
            .as_ref()
            .map(|s| s.handle.as_str())
            .unwrap_or("your PeckBoard")
    }
}

pub fn ctx(hub: &Hub, headers: &HeaderMap, uri: &Uri, forced: Option<Site>) -> ApiResult<Ctx> {
    let host = request_host(headers, uri);
    let site = forced.unwrap_or_else(|| match host.split('.').next() {
        Some("assistant") => Site::Assistant,
        Some("team") => Site::Team,
        _ => Site::Skills,
    });
    let signed_in = match current_session(hub, headers)? {
        Some(s) => Some(SignedIn {
            handle: hub.store().handle(&s.public_key)?,
            key_id: crate::auth::key_id(&s.public_key),
            csrf: s.csrf(),
            session_id: s.id,
            public_key: s.public_key,
        }),
        None => None,
    };
    Ok(Ctx {
        nav: if site == Site::Team {
            Nav::Teams
        } else {
            Nav::Marketplace
        },
        site,
        host,
        hosts: hub.cfg.hosts.clone(),
        signed_in,
        scripts: !uri.path().starts_with("/web/handoff"),
    })
}

/// The site a host name serves, from its first label (`memory.…` has none).
pub(crate) fn site_of_host(host: &str) -> Option<Site> {
    host.split('.').next().and_then(Site::parse)
}

/// A plain page: `body` in the narrow reading column. Sign-in, requests,
/// errors and the team page use it.
pub fn render(ctx: &Ctx, status: StatusCode, title: &str, body: &str, refresh: bool) -> Response {
    layout(
        ctx,
        status,
        title,
        &format!(r#"<div class="w page"><div class="narrow">{body}</div></div>"#),
        refresh,
    )
}

/// A page that lays out its own width (`.w` containers): the marketplace,
/// item pages, team lists and the dashboard.
pub fn render_wide(ctx: &Ctx, status: StatusCode, title: &str, main: &str) -> Response {
    layout(ctx, status, title, main, false)
}

/// The live script (see [`super::live`]), before `</body>`. Pages are
/// complete without it; it only updates elements carrying `data-live-*`
/// attributes.
pub fn page_scripts(ctx: &Ctx) -> String {
    super::live::page_scripts(
        &ctx.host,
        ctx.signed_in
            .as_ref()
            .map(|s| (s.key_id.as_str(), s.handle.as_str())),
    )
}

const LOGO: &str = r#"<span class="lg-mark" aria-hidden="true"></span>PeckBoard"#;

/// The one layout, with the security headers every HTML response carries.
/// No `Strict-Transport-Security`: the load balancer sends it.
fn layout(ctx: &Ctx, status: StatusCode, title: &str, main: &str, refresh: bool) -> Response {
    let current = |n: Nav| {
        if ctx.nav == n {
            r#" aria-current="page""#
        } else {
            ""
        }
    };
    let mine = if ctx.signed_in.is_some() {
        format!(
            r#"<a href="/web/me"{}>My PeckBoard</a>"#,
            current(Nav::Mine)
        )
    } else {
        String::new()
    };
    let nav = format!(
        r#"<a href="{}"{}>Marketplace</a><a href="{}"{}>Teams</a>{mine}"#,
        esc(&ctx.marketplace_link()),
        current(Nav::Marketplace),
        esc(&ctx.link(Site::Team)),
        current(Nav::Teams),
    );
    let who = match &ctx.signed_in {
        Some(s) => format!(
            r#"<a class="plain" href="/web/requests">Your requests</a><a class="srv" href="/web/me" data-live-server data-live-online="unknown" title="Your PeckBoard"><span class="dot" aria-hidden="true"></span><span class="txt">Signed in as</span> <strong>{}</strong> <small class="keyid">{}</small></a><form method="post" action="/web/logout"><input type="hidden" name="csrf" value="{}"><button type="submit" class="sm">Sign out</button></form>"#,
            esc(&s.handle),
            esc(&s.key_id),
            esc(&s.csrf)
        ),
        None => r#"<form method="post" action="/web/login"><button type="submit" class="pri">Sign in with your PeckBoard</button></form>"#.to_string(),
    };
    let refresh = if refresh {
        r#"<meta http-equiv="refresh" content="3">"#
    } else {
        ""
    };
    // The three sites by name, as in the mockup's footer (through the
    // handoff when signed in, like every cross-site link).
    let sites: Vec<String> = [Site::Skills, Site::Assistant, Site::Team]
        .into_iter()
        .map(|s| {
            let label = ctx
                .hosts
                .iter()
                .find(|h| site_of_host(h) == Some(s))
                .cloned()
                .unwrap_or_else(|| format!("PeckBoard {}", s.name()));
            format!(r#"<a href="{}">{}</a>"#, esc(&ctx.link(s)), esc(&label))
        })
        .collect();
    let html = format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">{refresh}
<title>{title} · PeckBoard {site}</title><link rel="stylesheet" href="/web/site.css"></head>
<body><header class="site"><div class="w"><a class="lg" href="{home}">{LOGO}</a><nav class="sites" aria-label="PeckBoard sites">{nav}</nav><div class="who">{who}</div></div></header>
<main>{main}</main>
<footer class="site"><div class="w"><p class="foot-sites">{sites}</p><p>Everything here is written by people who use PeckBoard. Read it before you install it. There are no accounts: you sign in from your own PeckBoard.</p></div></footer>
{scripts}</body></html>
"#,
        title = esc(title),
        site = ctx.site.name(),
        home = esc(&ctx.marketplace_link()),
        sites = sites.join(" · "),
        scripts = if ctx.scripts {
            page_scripts(ctx)
        } else {
            String::new()
        },
    );
    html_response(status, html)
}

/// A listed host with no site of its own (e.g. `memory.…`, which serves
/// only machine routes): a neutral page linking the three sites, with no
/// sign-in and nobody shown as signed in. 200 on `/`, 404 elsewhere.
pub(crate) fn no_site(hosts: &[String], front: bool) -> Response {
    let links: String = [Site::Skills, Site::Assistant, Site::Team]
        .iter()
        .filter_map(|s| {
            let h = hosts.iter().find(|h| site_of_host(h) == Some(*s))?;
            Some(format!(
                r#"<li><a href="https://{}/">PeckBoard {}</a></li>"#,
                esc(h),
                s.name()
            ))
        })
        .collect();
    let html = format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Nothing to see here · PeckBoard</title><link rel="stylesheet" href="/web/site.css"></head>
<body><header class="site"><div class="w"><span class="lg">{LOGO}</span></div></header>
<main><div class="w page"><div class="narrow"><h1>Nothing to see here</h1><p class="lead">This address has no pages. Try one of the PeckBoard sites:</p><ul class="site-list">{links}</ul></div></div></main>
</body></html>
"#
    );
    let status = if front {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    };
    html_response(status, html)
}

fn html_response(status: StatusCode, html: String) -> Response {
    let mut resp = (status, html).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    // The header shows who is signed in: never from a shared cache.
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn not_found(ctx: &Ctx, what: &str) -> Response {
    render(
        ctx,
        StatusCode::NOT_FOUND,
        "Not found",
        &format!(
            r#"<h1>Not found</h1><p>There is no {} with that name. It may have been removed.</p><p><a href="{}">See them all</a></p>"#,
            esc(what),
            esc(&ctx.link(ctx.site))
        ),
        false,
    )
}

/// A colour dot. CSP `style-src 'self'` blocks inline `style` attributes,
/// so the dot is an `<img>` of an SVG data URI (`img-src data:` allows it).
/// Only a colour that passed [`format::valid_color`] (`#` + 6 hex digits)
/// reaches the URI; anything else gets the default.
fn color_dot(color: &str) -> String {
    let c = if format::valid_color(color) {
        color
    } else {
        format::DEFAULT_PRESET_COLOR
    };
    let uri = format!(
        "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 10 10'%3E%3Ccircle cx='5' cy='5' r='5' fill='%23{}'/%3E%3C/svg%3E",
        &c[1..]
    );
    format!(
        r#"<img class="dot" src="{}" alt="" width="14" height="14">"#,
        esc(&uri)
    )
}

// ── sign-in pages ───────────────────────────────────────────────────────

const START_FORM: &str =
    r#"<form method="post" action="/web/login"><button type="submit">Start again</button></form>"#;

pub fn login_pending(ctx: &Ctx, code: &str, secs_left: i64, key: Option<&str>) -> Response {
    let minutes = (secs_left.max(0) + 59) / 60;
    let key = key.map_or(String::new(), |fingerprint| {
        format!(
            r#"<p class="muted">Browser key: <code>{}</code>. Your PeckBoard shows the same one.</p>"#,
            esc(fingerprint)
        )
    });
    let body = format!(
        r#"<div data-live-topic="login"><h1>Sign in with your PeckBoard</h1>
<p class="code" aria-label="Your sign-in code">{code}</p>
{key}<ol class="steps"><li>Open your PeckBoard.</li><li>Go to <strong>Settings → Marketplace → Website account</strong>.</li><li>Type this code and press <strong>Approve</strong>.</li></ol>
<p class="warn">Only approve a code that you see in your own browser.</p>
<p class="muted">This page checks again every few seconds. The code works for {minutes} more minute{s}.</p></div>"#,
        code = esc(code),
        s = if minutes == 1 { "" } else { "s" },
    );
    render(ctx, StatusCode::OK, "Sign in", &body, true)
}

pub fn login_expired(ctx: &Ctx) -> Response {
    let body = format!(
        "<h1>This code has expired</h1><p>Sign-in codes work for 10 minutes. Start again to get a new one.</p>{START_FORM}"
    );
    render(ctx, StatusCode::OK, "Code expired", &body, false)
}

pub fn login_none(ctx: &Ctx) -> Response {
    let body = format!(
        "<h1>Sign in with your PeckBoard</h1><p>No sign-in is in progress in this browser. Start one to get a code to approve in your PeckBoard.</p>{}",
        START_FORM.replace("Start again", "Get a code")
    );
    render(ctx, StatusCode::OK, "Sign in", &body, false)
}

pub fn form_expired(ctx: &Ctx) -> Response {
    render(
        ctx,
        StatusCode::FORBIDDEN,
        "Try again",
        "<h1>That did not work</h1><p>The form was out of date. Go back, reload the page and try again.</p>",
        false,
    )
}

/// A state-changing request whose `Origin` is missing, `null` or not a hub
/// page.
pub fn bad_origin(ctx: &Ctx) -> Response {
    render(
        ctx,
        StatusCode::BAD_REQUEST,
        "Try again",
        "<h1>That did not work</h1><p>This request did not come from a PeckBoard site page. Go back to the site and try again.</p>",
        false,
    )
}

pub fn bad_request(ctx: &Ctx) -> Response {
    render(
        ctx,
        StatusCode::BAD_REQUEST,
        "Try again",
        "<h1>That link does not work</h1><p>Go back to the site and try again.</p>",
        false,
    )
}

pub fn handoff_expired(ctx: &Ctx) -> Response {
    let body = format!(
        "<h1>That link has expired. Sign in again.</h1>{}",
        START_FORM.replace("Start again", "Sign in with your PeckBoard")
    );
    render(ctx, StatusCode::BAD_REQUEST, "Link expired", &body, false)
}

/// The Continue page on site A: one button that POSTs the handoff token to
/// `action` on site B. Its CSP lets forms post to the hub hosts, and it
/// sends `Referrer-Policy: strict-origin` so the cross-origin POST carries
/// the real `Origin` (with `no-referrer` or `same-origin` it would be
/// `null`) and nothing but the origin as Referer.
pub fn handoff_continue(
    ctx: &Ctx,
    to: &str,
    action: &str,
    token: &str,
    form_targets: &[String],
) -> Response {
    let handle = ctx
        .signed_in
        .as_ref()
        .map(|s| s.handle.as_str())
        .unwrap_or("");
    let body = format!(
        r#"<h1>Continue to {to} as {handle}</h1><p>You are signed in here. Continue to sign in on {to} too.</p><form method="post" action="{action}"><input type="hidden" name="token" value="{token}"><button type="submit">Continue to {to}</button></form><p class="muted">If you did not just open a link to {to}, close this page.</p>"#,
        to = esc(to),
        handle = esc(handle),
        action = esc(action),
        token = esc(token),
    );
    let mut resp = render(ctx, StatusCode::OK, "Continue", &body, false);
    let mut form_action = String::from("form-action 'self'");
    for t in form_targets {
        form_action.push(' ');
        form_action.push_str(t);
    }
    let csp = CSP.replace("form-action 'self'", &form_action);
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin"),
    );
    resp
}

// ── front page and shared helpers ──────────────────────────────────────────

/// `/`: the marketplace on the skills and assistant sites, the listed
/// teams on the team site. `?site=` picks the site on a host that doesn't.
pub async fn home(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    let params = query_pairs(&uri);
    let forced = params
        .iter()
        .find(|(k, _)| k == "site")
        .and_then(|(_, v)| Site::parse(v));
    let ctx = ctx(&hub, &headers, &uri, forced)?;
    match ctx.site {
        Site::Skills | Site::Assistant => super::market::browse(&hub, &ctx, &params),
        Site::Team => {
            let q = params
                .iter()
                .find(|(k, _)| k == "q")
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_default();
            super::teams::team_list(&hub, &ctx, &q)
        }
    }
}

/// Percent-decode a query or form component (`+` is a space). Invalid
/// escapes stay as they are; invalid UTF-8 is replaced.
pub fn decode_component(raw: &str) -> String {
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

/// Percent-encode a query component (everything but unreserved bytes).
pub fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The request's query as decoded pairs, in order (keys may repeat). At
/// most 64 pairs and 2 KiB are read: filters are short.
pub fn query_pairs(uri: &Uri) -> Vec<(String, String)> {
    let q = uri.query().unwrap_or("");
    let q = &q[..q.len().min(2048)];
    q.split('&')
        .filter(|kv| !kv.is_empty())
        .take(64)
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (decode_component(k), decode_component(v))
        })
        .collect()
}

/// `/` (or `path`) with these pairs as the query string.
pub fn href(path: &str, pairs: &[(String, String)]) -> String {
    if pairs.is_empty() {
        return path.to_string();
    }
    let q: Vec<String> = pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode_component(k), encode_component(v)))
        .collect();
    format!("{path}?{}", q.join("&"))
}

/// Two letters for an item's tile: the first letters of its first two
/// words (`board-design` → `BD`), or its first two letters.
pub fn initials(title: &str) -> String {
    let words: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let s: String = match words.as_slice() {
        [] => "?".to_string(),
        [one] => one.chars().take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    s.to_uppercase()
}

/// RFC 3339 → Unix seconds (0 when unreadable).
pub fn unix_of(rfc3339: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .map(|d| d.timestamp())
        .unwrap_or(0)
}

/// "today", "3 days ago", "2 weeks ago", "5 months ago", "2 years ago".
pub fn ago(secs: i64, now: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    let days = (now - secs).max(0) / 86_400;
    let (n, unit) = match days {
        0 => return "today".to_string(),
        1 => return "yesterday".to_string(),
        2..=13 => (days, "day"),
        14..=59 => (days / 7, "week"),
        60..=729 => (days / 30, "month"),
        _ => (days / 365, "year"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// `1234` → `1,234`.
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A colour dot (see [`color_dot`]), for the item modules.
pub(super) fn dot(color: &str) -> String {
    color_dot(color)
}

pub(super) fn not_found_page(ctx: &Ctx, what: &str) -> Response {
    not_found(ctx, what)
}

pub async fn css() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        SITE_CSS,
    )
        .into_response()
}

const SITE_CSS: &str = include_str!("site.css");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(initials("board-design"), "BD");
        assert_eq!(initials("Docker Doctor"), "DD");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials("<>"), "?");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(12), "12");
        assert_eq!(decode_component("a%20b+c%zz%4"), "a b c%zz%4");
        let pairs = vec![("cat".to_string(), "dev ops&".to_string())];
        assert_eq!(href("/", &pairs), "/?cat=dev%20ops%26");
        assert_eq!(ago(100, 100 + 3 * 86_400), "3 days ago");
        assert_eq!(ago(100, 100 + 20 * 86_400), "2 weeks ago");
    }
}

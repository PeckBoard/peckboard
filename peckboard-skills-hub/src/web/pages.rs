//! Server-rendered, read-only pages: the skills catalog, the assistant
//! presets gallery and the teams page, picked by the Host's first label
//! (`?site=` overrides it). No JavaScript anywhere.
//!
//! Everything shown is attacker-controlled (names, descriptions, bodies,
//! handles, tags, preset fields), so every interpolated value goes through
//! [`esc`], attribute values included.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use peckboard_skill_format::format;
use serde::Deserialize;

use super::current_session;
use super::install::{self, ItemKind};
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
    pub handle: String,
    pub key_id: String,
    pub csrf: String,
    /// The install key (not shown; for queries).
    pub public_key: String,
}

/// What every page needs: which site it is and who is signed in.
pub struct Ctx {
    pub site: Site,
    host: String,
    /// `PECKBOARD_HUB_HOSTS` (empty: single-host links with `?site=`).
    hosts: Vec<String>,
    pub signed_in: Option<SignedIn>,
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
            None => format!("/?site={}", site.as_str()),
        }
    }

    /// The hidden field that keeps `?site=` across the search form.
    fn site_field(&self) -> String {
        if self.link(self.site).starts_with("/?") {
            format!(
                r#"<input type="hidden" name="site" value="{}">"#,
                self.site.as_str()
            )
        } else {
            String::new()
        }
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
            public_key: s.public_key.clone(),
        }),
        None => None,
    };
    Ok(Ctx {
        site,
        host,
        hosts: hub.cfg.hosts.clone(),
        signed_in,
    })
}

/// The site a host name serves, from its first label (`memory.…` has none).
pub(crate) fn site_of_host(host: &str) -> Option<Site> {
    host.split('.').next().and_then(Site::parse)
}

/// The one layout, with the security headers every HTML response carries.
/// No `Strict-Transport-Security`: the load balancer sends it.
pub fn render(ctx: &Ctx, status: StatusCode, title: &str, body: &str, refresh: bool) -> Response {
    let nav: String = [Site::Skills, Site::Assistant, Site::Team]
        .iter()
        .map(|s| {
            let current = if *s == ctx.site {
                r#" aria-current="page""#
            } else {
                ""
            };
            format!(
                r#"<a href="{}"{current}>{}</a>"#,
                esc(&ctx.link(*s)),
                s.name()
            )
        })
        .collect();
    let who = match &ctx.signed_in {
        Some(s) => format!(
            r#"<a href="/web/requests">Your requests</a><span>Signed in as <strong>{}</strong> <small class="keyid">{}</small></span><form method="post" action="/web/logout"><input type="hidden" name="csrf" value="{}"><button type="submit">Sign out</button></form>"#,
            esc(&s.handle),
            esc(&s.key_id),
            esc(&s.csrf)
        ),
        None => r#"<form method="post" action="/web/login"><button type="submit">Sign in with your PeckBoard</button></form>"#.to_string(),
    };
    let refresh = if refresh {
        r#"<meta http-equiv="refresh" content="3">"#
    } else {
        ""
    };
    let html = format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">{refresh}
<title>{title} · PeckBoard {site}</title><link rel="stylesheet" href="/web/site.css"></head>
<body><header class="top"><a class="brand" href="{home}">PeckBoard {site}</a><nav aria-label="PeckBoard sites">{nav}</nav><div class="who">{who}</div></header>
<main>{body}</main>
<footer><p>PeckBoard sites hold what people share from their own PeckBoard. There are no accounts: you sign in from your PeckBoard.</p></footer>
</body></html>
"#,
        title = esc(title),
        site = ctx.site.name(),
        home = esc(&ctx.link(ctx.site)),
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
<body><header class="top"><span class="brand">PeckBoard</span></header>
<main><h1>Nothing to see here</h1><p>This address has no pages. Try one of the PeckBoard sites:</p><ul class="sites">{links}</ul></main>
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

pub fn login_pending(ctx: &Ctx, code: &str, secs_left: i64) -> Response {
    let minutes = (secs_left.max(0) + 59) / 60;
    let body = format!(
        r#"<h1>Sign in with your PeckBoard</h1>
<p class="code" aria-label="Your sign-in code">{code}</p>
<ol class="steps"><li>Open your PeckBoard.</li><li>Go to <strong>Settings → Websites</strong>.</li><li>Type this code and press <strong>Approve</strong>.</li></ol>
<p class="warn">Only approve a code that you see in your own browser.</p>
<p class="muted">This page checks again every few seconds. The code works for {minutes} more minute{s}.</p>"#,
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

// ── catalog pages ───────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct HomeQuery {
    site: Option<String>,
    q: Option<String>,
}

pub async fn home(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<HomeQuery>,
) -> ApiResult<Response> {
    let forced = q.site.as_deref().and_then(Site::parse);
    let ctx = ctx(&hub, &headers, &uri, forced)?;
    let search = q.q.as_deref().unwrap_or("").trim().to_string();
    match ctx.site {
        Site::Skills => skills_list(&hub, &ctx, &search),
        Site::Assistant => presets_list(&hub, &ctx, &search),
        Site::Team => super::teams::team_list(&hub, &ctx, &search),
    }
}

fn matches(search: &str, fields: &[&str]) -> bool {
    let s = search.to_lowercase();
    s.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(&s))
}

pub(super) fn search_form(ctx: &Ctx, label: &str, search: &str) -> String {
    format!(
        r#"<form method="get" action="/" class="search" role="search"><label for="q">{label}</label><input id="q" name="q" type="search" value="{}">{}<button type="submit">Search</button></form>"#,
        esc(search),
        ctx.site_field()
    )
}

fn empty_note(search: &str, what: &str) -> String {
    if search.is_empty() {
        format!(r#"<p class="muted">No {what} have been shared yet.</p>"#)
    } else {
        format!(r#"<p class="muted">No {what} match “{}”.</p>"#, esc(search))
    }
}

fn skills_list(hub: &Hub, ctx: &Ctx, search: &str) -> ApiResult<Response> {
    let idx = hub.index()?;
    let pending = install::pending_names(hub, ctx, ItemKind::Skill)?;
    let mut items = String::new();
    {
        let store = hub.store();
        for s in &idx.skills {
            let mut fields = vec![s.name.as_str(), s.description.as_str()];
            fields.extend(s.tags.iter().map(String::as_str));
            if !matches(search, &fields) {
                continue;
            }
            let author = match store.skill_owner(&s.name)? {
                Some(k) => store.handle(&k)?,
                None => String::new(),
            };
            let tags: String = s
                .tags
                .iter()
                .map(|t| format!("<li>{}</li>", esc(t)))
                .collect();
            items.push_str(&format!(
                r#"<li class="card"><h2><a href="/s/{name}">{name}</a></h2><p>{desc}</p><p class="meta">Version {ver} · shared by {author}</p>{tags}{install}</li>"#,
                name = esc(&s.name),
                desc = esc(&s.description),
                ver = esc(s.latest.as_deref().unwrap_or("")),
                author = esc(&author),
                tags = if tags.is_empty() {
                    String::new()
                } else {
                    format!(r#"<ul class="tags" aria-label="Tags">{tags}</ul>"#)
                },
                install = install::install_block(
                    ctx,
                    ItemKind::Skill,
                    &s.name,
                    pending.contains(&s.name),
                    true,
                ),
            ));
        }
    }
    let list = if items.is_empty() {
        empty_note(search, "skills")
    } else {
        format!(r#"<ul class="cards">{items}</ul>"#)
    };
    let body = format!(
        r#"<h1>Skills</h1><p class="lead">Skills are written instructions that teach a PeckBoard agent how to do a job. People share them here; you add one from your PeckBoard.</p>{}{}{list}"#,
        search_form(ctx, "Search skills", search),
        install::signed_out_note(ctx),
    );
    Ok(render(ctx, StatusCode::OK, "Skills", &body, false))
}

fn presets_list(hub: &Hub, ctx: &Ctx, search: &str) -> ApiResult<Response> {
    let idx = hub.assistants_index()?;
    let pending = install::pending_names(hub, ctx, ItemKind::Assistant)?;
    let mut items = String::new();
    for a in &idx.skills {
        if !matches(
            search,
            &[
                a.title.as_str(),
                &a.skill.description,
                &a.assistant_name,
                &a.skill.name,
            ],
        ) {
            continue;
        }
        let suggested = if a.assistant_name.trim().is_empty() {
            String::new()
        } else {
            format!(
                r#"<p class="meta">Suggested name: {}</p>"#,
                esc(&a.assistant_name)
            )
        };
        items.push_str(&format!(
            r#"<li class="card"><h2>{dot}<a href="/a/{name}">{title}</a></h2><p>{desc}</p>{suggested}<p class="meta">Shared by {author}</p>{install}</li>"#,
            dot = color_dot(&a.color),
            name = esc(&a.skill.name),
            title = esc(&a.title),
            desc = esc(&a.skill.description),
            author = esc(&a.author),
            install = install::install_block(
                ctx,
                ItemKind::Assistant,
                &a.skill.name,
                pending.contains(&a.skill.name),
                true,
            ),
        ));
    }
    let list = if items.is_empty() {
        empty_note(search, "assistants")
    } else {
        format!(r#"<ul class="cards">{items}</ul>"#)
    };
    let body = format!(
        r#"<h1>Assistants</h1><p class="lead">Ready-made voice assistants: each one has a job written out, so a new assistant knows what to do from the start.</p>{}{}{list}"#,
        search_form(ctx, "Search assistants", search),
        install::signed_out_note(ctx),
    );
    Ok(render(ctx, StatusCode::OK, "Assistants", &body, false))
}

/// The newest listed version's parsed document, or `None` when `name` is
/// not a listed name of `kind`.
fn latest_doc(
    hub: &Hub,
    kind: format::Kind,
    name: &str,
    latest: &str,
) -> ApiResult<Option<format::SkillDoc>> {
    let store = hub.store();
    if store.skill(name)?.is_none_or(|r| r.kind != kind) {
        return Ok(None);
    }
    Ok(store
        .served_skill(&hub.repos, name, latest)?
        .and_then(|t| format::parse_skill(&t).ok()))
}

fn author_of(hub: &Hub, name: &str) -> ApiResult<String> {
    let store = hub.store();
    Ok(match store.skill_owner(name)? {
        Some(k) => store.handle(&k)?,
        None => String::new(),
    })
}

pub async fn skill_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> ApiResult<Response> {
    let ctx = ctx(&hub, &headers, &uri, Some(Site::Skills))?;
    let idx = hub.index()?;
    let Some(entry) = idx.skills.iter().find(|s| s.name == name) else {
        return Ok(not_found(&ctx, "skill"));
    };
    let latest = entry.latest.clone().unwrap_or_default();
    let Some(doc) = latest_doc(&hub, format::Kind::Skill, &name, &latest)? else {
        return Ok(not_found(&ctx, "skill"));
    };
    let versions: String = entry
        .versions
        .iter()
        .map(|v| format!("<li>{}</li>", esc(v)))
        .collect();
    let body = format!(
        r#"<h1>{name}</h1><p class="lead">{desc}</p><p class="meta">Shared by {author}</p>{install}<h2>Versions</h2><ul class="versions">{versions}</ul><h2>Instructions (version {ver})</h2><pre class="body">{text}</pre>"#,
        name = esc(&entry.name),
        desc = esc(&entry.description),
        author = esc(&author_of(&hub, &name)?),
        ver = esc(&latest),
        text = esc(&doc.body),
        install = install::install_block(
            &ctx,
            ItemKind::Skill,
            &entry.name,
            install::pending_names(&hub, &ctx, ItemKind::Skill)?.contains(&entry.name),
            false,
        ),
    );
    Ok(render(&ctx, StatusCode::OK, &entry.name, &body, false))
}

pub async fn preset_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> ApiResult<Response> {
    let ctx = ctx(&hub, &headers, &uri, Some(Site::Assistant))?;
    let idx = hub.assistants_index()?;
    let Some(entry) = idx.skills.iter().find(|a| a.skill.name == name) else {
        return Ok(not_found(&ctx, "assistant"));
    };
    let latest = entry.skill.latest.clone().unwrap_or_default();
    let Some(doc) = latest_doc(&hub, format::Kind::Assistant, &name, &latest)? else {
        return Ok(not_found(&ctx, "assistant"));
    };
    let preset = format::parse_preset_body(&doc.body);
    let suggested = if entry.assistant_name.trim().is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"meta\">Suggested name: {}</p>",
            esc(&entry.assistant_name)
        )
    };
    let body = format!(
        r#"<h1>{dot}{title}</h1><p class="lead">{desc}</p>{suggested}<p class="meta">Shared by {author} · version {ver}</p>{install}<h2>Its job</h2><pre class="body">{job}</pre>"#,
        dot = color_dot(&entry.color),
        title = esc(&entry.title),
        desc = esc(&entry.skill.description),
        author = esc(&entry.author),
        ver = esc(&latest),
        job = esc(&preset.job),
        install = install::install_block(
            &ctx,
            ItemKind::Assistant,
            &entry.skill.name,
            install::pending_names(&hub, &ctx, ItemKind::Assistant)?.contains(&entry.skill.name),
            false,
        ),
    );
    Ok(render(&ctx, StatusCode::OK, &entry.title, &body, false))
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

const SITE_CSS: &str = r#":root {
  color-scheme: light dark;
  --bg: #ffffff; --fg: #1f2328; --muted: #59636e; --line: #d1d9e0;
  --card: #f6f8fa; --accent: #0b5cd5; --warn: #9a3412; --focus: #0b5cd5;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #0d1117; --fg: #e6edf3; --muted: #9198a1; --line: #3d444d;
    --card: #151b23; --accent: #6cb6ff; --warn: #fdba74; --focus: #6cb6ff;
  }
}
* { box-sizing: border-box; }
body {
  margin: 0; background: var(--bg); color: var(--fg); line-height: 1.5;
  font-family: system-ui, -apple-system, "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif;
}
a { color: var(--accent); }
a:focus-visible, button:focus-visible, input:focus-visible {
  outline: 3px solid var(--focus); outline-offset: 2px;
}
.top {
  display: flex; flex-wrap: wrap; gap: .5rem 1rem; align-items: center;
  padding: .75rem 1rem; border-bottom: 1px solid var(--line);
}
.brand { font-weight: 700; color: var(--fg); text-decoration: none; margin-right: auto; }
.top nav { display: flex; gap: .75rem; }
.top nav a[aria-current="page"] { font-weight: 700; color: var(--fg); }
.who { display: flex; flex-wrap: wrap; gap: .5rem; align-items: center; }
.who form, form { margin: 0; }
button {
  font: inherit; padding: .4rem .8rem; border-radius: 6px; cursor: pointer;
  border: 1px solid var(--line); background: var(--card); color: var(--fg);
}
main { max-width: 52rem; margin: 0 auto; padding: 1rem; }
footer { max-width: 52rem; margin: 2rem auto; padding: 0 1rem; color: var(--muted); font-size: .9rem; }
.lead { font-size: 1.1rem; }
.muted, .meta { color: var(--muted); }
.meta { font-size: .9rem; margin: .25rem 0; }
.warn { color: var(--warn); font-weight: 600; }
.search { display: flex; flex-wrap: wrap; gap: .5rem; align-items: center; margin: 1rem 0; }
.search label { width: 100%; font-weight: 600; }
.search input {
  flex: 1 1 12rem; min-width: 0; font: inherit; padding: .4rem .6rem; border-radius: 6px;
  border: 1px solid var(--line); background: var(--bg); color: var(--fg);
}
.cards { list-style: none; padding: 0; display: grid; gap: .75rem; }
.card { background: var(--card); border: 1px solid var(--line); border-radius: 8px; padding: .75rem 1rem; }
.card h2 { font-size: 1.1rem; margin: 0 0 .25rem; overflow-wrap: anywhere; }
.card p { margin: .25rem 0; overflow-wrap: anywhere; }
.tags { list-style: none; padding: 0; margin: .5rem 0 0; display: flex; flex-wrap: wrap; gap: .35rem; }
.tags li { font-size: .8rem; border: 1px solid var(--line); border-radius: 999px; padding: 0 .5rem; }
.dot { vertical-align: -1px; margin-right: .4rem; }
.code {
  font: 700 2.2rem/1.2 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  letter-spacing: .1em; margin: 1rem 0;
}
pre.body {
  white-space: pre-wrap; overflow-wrap: anywhere; background: var(--card);
  border: 1px solid var(--line); border-radius: 8px; padding: .75rem 1rem;
  font: .9rem/1.45 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
}
h1 { font-size: 1.6rem; overflow-wrap: anywhere; }
.keyid { color: var(--muted); font: .8rem ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }
.install { display: flex; flex-wrap: wrap; gap: .5rem; align-items: center; margin: .75rem 0; }
.install p { margin: 0; }
button.primary { background: var(--accent); border-color: var(--accent); color: var(--bg); font-weight: 600; }
.state { font-weight: 600; }
.state-pending { color: var(--warn); }
.notice {
  background: var(--card); border: 1px solid var(--line); border-left: 4px solid var(--accent);
  border-radius: 8px; padding: .25rem 1rem; margin: 1rem 0;
}
.notice p { overflow-wrap: anywhere; }
.install label { width: 100%; font-weight: 600; }
.install input[type="text"] {
  flex: 1 1 12rem; min-width: 0; max-width: 24rem; font: inherit; padding: .4rem .6rem;
  border-radius: 6px; border: 1px solid var(--line); background: var(--bg); color: var(--fg);
}
.request-code { font-size: 1.35rem; letter-spacing: .02em; }
"#;

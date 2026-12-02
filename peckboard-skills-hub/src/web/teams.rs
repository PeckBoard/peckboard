//! The Teams pages (see `API.md`, "Public Listing"): the listed teams, one
//! team's public card, and Request to join. Only what the listing says and
//! the number of members is ever shown; every value goes through [`esc`].

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use peckboard_skill_format::live::JoinSource;
use peckboard_team_format::{clean_name, public_request_code};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

use super::install::{form_param, signed_out_block};
use super::pages::{self, Ctx, Site, esc, render, render_wide};
use super::{MAX_FORM_BODY, OriginRule, current_session, origin_ok, see_other};
use crate::Hub;
use crate::api::{ApiResult, read_body};
use crate::listing::{self, Asked, PublicTeam};

const LEAD: &str = "A team is a group of PeckBoard servers that share skills, assistants and notes. Teams are private unless an owner lists them here. Open one to ask to join; its owners decide.";
const INVITED: &str =
    "Have an invite link? Paste it into your PeckBoard under Settings → Marketplace → Teams.";

fn members(n: usize) -> String {
    format!("{n} member{}", if n == 1 { "" } else { "s" })
}

/// `/` on the Teams site.
pub fn team_list(hub: &Hub, ctx: &Ctx, search: &str) -> ApiResult<Response> {
    let teams = listing::public_teams(&hub.store())?;
    let total = teams.len();
    let action = if ctx.signed_in.is_some() {
        "Request to join →"
    } else {
        "Open →"
    };
    let items: String = teams
        .iter()
        .filter(|t| listing::search_matches(t, search))
        .map(|t| {
            format!(
                r#"<li><a class="it" href="/t/{slug}"><span class="it-top"><span class="mo" aria-hidden="true">{ini}</span><span class="k">team</span></span><h3>{name}</h3><p>{desc}</p><span class="m"><span>{members}</span><span class="x">{action}</span></span></a></li>"#,
                slug = esc(&t.slug),
                ini = esc(&pages::initials(&t.name)),
                name = esc(&t.name),
                desc = esc(&t.description),
                members = members(t.members),
            )
        })
        .collect();
    let list = if !items.is_empty() {
        format!(r#"<ul class="grid teams-grid" aria-label="Listed teams">{items}</ul>"#)
    } else if search.is_empty() {
        r#"<div class="empty">No team is listed yet. An owner can list a team from their PeckBoard.</div>"#
            .to_string()
    } else {
        format!(
            r#"<div class="empty">No teams match “{}”. <a href="{}">See them all</a></div>"#,
            esc(search),
            esc(&ctx.link(Site::Team))
        )
    };
    let body = format!(
        r#"<div class="w"><section class="hero"><p class="eb">Teams · {total} listed</p><h1>Teams</h1><p class="lede">{LEAD}</p><p class="lede">{INVITED}</p>{search}</section>{list}</div>"#,
        search = search_form(ctx, "Search teams", search),
    );
    Ok(render_wide(ctx, StatusCode::OK, "Teams", &body))
}

fn search_form(ctx: &Ctx, label: &str, search: &str) -> String {
    format!(
        r#"<form class="bar" method="get" action="/" role="search">{site}<label class="sr" for="q">{label}</label><input id="q" name="q" type="search" value="{v}" placeholder="{label}"><button type="submit" class="sm">Search</button></form>"#,
        site = ctx.site_field(),
        label = esc(label),
        v = esc(search),
    )
}
fn description(team: &PublicTeam, class: &str) -> String {
    if team.description.is_empty() {
        return String::new();
    }
    let class = if class.is_empty() {
        String::new()
    } else {
        format!(r#" class="{class}""#)
    };
    format!("<p{class}>{}</p>", esc(&team.description))
}

fn not_listed(ctx: &Ctx) -> Response {
    render(
        ctx,
        StatusCode::NOT_FOUND,
        "Not found",
        &format!(
            r#"<h1>Not found</h1><p>No team is listed at this address. Its owners may have taken it off the list.</p><p><a href="{}">All listed teams</a></p>"#,
            esc(&ctx.link(Site::Team))
        ),
        false,
    )
}

/// Where the signed-in visitor stands with this team.
enum Standing {
    SignedOut,
    Member,
    Waiting { id: String, code: String },
    CanAsk,
}

#[derive(Deserialize)]
pub struct TeamQuery {
    /// How a Request to join went, after the redirect.
    r: Option<String>,
}

/// `GET /t/<id or slug>`.
pub async fn team_page(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(team): Path<String>,
    Query(q): Query<TeamQuery>,
) -> ApiResult<Response> {
    let ctx = pages::ctx(&hub, &headers, &uri, Some(Site::Team))?;
    // The store lock must not be held while rendering `ctx` links or session
    // lookups; read everything first.
    let (public, standing) = {
        let store = hub.store();
        let Some((public, state)) = listing::find_public(&store, &team)? else {
            drop(store);
            return Ok(not_listed(&ctx));
        };
        let standing = match &ctx.signed_in {
            None => Standing::SignedOut,
            Some(s) if state.role_of(&s.public_key).is_some() => Standing::Member,
            Some(s) => {
                match listing::open_request_id(store.conn(), &public.team_id, &s.public_key)? {
                    Some(id) => Standing::Waiting {
                        id,
                        code: public_request_code(&public.team_id, &s.public_key),
                    },
                    None => Standing::CanAsk,
                }
            }
        };
        (public, standing)
    };
    let join = match (&standing, &ctx.signed_in) {
        (Standing::Member, _) => {
            r#"<p class="state">Your PeckBoard is already in this team.</p>"#.to_string()
        }
        (Standing::Waiting { id, code }, _) => format!(
            r#"<p class="state state-pending" role="status" data-live-topic="join_request" data-live-team="{team}" data-live-request="{id}"><span data-live-text>Waiting for an owner to answer.</span></p><p>The owners see your request in their PeckBoard. If you know one of them, read them this code so they can tell it is you:</p><p class="code request-code" aria-label="Your request code">{code}</p>"#,
            team = esc(&public.team_id),
            id = esc(id),
            code = esc(code)
        ),
        (Standing::CanAsk, Some(s)) => format!(
            r#"<form class="install" method="post" action="/web/teams/{id}/join"><input type="hidden" name="csrf" value="{csrf}"><label for="label">Name for your PeckBoard in this team</label><input id="label" name="label" type="text" value="{label}" maxlength="64" required><button type="submit" class="primary">Request to join</button></form><p class="muted">The owners see this name and decide. Nothing is shared until one of them accepts.</p>"#,
            id = esc(&public.team_id),
            csrf = esc(&s.csrf),
            label = esc(&s.handle),
        ),
        _ => signed_out_block("Sign in with your PeckBoard to ask to join."),
    };
    // Only states this key is actually in are announced: the query string
    // is not trusted to say what happened.
    let notice = match (q.r.as_deref(), &standing) {
        (Some("sent"), Standing::Waiting { .. }) => {
            r#"<div class="notice" role="status"><p>Your request was sent. The owners will see it in their PeckBoard.</p></div>"#
        }
        (Some("already"), Standing::Waiting { .. }) => {
            r#"<div class="notice" role="status"><p>You have already asked to join this team. The owners will see it in their PeckBoard.</p></div>"#
        }
        _ => "",
    };
    let body = format!(
        r#"<nav class="crumb" aria-label="Breadcrumb"><a href="{all}">Teams</a> / {name}</nav><div class="dh"><span class="mo" aria-hidden="true">{ini}</span><div><h1>{name}</h1><div class="pub">team · {members}</div></div></div>{notice}{desc}<p class="muted">The member list and everything the team shares are visible to members only.</p>{join}<p><a href="{all}">All listed teams</a></p>"#,
        name = esc(&public.name),
        ini = esc(&pages::initials(&public.name)),
        desc = description(&public, "lead"),
        members = members(public.members),
        all = esc(&ctx.link(Site::Team)),
    );
    Ok(render(&ctx, StatusCode::OK, &public.name, &body, false))
}

fn refused(ctx: &Ctx, status: StatusCode, heading: &str, why: &str) -> Response {
    render(
        ctx,
        status,
        heading,
        &format!(
            r#"<h1>{}</h1><p>{}</p><p><a href="{}">All listed teams</a></p>"#,
            esc(heading),
            esc(why),
            esc(&ctx.link(Site::Team))
        ),
        false,
    )
}

/// `POST /web/teams/<team id>/join` (form `csrf`, `label`; same-host
/// Origin): ask to join a listed team with this web session's install key.
pub async fn join(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(team): Path<String>,
    body: Body,
) -> ApiResult<Response> {
    let host = pages::request_host(&headers, &uri);
    let ctx = pages::ctx(&hub, &headers, &uri, Some(Site::Team))?;
    if !origin_ok(&hub.cfg, &headers, &host, OriginRule::SameHost) {
        return Ok(pages::bad_origin(&ctx));
    }
    let body = read_body(body, MAX_FORM_BODY).await?;
    let form = std::str::from_utf8(&body).unwrap_or("");
    let Some(session) = current_session(&hub, &headers)? else {
        let body = format!(
            "<h1>Sign in first</h1>{}",
            signed_out_block("Sign in with your PeckBoard to ask to join.")
        );
        return Ok(render(&ctx, StatusCode::FORBIDDEN, "Sign in", &body, false));
    };
    if !session.check_csrf(&form_param(form, "csrf")) {
        return Ok(pages::form_expired(&ctx));
    }
    let label = match clean_name(&form_param(form, "label"), "The name") {
        Ok(label) => label,
        Err(e) => {
            return Ok(refused(
                &ctx,
                StatusCode::BAD_REQUEST,
                "Choose another name",
                &format!("{e} Go back and try again."),
            ));
        }
    };
    let (public, asked) = {
        let store = hub.store();
        let Some((public, state)) = listing::find_public(&store, &team)? else {
            drop(store);
            return Ok(not_listed(&ctx));
        };
        let asked = listing::ask_to_join(&store, &public, &state, &session.public_key, &label)?;
        if asked == Asked::Sent {
            // Owners and admins who are connected hear of it at once.
            let request: Option<String> = store
                .conn()
                .query_row(
                    "SELECT id FROM team_join_requests
                     WHERE team_id = ?1 AND public_key = ?2 AND source = ?3 AND state = 'pending'
                     ORDER BY created_at DESC, rowid DESC LIMIT 1",
                    params![state.id, session.public_key, listing::SOURCE_PUBLIC],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(request) = request {
                crate::teams::push_join_request(&hub, &state, &request, JoinSource::Public);
            }
        }
        (public, asked)
    };
    let result = match asked {
        Asked::Sent => "sent",
        Asked::Waiting => "already",
        Asked::AlreadyMember => "member",
        Asked::TooManyOfYours => {
            return Ok(refused(
                &ctx,
                StatusCode::CONFLICT,
                "Too many requests",
                &format!(
                    "Your PeckBoard already has {} requests to join teams waiting for an answer. Wait for those first.",
                    listing::MAX_PUBLIC_REQUESTS_PER_KEY
                ),
            ));
        }
        Asked::TeamFull => {
            return Ok(refused(
                &ctx,
                StatusCode::CONFLICT,
                "Too many requests",
                "This team already has many requests waiting. Try again later.",
            ));
        }
    };
    Ok(see_other(&format!("/t/{}?r={result}", public.slug)))
}

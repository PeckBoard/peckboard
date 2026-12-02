//! Publicly listed teams (see `API.md`, "Public Listing").
//!
//! A team is private unless one of its owners lists it with a signed
//! [`Listing`]; the rule (who may, what it holds, when it counts) lives in
//! `peckboard-team-format`. The hub only stores the newest one: it cannot
//! make one, and it stops showing a team the moment the listing no longer
//! counts (unlisted, signer no longer an owner, signer banned).
//!
//! A listed team shows its public name, description and number of members,
//! nothing else. Anyone signed in on the website can ask to join; that files
//! a join request with no invite (`source = 'public'`), which the owners and
//! admins decide on in their PeckBoard like any other.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use peckboard_skill_format::guard::{self, NoSecrets};
use peckboard_team_format::{Listing, Role, Team};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::api::{ApiError, ApiResult, content_findings, verify_signed};
use crate::store::Store;
use crate::teams::{
    bad_record, load_log, parse, random_id, signed, team_for_member, valid_team_id, verify,
};
use crate::{Hub, now_rfc3339, rfc3339_at};

/// Open requests from the public page one install key may have at once.
pub const MAX_PUBLIC_REQUESTS_PER_KEY: i64 = 5;
/// Open requests from the public page one team collects at once.
pub const MAX_PUBLIC_REQUESTS_PER_TEAM: i64 = 50;
/// A request nobody answered counts as turned down after this.
pub const PUBLIC_REQUEST_TTL: i64 = 30 * 24 * 3600;

/// `source` of a join request filed from the public page.
pub const SOURCE_PUBLIC: &str = "public";

pub fn routes(r: Router<Arc<Hub>>) -> Router<Arc<Hub>> {
    r.route("/api/teams/public", get(public_list))
        .route("/api/teams/public/{team}", get(public_one))
        .route("/api/teams/my-requests", get(my_requests))
        .route(
            "/api/teams/{id}/listing",
            get(read_listing).put(set_listing),
        )
}

// ── storage ─────────────────────────────────────────────────────────────

/// The newest listing stored for a team, in effect or not.
pub(crate) fn stored(conn: &Connection, team_id: &str) -> anyhow::Result<Option<Listing>> {
    let doc: Option<String> = conn
        .query_row(
            "SELECT doc FROM team_listings WHERE team_id = ?1",
            [team_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(doc.map(|d| serde_json::from_str(&d)).transpose()?)
}

/// What anyone may see of a listed team.
#[derive(Debug, Clone, Serialize)]
pub struct PublicTeam {
    pub team_id: String,
    /// Readable page address: `/t/<slug>`.
    pub slug: String,
    pub name: String,
    pub description: String,
    /// Counted by the hub from the membership log.
    pub members: usize,
    /// When the hub stored the listing.
    pub listed_at: String,
}

fn slug(name: &str, team_id: &str) -> String {
    let mut base = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    let base = base.trim_end_matches('-');
    let base = if base.is_empty() { "team" } else { base };
    format!("{base}-{}", &team_id[..8])
}

/// The team behind a stored listing, if the listing counts today. The log's
/// signatures were checked when each record was stored, and the listing's
/// when it was, so only the rules are replayed here.
fn in_effect(store: &Store, listing: &Listing) -> anyhow::Result<Option<Team>> {
    if !listing.listed || store.publisher(&listing.signer)?.is_some_and(|p| p.banned) {
        return Ok(None);
    }
    let log = load_log(store.conn(), &listing.team_id)?;
    Ok(listing.in_effect(&listing.team_id, &log, &|_, _, _| true))
}

fn public_view(listing: Listing, team: &Team, listed_at: String) -> PublicTeam {
    PublicTeam {
        slug: slug(&listing.name, &team.id),
        team_id: team.id.clone(),
        name: listing.name,
        description: listing.description,
        members: team.members.len(),
        listed_at,
    }
}

/// Every team whose listing counts today, by name.
pub fn public_teams(store: &Store) -> anyhow::Result<Vec<PublicTeam>> {
    let rows: Vec<(String, String)> = {
        let mut stmt = store
            .conn()
            .prepare("SELECT doc, updated_at FROM team_listings WHERE listed = 1")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    let mut teams = Vec::new();
    for (doc, updated_at) in rows {
        let listing: Listing = serde_json::from_str(&doc)?;
        if let Some(team) = in_effect(store, &listing)? {
            teams.push(public_view(listing, &team, updated_at));
        }
    }
    teams.sort_by_cached_key(|t| (t.name.to_lowercase(), t.team_id.clone()));
    Ok(teams)
}

/// One listed team by id or slug, with the team as its log has it.
pub fn find_public(store: &Store, id_or_slug: &str) -> anyhow::Result<Option<(PublicTeam, Team)>> {
    let team_id = if valid_team_id(id_or_slug) {
        id_or_slug.to_string()
    } else {
        match public_teams(store)?
            .into_iter()
            .find(|t| t.slug == id_or_slug)
        {
            Some(t) => t.team_id,
            None => return Ok(None),
        }
    };
    let row: Option<(String, String)> = store
        .conn()
        .query_row(
            "SELECT doc, updated_at FROM team_listings WHERE team_id = ?1 AND listed = 1",
            [&team_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((doc, updated_at)) = row else {
        return Ok(None);
    };
    let listing: Listing = serde_json::from_str(&doc)?;
    Ok(in_effect(store, &listing)?.map(|team| {
        let view = public_view(listing, &team, updated_at);
        (view, team)
    }))
}

/// Does `search` appear in the team's public text?
pub fn search_matches(team: &PublicTeam, search: &str) -> bool {
    let s = search.trim().to_lowercase();
    s.is_empty()
        || team.name.to_lowercase().contains(&s)
        || team.description.to_lowercase().contains(&s)
}

// ── join requests from the public page ──────────────────────────────────

/// Turn down requests from the public page nobody answered in time.
pub(crate) fn expire_public_requests(conn: &Connection) -> rusqlite::Result<()> {
    let cutoff = rfc3339_at(chrono::Utc::now().timestamp() - PUBLIC_REQUEST_TTL);
    conn.execute(
        "UPDATE team_join_requests SET state = 'rejected'
         WHERE source = ?1 AND state = 'pending' AND created_at <= ?2",
        params![SOURCE_PUBLIC, cutoff],
    )?;
    Ok(())
}

/// The open request from the public page for this key and team, if any.
pub(crate) fn open_request_id(
    conn: &Connection,
    team_id: &str,
    key: &str,
) -> rusqlite::Result<Option<String>> {
    expire_public_requests(conn)?;
    conn.query_row(
        "SELECT id FROM team_join_requests
         WHERE team_id = ?1 AND public_key = ?2 AND source = ?3 AND state = 'pending'
         ORDER BY created_at DESC, rowid DESC LIMIT 1",
        params![team_id, key, SOURCE_PUBLIC],
        |r| r.get(0),
    )
    .optional()
}

/// How asking to join from the public page went.
#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    Sent,
    /// An earlier request is still open.
    Waiting,
    AlreadyMember,
    /// The key already has [`MAX_PUBLIC_REQUESTS_PER_KEY`] open.
    TooManyOfYours,
    /// The team already has [`MAX_PUBLIC_REQUESTS_PER_TEAM`] waiting.
    TeamFull,
}

/// File a join request for the listed team `public` from `key`. `label` is
/// the name the server would have in the team (already cleaned). Only for a
/// signed-in web session; the key is checked against bans there.
pub fn ask_to_join(
    store: &Store,
    public: &PublicTeam,
    team: &Team,
    key: &str,
    label: &str,
) -> anyhow::Result<Asked> {
    let conn = store.conn();
    if team.role_of(key).is_some() {
        return Ok(Asked::AlreadyMember);
    }
    if open_request_id(conn, &team.id, key)?.is_some() {
        return Ok(Asked::Waiting);
    }
    let open = |column: &str, value: &str| -> rusqlite::Result<i64> {
        conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM team_join_requests
                 WHERE {column} = ?1 AND source = ?2 AND state = 'pending'"
            ),
            params![value, SOURCE_PUBLIC],
            |r| r.get(0),
        )
    };
    if open("public_key", key)? >= MAX_PUBLIC_REQUESTS_PER_KEY {
        return Ok(Asked::TooManyOfYours);
    }
    if open("team_id", &team.id)? >= MAX_PUBLIC_REQUESTS_PER_TEAM {
        return Ok(Asked::TeamFull);
    }
    // `invite_id` and `proof` stay empty: there is no invite.
    conn.execute(
        "INSERT INTO team_join_requests
           (id, team_id, invite_id, public_key, label, proof, created_at, source, team_name)
         VALUES (?1, ?2, '', ?3, ?4, '', ?5, ?6, ?7)",
        params![
            random_id(),
            team.id,
            key,
            label,
            now_rfc3339(),
            SOURCE_PUBLIC,
            public.name
        ],
    )?;
    store.audit("team-public-join-request", Some(key), &team.id);
    Ok(Asked::Sent)
}

// ── routes ──────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

/// `GET /api/teams/public?q=` (no signature).
async fn public_list(
    State(hub): State<Arc<Hub>>,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Response> {
    let search = q.q.unwrap_or_default();
    let mut teams = public_teams(&hub.store())?;
    teams.retain(|t| search_matches(t, &search));
    Ok(Json(serde_json::json!({ "teams": teams })).into_response())
}

/// `GET /api/teams/public/<id or slug>` (no signature).
async fn public_one(State(hub): State<Arc<Hub>>, Path(team): Path<String>) -> ApiResult<Response> {
    let found = find_public(&hub.store(), &team)?;
    let (public, _) = found.ok_or_else(|| ApiError::not_found("Listed team"))?;
    Ok(Json(public).into_response())
}

/// `GET /api/teams/<id>/listing` (signed, member): the stored listing, which
/// the next one must follow.
async fn read_listing(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let key = verify_signed(&hub, &method, &uri, &headers, b"")?;
    let store = hub.store();
    team_for_member(store.conn(), &id, &key)?;
    let listing = stored(store.conn(), &id)?;
    let public = match &listing {
        Some(l) => in_effect(&store, l)?.is_some(),
        None => false,
    };
    Ok(Json(serde_json::json!({ "listing": listing, "public": public })).into_response())
}

#[derive(Deserialize)]
struct ListingReq {
    listing: Listing,
}

/// `PUT /api/teams/<id>/listing` (signed, owner) `{listing}`: list the team,
/// change its public text, or take it off the list.
async fn set_listing(
    State(hub): State<Arc<Hub>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let s = signed(&hub, &method, &uri, &headers, body).await?;
    let ListingReq { listing } = parse(&s.body, "{listing}")?;
    // One lock from the read of the stored listing to its replacement.
    let store = hub.store();
    let (team, _) = team_for_member(store.conn(), &id, &s.key)?;
    if team.role_of(&s.key) != Some(Role::Owner) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_allowed",
            "Only an owner can list the team publicly or take it off the list.",
        ));
    }
    if listing.signer != s.key {
        return Err(ApiError::bad_request(
            "A listing must be signed by the server that sends it.",
        ));
    }
    let previous = stored(store.conn(), &id)?;
    listing
        .check_new(&team, previous.as_ref(), &verify)
        .map_err(bad_record)?;
    // The same screening as published text: no addresses, hosts or secrets.
    let findings = guard::scan(
        &format!("{}\n{}", listing.name, listing.description),
        &NoSecrets,
    );
    if !findings.is_empty() {
        let mut refused = content_findings(findings);
        refused.error = "The public name or description looks like it contains a credential or an internal detail (an address, a host name, an e-mail). Remove it and try again.".into();
        return Err(refused);
    }
    store.conn().execute(
        "INSERT INTO team_listings (team_id, listed, doc, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(team_id) DO UPDATE SET listed = ?2, doc = ?3, updated_at = ?4",
        params![
            id,
            listing.listed,
            serde_json::to_string(&listing).map_err(anyhow::Error::from)?,
            now_rfc3339()
        ],
    )?;
    store.audit(
        if listing.listed {
            "team-list"
        } else {
            "team-unlist"
        },
        Some(&s.key),
        &id,
    );
    Ok(Json(serde_json::json!({
        "team_id": id, "listed": listing.listed, "seq": listing.seq,
    }))
    .into_response())
}

/// `GET /api/teams/my-requests` (signed): the caller's own join requests
/// from the public page, so its PeckBoard can follow them.
async fn my_requests(
    State(hub): State<Arc<Hub>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let key = verify_signed(&hub, &method, &uri, &headers, b"")?;
    let store = hub.store();
    expire_public_requests(store.conn())?;
    let mut stmt = store.conn().prepare(
        "SELECT id, team_id, team_name, label, state, created_at FROM team_join_requests
         WHERE public_key = ?1 AND source = ?2 ORDER BY created_at DESC, rowid DESC LIMIT 100",
    )?;
    let requests: Vec<serde_json::Value> = stmt
        .query_map(params![key, SOURCE_PUBLIC], |r| {
            Ok(serde_json::json!({
                "request_id": r.get::<_, String>(0)?,
                "team_id": r.get::<_, String>(1)?,
                "team_name": r.get::<_, Option<String>>(2)?,
                "label": r.get::<_, String>(3)?,
                "state": r.get::<_, String>(4)?,
                "created_at": r.get::<_, String>(5)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(serde_json::json!({ "requests": requests })).into_response())
}

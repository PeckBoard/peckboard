//! "My PeckBoard": the signed-in server's dashboard on the hub websites
//! (`/web/me`, `/web/me/<part>`). See `API.md`, "Web Pages".
//!
//! The pages are complete server-rendered shells. What they show comes
//! from the newest [`live::DashboardSnapshot`] the server sent over its
//! live channel (`snapshot`); while there is none, from what the hub itself
//! knows (teams in its copy of the log, the key's published items, its
//! install requests). Card B's script keeps them current through the
//! `data-live-*` attributes.
//!
//! Every action is a form `POST /web/me/act` carrying `data-live-action`
//! and the action's parameters as fields. The page script signs it with
//! the browser key and sends it to `/web/actions`; without script there is
//! no browser key, so the form route only explains that.
//!
//! Everything shown is attacker-controlled or server-supplied text: every
//! interpolated value goes through [`esc`].

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use peckboard_skill_format::actions::{ActionClass, ActionKind, ActionStatus};
use peckboard_skill_format::format::Kind;
use peckboard_skill_format::live::{self, DashboardSnapshot, JoinSource, ServerPresence};
use peckboard_team_format::public_request_code;
use rusqlite::params;

use super::install::{ItemKind, signed_out_block};
use super::market::{self, Item};
use super::pages::{self, Ctx, Nav, esc, render, render_wide, thousands};
use crate::Hub;
use crate::api::ApiResult;
use crate::live::ActivityEntry;

/// The server's presence and newest snapshot, for `key`'s own pages only,
/// from its live socket (memory only). `None` when it has not connected
/// since the hub started: the pages then fall back to what the hub knows.
pub fn snapshot(hub: &Hub, key: &str) -> Option<(ServerPresence, Option<DashboardSnapshot>)> {
    // A connected server that has sent none is asked for it.
    hub.live.want_dashboard(key);
    match hub.live.dashboard(key) {
        live::BrowserEvent::Dashboard { server, snapshot }
            if server.online || server.last_seen.is_some() =>
        {
            Some((server, snapshot))
        }
        _ => None,
    }
}

/// Names on the signed-in server: from its snapshot when there is one,
/// else the items it reported installed through install requests. Empty
/// when signed out.
pub fn on_server(hub: &Hub, ctx: &Ctx) -> ApiResult<HashSet<String>> {
    let Some(s) = &ctx.signed_in else {
        return Ok(HashSet::new());
    };
    if let Some((_, Some(snap))) = snapshot(hub, &s.public_key) {
        return Ok(snap.items.into_iter().map(|i| i.name).collect());
    }
    Ok(hub.store().installed_by(&s.public_key)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Overview,
    Skills,
    Assistants,
    Memory,
    Teams,
    Published,
    Activity,
}

impl Part {
    const ALL: [Part; 7] = [
        Part::Overview,
        Part::Skills,
        Part::Assistants,
        Part::Memory,
        Part::Teams,
        Part::Published,
        Part::Activity,
    ];

    fn slug(self) -> &'static str {
        match self {
            Part::Overview => "overview",
            Part::Skills => "skills",
            Part::Assistants => "assistants",
            Part::Memory => "memory",
            Part::Teams => "teams",
            Part::Published => "published",
            Part::Activity => "activity",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Part::Overview => "Overview",
            Part::Skills => "Skills",
            Part::Assistants => "Assistants",
            Part::Memory => "Memory",
            Part::Teams => "Teams",
            Part::Published => "Published",
            Part::Activity => "Activity",
        }
    }

    fn href(self) -> String {
        match self {
            Part::Overview => "/web/me".to_string(),
            p => format!("/web/me/{}", p.slug()),
        }
    }
}

/// A team as the pages show it, from the snapshot or the hub's tables.
struct TeamView {
    team_id: String,
    name: String,
    role: String,
    members: u32,
    listed: bool,
    requests: Vec<RequestView>,
    /// The stored public listing (name, description), owners only.
    listing: Option<(String, String)>,
}

struct RequestView {
    request_id: String,
    label: String,
    public: bool,
    /// The comparison code; empty when only PeckBoard can compute it.
    code: String,
}

/// An installed skill or preset.
struct ItemView {
    kind: Kind,
    name: String,
    version: String,
    /// `None`: not known (no snapshot).
    enabled: Option<bool>,
    update: Option<String>,
}

/// One line of the activity feed.
struct Event {
    at: i64,
    html: String,
}

/// Everything a dashboard page reads.
struct Mine {
    presence: Option<ServerPresence>,
    snap: Option<DashboardSnapshot>,
    items: Vec<ItemView>,
    teams: Vec<TeamView>,
    published: Vec<Item>,
    activity: Vec<Event>,
}

fn gather(hub: &Hub, key: &str) -> ApiResult<Mine> {
    let (presence, snap) = match snapshot(hub, key) {
        Some((p, s)) => (Some(p), s),
        None => (None, None),
    };
    let items = match &snap {
        Some(s) => s
            .items
            .iter()
            .map(|i| ItemView {
                kind: i.kind,
                name: i.name.clone(),
                version: i.version.clone(),
                enabled: Some(i.enabled),
                update: i.update_available.clone(),
            })
            .collect(),
        None => {
            let store = hub.store();
            let mut st = store.conn().prepare(
                "SELECT i.name, i.kind, COALESCE((SELECT r.version FROM install_requests r
                     WHERE r.public_key = i.public_key AND r.name = i.name AND r.state = 'installed'
                     ORDER BY r.resolved_at DESC LIMIT 1), '')
                 FROM item_installs i WHERE i.public_key = ?1 ORDER BY i.name",
            )?;
            st.query_map([key], |r| {
                Ok(ItemView {
                    name: r.get(0)?,
                    kind: Kind::parse(&r.get::<_, String>(1)?).unwrap_or(Kind::Skill),
                    version: r.get(2)?,
                    enabled: None,
                    update: None,
                })
            })?
            .collect::<Result<_, _>>()?
        }
    };
    let mut teams = match &snap {
        Some(s) => s
            .teams
            .iter()
            .map(|t| TeamView {
                team_id: t.team_id.clone(),
                name: t.name.clone(),
                role: t.role.clone(),
                members: t.members,
                listed: t.listed,
                listing: None,
                requests: t
                    .requests
                    .iter()
                    .map(|r| RequestView {
                        request_id: r.request_id.clone(),
                        label: r.label.clone(),
                        public: r.source == JoinSource::Public,
                        code: r.code.clone(),
                    })
                    .collect(),
            })
            .collect(),
        None => hub_teams(hub, key)?,
    };
    {
        // The listing text an owner edits starts from the stored listing.
        let store = hub.store();
        for t in teams.iter_mut().filter(|t| t.role == "owner") {
            t.listing =
                crate::listing::stored(store.conn(), &t.team_id)?.map(|l| (l.name, l.description));
        }
    }
    let owned: HashSet<String> = {
        let store = hub.store();
        let mut st = store
            .conn()
            .prepare("SELECT name FROM skills WHERE owner_key = ?1 AND parent IS NULL")?;
        st.query_map([key], |r| r.get::<_, String>(0))?
            .collect::<Result<_, _>>()?
    };
    let published = market::items(hub)?
        .into_iter()
        .filter(|i| owned.contains(&i.name))
        .collect();
    let mut activity: Vec<Event> = {
        let store = hub.store();
        let mut st = store.conn().prepare(
            "SELECT kind, name, version, state, created_at, resolved_at FROM install_requests
             WHERE public_key = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 30",
        )?;
        st.query_map([key], |r| {
            let kind = ItemKind::parse(&r.get::<_, String>(0)?).unwrap_or(ItemKind::Skill);
            let name: String = r.get(1)?;
            let version: String = r.get(2)?;
            let state: String = r.get(3)?;
            let created: i64 = r.get(4)?;
            let resolved: Option<i64> = r.get(5)?;
            let link = format!(
                r#"<a href="{}">{}</a> {}"#,
                esc(&kind.page(&name)),
                esc(&name),
                esc(&version)
            );
            let html = match state.as_str() {
                "pending" => {
                    format!("Asked to install {link}; waiting for you to confirm in PeckBoard")
                }
                "installed" => format!("Installed {link}"),
                "declined" => format!("Declined {link} in PeckBoard"),
                "cancelled" => format!("Cancelled the request for {link}"),
                _ => format!("The request for {link} expired"),
            };
            Ok(Event {
                at: resolved.unwrap_or(created),
                html,
            })
        })?
        .collect::<Result<_, _>>()?
    };
    // What the website asked the server to do (rename, a confirmed job
    // change, …) is kept by the live channel as it passes through, newest
    // mixed in with the install requests.
    activity.extend(hub.live.activity(key).iter().map(action_event));
    activity.sort_by_key(|e| std::cmp::Reverse(e.at));
    Ok(Mine {
        presence,
        snap,
        items,
        teams,
        published,
        activity,
    })
}

/// What a kind of website action does, as a verb phrase for the feed.
fn action_phrase(kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::Install => "install an item",
        ActionKind::Update => "update an item",
        ActionKind::SetEnabled => "turn an item on or off",
        ActionKind::RenameAssistant => "rename an assistant",
        ActionKind::EditAssistantJob => "change an assistant's job",
        ActionKind::ApproveJoin => "approve a join request",
        ActionKind::DeclineJoin => "decline a join request",
        ActionKind::Invite => "invite someone to a team",
        ActionKind::EditListing => "edit a team's public listing",
        ActionKind::RemoveSkill => "remove a skill",
        ActionKind::DeleteAssistant => "delete an assistant",
        ActionKind::RemoveMember => "remove a team member",
        ActionKind::LeaveTeam => "leave a team",
        ActionKind::Publish => "publish an item",
        ActionKind::Unpublish => "unpublish an item",
        ActionKind::Transfer => "transfer an item",
    }
}

/// One website action as a feed line. The phrase is the hub's own; the
/// server's message is attacker-controlled text and is escaped.
fn action_event(e: &ActivityEntry) -> Event {
    let what = action_phrase(e.kind);
    let head = match e.status {
        None => format!("Asked to {what}; sent, no answer yet"),
        Some(ActionStatus::WaitingConfirm) => {
            format!("Asked to {what}; waiting for you to confirm in PeckBoard")
        }
        Some(ActionStatus::Done) => format!("Done: {what}"),
        Some(ActionStatus::Declined) => format!("Declined in PeckBoard: {what}"),
        Some(ActionStatus::Refused) => format!("PeckBoard refused to {what}"),
        Some(ActionStatus::Failed) => format!("Could not {what}"),
    };
    let detail = e
        .message
        .as_deref()
        .filter(|m| !m.is_empty())
        .or(e.code.as_deref())
        .map(|m| format!(": {}", esc(m)))
        .unwrap_or_default();
    Event {
        at: e.at,
        html: format!("{}{detail}", esc(&head)),
    }
}

/// The key's teams from the hub's own tables (no snapshot yet). Join
/// requests are listed for teams it manages; a public request's code is
/// computed here exactly as PeckBoard does, an invited one's only there.
fn hub_teams(hub: &Hub, key: &str) -> ApiResult<Vec<TeamView>> {
    let store = hub.store();
    let conn = store.conn();
    let mut out = Vec::new();
    for t in crate::teams::teams_of(conn, key)? {
        let listed: bool = conn
            .query_row(
                "SELECT listed FROM team_listings WHERE team_id = ?1",
                [&t.team_id],
                |r| r.get(0),
            )
            .unwrap_or(false);
        let requests = if matches!(t.role, "owner" | "admin") {
            let mut st = conn.prepare(
                "SELECT id, public_key, label, COALESCE(source, '') FROM team_join_requests
                 WHERE team_id = ?1 AND state = 'pending' ORDER BY created_at LIMIT ?2",
            )?;
            st.query_map(
                params![t.team_id, live::MAX_DASH_REQUESTS_PER_TEAM as i64],
                |r| {
                    let requester: String = r.get(1)?;
                    let public = r.get::<_, String>(3)? == crate::listing::SOURCE_PUBLIC;
                    Ok(RequestView {
                        request_id: r.get(0)?,
                        label: r.get(2)?,
                        code: if public {
                            public_request_code(&t.team_id, &requester)
                        } else {
                            String::new()
                        },
                        public,
                    })
                },
            )?
            .collect::<Result<_, _>>()?
        } else {
            Vec::new()
        };
        out.push(TeamView {
            members: t.members as u32,
            team_id: t.team_id,
            name: t.name,
            role: t.role.to_string(),
            listed,
            listing: None,
            requests,
        });
    }
    Ok(out)
}

// ── pieces ──────────────────────────────────────────────────────────────

/// One action form. `fields` are the action's parameters, named as in the
/// contract (booleans `true`/`false`, numbers in decimal); the script reads
/// them, signs the action and sends it. The class shown comes from the one
/// classification table.
pub(super) fn act(
    ctx: &Ctx,
    kind: ActionKind,
    fields: &[(&str, &str)],
    button: &str,
    class: &str,
) -> String {
    let csrf = ctx
        .signed_in
        .as_ref()
        .map(|s| s.csrf.as_str())
        .unwrap_or("");
    let hidden: String = fields
        .iter()
        .map(|(k, v)| {
            format!(
                r#"<input type="hidden" name="{}" value="{}">"#,
                esc(k),
                esc(v)
            )
        })
        .collect();
    format!(
        r#"<form method="post" action="/web/me/act" data-live-action="{kind}" data-live-class="{cls}"><input type="hidden" name="csrf" value="{csrf}">{hidden}<button type="submit" class="{class}">{button}</button><span class="status-line" data-live-action-status></span></form>"#,
        kind = kind.as_str(),
        cls = class_word(kind),
        csrf = esc(csrf),
        class = esc(class),
        button = esc(button),
    )
}

fn class_word(kind: ActionKind) -> &'static str {
    match kind.class() {
        ActionClass::Direct => "direct",
        ActionClass::Confirm => "confirm",
    }
}

/// An action with a text field, folded in a `<details>` (no script needed).
#[allow(clippy::too_many_arguments)]
fn act_with_text(
    ctx: &Ctx,
    kind: ActionKind,
    summary: &str,
    fields: &[(&str, &str)],
    input_name: &str,
    input_label: &str,
    value: &str,
    max: usize,
    multiline: bool,
    button: &str,
) -> String {
    let csrf = ctx
        .signed_in
        .as_ref()
        .map(|s| s.csrf.as_str())
        .unwrap_or("");
    let hidden: String = fields
        .iter()
        .map(|(k, v)| {
            format!(
                r#"<input type="hidden" name="{}" value="{}">"#,
                esc(k),
                esc(v)
            )
        })
        .collect();
    let input = if multiline {
        format!(
            r#"<textarea class="inline" name="{n}" maxlength="{max}" rows="6" aria-label="{l}" required>{v}</textarea>"#,
            n = esc(input_name),
            l = esc(input_label),
            v = esc(value),
        )
    } else {
        format!(
            r#"<input class="inline" type="text" name="{n}" maxlength="{max}" value="{v}" aria-label="{l}" required>"#,
            n = esc(input_name),
            l = esc(input_label),
            v = esc(value),
        )
    };
    format!(
        r#"<details class="more"><summary class="btn sm">{summary}</summary><form class="field" method="post" action="/web/me/act" data-live-action="{kind}" data-live-class="{cls}"><input type="hidden" name="csrf" value="{csrf}">{hidden}{input}<button type="submit" class="sm pri">{button}</button><span class="status-line" data-live-action-status></span></form></details>"#,
        summary = esc(summary),
        kind = kind.as_str(),
        cls = class_word(kind),
        csrf = esc(csrf),
        button = esc(button),
    )
}

fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::Assistant => "assistant",
        Kind::Memory => "memory",
        Kind::Skill => "skill",
    }
}

fn item_page(kind: Kind, name: &str) -> String {
    match kind {
        Kind::Assistant => format!("/a/{name}"),
        Kind::Memory => format!("/m/{name}"),
        Kind::Skill => format!("/s/{name}"),
    }
}

fn tile(text: &str) -> String {
    format!(
        r#"<span class="mo" aria-hidden="true">{}</span>"#,
        esc(&pages::initials(text))
    )
}

fn note_no_snapshot(server: &str, what: &str) -> String {
    format!(
        r#"<p class="live-note" data-live-hide-when-snapshot>{} has not sent its {} to the website yet. This page fills in when it connects; until then it shows what this site knows.</p>"#,
        esc(server),
        esc(what)
    )
}

// ── pages ───────────────────────────────────────────────────────────────

pub async fn overview(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    page(&hub, &headers, &uri, Part::Overview)
}

pub async fn part(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    Path(part): Path<String>,
) -> ApiResult<Response> {
    match Part::ALL.into_iter().find(|p| p.slug() == part) {
        Some(p) => page(&hub, &headers, &uri, p),
        None => {
            let mut ctx = pages::ctx(&hub, &headers, &uri, None)?;
            ctx.nav = Nav::Mine;
            Ok(render(
                &ctx,
                StatusCode::NOT_FOUND,
                "Not found",
                r#"<h1>Not found</h1><p>There is no such page. <a href="/web/me">My PeckBoard</a></p>"#,
                false,
            ))
        }
    }
}

fn page(hub: &Hub, headers: &HeaderMap, uri: &Uri, part: Part) -> ApiResult<Response> {
    let mut ctx = pages::ctx(hub, headers, uri, None)?;
    ctx.nav = Nav::Mine;
    let Some(s) = &ctx.signed_in else {
        let body = format!(
            r#"<p class="eb">My PeckBoard</p><h1>See and manage your PeckBoard here</h1>{}"#,
            signed_out_block(
                "Sign in with your PeckBoard to see its skills, assistants and teams on this site."
            )
        );
        return Ok(render(&ctx, StatusCode::OK, "My PeckBoard", &body, false));
    };
    let key = s.public_key.clone();
    let key_id = s.key_id.clone();
    // Read the session's results before the feed so the browser can ignore
    // replayed results without missing one that arrived during rendering.
    let action_states = (part == Part::Activity).then(|| {
        let states: std::collections::HashMap<_, _> = hub
            .live
            .session_results(&s.session_id)
            .into_iter()
            .map(|result| (result.id, result.status))
            .collect();
        esc(&serde_json::json!(states).to_string())
    });
    let mine = gather(hub, &key)?;
    let server = mine
        .snap
        .as_ref()
        .map(|s| s.server_label.clone())
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| ctx.server_name().to_string());
    let online = mine.presence.as_ref().is_some_and(|p| p.online);
    let version = mine
        .snap
        .as_ref()
        .map(|s| format!(" · v{}", s.version))
        .unwrap_or_default();
    let skills_n = mine.items.iter().filter(|i| i.kind == Kind::Skill).count();
    let assistants_n = mine.snap.as_ref().map(|s| s.assistants.len());
    let requests_n: usize = mine.teams.iter().map(|t| t.requests.len()).sum();
    let side_count = |p: Part| -> String {
        match p {
            Part::Skills => format!("<span>{skills_n}</span>"),
            Part::Assistants => assistants_n
                .map(|n| format!("<span>{n}</span>"))
                .unwrap_or_default(),
            Part::Memory => format!(
                "<span>{}</span>",
                mine.items.iter().filter(|i| i.kind == Kind::Memory).count()
            ),
            Part::Teams if requests_n > 0 => {
                format!(r#"<span class="bd" aria-label="{requests_n} waiting">{requests_n}</span>"#)
            }
            Part::Teams => format!("<span>{}</span>", mine.teams.len()),
            Part::Published => format!("<span>{}</span>", mine.published.len()),
            _ => String::new(),
        }
    };
    let links: String = Part::ALL
        .into_iter()
        .map(|p| {
            format!(
                r#"<a class="n" href="{}"{}>{}{}</a>"#,
                p.href(),
                if p == part {
                    r#" aria-current="page""#
                } else {
                    ""
                },
                p.label(),
                side_count(p)
            )
        })
        .collect();
    let csrf = esc(&s.csrf);
    let side = format!(
        r#"<aside class="side"><div class="srvcard" data-live-server data-live-online="{online}"><b><span class="dot{on}" aria-hidden="true"></span>{server}</b><small>id {key_id}{version}</small><div class="trust{on}"><span data-live-text>{presence}</span></div></div><nav aria-label="My PeckBoard">{links}</nav><form method="post" action="/web/logout"><input type="hidden" name="csrf" value="{csrf}"><button type="submit" class="sm">Switch server</button></form></aside>"#,
        on = if online { " on" } else { "" },
        server = esc(&server),
        key_id = esc(&key_id),
        version = esc(&version),
        presence = if online {
            "Connected"
        } else if mine.presence.is_some() {
            "Not connected"
        } else {
            "Live updates not connected"
        },
    );
    let pane = match part {
        Part::Overview => overview_pane(&mine, &server, online, skills_n, assistants_n),
        Part::Skills => skills_pane(&ctx, &mine, &server),
        Part::Assistants => assistants_pane(&ctx, &mine, &server),
        Part::Memory => memory_pane(&ctx, &mine, &server),
        Part::Teams => teams_pane(&ctx, &mine),
        Part::Published => published_pane(&ctx, &mine, &server),
        Part::Activity => {
            activity_pane(&mine, &server, action_states.as_deref().unwrap_or_default())
        }
    };
    // The snapshot this page was built from: the script compares it with the
    // first one the socket brings and reloads when a newer one came between.
    let body = format!(
        r#"<div class="w"><div class="dash">{side}<section data-live-topic="dashboard" data-live-part="{slug}" data-live-snapshot="{rendered}" aria-label="{label}">{pane}</section></div></div>"#,
        slug = part.slug(),
        label = part.label(),
        rendered = esc(mine.snap.as_ref().map_or("", |s| s.generated_at.as_str())),
    );
    let title = match part {
        Part::Overview => "My PeckBoard".to_string(),
        p => format!("{} · My PeckBoard", p.label()),
    };
    Ok(render_wide(&ctx, StatusCode::OK, &title, &body))
}

fn ph(title: &str, lead: &str, right: &str) -> String {
    let right = if right.is_empty() {
        String::new()
    } else {
        format!(r#"<div class="r">{right}</div>"#)
    };
    format!(
        r#"<div class="ph"><div><h1>{}</h1><p>{}</p></div>{right}</div>"#,
        esc(title),
        lead
    )
}

fn feed(events: &[Event], limit: usize) -> String {
    let now = chrono::Utc::now().timestamp();
    if events.is_empty() {
        return r#"<p class="muted">Nothing yet. What you do from this website shows up here.</p>"#
            .to_string();
    }
    let li: String = events
        .iter()
        .take(limit)
        .map(|e| {
            format!(
                r#"<li><span class="when">{}</span><span>{}</span></li>"#,
                esc(&pages::ago(e.at, now)),
                e.html
            )
        })
        .collect();
    format!(r#"<ul class="feed">{li}</ul>"#)
}

fn overview_pane(
    mine: &Mine,
    server: &str,
    online: bool,
    skills_n: usize,
    assistants_n: Option<usize>,
) -> String {
    let updates = mine.items.iter().filter(|i| i.update.is_some()).count();
    let status = match (&mine.presence, &mine.snap) {
        (Some(_), Some(s)) if online => format!("Online · PeckBoard {}", esc(&s.version)),
        (Some(p), _) if !online => match &p.last_seen {
            Some(t) => format!(
                "Not connected · last seen {}",
                esc(&pages::ago(
                    pages::unix_of(t),
                    chrono::Utc::now().timestamp()
                ))
            ),
            None => "Not connected".to_string(),
        },
        _ => "This page shows what this site knows; it fills in when your PeckBoard connects."
            .to_string(),
    };
    let stat = |n: Option<usize>, label: &str| {
        format!(
            "<div><b>{}</b><small>{label}</small></div>",
            n.map(|n| thousands(n as u64)).unwrap_or_else(|| "–".into())
        )
    };
    format!(
        r#"{ph}<div class="stats">{a}{b}{c}{d}</div><h2 class="rh">Recent activity</h2>{feed}"#,
        ph = ph(server, &status, ""),
        a = stat(Some(skills_n), "Skills"),
        b = stat(assistants_n, "Assistants"),
        c = stat(Some(mine.teams.len()), "Teams"),
        d = stat(
            Some(updates),
            if updates == 1 {
                "Update ready"
            } else {
                "Updates ready"
            }
        ),
        feed = feed(&mine.activity, 5),
    )
}

fn skills_pane(ctx: &Ctx, mine: &Mine, server: &str) -> String {
    let lead = format!(
        "On {}. Turning one off keeps it installed but hides it from agents. Changes are confirmed inside PeckBoard.",
        esc(server)
    );
    let head = ph(
        "Skills",
        &lead,
        &format!(
            r#"<a class="btn" href="{}">Browse marketplace</a>"#,
            esc(&ctx.marketplace_link())
        ),
    );
    let rows: String = mine
        .items
        .iter()
        .filter(|i| i.kind == Kind::Skill)
        .map(|i| skill_row(ctx, i))
        .collect();
    let presets: String = mine
        .items
        .iter()
        .filter(|i| i.kind == Kind::Assistant)
        .map(|i| skill_row(ctx, i))
        .collect();
    let table = |rows: &str, empty: &str| {
        if rows.is_empty() {
            format!(r#"<ul class="tbl"><li class="tr note">{empty}</li></ul>"#)
        } else {
            format!(
                r#"<ul class="tbl"><li class="tr h" aria-hidden="true"><span></span><span>Name</span><span>State</span><span>Version</span><span></span></li>{rows}</ul>"#
            )
        }
    };
    let note = if mine.snap.is_none() {
        note_no_snapshot(server, "list of skills")
    } else {
        String::new()
    };
    let mut out = format!(
        "{head}{note}{}",
        table(&rows, "No skills installed from the marketplace yet.")
    );
    if !presets.is_empty() {
        out.push_str(&format!(
            r#"<h2 class="rh">Assistant presets</h2>{}"#,
            table(&presets, "")
        ));
    }
    out
}

fn skill_row(ctx: &Ctx, i: &ItemView) -> String {
    let kind = kind_str(i.kind);
    let version = match (&i.update, i.version.is_empty()) {
        (Some(new), _) => format!(
            r#"<span class="tg up">v{} → {}</span>"#,
            esc(&i.version),
            esc(new)
        ),
        (None, false) => format!(r#"<span class="tg">v{}</span>"#, esc(&i.version)),
        (None, true) => String::new(),
    };
    let toggle = match (i.kind, i.enabled) {
        (Kind::Skill, Some(on)) => {
            let csrf = ctx
                .signed_in
                .as_ref()
                .map(|s| s.csrf.as_str())
                .unwrap_or("");
            format!(
                r#"<form method="post" action="/web/me/act" data-live-action="set_enabled" data-live-class="{cls}"><input type="hidden" name="csrf" value="{csrf}"><input type="hidden" name="name" value="{name}"><input type="hidden" name="enabled" value="{next}"><button type="submit" class="sw" aria-pressed="{on}" aria-label="{label}" title="{label}"></button><span class="status-line" data-live-action-status></span></form>"#,
                cls = class_word(ActionKind::SetEnabled),
                csrf = esc(csrf),
                name = esc(&i.name),
                next = !on,
                label = if on {
                    format!("On for agents. Turn {} off", esc(&i.name))
                } else {
                    format!("Off for agents. Turn {} on", esc(&i.name))
                },
            )
        }
        _ => String::new(),
    };
    let update = if i.update.is_some() {
        act(
            ctx,
            ActionKind::Update,
            &[("item_kind", kind), ("name", &i.name)],
            "Update",
            "sm pri",
        )
    } else {
        String::new()
    };
    let remove = act(
        ctx,
        ActionKind::RemoveSkill,
        &[("item_kind", kind), ("name", &i.name)],
        "Remove",
        "sm danger",
    );
    format!(
        r#"<li class="tr" data-live-item="{kind}:{name}">{tile}<div class="nm"><b><a href="{href}">{name}</a></b><small>{kind}</small></div><span class="mono">{state}</span><span>{version}</span><div class="acts">{toggle}{update}{remove}</div></li>"#,
        tile = tile(&i.name),
        name = esc(&i.name),
        href = esc(&item_page(i.kind, &i.name)),
        state = match i.enabled {
            Some(true) => "on for agents",
            Some(false) => "off for agents",
            None => "installed",
        },
    )
}

fn assistants_pane(ctx: &Ctx, mine: &Mine, server: &str) -> String {
    let lead = format!(
        "The voice assistants on {}. A new name applies at once; updates, a changed job and deleting are confirmed inside PeckBoard.",
        esc(server)
    );
    let head = ph(
        "Assistants",
        &lead,
        &format!(
            r#"<a class="btn pri" href="{}">New from preset</a>"#,
            esc(&pages::href(
                "/",
                &ctx.site_param()
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .chain([("type".to_string(), "assistant".to_string())])
                    .collect::<Vec<_>>()
            ))
        ),
    );
    let published: String = mine
        .published
        .iter()
        .filter(|i| i.kind == ItemKind::Assistant)
        .map(|i| published_row(ctx, i, server))
        .collect();
    let published = if published.is_empty() {
        String::new()
    } else {
        format!(
            r#"<h2 class="rh">Published by {}</h2><ul class="tbl">{published}</ul>"#,
            esc(server)
        )
    };
    let Some(snap) = &mine.snap else {
        return format!(
            "{head}{}{published}",
            note_no_snapshot(server, "assistants")
        );
    };
    if snap.assistants.is_empty() {
        return format!(
            r#"{head}<ul class="tbl"><li class="tr note">No assistants yet.</li></ul>{published}"#
        );
    }
    let rows: String = snap
        .assistants
        .iter()
        .map(|a| assistant_row(ctx, a, server))
        .collect();
    format!(
        r#"{head}<ul class="tbl"><li class="tr h" aria-hidden="true"><span></span><span>Assistant</span><span>From</span><span>Version</span><span></span></li>{rows}</ul>{published}"#
    )
}

fn assistant_row(ctx: &Ctx, a: &live::DashAssistant, server: &str) -> String {
    let dot = if a.color.is_empty() {
        String::new()
    } else {
        pages::dot(&a.color)
    };
    let mut about = vec![if a.is_default {
        "default".to_string()
    } else {
        format!("answers to “{}”", a.name)
    }];
    if let Some(n) = a.skills {
        about.push(format!("{n} skill{}", if n == 1 { "" } else { "s" }));
    }
    if let Some(n) = a.notes {
        about.push(format!("{n} note{}", if n == 1 { "" } else { "s" }));
    }
    let from = match &a.origin {
        Some(o) => format!(r#"<a href="/a/{}">{}</a>"#, esc(o), esc(o)),
        None => "made here".to_string(),
    };
    let edited = if a.edited { " (edited)" } else { "" };
    let version = match (&a.origin_version, &a.update_available) {
        (Some(v), Some(new)) => format!(
            r#"<span class="tg up">{} → {}{edited}</span>"#,
            esc(v),
            esc(new)
        ),
        (Some(v), None) => format!(r#"<span class="tg">{}{edited}</span>"#, esc(v)),
        (None, _) => String::new(),
    };
    let update = match (&a.origin, &a.update_available) {
        (Some(o), Some(_)) => act(
            ctx,
            ActionKind::Update,
            &[("item_kind", "assistant"), ("name", o)],
            "Update",
            "sm pri",
        ),
        _ => String::new(),
    };
    let versions = a
        .origin
        .as_deref()
        .map(|o| {
            format!(
                r#"<a class="btn sm" href="/assistants/{}/versions">Versions</a>"#,
                esc(o)
            )
        })
        .unwrap_or_default();
    let rename = act_with_text(
        ctx,
        ActionKind::RenameAssistant,
        "Rename",
        &[("assistant_id", &a.id)],
        "name",
        &format!("New name for {}", a.name),
        &a.name,
        peckboard_skill_format::actions::MAX_ASSISTANT_NAME_CHARS,
        false,
        "Rename",
    );
    let job = act_with_text(
        ctx,
        ActionKind::EditAssistantJob,
        "Edit job",
        &[("assistant_id", &a.id)],
        "job",
        &format!("Job of {}", a.name),
        &a.job,
        peckboard_skill_format::actions::MAX_ASSISTANT_JOB_CHARS,
        true,
        &format!("Send to {server}"),
    );
    let delete = if a.is_default {
        String::new()
    } else {
        act(
            ctx,
            ActionKind::DeleteAssistant,
            &[("assistant_id", &a.id)],
            "Delete",
            "sm danger",
        )
    };
    format!(
        r#"<li class="tr" data-live-assistant="{id}">{tile}<div class="nm"><b>{dot}{name}</b><small>{about}</small></div><span class="mono">{from}</span><span>{version}</span><div class="acts">{update}{rename}{versions}{job}{delete}</div></li>"#,
        id = esc(&a.id),
        tile = tile(&a.name),
        name = esc(&a.name),
        about = esc(&about.join(" · ")),
    )
}

/// An owner's public listing (`edit_listing`, direct): name and
/// description, starting from the stored listing (else the team's name).
fn listing_form(ctx: &Ctx, t: &TeamView) -> String {
    let csrf = ctx
        .signed_in
        .as_ref()
        .map(|s| s.csrf.as_str())
        .unwrap_or("");
    let (name, description) = t
        .listing
        .clone()
        .unwrap_or_else(|| (t.name.clone(), String::new()));
    format!(
        r#"<details class="more"><summary class="btn sm">{summary}</summary><form class="field" method="post" action="/web/me/act" data-live-action="edit_listing" data-live-class="{cls}"><input type="hidden" name="csrf" value="{csrf}"><input type="hidden" name="team_id" value="{id}"><input type="hidden" name="listed" value="true"><label>Public name<input class="inline" type="text" name="name" maxlength="{nmax}" value="{name}" required></label><label>Description<textarea class="inline" name="description" maxlength="{dmax}" rows="4">{description}</textarea></label><button type="submit" class="sm pri">Save listing</button><span class="status-line" data-live-action-status></span></form></details>"#,
        summary = if t.listed { "Listing" } else { "List publicly" },
        cls = class_word(ActionKind::EditListing),
        csrf = esc(csrf),
        id = esc(&t.team_id),
        nmax = peckboard_skill_format::actions::MAX_LISTING_NAME_BYTES,
        dmax = peckboard_skill_format::actions::MAX_LISTING_DESCRIPTION_BYTES,
        name = esc(&name),
        description = esc(&description),
    )
}
fn teams_pane(ctx: &Ctx, mine: &Mine) -> String {
    let head = ph(
        "Teams",
        "Teams this PeckBoard belongs to. Approving a request with an invite, declining one, inviting and the public listing apply at once; the rest is confirmed inside PeckBoard.",
        &format!(
            r#"<a class="btn" href="{}">Find a team</a>"#,
            esc(&ctx.link(pages::Site::Team))
        ),
    );
    if mine.teams.is_empty() {
        return format!(
            r#"{head}<ul class="tbl"><li class="tr note">Not in a team yet. Create one or join with an invite link under Settings → Marketplace → Teams in PeckBoard.</li></ul>"#
        );
    }
    let rows: String = mine
        .teams
        .iter()
        .map(|t| {
            let manages = matches!(t.role.as_str(), "owner" | "admin");
            let invite = if manages {
                act(
                    ctx,
                    ActionKind::Invite,
                    &[("team_id", &t.team_id), ("expires_in_hours", "72")],
                    "Invite",
                    "sm",
                )
            } else {
                String::new()
            };
            let listing = if t.role == "owner" {
                let field = listing_form(ctx, t);
                let unlist = if t.listed {
                    act(
                        ctx,
                        ActionKind::EditListing,
                        &[
                            ("team_id", &t.team_id),
                            ("listed", "false"),
                            ("name", ""),
                            ("description", ""),
                        ],
                        "Unlist",
                        "sm",
                    )
                } else {
                    String::new()
                };
                format!("{field}{unlist}")
            } else {
                String::new()
            };
            let leave = if t.role == "owner" {
                String::new()
            } else {
                act(
                    ctx,
                    ActionKind::LeaveTeam,
                    &[("team_id", &t.team_id)],
                    "Leave",
                    "sm danger",
                )
            };
            format!(
                r#"<li class="tr" data-live-team="{id}">{tile}<div class="nm"><b>{name}</b><small>{vis}</small></div><span class="mono">{role}</span><span class="mono">{members} member{s}</span><div class="acts">{invite}{listing}{leave}</div></li>"#,
                id = esc(&t.team_id),
                tile = tile(&t.name),
                name = esc(&t.name),
                vis = if t.listed {
                    "public · listed on the Teams site"
                } else {
                    "private"
                },
                role = esc(&t.role),
                members = t.members,
                s = if t.members == 1 { "" } else { "s" },
            )
        })
        .collect();
    let requests: String = mine
        .teams
        .iter()
        .flat_map(|t| t.requests.iter().map(move |r| (t, r)))
        .map(|(t, r)| {
            let ids = [("team_id", t.team_id.as_str()), ("request_id", r.request_id.as_str())];
            let decline = act(ctx, ActionKind::DeclineJoin, &ids, "Decline", "sm");
            let approve = act(
                ctx,
                ActionKind::ApproveJoin,
                &[ids[0], ids[1], ("role", "member")],
                "Approve",
                "sm pri",
            );
            let code = if r.code.is_empty() {
                "code in PeckBoard".to_string()
            } else {
                format!("code {}", esc(&r.code))
            };
            format!(
                r#"<li class="tr" data-live-join="{rid}">{tile}<div class="nm"><b>{label}</b><small>wants to join {team} · {via}</small></div><span class="mono">{code}</span><span></span><div class="acts">{decline}{approve}</div></li>"#,
                rid = esc(&r.request_id),
                tile = tile(&r.label),
                label = esc(&r.label),
                team = esc(&t.name),
                via = if r.public { "public page" } else { "invite link" },
            )
        })
        .collect();
    let requests = if requests.is_empty() {
        r#"<li class="tr note">No requests waiting. New ones appear here when they arrive.</li>"#
            .to_string()
    } else {
        requests
    };
    format!(
        r#"{head}<ul class="tbl"><li class="tr h" aria-hidden="true"><span></span><span>Team</span><span>Role</span><span>Members</span><span></span></li>{rows}</ul><h2 class="rh">Join requests</h2><ul class="tbl" data-live-part="join_requests">{requests}</ul>"#
    )
}

/// One row of what the server published: installs, versions, and what can
/// be done from here. A new version is written in PeckBoard, never here.
fn published_row(ctx: &Ctx, i: &Item, server: &str) -> String {
    let kind = i.kind.as_str();
    let versions = if i.kind == ItemKind::Assistant {
        format!("/assistants/{}/versions", i.name)
    } else {
        i.kind.page(&i.name)
    };
    format!(
        r#"<li class="tr">{tile}<div class="nm"><b><a href="{href}">{title}</a></b><small>{kind} · public</small></div><span class="mono">{n} install{s} · {vn} version{vs}</span><span class="tg">v{ver}</span><div class="acts"><a class="btn sm" href="{versions}">Versions</a><details class="more"><summary class="btn sm">New version</summary><p class="note">Finish this in PeckBoard on {server}: open it there and publish a new version. This site can't write one.</p></details>{unpublish}</div></li>"#,
        tile = tile(&i.title),
        href = esc(&i.kind.page(&i.name)),
        title = esc(&i.title),
        n = thousands(i.installs),
        s = if i.installs == 1 { "" } else { "s" },
        vn = i.versions.len(),
        vs = if i.versions.len() == 1 { "" } else { "s" },
        ver = esc(&i.latest),
        versions = esc(&versions),
        server = esc(server),
        unpublish = act(
            ctx,
            ActionKind::Unpublish,
            &[("item_kind", kind), ("name", &i.name)],
            "Unpublish",
            "sm danger",
        ),
    )
}

fn published_pane(ctx: &Ctx, mine: &Mine, server: &str) -> String {
    let head = ph(
        "Published",
        &format!(
            "What {} has shared on the marketplace. Unpublishing is confirmed inside PeckBoard; a server that pinned a version can still fetch it.",
            esc(server)
        ),
        "",
    );
    if mine.published.is_empty() {
        return format!(
            r#"{head}<ul class="tbl"><li class="tr note">Nothing published yet. Publish a skill, an assistant or a memory from PeckBoard.</li></ul>"#
        );
    }
    let rows: String = mine
        .published
        .iter()
        .map(|i| published_row(ctx, i, server))
        .collect();
    format!("{head}<ul class=\"tbl\">{rows}</ul>")
}

fn memory_pane(ctx: &Ctx, mine: &Mine, server: &str) -> String {
    let head = ph(
        "Memory",
        &format!(
            "Memory items installed on {} from the marketplace. Updating and removing are confirmed inside PeckBoard.",
            esc(server)
        ),
        "",
    );
    let note = if mine.snap.is_none() {
        note_no_snapshot(server, "list of memory items")
    } else {
        String::new()
    };
    let rows: String = mine
        .items
        .iter()
        .filter(|i| i.kind == Kind::Memory)
        .map(|i| skill_row(ctx, i))
        .collect();
    let table = if rows.is_empty() {
        r#"<ul class="tbl"><li class="tr note">No memory installed from the marketplace yet.</li></ul>"#
            .to_string()
    } else {
        format!(
            r#"<ul class="tbl"><li class="tr h" aria-hidden="true"><span></span><span>Name</span><span>State</span><span>Version</span><span></span></li>{rows}</ul>"#
        )
    };
    format!("{head}{note}{table}")
}

fn activity_pane(mine: &Mine, server: &str, action_states: &str) -> String {
    let head = ph(
        "Activity",
        &format!(
            "What this website asked {} to do. PeckBoard keeps the full log, with every website action, under Settings → Marketplace → Website account; end every website session there too.",
            esc(server)
        ),
        "",
    );
    format!(
        r#"{head}<div data-live-action-states="{action_states}">{}</div>"#,
        feed(&mine.activity, 30)
    )
}

/// `POST /web/me/act` without script: website actions are signed in the
/// browser by a key only the page script holds, so a plain form post can
/// never carry one. Card B's script intercepts these forms.
pub async fn act_without_script(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
) -> ApiResult<Response> {
    let mut ctx = pages::ctx(&hub, &headers, &uri, None)?;
    ctx.nav = Nav::Mine;
    Ok(render(
        &ctx,
        StatusCode::NOT_IMPLEMENTED,
        "Not available yet",
        r#"<h1>Not available yet</h1><p class="lead">Changing your PeckBoard from this website is not wired up yet. Nothing was sent.</p><p>Until then, make the change in PeckBoard itself. <a href="/web/me">Back to My PeckBoard</a></p>"#,
        false,
    ))
}

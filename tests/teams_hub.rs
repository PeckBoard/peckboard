//! Teams end to end: three PeckBoard servers (three databases, three
//! identity keys) and the real team hub, run in-process on a local port.
//! Covers the whole life of a membership — create, invite, ask to join,
//! compare the code, approve, promote, remove — a public listing with a
//! join request from the public page, and that a server refuses a history
//! that does not continue the one it already verified.
//!
//! One test function on purpose: the hub address is a process-wide
//! environment variable.

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use peckboard::db::Db;
use peckboard::service::skills::{self, Actor, SourceInput, sources, web_login};
use peckboard::service::teams;
use peckboard_skills_hub::{Config, Hub, api};
use serde_json::Value;
use tower::ServiceExt;

struct Server {
    db: Db,
    dir: tempfile::TempDir,
}

impl Server {
    fn new() -> Self {
        Self {
            db: Db::in_memory().unwrap(),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn dir(&self) -> &Path {
        self.dir.path()
    }

    async fn key(&self) -> String {
        let v = teams::overview(&self.db, self.dir()).await.unwrap();
        v["server_key"].as_str().unwrap().to_string()
    }
}

async fn start_hub() -> (String, Arc<Hub>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new("team.test", dir.path().to_path_buf());
    cfg.new_key_pow_bits = 4;
    let hub = Hub::open(cfg).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = hub.clone();
    tokio::spawn(async move {
        axum::serve(listener, api::router(served)).await.unwrap();
    });
    (format!("http://{addr}"), hub, dir)
}

#[tokio::test(flavor = "multi_thread")]
async fn two_servers_form_a_team_through_the_real_hub() {
    let (hub_url, hub, _hub_dir) = start_hub().await;
    let web_app = api::router(hub);
    // SAFETY: set once, before any other thread reads the environment in
    // this test binary (this is its only test).
    unsafe { std::env::set_var("PECKBOARD_TEAM_HUB_URL", &hub_url) };

    let (office, laptop, stranger) = (Server::new(), Server::new(), Server::new());
    let laptop_key = laptop.key().await;

    // The office server founds the team and is its owner.
    let team = teams::create(&office.db, office.dir(), "  Acme ", "office")
        .await
        .unwrap();
    assert_eq!(team.name, "Acme");
    assert_eq!(team.state, "member");
    assert_eq!(team.role.as_deref(), Some("owner"));
    assert_eq!(team.members.len(), 1);
    assert!(team.members[0].is_self);
    let id = team.id.clone();

    // It invites one server. The link carries the secret; the hub does not.
    let invite = teams::create_invite(&office.db, office.dir(), &id, None)
        .await
        .unwrap();
    let link = invite["link"].as_str().unwrap().to_string();
    assert!(link.starts_with(&format!("{hub_url}/join#{id}.")), "{link}");

    // The laptop looks at the invite, then asks to join.
    let preview = teams::preview_invite(&link).await.unwrap();
    assert_eq!(preview["name"], "Acme");
    assert_eq!(preview["members"], 1);
    let pending = teams::request_join(&laptop.db, laptop.dir(), &link, "laptop")
        .await
        .unwrap();
    assert_eq!(pending.state, "pending");
    let spoken_code = pending.pending_code.clone().expect("a code to read out");
    assert!(pending.members.is_empty(), "nothing verified yet");

    // Still pending after a refresh: nobody approved it.
    let still = teams::refresh(&laptop.db, laptop.dir(), &id).await.unwrap();
    assert_eq!(still.state, "pending");

    // Another server asks with the same link, then takes its request back:
    // it is gone for the people who could approve it.
    teams::request_join(&stranger.db, stranger.dir(), &link, "wrong one")
        .await
        .unwrap();
    teams::forget(&stranger.db, stranger.dir(), &id)
        .await
        .unwrap();

    // The office sees the request, vouched for by the invite it created,
    // with the same code the laptop shows.
    let listed = teams::list_requests(&office.db, office.dir(), &id)
        .await
        .unwrap();
    let requests = listed["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request["label"], "laptop");
    assert_eq!(request["key"], laptop_key.as_str());
    assert_eq!(request["can_approve"], true);
    assert_eq!(request["genuine"], true);
    assert_eq!(request["code"], spoken_code.as_str());
    let request_id = request["request_id"].as_str().unwrap();

    let approved = teams::approve_request(&office.db, office.dir(), &id, request_id)
        .await
        .unwrap();
    assert_eq!(approved.members.len(), 2);
    // The invite is used up on both sides.
    let open = teams::list_invites(&office.db, &id).await.unwrap();
    assert_eq!(open["invites"], serde_json::json!([]));
    let err = teams::request_join(&stranger.db, stranger.dir(), &link, "late")
        .await
        .unwrap_err();
    assert_eq!(err.code, "invite_invalid", "{}", err.message);

    // The laptop learns it is in, having checked the whole history itself.
    let joined = teams::refresh(&laptop.db, laptop.dir(), &id).await.unwrap();
    assert_eq!(joined.state, "member");
    assert_eq!(joined.role.as_deref(), Some("member"));
    assert_eq!(joined.members.len(), 2);
    assert!(joined.pending_code.is_none());

    public_listing(&hub_url, &web_app, (&office, &laptop, &stranger), &id).await;

    // A plain member cannot invite or rename; an owner can promote it.
    let err = teams::create_invite(&laptop.db, laptop.dir(), &id, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, "not_allowed");
    let err = teams::rename(&laptop.db, laptop.dir(), &id, "Mine")
        .await
        .unwrap_err();
    assert_eq!(err.code, "not_allowed", "{}", err.message);
    teams::set_role(&office.db, office.dir(), &id, &laptop_key, "admin")
        .await
        .unwrap();
    teams::rename(&office.db, office.dir(), &id, "Acme Ltd")
        .await
        .unwrap();
    let promoted = teams::refresh(&laptop.db, laptop.dir(), &id).await.unwrap();
    assert_eq!(promoted.name, "Acme Ltd");
    assert_eq!(promoted.role.as_deref(), Some("admin"));
    teams::create_invite(&laptop.db, laptop.dir(), &id, Some(1))
        .await
        .expect("an admin can invite");

    // The last owner cannot leave.
    let err = teams::leave(&office.db, office.dir(), &id)
        .await
        .unwrap_err();
    assert_eq!(err.code, "bad_record", "{}", err.message);

    // A history that does not continue the one the laptop verified is
    // refused, and nothing it knew is thrown away.
    let mut row = laptop.db.get_team(&id).await.unwrap().unwrap();
    let real_head = row.log_head.clone();
    row.log_head = "0".repeat(64);
    laptop.db.save_team(row, None).await.unwrap();
    let err = teams::refresh(&laptop.db, laptop.dir(), &id)
        .await
        .unwrap_err();
    assert_eq!(err.code, "history_mismatch", "{}", err.message);
    let kept = teams::get(&laptop.db, laptop.dir(), &id).await.unwrap();
    assert_eq!(kept.state, "member");
    assert_eq!(kept.members.len(), 2);
    assert!(kept.last_error.is_some(), "the page shows what went wrong");
    let mut row = laptop.db.get_team(&id).await.unwrap().unwrap();
    row.log_head = real_head;
    laptop.db.save_team(row, None).await.unwrap();

    // Removed by the owner: the laptop finds out on its next refresh and
    // can then drop the team from its list.
    teams::remove_member(&office.db, office.dir(), &id, &laptop_key)
        .await
        .unwrap();
    let removed = teams::refresh(&laptop.db, laptop.dir(), &id).await.unwrap();
    assert_eq!(removed.state, "removed");
    assert_eq!(removed.role, None);
    let err = teams::forget(&office.db, office.dir(), &id)
        .await
        .unwrap_err();
    assert_eq!(err.code, "bad_request", "a member must leave first");
    teams::forget(&laptop.db, laptop.dir(), &id).await.unwrap();
    let after = teams::overview(&laptop.db, laptop.dir()).await.unwrap();
    assert_eq!(after["teams"], serde_json::json!([]));

    // An invite link for some other service is refused before any request.
    let foreign = link.replace(&hub_url, "https://elsewhere.example");
    let err = teams::preview_invite(&foreign).await.unwrap_err();
    assert_eq!(err.code, "bad_request", "{}", err.message);
}

// ── Public listing and Request to join from the public page ─────────────

const WEB_HOST: &str = "team.test";
const WEB_ORIGIN: &str = "https://team.test";

fn between<'a>(s: &'a str, start: &str, end: &str) -> &'a str {
    let i = s
        .find(start)
        .unwrap_or_else(|| panic!("{start} not in {s}"))
        + start.len();
    &s[i..i + s[i..].find(end).unwrap()]
}

/// One browser request to the hub's web pages, in process (same hub as the
/// one the servers reach over HTTP).
async fn web(
    app: &Router,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    form: Option<&str>,
) -> (StatusCode, Vec<String>, String) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, WEB_HOST);
    if let Some(c) = cookie {
        b = b.header(header::COOKIE, c);
    }
    if method == "POST" {
        b = b
            .header(header::ORIGIN, WEB_ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    }
    let req = b
        .body(Body::from(form.unwrap_or_default().to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let cookies = resp
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|c| c.split(';').next().unwrap().to_string())
        .collect();
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, cookies, String::from_utf8_lossy(&body).into_owned())
}

fn cookie(cookies: &[String], name: &str) -> String {
    cookies
        .iter()
        .find(|c| c.starts_with(name))
        .unwrap_or_else(|| panic!("no {name} cookie in {cookies:?}"))
        .clone()
}

/// Sign a browser in on the team site as `server`, approved from that
/// server's own Settings → Websites path (which also registers it).
async fn sign_in_on_web(app: &Router, server: &Server, hub_url: &str) -> String {
    let admin = Actor {
        user_id: Some("admin".into()),
        is_admin: true,
    };
    let _ = server
        .db
        .delete_skill_source(sources::PUBLIC_SOURCE_ID)
        .await;
    skills::create_source(
        &server.db,
        &admin,
        SourceInput {
            kind: "public".into(),
            name: "hub".into(),
            url: format!("{hub_url}/index.json"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (_, cookies, _) = web(app, "POST", "/web/login", None, Some("")).await;
    let login = cookie(&cookies, "__Host-pb_login=");
    let (_, _, page) = web(app, "GET", "/web/login", Some(&login), None).await;
    let code = between(&page, r#"aria-label="Your sign-in code">"#, "</p>").to_string();
    web_login::approve(&server.db, server.dir(), &admin, &code, None)
        .await
        .unwrap();
    let (_, cookies, _) = web(app, "GET", "/web/login", Some(&login), None).await;
    cookie(&cookies, "__Host-pb_session=")
}

async fn public_teams(hub_url: &str) -> Vec<Value> {
    let v: Value = peckboard::http_client::client()
        .get(format!("{hub_url}/api/teams/public"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    v["teams"].as_array().unwrap().clone()
}

/// The owner lists the team, a server that was never invited asks to join
/// on the public page, the owner sees the request marked as such and
/// approves it, and the newcomer joins having verified the log itself.
/// Leaves the team as it found it: listing off, the newcomer removed.
async fn public_listing(
    hub_url: &str,
    app: &Router,
    (office, laptop, stranger): (&Server, &Server, &Server),
    id: &str,
) {
    // Private until an owner lists it; a plain member may look, not list.
    let seen = teams::get_listing(&laptop.db, laptop.dir(), id)
        .await
        .unwrap();
    assert!(!seen.listed && !seen.can_edit);
    let err = teams::set_listing(&laptop.db, laptop.dir(), id, true, "Ours", "")
        .await
        .unwrap_err();
    assert_eq!(err.code, "not_allowed", "{}", err.message);
    assert!(public_teams(hub_url).await.is_empty());
    // The shared text rule refuses before anything is sent.
    let err = teams::set_listing(&office.db, office.dir(), id, true, "", "")
        .await
        .unwrap_err();
    assert_eq!(err.code, "bad_record", "{}", err.message);

    let listed = teams::set_listing(
        &office.db,
        office.dir(),
        id,
        true,
        " Anvil Makers ",
        "We make anvils.",
    )
    .await
    .unwrap();
    assert!(listed.listed && listed.shown && listed.can_edit);
    assert_eq!(listed.name, "Anvil Makers");
    assert_eq!(listed.public_url, format!("{hub_url}/t/{id}"));
    let public = public_teams(hub_url).await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["team_id"], id);
    assert_eq!(public[0]["description"], "We make anvils.");
    assert_eq!(public[0]["members"], 2);
    let seen = teams::get_listing(&laptop.db, laptop.dir(), id)
        .await
        .unwrap();
    assert!(seen.listed && !seen.can_edit);
    assert_eq!(seen.listed_by.as_deref(), Some("office"));

    // A third PeckBoard, never invited, signs in on the team site and asks.
    let stranger_key = stranger.key().await;
    let session = sign_in_on_web(app, stranger, hub_url).await;
    let (status, _, page) = web(app, "GET", &format!("/t/{id}"), Some(&session), None).await;
    assert_eq!(status, StatusCode::OK);
    let csrf = between(&page, r#"name="csrf" value=""#, "\"").to_string();
    let (status, _, body) = web(
        app,
        "POST",
        &format!("/web/teams/{id}/join"),
        Some(&session),
        Some(&format!("csrf={csrf}&label=Jo%27s+laptop")),
    )
    .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{body}");

    // Its own PeckBoard picks the request up and waits, with the code the
    // owners will see.
    let code = peckboard_team_format::public_request_code(id, &stranger_key);
    teams::refresh_all(&stranger.db, stranger.dir())
        .await
        .unwrap();
    let waiting = teams::get(&stranger.db, stranger.dir(), id).await.unwrap();
    assert_eq!(waiting.state, "pending");
    assert!(waiting.from_public_page);
    assert_eq!(waiting.pending_code.as_deref(), Some(code.as_str()));
    assert_eq!(
        waiting.name, "Anvil Makers",
        "the public name until verified"
    );

    // The owner sees it marked as coming from the public page.
    let listed = teams::list_requests(&office.db, office.dir(), id)
        .await
        .unwrap();
    let requests = listed["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 1, "{listed}");
    let request = &requests[0];
    assert_eq!(request["source"], "public");
    assert_eq!(request["key"], stranger_key.as_str());
    assert_eq!(request["label"], "Jo's laptop");
    assert_eq!(request["code"], code.as_str());
    assert_eq!(request["invite_id"], Value::Null);
    let request_id = request["request_id"].as_str().unwrap();
    let approved = teams::approve_request(&office.db, office.dir(), id, request_id)
        .await
        .unwrap();
    assert_eq!(approved.members.len(), 3);

    // The newcomer is in, as a plain member, having replayed the whole log;
    // every member holds the same verified history.
    teams::refresh_all(&stranger.db, stranger.dir())
        .await
        .unwrap();
    let joined = teams::get(&stranger.db, stranger.dir(), id).await.unwrap();
    assert_eq!(joined.state, "member");
    assert_eq!(joined.role.as_deref(), Some("member"));
    assert_eq!(joined.name, "Acme", "the team's own name, from the log");
    assert!(!joined.from_public_page);
    let laptop_view = teams::refresh(&laptop.db, laptop.dir(), id).await.unwrap();
    assert_eq!(laptop_view.members.len(), 3);
    let mut heads = Vec::new();
    for s in [office, laptop, stranger] {
        heads.push(s.db.get_team(id).await.unwrap().unwrap().log_head);
    }
    assert!(heads.iter().all(|h| h == &heads[0]), "{heads:?}");
    // Taken in once: a later refresh does not bring the request back.
    assert_eq!(
        teams::refresh_all(&stranger.db, stranger.dir())
            .await
            .unwrap(),
        0
    );

    // Unlisting takes it off the public list at once.
    let off = teams::set_listing(&office.db, office.dir(), id, false, "ignored", "")
        .await
        .unwrap();
    assert!(!off.listed && !off.shown);
    assert!(off.name.is_empty());
    assert!(public_teams(hub_url).await.is_empty());
    let seen = teams::get_listing(&stranger.db, stranger.dir(), id)
        .await
        .unwrap();
    assert!(!seen.listed);

    teams::remove_member(&office.db, office.dir(), id, &stranger_key)
        .await
        .unwrap();
    teams::refresh(&laptop.db, laptop.dir(), id).await.unwrap();
}

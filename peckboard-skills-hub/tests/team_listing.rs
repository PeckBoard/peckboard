//! Publicly listed teams and Request to join from the Teams site, against an
//! in-process router with real Ed25519 signing.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signer, SigningKey};
use http_body_util::BodyExt;
use peckboard_skills_hub::{Config, Hub, api, auth};
use peckboard_team_format::{
    Action, Listing, Record, Role, Team, log_message, public_request_code, replay,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const HOST: &str = "team.test";
const ORIGIN: &str = "https://team.test";

struct T {
    hub: Arc<Hub>,
    app: Router,
    _dir: tempfile::TempDir,
}

fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::new("team.test", dir.path().to_path_buf());
    cfg.new_key_pow_bits = 4;
    let hub = Hub::open(cfg).unwrap();
    T {
        app: api::router(hub.clone()),
        hub,
        _dir: dir,
    }
}

fn new_key() -> SigningKey {
    SigningKey::from_bytes(&rand::random::<[u8; 32]>())
}

fn pk(sk: &SigningKey) -> String {
    STANDARD.encode(sk.verifying_key().to_bytes())
}

fn sign(sk: &SigningKey, message: &str) -> String {
    STANDARD.encode(sk.sign(message.as_bytes()).to_bytes())
}

fn verify(key: &str, msg: &str, signature: &str) -> bool {
    auth::parse_public_key(key).is_some_and(|(vk, _)| auth::verify(&vk, msg, signature))
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> &'a str {
    let i = s
        .find(start)
        .unwrap_or_else(|| panic!("{start} not in {s}"))
        + start.len();
    &s[i..i + s[i..].find(end).unwrap()]
}

impl T {
    async fn send(&self, req: Request<Body>) -> (Response, String) {
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (
            Response::from_parts(parts, Body::empty()),
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    async fn get(&self, uri: &str, cookie: Option<&str>) -> (Response, String) {
        let mut b = Request::get(uri).header(header::HOST, HOST);
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        self.send(b.body(Body::empty()).unwrap()).await
    }

    async fn json(&self, uri: &str) -> (StatusCode, Value) {
        let (resp, body) = self.get(uri, None).await;
        (
            resp.status(),
            serde_json::from_str(&body).unwrap_or(Value::Null),
        )
    }

    async fn post(
        &self,
        uri: &str,
        origin: Option<&str>,
        cookie: Option<&str>,
        form: &str,
    ) -> (Response, String) {
        let mut b = Request::post(uri)
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        if let Some(c) = cookie {
            b = b.header(header::COOKIE, c);
        }
        self.send(b.body(Body::from(form.to_string())).unwrap())
            .await
    }

    /// One signed request; the signature covers the path without the query.
    async fn signed(
        &self,
        sk: &SigningKey,
        method: &str,
        uri: &str,
        body: Option<&Value>,
    ) -> (StatusCode, Value) {
        let url_key = URL_SAFE_NO_PAD.encode(sk.verifying_key().to_bytes());
        let (s, c) = self
            .json(&format!("/api/challenge?public_key={url_key}"))
            .await;
        assert_eq!(s, StatusCode::OK, "{c}");
        let nonce = c["nonce"].as_str().unwrap();
        let pow = auth::solve_pow(nonce, c["pow_difficulty"].as_u64().unwrap() as u32);
        let raw = body.map(Value::to_string).unwrap_or_default();
        let path = uri.split('?').next().unwrap();
        let message = auth::request_message(method, path, nonce, raw.as_bytes());
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(auth::H_KEY, pk(sk))
            .header(auth::H_NONCE, nonce)
            .header(auth::H_POW, pow)
            .header(auth::H_SIGNATURE, sign(sk, &message))
            .body(Body::from(raw))
            .unwrap();
        let (resp, body) = self.send(req).await;
        (
            resp.status(),
            serde_json::from_str(&body).unwrap_or(Value::Null),
        )
    }

    async fn create_team(&self, owner: &SigningKey) -> String {
        let r = record(
            owner,
            None,
            &Action::Create {
                name: "Private team name".into(),
                founder: pk(owner),
                label: "secret office server".into(),
                salt: hex::encode(rand::random::<[u8; 16]>()),
            },
        );
        let (s, v) = self
            .signed(owner, "POST", "/api/teams", Some(&json!({ "record": r })))
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        v["team_id"].as_str().unwrap().to_string()
    }

    async fn team(&self, member: &SigningKey, id: &str) -> Team {
        let (s, v) = self
            .signed(member, "GET", &format!("/api/teams/{id}/log"), None)
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let records: Vec<Record> = serde_json::from_value(v["records"].clone()).unwrap();
        replay(&records, &verify).unwrap()
    }

    async fn append(
        &self,
        signer: &SigningKey,
        id: &str,
        action: &Action,
        request_id: Option<&str>,
    ) -> (StatusCode, Value) {
        let team = self.team(signer, id).await;
        let r = record(signer, Some(&team), action);
        self.signed(
            signer,
            "POST",
            &format!("/api/teams/{id}/log"),
            Some(&json!({ "record": r, "request_id": request_id })),
        )
        .await
    }

    async fn add(&self, owner: &SigningKey, id: &str, who: &SigningKey, role: Role) {
        let action = Action::Add {
            key: pk(who),
            role,
            label: "laptop".into(),
        };
        let (s, v) = self.append(owner, id, &action, None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    async fn stored_listing(&self, member: &SigningKey, id: &str) -> Option<Listing> {
        let (s, v) = self
            .signed(member, "GET", &format!("/api/teams/{id}/listing"), None)
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        serde_json::from_value(v["listing"].clone()).unwrap()
    }

    async fn put_listing(
        &self,
        signer: &SigningKey,
        id: &str,
        listing: &Listing,
    ) -> (StatusCode, Value) {
        self.signed(
            signer,
            "PUT",
            &format!("/api/teams/{id}/listing"),
            Some(&json!({ "listing": listing })),
        )
        .await
    }

    /// The next listing for the team, signed by `signer`.
    async fn next_listing(
        &self,
        signer: &SigningKey,
        id: &str,
        listed: bool,
        name: &str,
        description: &str,
    ) -> Listing {
        let team = self.team(signer, id).await;
        let previous = self.stored_listing(signer, id).await;
        let mut l = Listing::unsigned(
            &team,
            previous.as_ref(),
            listed,
            name,
            description,
            "2026-12-01T10:00:00Z",
            &pk(signer),
        );
        l.signature = sign(signer, &l.message());
        l
    }

    async fn list(&self, owner: &SigningKey, id: &str, name: &str, description: &str) {
        let l = self.next_listing(owner, id, true, name, description).await;
        let (s, v) = self.put_listing(owner, id, &l).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    async fn public_teams(&self) -> Vec<Value> {
        let (s, v) = self.json("/api/teams/public").await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["teams"].as_array().unwrap().clone()
    }

    /// Sign a browser in as `sk`: the session cookie pair.
    async fn sign_in(&self, sk: &SigningKey) -> String {
        let cookie = |resp: &Response, name: &str| {
            resp.headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .find(|c| c.starts_with(name))
                .map(|c| c.split(';').next().unwrap().to_string())
                .unwrap()
        };
        let (resp, _) = self.post("/web/login", Some(ORIGIN), None, "").await;
        let login = cookie(&resp, "__Host-pb_login=");
        let (_, body) = self.get("/web/login", Some(&login)).await;
        let code = between(&body, r#"aria-label="Your sign-in code">"#, "</p>").to_string();
        let (s, v) = self
            .signed(sk, "POST", &format!("/api/web/login/{code}/approve"), None)
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let (resp, _) = self.get("/web/login", Some(&login)).await;
        cookie(&resp, "__Host-pb_session=")
    }
}

fn record(sk: &SigningKey, tip: Option<&Team>, action: &Action) -> Record {
    let body = serde_json::to_string(action).unwrap();
    let (seq, prev) = tip.map_or((0, String::new()), |t| (t.len, t.head.clone()));
    let at = "2026-11-25T10:00:00Z".to_string();
    let signature = sign(sk, &log_message(seq, &prev, &at, &body));
    Record {
        seq,
        prev,
        at,
        body,
        signer: pk(sk),
        signature,
    }
}

#[tokio::test]
async fn a_listed_team_is_public_until_it_is_unlisted() {
    let t = setup();
    let (owner, member) = (new_key(), new_key());
    let id = t.create_team(&owner).await;
    t.add(&owner, &id, &member, Role::Member).await;
    assert!(t.public_teams().await.is_empty(), "teams start private");
    let (_, page) = t.get("/", None).await;
    assert!(page.contains("No team is listed yet."), "{page}");

    let first = t
        .next_listing(&owner, &id, true, "Anvil Makers", "We make anvils.")
        .await;
    let (s, v) = t.put_listing(&owner, &id, &first).await;
    assert_eq!(s, StatusCode::OK, "{v}");

    let teams = t.public_teams().await;
    assert_eq!(teams.len(), 1);
    assert_eq!(teams[0]["name"], "Anvil Makers");
    assert_eq!(teams[0]["description"], "We make anvils.");
    assert_eq!(teams[0]["members"], 2);
    assert_eq!(teams[0]["team_id"], id.as_str());
    let slug = teams[0]["slug"].as_str().unwrap().to_string();
    assert_eq!(slug, format!("anvil-makers-{}", &id[..8]));
    let (s, one) = t.json(&format!("/api/teams/public/{slug}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(one["team_id"], id.as_str());

    // Nothing private on the pages.
    for uri in ["/".to_string(), format!("/t/{slug}"), format!("/t/{id}")] {
        let (resp, page) = t.get(&uri, None).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert!(page.contains("Anvil Makers"), "{page}");
        assert!(page.contains("2 members"), "{page}");
        for private in ["Private team name", "secret office server", &pk(&owner)] {
            assert!(!page.contains(private), "{uri} shows {private}");
        }
    }
    let (_, page) = t.get("/?q=anvil", None).await;
    assert!(page.contains("Anvil Makers"));
    let (_, page) = t.get("/?q=zebra", None).await;
    assert!(page.contains("No teams match"), "{page}");
    assert!(!page.contains("Anvil Makers"));
    let (_, v) = t.json("/api/teams/public?q=zebra").await;
    assert_eq!(v["teams"], json!([]));

    let off = t.next_listing(&owner, &id, false, "", "").await;
    let (s, v) = t.put_listing(&owner, &id, &off).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(t.public_teams().await.is_empty());
    let (resp, _) = t.get(&format!("/t/{id}"), None).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // The older listing cannot be put back over the unlisting.
    let (s, v) = t.put_listing(&owner, &id, &first).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert!(t.public_teams().await.is_empty());
}

#[tokio::test]
async fn only_a_current_owner_can_list_a_team() {
    let t = setup();
    let (owner, admin, second, stranger) = (new_key(), new_key(), new_key(), new_key());
    let id = t.create_team(&owner).await;
    let other = t.create_team(&owner).await;
    t.add(&owner, &id, &admin, Role::Admin).await;

    // An admin signs a well-formed listing: refused.
    let l = t.next_listing(&admin, &id, true, "Ours", "").await;
    let (s, v) = t.put_listing(&admin, &id, &l).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("not_allowed"))
    );
    // Sent by the owner but signed by the admin: refused.
    let (s, _) = t.put_listing(&owner, &id, &l).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // A stranger learns nothing.
    let (s, v) = t
        .signed(
            &stranger,
            "PUT",
            &format!("/api/teams/{id}/listing"),
            Some(&json!({ "listing": l })),
        )
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("not_member"))
    );

    // Signed for another team.
    let l = t.next_listing(&owner, &other, true, "Ours", "").await;
    let (s, v) = t.put_listing(&owner, &id, &l).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // Signed before the log moved on.
    let stale = t.next_listing(&owner, &id, true, "Ours", "").await;
    t.add(&owner, &id, &second, Role::Owner).await;
    let (s, v) = t.put_listing(&owner, &id, &stale).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("log_conflict"))
    );

    // The content guard screens the public text.
    let l = t
        .next_listing(&owner, &id, true, "Ours", "Mail jane@acmecorp.io to join")
        .await;
    let (s, v) = t.put_listing(&owner, &id, &l).await;
    assert!(s.is_client_error(), "{v}");
    assert!(t.public_teams().await.is_empty());

    // A signer who stops being an owner takes the listing with them.
    t.list(&second, &id, "Ours", "").await;
    assert_eq!(t.public_teams().await.len(), 1);
    let (s, v) = t
        .append(
            &owner,
            &id,
            &Action::SetRole {
                key: pk(&second),
                role: Role::Member,
            },
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(t.public_teams().await.is_empty());

    // A banned key cannot list, and its listing is not shown.
    t.list(&owner, &id, "Ours", "").await;
    t.hub.store().set_banned(&pk(&owner), true).unwrap();
    assert!(t.public_teams().await.is_empty());
}

#[tokio::test]
async fn hostile_listing_text_is_escaped() {
    let t = setup();
    let owner = new_key();
    let id = t.create_team(&owner).await;
    t.list(
        &owner,
        &id,
        "<script>alert(1)</script>",
        "\"><img src=x onerror=alert(2)> & co",
    )
    .await;
    let slug = t.public_teams().await[0]["slug"]
        .as_str()
        .unwrap()
        .to_string();
    for uri in [
        "/".to_string(),
        format!("/t/{slug}"),
        "/?q=<script>"
            .to_string()
            .replace('<', "%3C")
            .replace('>', "%3E"),
    ] {
        let (resp, page) = t.get(&uri, None).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
        assert!(!page.contains("<script>"), "{page}");
        assert!(!page.contains("<img src=x"), "{page}");
        assert!(page.contains("&lt;script&gt;"), "{page}");
        assert!(resp.headers().contains_key(header::CONTENT_SECURITY_POLICY));
    }
}

#[tokio::test]
async fn request_to_join_reaches_the_owners_and_can_be_approved() {
    let t = setup();
    let (owner, asker) = (new_key(), new_key());
    let id = t.create_team(&owner).await;
    t.list(&owner, &id, "Anvil Makers", "").await;
    let page_uri = format!("/t/{id}");
    let action = format!("/web/teams/{id}/join");

    let (_, page) = t.get(&page_uri, None).await;
    assert!(
        page.contains("Sign in with your PeckBoard to ask to join."),
        "{page}"
    );
    assert!(!page.contains("Request to join</button>"));
    let (resp, _) = t.post(&action, Some(ORIGIN), None, "label=Laptop").await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let cookie = t.sign_in(&asker).await;
    let (_, page) = t.get(&page_uri, Some(&cookie)).await;
    assert!(page.contains("Request to join</button>"), "{page}");
    let csrf = between(&page, r#"name="csrf" value=""#, "\"").to_string();
    let form = format!("csrf={csrf}&label=Jo%27s+laptop");

    let (resp, _) = t.post(&action, None, Some(&cookie), &form).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "no Origin");
    let (resp, _) = t
        .post(&action, Some("https://evil.test"), Some(&cookie), &form)
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "foreign Origin");
    let (resp, _) = t
        .post(&action, Some(ORIGIN), Some(&cookie), "label=Laptop")
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "no CSRF token");
    let (resp, _) = t
        .post(
            &action,
            Some(ORIGIN),
            Some(&cookie),
            &format!("csrf={csrf}&label=+"),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "no name");

    let (resp, body) = t.post(&action, Some(ORIGIN), Some(&cookie), &form).await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER, "{body}");
    let location = resp.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.ends_with("?r=sent"), "{location}");
    let (_, page) = t.get(&location, Some(&cookie)).await;
    assert!(
        page.contains("The owners will see it in their PeckBoard."),
        "{page}"
    );
    let code = public_request_code(&id, &pk(&asker));
    assert!(page.contains(&code), "{page}");
    // Asking again keeps one open request.
    let (resp, _) = t.post(&action, Some(ORIGIN), Some(&cookie), &form).await;
    assert!(
        resp.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .ends_with("?r=already")
    );

    // A server that does not know about public requests sees none.
    let requests_uri = format!("/api/teams/{id}/requests");
    let (_, v) = t.signed(&owner, "GET", &requests_uri, None).await;
    assert_eq!(v["requests"], json!([]));
    let (s, v) = t
        .signed(
            &owner,
            "GET",
            &format!("{requests_uri}?include=public"),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["requests"].as_array().unwrap().len(), 1, "{v}");
    let request = &v["requests"][0];
    assert_eq!(request["source"], "public");
    assert_eq!(request["key"], pk(&asker));
    assert_eq!(request["label"], "Jo's laptop");
    assert_eq!(request["proof"], Value::Null);
    assert_eq!(request["invite_id"], Value::Null);
    let request_id = request["request_id"].as_str().unwrap().to_string();
    assert!(
        page.contains(&format!(
            r#"data-live-topic="join_request" data-live-team="{id}" data-live-request="{request_id}""#
        )),
        "{page}"
    );

    let (_, v) = t
        .signed(&asker, "GET", "/api/teams/my-requests", None)
        .await;
    assert_eq!(v["requests"][0]["request_id"], request_id.as_str());
    assert_eq!(v["requests"][0]["team_name"], "Anvil Makers");
    assert_eq!(v["requests"][0]["state"], "pending");

    // Approval is the ordinary signed `add`.
    let add = Action::Add {
        key: pk(&asker),
        role: Role::Member,
        label: "Jo's laptop".into(),
    };
    let (s, v) = t.append(&owner, &id, &add, Some(&request_id)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = t
        .signed(&asker, "GET", &format!("{requests_uri}/{request_id}"), None)
        .await;
    assert_eq!((s, v["state"].as_str()), (StatusCode::OK, Some("approved")));
    let (_, page) = t.get(&page_uri, Some(&cookie)).await;
    assert!(page.contains("already in this team"), "{page}");
    assert!(page.contains("2 members"));
}

#[tokio::test]
async fn one_key_has_only_a_few_requests_open_and_a_rejection_frees_one() {
    let t = setup();
    let asker = new_key();
    let mut teams = Vec::new();
    for n in 0..6 {
        let owner = new_key();
        let id = t.create_team(&owner).await;
        t.list(&owner, &id, &format!("Team {n}"), "").await;
        teams.push((owner, id));
    }
    let cookie = t.sign_in(&asker).await;
    let (_, page) = t.get(&format!("/t/{}", teams[0].1), Some(&cookie)).await;
    let form = format!(
        "csrf={}&label=Laptop",
        between(&page, r#"name="csrf" value=""#, "\"")
    );
    for (n, (_, id)) in teams.iter().enumerate() {
        let (resp, body) = t
            .post(
                &format!("/web/teams/{id}/join"),
                Some(ORIGIN),
                Some(&cookie),
                &form,
            )
            .await;
        let expected = if n < 5 {
            StatusCode::SEE_OTHER
        } else {
            StatusCode::CONFLICT
        };
        assert_eq!(resp.status(), expected, "team {n}: {body}");
    }

    let (owner, id) = &teams[0];
    let uri = format!("/api/teams/{id}/requests");
    let (_, v) = t
        .signed(owner, "GET", &format!("{uri}?include=public"), None)
        .await;
    let request_id = v["requests"][0]["request_id"].as_str().unwrap().to_string();
    let (s, _) = t
        .signed(owner, "POST", &format!("{uri}/{request_id}/reject"), None)
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (resp, _) = t
        .post(
            &format!("/web/teams/{}/join", teams[5].1),
            Some(ORIGIN),
            Some(&cookie),
            &form,
        )
        .await;
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);

    // A team that is not listed takes no requests.
    let owner = new_key();
    let private = t.create_team(&owner).await;
    let (resp, _) = t
        .post(
            &format!("/web/teams/{private}/join"),
            Some(ORIGIN),
            Some(&cookie),
            &form,
        )
        .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

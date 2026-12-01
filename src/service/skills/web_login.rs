//! "Sign in with your PeckBoard" on the hosted sites (skills / assistant /
//! team `.peckboard.com`, one hub program). There are no accounts: the
//! website shows a short code, an admin types it here, sees who is asking,
//! and approves; this server then tells the hub "this code is mine" with a
//! request signed by the install key (the same `X-Peck-*` scheme as forks
//! and merge requests, through [`HubClient`]). Contract in
//! `peckboard-skills-hub/API.md` (`/api/web/*`).
//!
//! Admin only: a website session may later ask this server to install
//! things, so only an admin may hand one out or end one.

use std::path::Path;

use serde_json::{Value, json};

use super::hub::{self, HubClient};
use super::{Actor, SkillError, SkillResult, bad, collab, sources};
use crate::db::Db;
use crate::service::website::{self, approvals};

/// Characters in a sign-in code, without the dash.
const CODE_LEN: usize = 8;

/// What the user typed → the canonical `XXXX-XXXX`, or a plain 400. Accepts
/// any case, surrounding space, and the code with or without its dash.
pub fn normalize_code(input: &str) -> SkillResult<String> {
    let raw: String = input
        .trim()
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if raw.len() != CODE_LEN || !raw.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(SkillError::Refused {
            status: 400,
            code: "bad_code".into(),
            message: "A sign-in code is 8 letters or digits, like ABCD-1234. Check what the \
                      website shows and type it again."
                .into(),
        });
    }
    Ok(format!("{}-{}", &raw[..4], &raw[4..]))
}

/// A website session id safe to put in the signed URL path as is.
fn session_id(id: &str) -> SkillResult<&str> {
    let ok = !id.is_empty()
        && id.len() <= 100
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_');
    if ok {
        Ok(id)
    } else {
        Err(bad(format!("'{id}' is not a website session id")))
    }
}

pub(super) async fn client(db: &Db) -> SkillResult<HubClient> {
    let source = collab::public_source(db).await?;
    HubClient::new(&sources::hub_base_url(&source))
}

/// The hub's generic error, reworded for this feature.
pub(super) fn reword(e: SkillError, not_found: &str) -> SkillError {
    let refused = |status: u16, code: &str, message: &str| SkillError::Refused {
        status,
        code: code.into(),
        message: message.into(),
    };
    match e {
        SkillError::Refused { code, .. } if code == "not_found" => {
            refused(404, "not_found", not_found)
        }
        SkillError::Refused { code, .. } if code == "already_used" => refused(
            409,
            "already_used",
            "That code has already been used. Start again on the website.",
        ),
        SkillError::Upstream(m) => {
            tracing::warn!("website sign-in: {m}");
            refused(
                502,
                "hub_unreachable",
                "Couldn't reach the PeckBoard websites. Check this PeckBoard's internet \
                 connection and try again.",
            )
        }
        SkillError::Refused { code, .. } if code == "key_mismatch" => key_mismatch(),
        SkillError::Refused { code, .. } if code == "banned" => refused(
            403,
            "banned",
            "The PeckBoard websites have blocked this PeckBoard, so it can't sign in there.",
        ),
        other => other,
    }
}

/// The browser key is not the one the admin compared.
fn key_mismatch() -> SkillError {
    SkillError::Refused {
        status: 409,
        code: "key_mismatch".into(),
        message: "The browser key is not the one you checked. Look the code up again and compare \
                  it with the sign-in page."
            .into(),
    }
}

const CODE_GONE: &str = "That code isn't valid any more. Start again on the website.";

fn pick(v: &Value, keys: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for k in keys {
        out.insert((*k).to_string(), v.get(*k).cloned().unwrap_or(Value::Null));
    }
    Value::Object(out)
}

fn rfc3339(secs: i64) -> Value {
    chrono::DateTime::from_timestamp(secs, 0).map_or(Value::Null, |t| json!(t.to_rfc3339()))
}

/// Add this server's view of a website session's browser key and trusted
/// window (`browser_key_fingerprint`, `trusted_until`, `trust_ends_by`).
fn add_trust(out: &mut Value, approval: Option<&crate::db::crud::WebsiteApproval>, now: i64) {
    use peckboard_skill_format::actions::{TRUSTED_MAX_SECS, trusted_until};
    let Some(a) = approval else {
        out["browser_key_fingerprint"] = Value::Null;
        out["trusted_until"] = Value::Null;
        out["trust_ends_by"] = Value::Null;
        return;
    };
    let until = trusted_until(a.approved_at, a.last_used).min(a.expires_at);
    out["browser_key_fingerprint"] = json!(a.fingerprint);
    out["trusted_until"] = if until > now {
        rfc3339(until)
    } else {
        Value::Null
    };
    out["trust_ends_by"] = rfc3339((a.approved_at + TRUSTED_MAX_SECS).min(a.expires_at));
}

/// Who is asking to sign in with `code`: `{code, site, browser, started_at,
/// expires_at, browser_key_fingerprint}`. Nothing is approved. The
/// fingerprint is computed **here** from the key (never taken from the hub)
/// and is `null` for a sign-in without a key (a browser without script).
pub async fn lookup(db: &Db, data_dir: &Path, actor: &Actor, code: &str) -> SkillResult<Value> {
    actor.require_admin("Signing in to a website as this PeckBoard")?;
    let code = normalize_code(code)?;
    let client = client(db).await?;
    let identity = hub::identity(db, data_dir).await?;
    let v = client
        .web_login(&identity, &code)
        .await
        .map_err(|e| reword(e, CODE_GONE))?;
    let mut out = pick(&v, &["code", "site", "browser", "started_at", "expires_at"]);
    if out["code"].is_null() {
        out["code"] = json!(code);
    }
    out["browser_key_fingerprint"] = json!(approvals::browser_key(&v).map(|k| k.fingerprint()));
    Ok(out)
}

/// Approve `code`: the browser showing it is now signed in as this install.
/// Registers this install first when it never has. `{expires_at, key_id,
/// handle}`; `expires_at` is when that website session ends.
///
/// `fingerprint` is the browser-key fingerprint the admin was shown (from
/// [`lookup`]), required when the sign-in has a key: it must still be that
/// key. The key is then recorded here, and website actions are checked
/// against that record only.
pub async fn approve(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    code: &str,
    fingerprint: Option<&str>,
) -> SkillResult<Value> {
    actor.require_admin("Signing in to a website as this PeckBoard")?;
    let code = normalize_code(code)?;
    let client = client(db).await?;
    if local_identity(db).await?.is_none() {
        register_with(db, &client, data_dir).await?;
    }
    let identity = hub::identity(db, data_dir).await?;
    // Only a sign-in whose key the admin was shown is looked up again; one
    // without a fingerprint is approved without a key (the hub refuses it
    // when the pending sign-in has one).
    let pending = match fingerprint {
        Some(_) => Some(
            client
                .web_login(&identity, &code)
                .await
                .map_err(|e| reword(e, CODE_GONE))?,
        ),
        None => None,
    };
    let key = pending.as_ref().and_then(approvals::browser_key);
    let shown = key.as_ref().map(|k| k.fingerprint());
    if shown.as_deref() != fingerprint {
        return Err(key_mismatch());
    }
    let v = client
        .approve_web_login(&identity, &code, shown.as_deref())
        .await
        .map_err(|e| reword(e, CODE_GONE))?;
    let out = pick(&v, &["expires_at", "key_id", "handle"]);
    refresh_local_identity(db, out["key_id"].as_str(), out["handle"].as_str()).await?;
    let field = |k: &str| {
        pending
            .as_ref()
            .and_then(|p| p[k].as_str())
            .unwrap_or_default()
            .to_string()
    };
    let (site, browser) = (field("site"), field("browser"));
    if let (Some(key), Some(approval_id), Some(admin_id)) =
        (&key, v["approval_id"].as_str(), actor.user_id.as_deref())
    {
        let expires_at = out["expires_at"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp())
            .ok_or_else(|| SkillError::Upstream("the website sent no session end".into()))?;
        approvals::record(
            db,
            approvals::NewApproval {
                approval_id,
                key,
                host: &site,
                browser: &browser,
                admin_id,
                expires_at,
            },
        )
        .await?;
    }
    website::runtime(data_dir).login_done(&site, &browser);
    Ok(out)
}

/// `{sessions: [{id, site, browser, created_at, last_seen_at, expires_at,
/// browser_key_fingerprint, trusted_until, trust_ends_by}]}`, newest first.
///
/// The key and trust fields come from **this server's** approval record of
/// that site and browser (never from the hub): `browser_key_fingerprint` is
/// `null` without one, `trusted_until` (RFC 3339) is `null` once the trusted
/// window has closed, `trust_ends_by` is the hard cap.
pub async fn sessions(db: &Db, data_dir: &Path, actor: &Actor) -> SkillResult<Value> {
    actor.require_admin("Website sessions are")?;
    let client = client(db).await?;
    let identity = hub::identity(db, data_dir).await?;
    let v = client
        .web_sessions(&identity)
        .await
        .map_err(|e| reword(e, "The websites don't know this PeckBoard yet."))?;
    let now = chrono::Utc::now().timestamp();
    let approvals = db.live_website_approvals(now).await?;
    let list: Vec<Value> = v
        .get("sessions")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| {
                    let mut out = pick(
                        s,
                        &[
                            "id",
                            "site",
                            "browser",
                            "created_at",
                            "last_seen_at",
                            "expires_at",
                        ],
                    );
                    let site = s["site"].as_str().unwrap_or_default();
                    let browser = s["browser"].as_str().unwrap_or_default();
                    let approval = approvals
                        .iter()
                        .find(|a| a.host.eq_ignore_ascii_case(site) && a.browser == browser);
                    add_trust(&mut out, approval, now);
                    out
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({ "sessions": list }))
}

/// End website session `id`.
pub async fn revoke(db: &Db, data_dir: &Path, actor: &Actor, id: &str) -> SkillResult<()> {
    actor.require_admin("Ending a website session")?;
    let id = session_id(id)?;
    let client = client(db).await?;
    let identity = hub::identity(db, data_dir).await?;
    // Stop trusting that sign-in's browser key before the hub is told.
    let list = client
        .web_sessions(&identity)
        .await
        .map_err(|e| reword(e, "That website session has already ended."))?;
    if let Some(s) = list["sessions"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["id"] == id))
    {
        let refused = approvals::revoke_matching(
            db,
            s["site"].as_str().unwrap_or_default(),
            s["browser"].as_str().unwrap_or_default(),
        )
        .await?;
        website::gate::send_results(data_dir, &refused);
        website::runtime(data_dir).mark_dirty();
    }
    client
        .revoke_web_session(&identity, id)
        .await
        .map_err(|e| reword(e, "That website session has already ended."))
}

/// End every website session of this install, on every site. Trust in every
/// approved browser key ends first, so it holds even if the hub is down.
pub async fn revoke_all(db: &Db, data_dir: &Path, actor: &Actor) -> SkillResult<()> {
    actor.require_admin("Ending website sessions")?;
    let refused = approvals::revoke_all(db).await?;
    website::gate::send_results(data_dir, &refused);
    website::runtime(data_dir).mark_dirty();
    let client = client(db).await?;
    let identity = hub::identity(db, data_dir).await?;
    client
        .revoke_all_web_sessions(&identity)
        .await
        .map_err(|e| reword(e, "There are no website sessions to end."))
}

// ── This install on the hub ──────────────────────────────────────────────

/// `plugin_settings` key (under [`collab::SETTINGS_ID`]) holding the last
/// successful registration: `{key_id, handle, registered_at}`.
const IDENTITY_KEY: &str = "web_identity";

async fn register_with(db: &Db, client: &HubClient, data_dir: &Path) -> SkillResult<Value> {
    let identity = hub::identity(db, data_dir).await?;
    let v = client.register(&identity).await.map_err(|e| {
        reword(
            e,
            "The PeckBoard websites couldn't register this PeckBoard.",
        )
    })?;
    let out = pick(&v, &["key_id", "handle", "registered_at", "banned"]);
    let record = pick(&out, &["key_id", "handle", "registered_at"]);
    db.set_plugin_setting(collab::SETTINGS_ID, IDENTITY_KEY, &record)
        .await?;
    // Registered: the live channel may connect now.
    website::runtime(data_dir).kick.notify_one();
    Ok(out)
}

/// Introduce this install to the hub (`POST /api/register`, idempotent) and
/// remember the answer for [`identity`]: `{key_id, handle, registered_at,
/// banned}`. Never called at boot or on a timer: only when an admin acts
/// (approving a sign-in, the Register button). Callers decide who may
/// trigger it.
pub async fn register(db: &Db, data_dir: &Path) -> SkillResult<Value> {
    let client = client(db).await?;
    register_with(db, &client, data_dir).await
}

/// [`register`] on an admin's request (the Register button).
pub async fn register_by(db: &Db, data_dir: &Path, actor: &Actor) -> SkillResult<Value> {
    actor.require_admin("Registering this PeckBoard with the websites")?;
    register(db, data_dir).await
}

/// The record of this install's last successful registration, if any. No
/// hub request: what decides whether this install may contact the hub for
/// anything it did not ask for.
pub(crate) async fn local_identity(db: &Db) -> SkillResult<Option<Value>> {
    Ok(db
        .list_plugin_settings(collab::SETTINGS_ID)
        .await?
        .get(IDENTITY_KEY)
        .filter(|v| {
            v.get("key_id")
                .and_then(Value::as_str)
                .is_some_and(|k| !k.is_empty())
        })
        .cloned())
}
/// Bring the saved registration record in line with what the hub just said
/// about this install (`key_id` and/or `handle`, from an approve or a handle
/// change), keeping `registered_at`. Does nothing when this install never
/// registered: only [`register`] creates the record.
pub(super) async fn refresh_local_identity(
    db: &Db,
    key_id: Option<&str>,
    handle: Option<&str>,
) -> SkillResult<()> {
    let Some(mut record) = local_identity(db).await? else {
        return Ok(());
    };
    let before = record.clone();
    for (k, v) in [("key_id", key_id), ("handle", handle)] {
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            record[k] = json!(v);
        }
    }
    if record != before {
        db.set_plugin_setting(collab::SETTINGS_ID, IDENTITY_KEY, &record)
            .await?;
    }
    Ok(())
}

/// `{registered, key_id?, handle?, registered_at?}` from the local record of
/// the last successful registration. No hub request.
pub async fn identity(db: &Db, actor: &Actor) -> SkillResult<Value> {
    actor.require_admin("This PeckBoard's website identity is")?;
    Ok(match local_identity(db).await? {
        Some(r) => json!({
            "registered": true,
            "key_id": r["key_id"],
            "handle": r["handle"],
            "registered_at": r["registered_at"],
        }),
        None => json!({ "registered": false }),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use axum::routing::{delete, get, post};
    use axum::{Json, Router};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use peckboard_relay::identity::verify_skills_request;
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::service::skills::{self, SourceInput};

    #[derive(Default)]
    struct Stub {
        nonces: Vec<String>,
        /// `METHOD path` of every request, signed or not.
        seen: Vec<String>,
        approved: bool,
        /// Live website sessions: `(id, site)`.
        sessions: Vec<(String, String)>,
        /// This install's handle on the hub, when changed from the default.
        handle: Option<String>,
    }
    type Shared = Arc<Mutex<Stub>>;

    async fn challenge(State(hub): State<Shared>) -> Json<Value> {
        let nonce = STANDARD.encode(rand::random::<[u8; 16]>());
        hub.lock().unwrap().nonces.push(nonce.clone());
        Json(json!({"nonce": nonce, "expires_in": 60, "pow_difficulty": 0}))
    }

    /// Every signed request: refused unless its `X-Peck-*` headers verify
    /// against a fresh nonce, like the hub.
    async fn web(
        State(hub): State<Shared>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> (StatusCode, Json<Value>) {
        let h = |k: &str| {
            headers
                .get(k)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string()
        };
        let mut st = hub.lock().unwrap();
        st.seen.push(format!("{method} {}", uri.path()));
        let fresh = st.nonces.iter().position(|n| *n == h("x-peck-nonce"));
        let verified = fresh.is_some() && {
            let key: [u8; 32] = STANDARD
                .decode(h("x-peck-key"))
                .unwrap_or_default()
                .try_into()
                .unwrap_or([0; 32]);
            let sig: [u8; 64] = STANDARD
                .decode(h("x-peck-signature"))
                .unwrap_or_default()
                .try_into()
                .unwrap_or([0; 64]);
            verify_skills_request(
                &key,
                method.as_str(),
                uri.path(),
                &h("x-peck-nonce"),
                &hex::encode(Sha256::digest(&body)),
                &sig,
            )
        };
        if !verified {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "bad signature", "code": "bad_signature"})),
            );
        }
        st.nonces.remove(fresh.unwrap());
        let gone = || {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "no such code", "code": "not_found"})),
            )
        };
        let path = uri.path().to_string();
        let handle = st.handle.clone().unwrap_or_else(|| "k-1a2b3c4d".into());
        match (method.as_str(), path.as_str()) {
            ("POST", "/api/register") => (
                StatusCode::OK,
                Json(json!({"key_id": "1a2b3c4d5e6f7a8b", "handle": handle,
                    "registered_at": "2026-11-30T09:00:00Z", "banned": false})),
            ),
            ("POST", "/api/handle") => {
                let asked: Value = serde_json::from_slice(&body).unwrap_or_default();
                let asked = asked["handle"].as_str().unwrap_or_default().to_string();
                st.handle = Some(asked.clone());
                (StatusCode::OK, Json(json!({ "handle": asked })))
            }
            ("GET", "/api/web/login/ABCD-1234") => (
                StatusCode::OK,
                Json(json!({"code": "ABCD-1234", "site": "skills.peckboard.com",
                    "browser": "Firefox on Linux", "started_at": "2026-11-30T10:00:00Z",
                    "expires_at": "2026-11-30T10:10:00Z"})),
            ),
            ("POST", "/api/web/login/ABCD-1234/approve") if st.approved => (
                StatusCode::CONFLICT,
                Json(json!({"error": "used", "code": "already_used"})),
            ),
            ("POST", "/api/web/login/ABCD-1234/approve") => {
                st.approved = true;
                // One sign-in, one session per site visited.
                st.sessions = vec![
                    ("ws1".into(), "skills.peckboard.com".into()),
                    ("ws2".into(), "assistant.peckboard.com".into()),
                    ("ws3".into(), "team.peckboard.com".into()),
                ];
                (
                    StatusCode::OK,
                    Json(json!({"expires_at": "2026-12-30T10:00:00Z",
                        "key_id": "1a2b3c4d5e6f7a8b", "handle": handle})),
                )
            }
            ("GET", "/api/web/sessions") => {
                let list: Vec<Value> = st
                    .sessions
                    .iter()
                    .map(|(id, site)| {
                        json!({"id": id, "site": site, "browser": "Firefox on Linux",
                            "created_at": "2026-11-30T10:00:00Z",
                            "last_seen_at": "2026-11-30T10:00:00Z",
                            "expires_at": "2026-12-30T10:00:00Z"})
                    })
                    .collect();
                (StatusCode::OK, Json(json!({ "sessions": list })))
            }
            ("DELETE", "/api/web/sessions") => {
                st.sessions.clear();
                (StatusCode::NO_CONTENT, Json(Value::Null))
            }
            ("DELETE", p) => {
                let id = p.trim_start_matches("/api/web/sessions/");
                let before = st.sessions.len();
                st.sessions.retain(|(i, _)| i != id);
                if st.sessions.len() == before {
                    gone()
                } else {
                    (StatusCode::NO_CONTENT, Json(Value::Null))
                }
            }
            _ => gone(),
        }
    }

    #[tokio::test]
    async fn sign_in_is_signed_and_a_bad_code_never_reaches_the_hub() {
        let hub: Shared = Arc::default();
        let app = Router::new()
            .route("/api/challenge", get(challenge))
            .route("/api/register", post(web))
            .route("/api/handle", post(web))
            .route("/api/web/login/{code}", get(web))
            .route("/api/web/login/{code}/approve", post(web))
            .route("/api/web/sessions", get(web).delete(web))
            .route("/api/web/sessions/{id}", delete(web))
            .with_state(hub.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let db = Db::in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let admin = Actor {
            user_id: Some("u1".into()),
            is_admin: true,
        };
        let _ = db.delete_skill_source(sources::PUBLIC_SOURCE_ID).await;
        skills::create_source(
            &db,
            &admin,
            SourceInput {
                kind: "public".into(),
                name: "stub hub".into(),
                url: format!("http://{addr}/index.json"),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        // A bad code is refused here, without a request.
        for typed in ["abc", "ABCD-12345", "ABCD_12!4", ""] {
            let e = lookup(&db, dir.path(), &admin, typed).await.unwrap_err();
            assert_eq!(e.status(), 400, "{typed}");
        }
        assert!(hub.lock().unwrap().seen.is_empty());

        // Not an admin: refused before the hub.
        let user = Actor {
            user_id: Some("u2".into()),
            is_admin: false,
        };
        let e = approve(&db, dir.path(), &user, "ABCD-1234", None)
            .await
            .unwrap_err();
        assert_eq!(e.status(), 403);
        assert_eq!(
            register_by(&db, dir.path(), &user)
                .await
                .unwrap_err()
                .status(),
            403
        );
        // Nothing registered yet, and asking costs no request.
        assert_eq!(identity(&db, &admin).await.unwrap()["registered"], false);

        // Lower case, no dash, stray space: the canonical code is asked for.
        let who = lookup(&db, dir.path(), &admin, " abcd1234 ").await.unwrap();
        assert_eq!(who["site"], "skills.peckboard.com");
        assert_eq!(who["browser"], "Firefox on Linux");
        // Unknown code: the plain words, with the hub's code.
        let e = lookup(&db, dir.path(), &admin, "ZZZZ-9999")
            .await
            .unwrap_err();
        assert_eq!(e.status(), 404);
        assert_eq!(e.body()["code"], "not_found");
        assert_eq!(e.body()["error"], CODE_GONE);

        // The first approve registers this install first, and remembers it.
        let ok = approve(&db, dir.path(), &admin, "ABCD-1234", None)
            .await
            .unwrap();
        assert_eq!(ok["expires_at"], "2026-12-30T10:00:00Z");
        assert_eq!(ok["handle"], "k-1a2b3c4d");
        let me = identity(&db, &admin).await.unwrap();
        assert_eq!(me["registered"], true);
        assert_eq!(me["key_id"], "1a2b3c4d5e6f7a8b");
        assert_eq!(me["registered_at"], "2026-11-30T09:00:00Z");
        // A second approve doesn't register again.
        let e = approve(&db, dir.path(), &admin, "ABCD-1234", None)
            .await
            .unwrap_err();
        assert_eq!(
            (e.status(), e.body()["code"].clone()),
            (409, json!("already_used"))
        );
        // The handle was changed on the hub some other way: the next approve
        // refreshes the saved record, keeping when it registered.
        {
            let mut st = hub.lock().unwrap();
            st.approved = false;
            st.handle = Some("renamed-box".into());
        }
        let ok = approve(&db, dir.path(), &admin, "ABCD-1234", None)
            .await
            .unwrap();
        assert_eq!(ok["handle"], "renamed-box");
        let me = identity(&db, &admin).await.unwrap();
        assert_eq!(me["handle"], "renamed-box");
        assert_eq!(me["registered_at"], "2026-11-30T09:00:00Z");
        // Changing the handle through this server refreshes it too.
        collab::set_handle(&db, dir.path(), &admin, "picked-name")
            .await
            .unwrap();
        let me = identity(&db, &admin).await.unwrap();
        assert_eq!(me["handle"], "picked-name");
        assert_eq!(me["key_id"], "1a2b3c4d5e6f7a8b");
        assert_eq!(me["registered_at"], "2026-11-30T09:00:00Z");
        // The Register button: idempotent on the hub.
        let reg = register_by(&db, dir.path(), &admin).await.unwrap();
        assert_eq!(reg["banned"], false);

        let list = sessions(&db, dir.path(), &admin).await.unwrap();
        assert_eq!(list["sessions"].as_array().unwrap().len(), 3);
        assert_eq!(list["sessions"][1]["site"], "assistant.peckboard.com");
        revoke(&db, dir.path(), &admin, "ws1").await.unwrap();
        let list = sessions(&db, dir.path(), &admin).await.unwrap();
        assert_eq!(list["sessions"].as_array().unwrap().len(), 2);
        let e = revoke(&db, dir.path(), &admin, "ws1").await.unwrap_err();
        assert_eq!(e.status(), 404);
        // End all: admin only, then every remaining session is gone.
        assert_eq!(
            revoke_all(&db, dir.path(), &user)
                .await
                .unwrap_err()
                .status(),
            403
        );
        revoke_all(&db, dir.path(), &admin).await.unwrap();
        let list = sessions(&db, dir.path(), &admin).await.unwrap();
        assert_eq!(list["sessions"].as_array().unwrap().len(), 0);

        // Every request verified (an unsigned one would have been a 401 →
        // a 502 here, failing the asserts above).
        let seen = hub.lock().unwrap().seen.clone();
        assert_eq!(
            seen,
            [
                "GET /api/web/login/ABCD-1234",
                "GET /api/web/login/ZZZZ-9999",
                "POST /api/register",
                "POST /api/web/login/ABCD-1234/approve",
                "POST /api/web/login/ABCD-1234/approve",
                "POST /api/web/login/ABCD-1234/approve",
                "POST /api/handle",
                "POST /api/register",
                "GET /api/web/sessions",
                // Ending one session reads it first (which key to distrust).
                "GET /api/web/sessions",
                "DELETE /api/web/sessions/ws1",
                "GET /api/web/sessions",
                "GET /api/web/sessions",
                "DELETE /api/web/sessions/ws1",
                "DELETE /api/web/sessions",
                "GET /api/web/sessions",
            ]
        );
    }

    #[test]
    fn a_session_shows_its_own_key_and_trust_window() {
        use crate::db::crud::WebsiteApproval;
        let now = 1_800_000_000;
        let mut a = WebsiteApproval {
            approval_id: "a".repeat(24),
            browser_alg: "es256".into(),
            browser_key: String::new(),
            fingerprint: "3F9A71C2".into(),
            host: "skills.example".into(),
            browser: "Firefox".into(),
            approved_by: "u".into(),
            approved_at: now - 3600,
            last_used: now - 60,
            expires_at: now + 30 * 24 * 3600,
            revoked_at: None,
        };
        let mut out = json!({});
        add_trust(&mut out, Some(&a), now);
        assert_eq!(out["browser_key_fingerprint"], "3F9A71C2");
        // Sliding 8 h from the last use, capped 12 h after the approval.
        assert_eq!(out["trusted_until"], rfc3339(now - 60 + 8 * 3600));
        assert_eq!(out["trust_ends_by"], rfc3339(now - 3600 + 12 * 3600));

        a.approved_at = now - 13 * 3600;
        add_trust(&mut out, Some(&a), now);
        assert!(out["trusted_until"].is_null(), "past the hard cap");

        add_trust(&mut out, None, now);
        assert!(out["browser_key_fingerprint"].is_null());
        assert!(out["trusted_until"].is_null());
    }
}

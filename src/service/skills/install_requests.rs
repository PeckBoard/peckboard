//! "Install to my PeckBoard" on the hosted sites (skills / assistant
//! `.peckboard.com`). The site cannot reach this server, so the hub queues a
//! request for this install's key; this server fetches its pending requests
//! with signed calls ([`HubClient`]), shows them under Settings → Marketplace → Requests,
//! and an admin installs or declines each one **here**. The outcome is
//! reported back with another signed call. Contract in
//! `peckboard-skills-hub/API.md` → "Install Requests".
//!
//! What a request may decide is only *which* item: a kind and a name, both
//! validated before use. The text, the version installed and the source all
//! come from this server's own public source, never from the request.
//!
//! Only an install that is registered with the hub
//! ([`web_login::local_identity`]) ever asks: one that never used the sites
//! makes no request at all. The last pending list is kept in the hub
//! client's key-value state (`core.skills-hub` → `install_requests`): it is
//! how a request is known to be new (WS event + web push), and what the
//! Settings badge reads without a hub request.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::format::{self, DepKind, Kind};
use super::hub;
use super::{
    Actor, SkillError, SkillResult, bad, bundles, collab, fetch_remote, missing, presets,
    remote_index, web_login,
};
use crate::db::Db;
use crate::service::push::{PushMessage, PushService};
use crate::service::website;
use crate::state::AppState;
use crate::ws::broadcaster::{Broadcaster, WsEvent};
/// `plugin_settings` key (under [`collab::SETTINGS_ID`]) holding the last
/// pending list seen.
const CACHE_KEY: &str = "install_requests";
/// WS event: `{pending, new}` counts (global; no names).
pub const EVENT: &str = "hub-web-install-requests";
/// Longest site / browser / time label kept from the hub.
const MAX_LABEL: usize = 120;

const GONE: &str = "This request is no longer waiting: it was cancelled on the website, already \
                    answered, or it expired.";
const NOT_SIGNED_IN: &str = "This PeckBoard has not signed in to the PeckBoard websites, so \
                             there are no requests from them.";

/// One pending request, as checked here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstallRequest {
    pub id: String,
    /// `skill` or `assistant`.
    pub kind: String,
    pub name: String,
    /// The version listed when the visitor pressed Install.
    pub version: String,
    pub site: String,
    pub browser: String,
    pub created_at: String,
    /// An assistant's title, when it brings parts along.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What comes with an assistant, resolved for this server when the
    /// request was first seen: `{kind, name, title, version, state, note}`,
    /// the assistant first. `[]` = looked, it brings nothing; absent = not
    /// looked up (yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<Value>>,
}

impl InstallRequest {
    fn kind(&self) -> Kind {
        match self.kind.as_str() {
            "assistant" => Kind::Assistant,
            "memory" => Kind::Memory,
            _ => Kind::Skill,
        }
    }
}

fn valid_id(id: &str) -> bool {
    id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn label(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL)
        .collect()
}

/// A hub entry → a request, or `None` when anything in it is malformed (an
/// unknown kind, a name or version that isn't one). Dropped, not shown.
fn checked(v: &Value) -> Option<InstallRequest> {
    let id = v.get("id")?.as_str()?;
    let kind = v.get("kind")?.as_str()?;
    let name = v.get("name")?.as_str()?;
    let version = v.get("version")?.as_str()?;
    let ok = valid_id(id)
        && matches!(kind, "skill" | "assistant" | "memory")
        && format::valid_name(name)
        && semver::Version::parse(version).is_ok();
    ok.then(|| InstallRequest {
        id: id.to_ascii_lowercase(),
        kind: kind.to_string(),
        name: name.to_string(),
        version: version.to_string(),
        site: label(v, "site"),
        browser: label(v, "browser"),
        created_at: label(v, "created_at"),
        title: None,
        parts: None,
    })
}

async fn cached_list(db: &Db) -> SkillResult<Vec<InstallRequest>> {
    Ok(db
        .list_plugin_settings(collab::SETTINGS_ID)
        .await?
        .get(CACHE_KEY)
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default())
}

async fn store(db: &Db, list: &[InstallRequest]) -> SkillResult<()> {
    db.set_plugin_setting(collab::SETTINGS_ID, CACHE_KEY, &json!(list))
        .await?;
    Ok(())
}

fn announce(broadcaster: Option<&Broadcaster>, pending: usize, new: usize) {
    if let Some(b) = broadcaster {
        b.broadcast(WsEvent {
            event_type: EVENT.into(),
            session_id: String::new(),
            data: json!({ "pending": pending, "new": new }),
        });
    }
}

/// The pending requests on the hub, or `None` when this install is not
/// registered (then nothing is asked).
async fn fetch(db: &Db, data_dir: &Path) -> SkillResult<Option<Vec<InstallRequest>>> {
    if web_login::local_identity(db).await?.is_none() {
        return Ok(None);
    }
    let client = web_login::client(db).await?;
    let identity = hub::identity(db, data_dir).await?;
    let v = client
        .install_requests(&identity)
        .await
        .map_err(|e| web_login::reword(e, "The websites don't know this PeckBoard yet."))?;
    let list = v
        .get("requests")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(checked).collect())
        .unwrap_or_default();
    Ok(Some(list))
}

/// The parts of `plan` as the Requests inbox lists them, the assistant
/// first.
fn request_parts(plan: &bundles::BundlePlan) -> Vec<Value> {
    let mut out = vec![json!({
        "kind": "assistant", "name": plan.name, "title": plan.title,
        "version": plan.version, "state": "new",
    })];
    for p in &plan.parts {
        let (state, note) = match p.status {
            "new" if p.kind == DepKind::Memory => (
                "install",
                Some(format!("{} notes", p.notes.as_ref().map_or(0, Vec::len))),
            ),
            "new" => ("install", None),
            "installed" => match &p.installed_via {
                Some(via) => (
                    "via_team",
                    Some(format!("you already have it through {via}")),
                ),
                None => ("installed", None),
            },
            "differs" => (
                "differs",
                Some(format!(
                    "you have v{}",
                    p.installed_version.as_deref().unwrap_or("?")
                )),
            ),
            _ => (
                "excluded",
                Some(format!(
                    "Not included · {}",
                    p.note.as_deref().unwrap_or(format::NOT_INCLUDED_TEAM_ONLY)
                )),
            ),
        };
        out.push(json!({
            "kind": p.kind, "name": p.name, "version": p.version,
            "state": state, "note": note,
        }));
    }
    out
}

/// Look up what assistant request `r` brings. A failed look-up leaves it
/// unset, to be tried again at the next check.
async fn describe_bundle(db: &Db, data_dir: &Path, r: &mut InstallRequest) {
    let plan = async {
        let source = collab::public_source(db).await?;
        bundles::plan(db, data_dir, Some(&source.id), &r.name, Some(&r.version)).await
    };
    match plan.await {
        Ok(plan) if plan.parts.is_empty() => r.parts = Some(Vec::new()),
        Ok(plan) => {
            r.title = Some(plan.title.clone());
            r.parts = Some(request_parts(&plan));
        }
        Err(e) => tracing::debug!("website install request {}: {e}", r.id),
    }
}

/// Ask the hub for the pending requests; remember them, broadcast the counts
/// and announce the ones not seen before (web push). `{registered, requests,
/// new}`. Not registered → `{registered: false, requests: []}` and no request
/// is made.
pub async fn check(
    db: &Db,
    data_dir: &Path,
    broadcaster: Option<&Broadcaster>,
    push: Option<&PushService>,
) -> SkillResult<Value> {
    let Some(mut list) = fetch(db, data_dir).await? else {
        return Ok(json!({ "registered": false, "requests": [], "new": 0 }));
    };
    let seen = cached_list(db).await?;
    // What each assistant brings is looked up once, when first seen.
    for r in &mut list {
        if let Some(known) = seen.iter().find(|s| s.id == r.id && s.parts.is_some()) {
            r.title = known.title.clone();
            r.parts = known.parts.clone();
        } else if r.kind() == Kind::Assistant {
            describe_bundle(db, data_dir, r).await;
        }
    }
    let new: Vec<&InstallRequest> = list
        .iter()
        .filter(|r| !seen.iter().any(|s| s.id == r.id))
        .collect();
    // Tell open tabs only when the list changed: the poller runs every few
    // minutes and an unchanged list needs no re-read.
    if list != seen {
        store(db, &list).await?;
        announce(broadcaster, list.len(), new.len());
    }
    if !new.is_empty()
        && let Some(push) = push
        && !crate::service::push::delivery_suppressed()
    {
        let body = match new.as_slice() {
            [r] => format!(
                "{} asks to install the {} {}. Confirm it in Settings → Marketplace → \
                 Requests.",
                if r.site.is_empty() {
                    "A PeckBoard website"
                } else {
                    r.site.as_str()
                },
                noun(r.kind()),
                r.name
            ),
            many => format!(
                "{} install requests from the PeckBoard websites. Confirm them in Settings → \
                 Marketplace → Requests.",
                many.len()
            ),
        };
        let msg = PushMessage {
            title: "Install request".into(),
            body,
            url: "/settings/requests".into(),
            tag: "peckboard-hub-web-install".into(),
        };
        push.send_to_all(db, &crate::service::push::http_client(), &msg, 24 * 60 * 60)
            .await;
    }
    Ok(json!({ "registered": true, "requests": list, "new": new.len() }))
}

fn noun(kind: Kind) -> &'static str {
    match kind {
        Kind::Skill => "skill",
        Kind::Assistant => "assistant preset",
        Kind::Memory => "memory item",
    }
}

/// `GET /api/hub-web/install-requests`: [`check`] (`cached` → the list
/// remembered from the last check, without a hub request).
pub async fn list(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    cached: bool,
    broadcaster: Option<&Broadcaster>,
    push: Option<&PushService>,
) -> SkillResult<Value> {
    actor.require_admin("Website install requests are")?;
    if cached {
        let registered = web_login::local_identity(db).await?.is_some();
        let requests = if registered {
            cached_list(db).await?
        } else {
            Vec::new()
        };
        return Ok(json!({ "registered": registered, "requests": requests }));
    }
    check(db, data_dir, broadcaster, push).await
}

/// The pending request `id`, read fresh from the hub: a request cancelled
/// on the website a moment ago is not acted on.
async fn pending_one(db: &Db, data_dir: &Path, id: &str) -> SkillResult<InstallRequest> {
    if !valid_id(id) {
        return Err(bad(format!("'{id}' is not an install request id")));
    }
    let list = fetch(db, data_dir)
        .await?
        .ok_or_else(|| bad(NOT_SIGNED_IN))?;
    list.into_iter()
        .find(|r| r.id.eq_ignore_ascii_case(id))
        .ok_or_else(|| missing(GONE))
}

/// `"x" is no longer on Peckboard Public` instead of the catalog's wording.
fn not_listed(r: &InstallRequest, source: &str) -> SkillError {
    missing(format!(
        "The {} '{}' is no longer on {source}, so it can't be installed. You can decline the \
         request.",
        noun(r.kind()),
        r.name
    ))
}

/// What the request would install, read from this server's own public
/// source so it can be read first: `{request, version, title, description,
/// text, assistant_name, tags, source_name, installed}`. `text` is a skill's
/// instructions or a preset's job. `version` is the one asked for while it
/// is still listed, else the newest.
pub async fn read(db: &Db, data_dir: &Path, actor: &Actor, id: &str) -> SkillResult<Value> {
    actor.require_admin("Website install requests are")?;
    let r = pending_one(db, data_dir, id).await?;
    let kind = r.kind();
    let source = collab::public_source(db).await?;
    let index = remote_index(db, data_dir, &source, kind).await?;
    let entry = index
        .skills
        .iter()
        .find(|s| s.name == r.name)
        .ok_or_else(|| not_listed(&r, &source.name))?;
    let version = if entry.versions.contains(&r.version) {
        r.version.clone()
    } else {
        entry
            .latest_version()
            .ok_or_else(|| not_listed(&r, &source.name))?
    };
    let doc = fetch_remote(db, data_dir, &source, kind, &r.name, &version).await?;
    let installed = db
        .find_skill(Some(&source.id), &r.name)
        .await?
        .is_some_and(|row| super::row_kind(&row) == kind);
    let (title, text, assistant_name) = match kind {
        Kind::Skill | Kind::Memory => (r.name.clone(), doc.body.clone(), String::new()),
        Kind::Assistant => {
            let body = format::parse_preset_body(&doc.body);
            let title = body.title.trim();
            (
                if title.is_empty() {
                    r.name.clone()
                } else {
                    title.to_string()
                },
                body.job.trim().to_string(),
                body.assistant_name.trim().to_string(),
            )
        }
    };
    // What comes with an assistant, resolved for this server.
    let bundle = match kind {
        Kind::Assistant => bundles::plan(db, data_dir, Some(&source.id), &r.name, Some(&version))
            .await
            .ok()
            .filter(|p| !p.parts.is_empty()),
        Kind::Skill | Kind::Memory => None,
    };
    Ok(json!({
        "request": r,
        "version": version,
        "title": title,
        "description": doc.description,
        "text": text,
        "assistant_name": assistant_name,
        "tags": doc.tags,
        "source_name": source.name,
        "installed": installed,
        "bundle": bundle,
    }))
}

/// Report `result` for request `id` to the hub.
async fn report(db: &Db, data_dir: &Path, id: &str, result: &str) -> SkillResult<()> {
    let client = web_login::client(db).await?;
    let identity = hub::identity(db, data_dir).await?;
    client
        .resolve_install_request(&identity, id, result)
        .await
        .map_err(|e| web_login::reword(e, GONE))
}

/// Forget `id` locally and tell open tabs.
async fn forget(db: &Db, id: &str, broadcaster: Option<&Broadcaster>) -> SkillResult<()> {
    let mut list = cached_list(db).await?;
    list.retain(|r| !r.id.eq_ignore_ascii_case(id));
    store(db, &list).await?;
    announce(broadcaster, list.len(), 0);
    Ok(())
}

/// What the admin chose on the confirmation of a bundle.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BundleAnswers {
    /// Skill name → `keep` or `take`, for versions that differ.
    #[serde(default)]
    pub choices: HashMap<String, String>,
    #[serde(default)]
    pub assistant_name: Option<String>,
    /// A memory item: the assistant whose notes it joins.
    #[serde(default)]
    pub assistant_id: Option<String>,
}

/// [`install`] for any request, with the app at hand: an assistant that
/// brings skills or memory is installed as a bundle (a new assistant with
/// all of it), everything else as before.
pub async fn install_with_parts(
    state: &Arc<AppState>,
    actor: &Actor,
    id: &str,
    answers: BundleAnswers,
) -> SkillResult<Value> {
    actor.require_admin("Installing from a website request")?;
    let db = &state.db;
    let data_dir = state.config.data_dir.as_path();
    let r = pending_one(db, data_dir, id).await?;
    if r.kind() == Kind::Assistant {
        let source = collab::public_source(db).await?;
        let plan = bundles::plan(db, data_dir, Some(&source.id), &r.name, Some(&r.version))
            .await
            .map_err(|e| match e {
                SkillError::NotFound(_) => not_listed(&r, &source.name),
                other => other,
            })?;
        if !plan.parts.is_empty() {
            let out = bundles::install(
                state,
                actor,
                bundles::InstallInput {
                    source_id: Some(source.id.clone()),
                    name: r.name.clone(),
                    version: Some(plan.version.clone()),
                    assistant_name: answers.assistant_name,
                    choices: answers.choices,
                },
                true,
            )
            .await?;
            let reported = match report(db, data_dir, &r.id, "installed").await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("website install request {}: reporting failed: {e}", r.id);
                    false
                }
            };
            if reported {
                forget(db, &r.id, Some(&state.broadcaster)).await?;
            }
            return Ok(json!({
                "kind": r.kind,
                "name": r.name,
                "item_id": out["assistant_id"],
                "title": out["assistant_name"],
                "version": out["version"],
                "reported": reported,
                "bundle": out,
            }));
        }
    }
    // A memory item: installed into the gallery, then its notes go to the
    // assistant the admin picked on the confirmation (if any).
    if r.kind() == Kind::Memory
        && let Some(aid) = answers
            .assistant_id
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
    {
        // Checked first, so a stale pick installs nothing.
        let assistant = crate::service::assistants::resolve(db, Some(aid))
            .await?
            .ok_or_else(|| {
                bad("That assistant no longer exists or has no conversation yet. Pick another.")
            })?;
        let mut out = install(db, data_dir, actor, id, Some(&state.broadcaster)).await?;
        let item_id = out["item_id"].as_str().unwrap_or_default().to_string();
        match super::memory_items::install_into(db, &item_id, &assistant).await {
            Ok(res) => {
                website::runtime(data_dir).mark_dirty();
                out["memory"] = json!({
                    "assistant_id": assistant.assistant().id,
                    "assistant_name": assistant.assistant().name,
                    "added": res.added,
                    "skipped": res.skipped,
                });
            }
            Err(e) => {
                out["warning"] = json!(format!(
                    "It was installed, but its notes were not added to {}: {e}",
                    assistant.assistant().name
                ));
            }
        }
        return Ok(out);
    }
    install(db, data_dir, actor, id, Some(&state.broadcaster)).await
}

/// Install what request `id` asks for, from this server's public source
/// (following its newest version), then report `installed`. A failure
/// leaves the request pending, unless the item turns out to be installed
/// already. `{kind, name, item_id, title, version, reported}`; `reported`
/// is false when the website could not be told (the item is installed
/// either way, and the request will show again until it is told).
pub async fn install(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    id: &str,
    broadcaster: Option<&Broadcaster>,
) -> SkillResult<Value> {
    actor.require_admin("Installing from a website request")?;
    let r = pending_one(db, data_dir, id).await?;
    let kind = r.kind();
    let source = collab::public_source(db).await?;
    let done = match kind {
        // A memory item from a website request is installed like a skill
        // (kept in the gallery); which assistant gets its notes is picked in
        // the Assistant dialog.
        Kind::Skill | Kind::Memory => {
            super::subscribe(db, data_dir, actor, kind, &source.id, &r.name, None)
                .await
                .map(|v| (v.id.unwrap_or_default(), r.name.clone(), v.version))
        }
        Kind::Assistant => presets::add(db, data_dir, actor, &source.id, &r.name)
            .await
            .map(|p| (p.id, p.title, p.version.unwrap_or_default())),
    };
    let (item_id, title, version) = match done {
        Ok(d) => d,
        Err(e) => match db.find_skill(Some(&source.id), &r.name).await? {
            // Already here (installing again only failed to refresh it).
            Some(row) if super::row_kind(&row) == kind => (row.id, r.name.clone(), row.version),
            _ => {
                return Err(match e {
                    SkillError::NotFound(_) => not_listed(&r, &source.name),
                    SkillError::Conflict(m) => SkillError::Conflict(format!(
                        "It can't be installed: {m}. You can decline the request."
                    )),
                    other => other,
                });
            }
        },
    };
    // The dashboard can show the local install while the hub is being told.
    website::runtime(data_dir).mark_dirty();
    let reported = match report(db, data_dir, &r.id, "installed").await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("website install request {}: reporting failed: {e}", r.id);
            false
        }
    };
    if reported {
        forget(db, &r.id, broadcaster).await?;
    }
    if let Some(b) = broadcaster {
        b.broadcast(WsEvent {
            event_type: crate::service::website::SKILLS_CHANGED_EVENT.into(),
            session_id: String::new(),
            data: json!({}),
        });
    }
    Ok(json!({
        "kind": r.kind,
        "name": r.name,
        "item_id": item_id,
        "title": title,
        "version": version,
        "reported": reported,
    }))
}

/// Decline request `id`: the website is told, nothing is installed.
pub async fn decline(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    id: &str,
    broadcaster: Option<&Broadcaster>,
) -> SkillResult<()> {
    actor.require_admin("Declining a website request")?;
    if !valid_id(id) {
        return Err(bad(format!("'{id}' is not an install request id")));
    }
    if web_login::local_identity(db).await?.is_none() {
        return Err(bad(NOT_SIGNED_IN));
    }
    let id = id.to_ascii_lowercase();
    report(db, data_dir, &id, "declined").await?;
    forget(db, &id, broadcaster).await
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use peckboard_relay::identity::verify_skills_request;
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::service::skills::{self, SourceInput, sources};

    const SKILL_REQ: &str = "aaaaaaaaaaaaaaaaaaaaaaa1";
    const PRESET_REQ: &str = "aaaaaaaaaaaaaaaaaaaaaaa2";
    const DECLINE_REQ: &str = "aaaaaaaaaaaaaaaaaaaaaaa3";
    const GONE_REQ: &str = "aaaaaaaaaaaaaaaaaaaaaaa4";

    #[derive(Default)]
    struct Stub {
        nonces: Vec<String>,
        fail_report: bool,
        /// `METHOD path` of every signed-route request.
        seen: Vec<String>,
        pending: Vec<Value>,
        /// `(id, result)` reported.
        results: Vec<(String, String)>,
    }
    type Shared = Arc<Mutex<Stub>>;

    fn req(id: &str, kind: &str, name: &str) -> Value {
        json!({"id": id, "kind": kind, "name": name, "version": "1.0.0",
            "site": "skills.peckboard.com", "browser": "Firefox on Linux",
            "created_at": "2026-12-01T10:00:00Z"})
    }

    #[test]
    fn a_memory_request_is_kept_as_a_memory_item() {
        let r = checked(&req("aaaaaaaaaaaaaaaaaaaaaaa5", "memory", "house-rules")).unwrap();
        assert_eq!(r.kind(), Kind::Memory);
        assert!(checked(&req("aaaaaaaaaaaaaaaaaaaaaaa6", "plugin", "x")).is_none());
    }
    fn skill_md() -> String {
        "---\nname: tidy-commits\ndescription: Keep commits small\nversion: 1.0.0\ntags: []\n\
         groups: []\n---\nWrite one change per commit.\n"
            .into()
    }

    fn preset_md() -> String {
        "---\nname: release-manager\ndescription: Keeps releases moving\nversion: 1.0.0\n\
         tags: []\ngroups: []\nkind: assistant\n---\n---\ntitle: Release Manager\n\
         assistant_name: Rel\ncolor: \"#10b981\"\n---\nYou look after releases.\n"
            .into()
    }

    async fn challenge(State(hub): State<Shared>) -> Json<Value> {
        let nonce = STANDARD.encode(rand::random::<[u8; 16]>());
        hub.lock().unwrap().nonces.push(nonce.clone());
        Json(json!({"nonce": nonce, "expires_in": 60, "pow_difficulty": 0}))
    }

    async fn skills_index() -> Json<Value> {
        Json(json!({"schema": 1, "skills": [{"name": "tidy-commits",
            "description": "Keep commits small", "versions": ["1.0.0"], "latest": "1.0.0"}],
            "groups": []}))
    }

    async fn presets_index() -> Json<Value> {
        Json(json!({"schema": 1, "skills": [{"name": "release-manager",
            "description": "Keeps releases moving", "versions": ["1.0.0"], "latest": "1.0.0",
            "title": "Release Manager"}], "groups": []}))
    }

    /// Every signed request: refused unless its `X-Peck-*` headers verify
    /// against a fresh nonce, like the hub.
    async fn signed(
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
        let path = uri.path().to_string();
        if path == "/api/register" {
            return (
                StatusCode::OK,
                Json(json!({"key_id": "1a2b3c4d5e6f7a8b", "handle": "k-1a2b3c4d",
                    "registered_at": "2026-11-30T09:00:00Z", "banned": false})),
            );
        }
        if path == "/api/web/install-requests" {
            return (
                StatusCode::OK,
                Json(json!({ "requests": st.pending.clone() })),
            );
        }
        if st.fail_report {
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
        }
        let id = path
            .trim_start_matches("/api/web/install-requests/")
            .trim_end_matches("/result")
            .to_string();
        let result = serde_json::from_slice::<Value>(&body).unwrap_or_default()["result"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let before = st.pending.len();
        st.pending.retain(|r| r["id"] != id.as_str());
        if st.pending.len() == before {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "no such request", "code": "not_found"})),
            );
        }
        st.results.push((id, result));
        (StatusCode::NO_CONTENT, Json(Value::Null))
    }

    #[tokio::test]
    async fn requests_are_read_installed_and_declined_only_when_registered() {
        let hub: Shared = Arc::default();
        let app = Router::new()
            .route("/index.json", get(skills_index))
            .route("/assistants/index.json", get(presets_index))
            .route(
                "/skills/tidy-commits/1.0.0/SKILL.md",
                get(|| async { skill_md() }),
            )
            .route(
                "/assistants/release-manager/1.0.0/ASSISTANT.md",
                get(|| async { preset_md() }),
            )
            .route("/api/challenge", get(challenge))
            .route("/api/register", post(signed))
            .route("/api/web/install-requests", get(signed))
            .route("/api/web/install-requests/{id}/result", post(signed))
            .with_state(hub.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        let db = state.db.clone();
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
        hub.lock().unwrap().pending = vec![
            req(SKILL_REQ, "skill", "tidy-commits"),
            req(PRESET_REQ, "assistant", "release-manager"),
            req(DECLINE_REQ, "skill", "tidy-commits"),
            req(GONE_REQ, "skill", "no-such-skill"),
            // Malformed entries are dropped, never shown or acted on.
            req("aaaaaaaaaaaaaaaaaaaaaaa5", "plugin", "tidy-commits"),
            req("aaaaaaaaaaaaaaaaaaaaaaa6", "skill", "../etc"),
            req("not-an-id", "skill", "tidy-commits"),
        ];

        // Not registered: nothing is asked, ever.
        let out = check(&db, dir.path(), None, None).await.unwrap();
        assert_eq!(out["registered"], false);
        let out = list(&db, dir.path(), &admin, false, None, None)
            .await
            .unwrap();
        assert_eq!(out["requests"].as_array().unwrap().len(), 0);
        assert_eq!(
            read(&db, dir.path(), &admin, SKILL_REQ)
                .await
                .unwrap_err()
                .status(),
            400
        );
        assert_eq!(
            decline(&db, dir.path(), &admin, DECLINE_REQ, None)
                .await
                .unwrap_err()
                .status(),
            400
        );
        assert!(hub.lock().unwrap().seen.is_empty());

        // Not an admin: refused before the hub.
        let user = Actor {
            user_id: Some("u2".into()),
            is_admin: false,
        };
        assert_eq!(
            list(&db, dir.path(), &user, true, None, None)
                .await
                .unwrap_err()
                .status(),
            403
        );

        web_login::register(&db, dir.path()).await.unwrap();

        // Registered: the well-formed pending ones, remembered for the badge.
        let out = list(&db, dir.path(), &admin, false, None, None)
            .await
            .unwrap();
        let ids: Vec<&str> = out["requests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, [SKILL_REQ, PRESET_REQ, DECLINE_REQ, GONE_REQ]);
        assert_eq!(out["new"], 4);
        let again = check(&db, dir.path(), None, None).await.unwrap();
        assert_eq!(again["new"], 0);
        let cached = list(&db, dir.path(), &admin, true, None, None)
            .await
            .unwrap();
        assert_eq!(cached["requests"].as_array().unwrap().len(), 4);

        // Read it first: the text comes from this server's public source.
        let doc = read(&db, dir.path(), &admin, SKILL_REQ).await.unwrap();
        assert!(
            doc["text"]
                .as_str()
                .unwrap()
                .contains("Write one change per commit."),
            "{doc}"
        );
        assert_eq!(doc["description"], "Keep commits small");
        assert_eq!(doc["installed"], false);
        let doc = read(&db, dir.path(), &admin, PRESET_REQ).await.unwrap();
        assert_eq!(doc["title"], "Release Manager");
        assert_eq!(doc["text"], "You look after releases.");
        assert_eq!(doc["assistant_name"], "Rel");

        // An unknown item: a plain error, and the request stays pending.
        let e = install(&db, dir.path(), &admin, GONE_REQ, None)
            .await
            .unwrap_err();
        assert_eq!(e.status(), 404);
        assert!(e.to_string().contains("no longer on stub hub"), "{e}");
        assert!(
            hub.lock()
                .unwrap()
                .pending
                .iter()
                .any(|r| r["id"] == GONE_REQ)
        );

        let runtime = website::runtime(dir.path());
        let mut changes = runtime.changes();
        runtime.mark_dirty();
        changes.mark_unchanged();
        let before = website::snapshot::build(&state).await.unwrap();
        assert!(!before.items.iter().any(|i| i.name == "tidy-commits"));

        // Confirmation runs after the registry's earlier dirty signal was consumed.
        // The local write must wake the dashboard even if the result cannot be reported.
        hub.lock().unwrap().fail_report = true;
        let out = crate::service::mcp_server::apply_hub_action(
            state.clone(),
            "u1",
            json!({"tool": "skills_hub", "action": "accept_request",
                "params": {"request": SKILL_REQ}}),
        )
        .await
        .unwrap();
        assert_eq!(out["reported"], false);
        assert!(changes.has_changed().unwrap());
        let after = website::snapshot::build(&state).await.unwrap();
        assert!(after.items.iter().any(|i| {
            i.kind == Kind::Skill && i.name == "tidy-commits" && i.version == "1.0.0"
        }));
        hub.lock().unwrap().fail_report = false;

        // Retry the report, then install a preset.
        let out = install(&db, dir.path(), &admin, SKILL_REQ, None)
            .await
            .unwrap();
        assert_eq!(out["reported"], true);
        let skills = skills::list(&db, Kind::Skill, None, None, None)
            .await
            .unwrap();
        assert!(skills.iter().any(|s| s.name == "tidy-commits"));
        let out = install(&db, dir.path(), &admin, PRESET_REQ, None)
            .await
            .unwrap();
        assert_eq!(out["title"], "Release Manager");
        let mine = presets::installed(&db).await.unwrap();
        assert!(
            mine.iter()
                .any(|p| p.slug.as_deref() == Some("release-manager"))
        );
        // A preset never shows up as a skill.
        let skills = skills::list(&db, Kind::Skill, None, None, None)
            .await
            .unwrap();
        assert!(!skills.iter().any(|s| s.name == "release-manager"));

        // Decline: reported, nothing installed.
        decline(&db, dir.path(), &admin, DECLINE_REQ, None)
            .await
            .unwrap();
        // Answered already: the plain words.
        let e = decline(&db, dir.path(), &admin, DECLINE_REQ, None)
            .await
            .unwrap_err();
        assert_eq!(e.status(), 404);
        assert_eq!(e.body()["error"], GONE);

        let st = hub.lock().unwrap();
        assert_eq!(
            st.results,
            [
                (SKILL_REQ.to_string(), "installed".to_string()),
                (PRESET_REQ.to_string(), "installed".to_string()),
                (DECLINE_REQ.to_string(), "declined".to_string()),
            ]
        );
        let left: Vec<&Value> = st.pending.iter().map(|r| &r["id"]).collect();
        assert!(left.contains(&&json!(GONE_REQ)));
        drop(st);
        let cached = list(&db, dir.path(), &admin, true, None, None)
            .await
            .unwrap();
        let ids: Vec<&str> = cached["requests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, [GONE_REQ]);
    }
}

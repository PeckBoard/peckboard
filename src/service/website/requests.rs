//! Everything waiting for an admin, in one list: install requests, team
//! join requests, sign-ins started with this server's name and website
//! actions held for a confirmation. Sent as `marketplace-requests` whenever
//! it changes, and read by `GET /api/hub-web/requests`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use super::{REQUESTS_EVENT, TEAM_CHANGED_EVENT, gate, runtime};
use crate::service::skills::{Actor, install_requests};
use crate::service::teams;
use crate::state::AppState;

/// The list is also re-read this often, for changes made elsewhere (the
/// install-request routes and pollers).
const RECHECK: Duration = Duration::from_secs(10);
/// Most pending sign-ins remembered.
const MAX_LOGINS: usize = 10;

/// A sign-in a browser started naming this server. It carries no code: the
/// user still types the code their own browser shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PendingLogin {
    pub site: String,
    pub browser: String,
    pub expires_at: String,
}

fn still_open(l: &PendingLogin) -> bool {
    chrono::DateTime::parse_from_rfc3339(&l.expires_at)
        .is_ok_and(|t| t.with_timezone(&chrono::Utc) > chrono::Utc::now())
}

/// Remember a `login_pending` push.
pub fn add_login(state: &AppState, login: PendingLogin) {
    let rt = runtime(&state.config.data_dir);
    {
        let mut logins = rt.pending_logins.lock().unwrap_or_else(|e| e.into_inner());
        logins.retain(|l| still_open(l) && l != &login);
        logins.push(login);
        let extra = logins.len().saturating_sub(MAX_LOGINS);
        logins.drain(..extra);
    }
    rt.mark_dirty();
}

#[derive(Default)]
pub(crate) struct JoinCache {
    pub(crate) items: Vec<Value>,
    revision: u64,
}
/// Read the open join requests of every team this server manages. A team
/// that can't be read keeps what it had. Tells open pages when the list
/// changed. Call it after anything that answers a request (here or on the
/// website): the dashboard's request list is built from this one.
pub async fn refresh_joins(state: &AppState) {
    let rt = runtime(&state.config.data_dir);
    let (revision, before) = {
        let cache = rt.joins.lock().unwrap_or_else(|e| e.into_inner());
        (cache.revision, cache.items.clone())
    };
    let rows = match state.db.list_teams().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::debug!("website requests: teams: {e:#}");
            return;
        }
    };
    let mut joins: Vec<Value> = Vec::new();
    for row in rows
        .iter()
        .filter(|r| r.state == "member" && matches!(r.role.as_deref(), Some("owner" | "admin")))
    {
        match teams::list_requests(&state.db, &state.config.data_dir, &row.id).await {
            Ok(list) => {
                for r in list["requests"].as_array().into_iter().flatten() {
                    joins.push(json!({
                        "type": "join",
                        "team_id": row.id,
                        "team_name": row.name,
                        "request_id": r["request_id"],
                        "source": r["source"],
                        "label": r["label"],
                        "code": r["code"],
                        "genuine": r["genuine"],
                        "can_approve": r["can_approve"],
                        "created_at": r["created_at"],
                    }));
                }
            }
            Err(e) => {
                tracing::debug!("website requests: team {}: {}", row.id, e.message);
                joins.extend(
                    before
                        .iter()
                        .filter(|j| j["team_id"] == row.id.as_str())
                        .cloned(),
                );
            }
        }
    }
    {
        let mut cache = rt.joins.lock().unwrap_or_else(|e| e.into_inner());
        // A concurrent refresh or answer may already have changed these rows.
        if cache.revision != revision || joins == before {
            return;
        }
        cache.items = joins;
        cache.revision = cache.revision.wrapping_add(1);
    }
    super::to_admins(state, TEAM_CHANGED_EVENT, json!({})).await;
}

/// Apply a successful answer before the caller wakes the dashboard.
/// A refresh already in flight cannot put the answered row back.
pub(crate) fn join_answered(data_dir: &Path, team_id: &str, request_id: &str) {
    let rt = runtime(data_dir);
    let mut cache = rt.joins.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .items
        .retain(|j| j["team_id"] != team_id || j["request_id"] != request_id);
    cache.revision = cache.revision.wrapping_add(1);
}

/// `{items: [...]}`; each item has a `type`: `sign_in`, `install`, `join`
/// or `action`. Local state only (no hub request).
pub async fn combined(state: &AppState) -> Value {
    let rt = runtime(&state.config.data_dir);
    let mut items: Vec<Value> = rt
        .pending_logins
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|l| still_open(l))
        .map(|l| {
            json!({
                "type": "sign_in",
                "site": l.site,
                "browser": l.browser,
                "expires_at": l.expires_at,
            })
        })
        .collect();
    // The list remembered from the last check; `cached` makes no hub request.
    let admin = Actor {
        user_id: None,
        is_admin: true,
    };
    match install_requests::list(&state.db, &state.config.data_dir, &admin, true, None, None).await
    {
        Ok(v) => {
            for r in v["requests"].as_array().into_iter().flatten() {
                let mut item = r.clone();
                item["type"] = json!("install");
                // `kind` here is the item kind.
                items.push(item);
            }
        }
        Err(e) => tracing::debug!("website requests: installs: {e}"),
    }
    items.extend(
        rt.joins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .clone(),
    );
    let oldest = chrono::Utc::now().timestamp() - gate::HELD_FOR_SECS;
    match state.db.held_website_actions().await {
        Ok(rows) => {
            for row in rows.iter().filter(|r| r.created_at >= oldest) {
                let mut item = json!({
                    "type": "action",
                    "id": row.id,
                    "kind": row.kind,
                    "summary": row.message,
                    "site": row.site,
                    "browser": row.browser,
                    "created_at": row.created_at,
                });
                let targets = super::exec::update_targets(state, &row.params).await;
                if !targets.is_empty() {
                    item["assistants"] = targets.into();
                }
                if let Some(details) = super::exec::details(&row.params) {
                    item["details"] = details;
                }
                items.push(item);
            }
        }
        Err(e) => tracing::debug!("website requests: actions: {e:#}"),
    }
    json!({ "items": items })
}

/// Send the list to admins whenever it changes.
pub fn spawn_watcher(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut changes = runtime(&state.config.data_dir).changes();
        let mut last = json!({ "items": [] });
        loop {
            tokio::select! {
                r = changes.changed() => { if r.is_err() { return; } }
                () = tokio::time::sleep(RECHECK) => {}
            }
            // Held rows nobody answered in a week are refused here, not
            // only when someone happens to open one.
            gate::expire_stale(&state).await;
            let now = combined(&state).await;
            if now != last {
                super::to_admins(&state, REQUESTS_EVENT, now.clone()).await;
                last = now;
            }
        }
    });
}

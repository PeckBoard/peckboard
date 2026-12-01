//! What the website's dashboard shows about this server (API.md, "Frames").
//! Names, versions and short summaries only: no secrets and no file or
//! skill contents (an assistant's job is the one longer text the contract
//! carries).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use peckboard_skill_format::actions::{
    MAX_ASSISTANT_JOB_CHARS, MAX_ASSISTANT_NAME_CHARS, valid_ref_id,
};
use peckboard_skill_format::format::{valid_color, valid_skill_name};
use peckboard_skill_format::live::{
    DashAssistant, DashItem, DashJoinRequest, DashTeam, DashboardSnapshot, JoinSource,
    MAX_DASH_ASSISTANTS, MAX_DASH_ITEMS, MAX_DASH_REQUESTS_PER_TEAM, MAX_DASH_TEAMS,
    MAX_DASH_TEXT_CHARS,
};

use super::runtime;
use crate::service::skills::format::Kind;
use crate::service::skills::{collab, sources};
use crate::service::teams;
use crate::state::AppState;

/// How long a catalog or a team's listing state is reused.
const REFRESH: Duration = Duration::from_secs(10 * 60);

const KINDS: [Kind; 3] = [Kind::Skill, Kind::Assistant, Kind::Memory];

/// Newest public version per `(kind, name)`.
type Latest = HashMap<(&'static str, String), String>;

/// Network answers reused between snapshots.
#[derive(Default)]
pub(crate) struct Cache {
    latest: Mutex<Option<(Instant, Latest)>>,
    /// Whether a team is publicly listed.
    listed: Mutex<HashMap<String, (Instant, bool)>>,
}

fn short(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect()
}

async fn latest_versions(state: &AppState) -> Latest {
    let rt = runtime(&state.config.data_dir);
    if let Some((at, map)) = rt
        .cache
        .latest
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        && at.elapsed() < REFRESH
    {
        return map.clone();
    }
    let mut map = HashMap::new();
    if let Ok(source) = collab::public_source(&state.db).await {
        for kind in KINDS {
            // A catalog that can't be read just means no update badges.
            if let Ok(index) = sources::fetch_public_index(&source, kind).await {
                for entry in &index.skills {
                    if let Some(v) = entry.latest_version() {
                        map.insert((kind.as_str(), entry.name.clone()), v);
                    }
                }
            }
        }
    }
    *rt.cache.latest.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((Instant::now(), map.clone()));
    map
}

fn newer(latest: &str, installed: &str) -> bool {
    match (
        semver::Version::parse(latest),
        semver::Version::parse(installed),
    ) {
        (Ok(l), Ok(i)) => l > i,
        _ => false,
    }
}

async fn items(state: &AppState) -> anyhow::Result<Vec<DashItem>> {
    let latest = latest_versions(state).await;
    let public_id = collab::public_source(&state.db).await.ok().map(|s| s.id);
    let mut out: Vec<DashItem> = Vec::new();
    for kind in KINDS {
        let mut rows = state.db.list_skills(kind).await?;
        // The public copy of a name first, so it is the one kept.
        rows.sort_by_key(|r| r.source_id != public_id);
        for row in rows {
            if !valid_skill_name(&row.name)
                || out.iter().any(|i| i.kind == kind && i.name == row.name)
            {
                continue;
            }
            let update_available = (row.source_id == public_id)
                .then(|| latest.get(&(kind.as_str(), row.name.clone())))
                .flatten()
                .filter(|l| newer(l, &row.version))
                .cloned();
            out.push(DashItem {
                kind,
                name: row.name,
                version: short(&row.version, 64),
                // Skills have no off switch yet.
                enabled: true,
                update_available,
            });
        }
    }
    out.truncate(MAX_DASH_ITEMS);
    Ok(out)
}

async fn assistants(state: &AppState) -> anyhow::Result<Vec<DashAssistant>> {
    Ok(state
        .db
        .list_assistants()
        .await?
        .into_iter()
        .filter(|a| valid_ref_id(&a.id))
        .take(MAX_DASH_ASSISTANTS)
        .map(|a| DashAssistant {
            id: a.id,
            name: short(&a.name, MAX_ASSISTANT_NAME_CHARS),
            job: a.job.chars().take(MAX_ASSISTANT_JOB_CHARS).collect(),
            color: a.color.filter(|c| valid_color(c)).unwrap_or_default(),
            is_default: a.is_default,
            ..Default::default()
        })
        .collect())
}

async fn listed(state: &AppState, team_id: &str) -> bool {
    let rt = runtime(&state.config.data_dir);
    let known = rt
        .cache
        .listed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(team_id)
        .copied();
    if let Some((at, listed)) = known
        && at.elapsed() < REFRESH
    {
        return listed;
    }
    let now = teams::get_listing(&state.db, &state.config.data_dir, team_id)
        .await
        .map(|v| v.listed)
        .unwrap_or(known.is_some_and(|(_, l)| l));
    rt.cache
        .listed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(team_id.to_string(), (Instant::now(), now));
    now
}

/// Forget what is cached about listings (one was just changed).
pub(crate) fn forget_listings(state: &AppState) {
    runtime(&state.config.data_dir)
        .cache
        .listed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

async fn team_list(state: &AppState) -> anyhow::Result<Vec<DashTeam>> {
    let joins = runtime(&state.config.data_dir)
        .joins
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut out = Vec::new();
    for row in state.db.list_teams().await? {
        if row.state != "member" || out.len() >= MAX_DASH_TEAMS {
            continue;
        }
        let Some(role) = row.role.clone() else {
            continue;
        };
        let members = teams::get(&state.db, &state.config.data_dir, &row.id)
            .await
            .map(|t| t.members.len() as u32)
            .unwrap_or(0);
        let requests = joins
            .iter()
            .filter(|j| j["team_id"] == row.id.as_str())
            .filter_map(|j| {
                let text = |k: &str| j[k].as_str().unwrap_or_default();
                let request_id = text("request_id").to_string();
                valid_ref_id(&request_id).then(|| DashJoinRequest {
                    request_id,
                    label: short(text("label"), MAX_DASH_TEXT_CHARS),
                    source: if text("source") == "public" {
                        JoinSource::Public
                    } else {
                        JoinSource::Invite
                    },
                    code: short(text("code"), 32),
                    created_at: short(text("created_at"), 40),
                })
            })
            .take(MAX_DASH_REQUESTS_PER_TEAM)
            .collect();
        out.push(DashTeam {
            listed: listed(state, &row.id).await,
            team_id: row.id,
            name: short(&row.name, MAX_DASH_TEXT_CHARS),
            role,
            members,
            requests,
        });
    }
    Ok(out)
}

/// Held actions that can still be confirmed.
async fn pending_confirmations(state: &AppState) -> anyhow::Result<u32> {
    let oldest = chrono::Utc::now().timestamp() - super::gate::HELD_FOR_SECS;
    let held = state.db.held_website_actions().await?;
    Ok(held.iter().filter(|r| r.created_at >= oldest).count() as u32)
}

pub async fn build(state: &AppState) -> anyhow::Result<DashboardSnapshot> {
    let snapshot = DashboardSnapshot {
        generated_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        server_label: short(&teams::default_label(), MAX_DASH_TEXT_CHARS),
        version: env!("CARGO_PKG_VERSION").to_string(),
        items: items(state).await?,
        assistants: assistants(state).await?,
        teams: team_list(state).await?,
        pending_confirmations: pending_confirmations(state).await?,
    };
    snapshot.validate().map_err(|e| anyhow::anyhow!(e))?;
    Ok(snapshot)
}

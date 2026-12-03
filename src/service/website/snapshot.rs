//! What the website's dashboard shows about this server (API.md, "Frames").
//! Names, versions and short summaries only: no secrets and no file or
//! skill contents (an assistant's job is the one longer text the contract
//! carries).

use std::collections::HashMap;
use std::path::Path;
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
use crate::service::skills::{collab, sources, versions};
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
    listed: Mutex<ListingCache>,
}

#[derive(Default)]
struct ListingCache {
    items: HashMap<String, (Instant, bool)>,
    revision: u64,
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
        // Names with any copy switched on: that is what agents can get.
        let on: std::collections::HashSet<String> = rows
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.name.clone())
            .collect();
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
            // Only a skill has the switch.
            let enabled = kind != Kind::Skill || on.contains(&row.name);
            out.push(DashItem {
                kind,
                name: row.name,
                version: short(&row.version, 64),
                enabled,
                update_available,
            });
        }
    }
    out.truncate(MAX_DASH_ITEMS);
    Ok(out)
}

async fn assistants(state: &AppState) -> anyhow::Result<Vec<DashAssistant>> {
    let latest = latest_versions(state).await;
    let public_id = collab::public_source(&state.db).await.ok().map(|s| s.id);
    let mut out = Vec::new();
    for a in state.db.list_assistants().await? {
        if out.len() >= MAX_DASH_ASSISTANTS {
            break;
        }
        if !valid_ref_id(&a.id) {
            continue;
        }
        // Only a preset from the public source is named: a private or team
        // preset's name means nothing on the website.
        let from_public = a.origin_source_id.is_some() && a.origin_source_id == public_id;
        let origin = a
            .origin_slug
            .clone()
            .filter(|s| from_public && valid_skill_name(s));
        let origin_version = origin
            .as_ref()
            .and(a.origin_version.as_deref())
            .map(|v| short(v, 64));
        let update_available = match (&origin, &origin_version) {
            (Some(name), Some(have)) => latest
                .get(&(Kind::Assistant.as_str(), name.clone()))
                .filter(|l| newer(l, have))
                .map(|l| short(l, 64)),
            _ => None,
        };
        let (skills, notes) = match a.session_id.as_deref() {
            Some(sid) => (
                Some(state.db.list_session_skills(sid).await?.len() as u32),
                Some(state.db.list_session_memories(sid).await?.len() as u32),
            ),
            None => (None, None),
        };
        // Edited since install or update: only an assistant from a preset
        // with a recorded base can be.
        let edited = match a.origin_slug {
            Some(_) => match state.db.assistant_base(&a.id).await? {
                Some(base) => versions::edited_since(&state.db, &a, &base).await?.any(),
                None => false,
            },
            None => false,
        };
        out.push(DashAssistant {
            id: a.id,
            name: short(&a.name, MAX_ASSISTANT_NAME_CHARS),
            job: a.job.chars().take(MAX_ASSISTANT_JOB_CHARS).collect(),
            color: a.color.filter(|c| valid_color(c)).unwrap_or_default(),
            is_default: a.is_default,
            origin,
            origin_version,
            edited,
            update_available,
            skills,
            notes,
        });
    }
    Ok(out)
}

async fn listed(state: &AppState, team_id: &str) -> bool {
    let rt = runtime(&state.config.data_dir);
    let (revision, known) = {
        let cache = rt.cache.listed.lock().unwrap_or_else(|e| e.into_inner());
        (cache.revision, cache.items.get(team_id).copied())
    };
    if let Some((at, listed)) = known
        && at.elapsed() < REFRESH
    {
        return listed;
    }
    let now = teams::get_listing(&state.db, &state.config.data_dir, team_id)
        .await
        .map(|v| v.listed)
        .unwrap_or(known.is_some_and(|(_, l)| l));
    let mut cache = rt.cache.listed.lock().unwrap_or_else(|e| e.into_inner());
    // A listing written during this fetch supersedes its cached result.
    if cache.revision == revision {
        cache
            .items
            .insert(team_id.to_string(), (Instant::now(), now));
    }
    now
}

/// Forget the cached listing after the hub accepts a change.
pub(crate) fn forget_listing(data_dir: &Path, team_id: &str) {
    let rt = runtime(data_dir);
    let mut cache = rt.cache.listed.lock().unwrap_or_else(|e| e.into_inner());
    cache.items.remove(team_id);
    cache.revision = cache.revision.wrapping_add(1);
}

async fn team_list(state: &AppState) -> anyhow::Result<Vec<DashTeam>> {
    let joins = runtime(&state.config.data_dir)
        .joins
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .items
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::crud::assistants::NewAssistant;
    use crate::db::models::{NewFolder, NewSession};

    #[tokio::test]
    async fn an_assistant_from_a_public_preset_shows_its_origin_and_update() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        let db = &state.db;
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts,
            ..Default::default()
        })
        .await
        .unwrap();
        let new = |name: &str| NewAssistant {
            name: name.into(),
            job: "Helps.".into(),
            ..Default::default()
        };
        let public = db.create_assistant(new("Pub")).await.unwrap();
        let private = db.create_assistant(new("Priv")).await.unwrap();
        db.set_assistant_origin(
            &public.id,
            Some(sources::PUBLIC_SOURCE_ID),
            "helper",
            "1.0.0",
        )
        .await
        .unwrap();
        db.set_assistant_origin(&private.id, None, "helper", "1.0.0")
            .await
            .unwrap();
        db.set_assistant_session(&public.id, Some("s1"))
            .await
            .unwrap();
        db.add_session_memory("s1", "one").await.unwrap();
        db.add_session_memory("s1", "two").await.unwrap();
        // The catalog as if just fetched from the hub.
        let latest: Latest =
            HashMap::from([((Kind::Assistant.as_str(), "helper".into()), "1.2.0".into())]);
        *runtime(&state.config.data_dir).cache.latest.lock().unwrap() =
            Some((Instant::now(), latest));

        let all = assistants(&state).await.unwrap();
        let p = all.iter().find(|a| a.id == public.id).unwrap();
        assert_eq!(p.origin.as_deref(), Some("helper"));
        assert_eq!(p.origin_version.as_deref(), Some("1.0.0"));
        assert_eq!(p.update_available.as_deref(), Some("1.2.0"));
        assert_eq!((p.skills, p.notes), (Some(0), Some(2)));
        assert!(!p.edited);
        // Installed from the preset (base recorded), then the job is edited.
        let plan = crate::service::skills::bundles::BundlePlan {
            source_id: Some(sources::PUBLIC_SOURCE_ID.into()),
            source_name: None,
            name: "helper".into(),
            version: "1.0.0".into(),
            title: "Helper".into(),
            description: String::new(),
            assistant_name: "Pub".into(),
            color: String::new(),
            job: "Helps.".into(),
            parts: Vec::new(),
        };
        crate::service::skills::versions::record_base(db, &public.id, &plan)
            .await
            .unwrap();
        let p = assistants(&state).await.unwrap();
        assert!(!p.iter().find(|a| a.id == public.id).unwrap().edited);
        db.update_assistant(
            &public.id,
            crate::db::crud::assistants::AssistantPatch {
                job: Some("Helps, and more.".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let p = assistants(&state).await.unwrap();
        assert!(p.iter().find(|a| a.id == public.id).unwrap().edited);
        // A private preset's name means nothing on the website.
        let q = all.iter().find(|a| a.id == private.id).unwrap();
        assert_eq!(
            (q.origin.as_ref(), q.update_available.as_ref()),
            (None, None)
        );
        assert_eq!(q.origin_version, None);
        assert_eq!((q.skills, q.notes), (None, None));
    }
}

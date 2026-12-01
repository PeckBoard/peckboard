//! Versions of an assistant installed from a preset: what changed here
//! ("edited"), whether a newer version exists, the three-way update (what it
//! was installed as, what it is now, what the new version brings), backups
//! to go back to, deleting with options and unpublishing.
//!
//! Rules: nothing here runs on its own (the poller only looks for newer
//! versions); an update never removes a note; a job the user edited is kept
//! unless they say otherwise; a backup is taken before anything changes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::bundles::{self, BundlePlan, PlanPart};
use super::format::{self, DepKind, MemoryNote};
use super::{
    Actor, Kind, SkillError, SkillResult, bad, hub, memory_items, missing, remote_index, row_kind,
    sources,
};
use crate::db::Db;
use crate::db::crud::assistant_versions::{Snapshot, SnapshotNote, SnapshotRow, SnapshotSkill};
use crate::db::crud::assistants::AssistantPatch;
use crate::db::models::{Assistant, SessionMemory, SkillRow, SkillSourceRow};
use crate::service::assistants::AssistantRef;
use crate::state::AppState;

/// How many backups an assistant keeps.
const MAX_BACKUPS: usize = 5;
/// Versions listed on the Versions tab.
const MAX_LISTED: usize = 20;
/// Changelogs fetched at once for the Versions tab.
const FETCH_AT_ONCE: usize = 5;

// ── Latest versions ─────────────────────────────────────────────────────

/// `(data dir, source id, preset name)` → `(newest version, when looked)`.
type Seen = HashMap<(PathBuf, String, String), (String, String)>;

/// What the last look at each remote preset found. In memory only: the
/// poller and the Versions tab fill it again.
static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);

fn seen() -> std::sync::MutexGuard<'static, Seen> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner())
}

fn newer(a: &str, b: &str) -> bool {
    matches!(
        (semver::Version::parse(a), semver::Version::parse(b)),
        (Ok(a), Ok(b)) if a > b
    )
}

fn note_latest(data_dir: &Path, source_id: &str, name: &str, latest: &str) -> bool {
    let key = (
        data_dir.to_path_buf(),
        source_id.to_string(),
        name.to_string(),
    );
    let at = chrono::Utc::now().to_rfc3339();
    let before = seen().insert(key, (latest.to_string(), at));
    before.is_none_or(|(v, _)| v != latest)
}

/// Look for newer versions of every preset an assistant here came from.
/// Asks nothing when none did. True when something new turned up.
pub async fn check_updates(db: &Db, data_dir: &Path) -> anyhow::Result<bool> {
    let mut by_source: HashMap<String, HashSet<String>> = HashMap::new();
    for a in db.list_assistants().await? {
        if let (Some(source), Some(slug)) = (a.origin_source_id, a.origin_slug) {
            by_source.entry(source).or_default().insert(slug);
        }
    }
    if by_source.is_empty() {
        return Ok(false);
    }
    let sources_here = db.list_skill_sources().await?;
    let mut changed = false;
    for (source_id, names) in by_source {
        let Some(source) = sources_here.iter().find(|s| s.id == source_id) else {
            continue;
        };
        if source.kind == "team"
            && let Err(e) = sources::sync_team(db, data_dir, source).await
        {
            tracing::debug!("assistant updates: syncing {}: {e:#}", source.name);
        }
        match remote_index(db, data_dir, source, Kind::Assistant).await {
            Ok(index) => {
                for entry in index.skills.iter().filter(|e| names.contains(&e.name)) {
                    if let Some(latest) = entry.latest_version() {
                        changed |= note_latest(data_dir, &source_id, &entry.name, &latest);
                    }
                }
            }
            Err(e) => tracing::debug!("assistant updates: {}: {e}", source.name),
        }
    }
    Ok(changed)
}

// ── Status ──────────────────────────────────────────────────────────────

/// What was changed here since the assistant was installed or updated.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Edited {
    pub job: bool,
    pub skills: bool,
    /// Notes it learned since.
    pub notes: usize,
}

impl Edited {
    pub fn any(&self) -> bool {
        self.job || self.skills || self.notes > 0
    }
}

/// Where an assistant came from and where it stands, without asking any
/// remote source.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    /// `None` = made here by hand.
    pub origin: Option<String>,
    pub version: Option<String>,
    /// `None` when there is no record of what it was installed as.
    pub edited: Option<Edited>,
    /// A newer version, as far as the last look knows.
    pub update_available: Option<String>,
    pub checked_at: Option<String>,
}

/// The skills attached to a session directly (not through a group), by name:
/// `(row, effective version)`.
async fn direct_skills(
    db: &Db,
    session_id: &str,
) -> anyhow::Result<HashMap<String, (SkillRow, String)>> {
    let skills = db.list_skills(Kind::Skill).await?;
    let subs = db.list_skill_subscriptions().await?;
    Ok(db
        .list_session_skills(session_id)
        .await?
        .iter()
        .filter_map(|r| r.skill_id.as_ref())
        .filter_map(|id| skills.iter().find(|s| &s.id == id))
        .map(|s| {
            let v = super::effective_version(s, subs.iter().find(|x| x.skill_id == s.id));
            (s.name.clone(), (s.clone(), v))
        })
        .collect())
}

async fn notes_of(db: &Db, a: &Assistant) -> anyhow::Result<Vec<SessionMemory>> {
    match a.session_id.as_deref() {
        Some(sid) => db.list_session_memories(sid).await,
        None => Ok(Vec::new()),
    }
}

pub(crate) async fn edited_since(
    db: &Db,
    a: &Assistant,
    base: &Snapshot,
) -> anyhow::Result<Edited> {
    let skills = match a.session_id.as_deref() {
        Some(sid) => {
            let now: HashSet<String> = direct_skills(db, sid).await?.into_keys().collect();
            let then: HashSet<String> = base
                .skills
                .iter()
                .filter(|s| s.attached)
                .map(|s| s.name.clone())
                .collect();
            now != then
        }
        None => false,
    };
    let since = base.row.created_at.as_str();
    let learned = notes_of(db, a)
        .await?
        .iter()
        .filter(|m| m.origin.is_none() && m.created_at.as_str() > since)
        .count();
    Ok(Edited {
        job: a.job.trim() != base.row.job.trim(),
        skills,
        notes: learned,
    })
}

pub async fn status(db: &Db, data_dir: &Path, a: &Assistant) -> anyhow::Result<Status> {
    let Some(slug) = a.origin_slug.clone() else {
        return Ok(Status::default());
    };
    let have = a.origin_version.clone().unwrap_or_default();
    let (latest, checked_at) = match a.origin_source_id.as_deref() {
        // A private preset: this server's own row says.
        None => (
            db.find_skill(None, &slug)
                .await?
                .filter(|r| row_kind(r) == Kind::Assistant)
                .map(|r| r.version),
            None,
        ),
        Some(source) => seen()
            .get(&(data_dir.to_path_buf(), source.to_string(), slug.clone()))
            .map(|(v, at)| (Some(v.clone()), Some(at.clone())))
            .unwrap_or_default(),
    };
    let edited = match db.assistant_base(&a.id).await? {
        Some(base) => Some(edited_since(db, a, &base).await?),
        None => None,
    };
    Ok(Status {
        origin: Some(slug),
        version: a.origin_version.clone(),
        edited,
        update_available: latest.filter(|l| newer(l, &have)),
        checked_at,
    })
}

// ── Base and backups ────────────────────────────────────────────────────

fn snapshot_row(a: &Assistant, job: &str, reason: &str) -> SnapshotRow {
    SnapshotRow {
        assistant_id: a.id.clone(),
        source_id: a.origin_source_id.clone(),
        slug: a.origin_slug.clone(),
        version: a.origin_version.clone(),
        job: job.to_string(),
        reason: reason.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        ..Default::default()
    }
}

/// `memory:<name>@<version>` → `<name>`: which memory part a note came from.
fn memory_part_name(origin: &str) -> &str {
    let rest = origin.strip_prefix("memory:").unwrap_or(origin);
    rest.split('@').next().unwrap_or(rest)
}

fn snapshot_note(category: Option<String>, content: &str, origin: Option<String>) -> SnapshotNote {
    SnapshotNote {
        snapshot_id: String::new(),
        position: 0,
        category,
        content: content.to_string(),
        origin,
    }
}

/// Record what `assistant_id` was installed (or updated) as: the preset's
/// job and notes, its skill parts and which skills ended up attached.
pub async fn record_base(db: &Db, assistant_id: &str, plan: &BundlePlan) -> SkillResult<()> {
    let a = db
        .get_assistant(assistant_id)
        .await?
        .ok_or_else(|| missing("no such assistant"))?;
    let attached = match a.session_id.as_deref() {
        Some(sid) => direct_skills(db, sid).await?,
        None => HashMap::new(),
    };
    let mut skills: Vec<SnapshotSkill> = plan
        .parts
        .iter()
        .filter(|p| p.kind == DepKind::Skill)
        .map(|p| {
            let here = attached.get(&p.name);
            SnapshotSkill {
                snapshot_id: String::new(),
                name: p.name.clone(),
                skill_id: here
                    .map(|(s, _)| s.id.clone())
                    .or_else(|| p.local_id.clone()),
                version: p.version.clone(),
                from_preset: true,
                attached: here.is_some(),
            }
        })
        .collect();
    for (name, (row, version)) in &attached {
        if !skills.iter().any(|s| &s.name == name) {
            skills.push(SnapshotSkill {
                snapshot_id: String::new(),
                name: name.clone(),
                skill_id: Some(row.id.clone()),
                version: version.clone(),
                from_preset: false,
                attached: true,
            });
        }
    }
    let notes = plan
        .parts
        .iter()
        .filter(|p| p.kind == DepKind::Memory)
        .flat_map(|p| {
            let origin = format!("memory:{}@{}", p.name, p.version);
            p.notes.iter().flatten().map(move |n| {
                snapshot_note(Some(n.category.clone()), &n.text, Some(origin.clone()))
            })
        })
        .collect();
    let mut row = snapshot_row(&a, plan.job.trim(), "");
    row.source_id = plan.source_id.clone();
    row.slug = Some(plan.name.clone());
    row.version = Some(plan.version.clone());
    db.set_assistant_base(&a.id, Some(Snapshot { row, skills, notes }))
        .await?;
    Ok(())
}

/// Keep a copy of the assistant as it is now, to go back to.
async fn backup(db: &Db, assistant: &AssistantRef, reason: &str) -> SkillResult<String> {
    let a = assistant.assistant();
    let skills = direct_skills(db, assistant.session_id())
        .await?
        .into_iter()
        .map(|(name, (row, version))| SnapshotSkill {
            snapshot_id: String::new(),
            name,
            skill_id: Some(row.id),
            version,
            from_preset: false,
            attached: true,
        })
        .collect();
    let notes = notes_of(db, a)
        .await?
        .into_iter()
        .filter(|m| m.expires_at.is_none())
        .map(|m| snapshot_note(m.category, &m.content, m.origin))
        .collect();
    let snap = Snapshot {
        row: snapshot_row(a, &a.job, reason),
        skills,
        notes,
    };
    Ok(db.add_assistant_backup(snap, MAX_BACKUPS).await?)
}

// ── The preset an assistant came from ───────────────────────────────────

struct Origin {
    source: Option<SkillSourceRow>,
    slug: String,
    version: String,
}

async fn origin_of(db: &Db, a: &Assistant) -> SkillResult<Origin> {
    let slug = a
        .origin_slug
        .clone()
        .ok_or_else(|| bad(format!("{} was not installed from a preset", a.name)))?;
    let source = match a.origin_source_id.as_deref() {
        Some(id) => Some(
            db.list_skill_sources()
                .await?
                .into_iter()
                .find(|s| s.id == id)
                .ok_or_else(|| missing("the source it came from is no longer here"))?,
        ),
        None => None,
    };
    Ok(Origin {
        source,
        slug,
        version: a.origin_version.clone().unwrap_or_default(),
    })
}

/// The versions the origin offers now, newest first.
async fn offered(db: &Db, data_dir: &Path, origin: &Origin) -> SkillResult<Vec<String>> {
    let mut versions = match &origin.source {
        None => {
            let row = db
                .find_skill(None, &origin.slug)
                .await?
                .filter(|r| row_kind(r) == Kind::Assistant)
                .ok_or_else(|| missing(format!("the preset '{}' is gone", origin.slug)))?;
            db.list_skill_versions(&row.id)
                .await?
                .into_iter()
                .map(|v| v.version)
                .collect()
        }
        Some(source) => {
            if source.kind == "team"
                && let Err(e) = sources::sync_team(db, data_dir, source).await
            {
                tracing::debug!("assistant versions: syncing {}: {e:#}", source.name);
            }
            let index = remote_index(db, data_dir, source, Kind::Assistant).await?;
            let entry = index
                .skills
                .iter()
                .find(|s| s.name == origin.slug)
                .ok_or_else(|| {
                    missing(format!("'{}' is no longer in {}", origin.slug, source.name))
                })?;
            if let Some(latest) = entry.latest_version() {
                note_latest(data_dir, &source.id, &origin.slug, &latest);
            }
            entry.versions.clone()
        }
    };
    format::sort_versions_desc(&mut versions);
    Ok(versions)
}

// ── Versions tab ────────────────────────────────────────────────────────

/// `GET /api/assistants/{id}/versions`.
pub async fn view(db: &Db, data_dir: &Path, a: &Assistant) -> SkillResult<Value> {
    let all_sources = db.list_skill_sources().await?;
    let source_name = |id: &str| {
        all_sources
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.clone())
    };
    let publications: Vec<Value> = db
        .assistant_publications(&a.id)
        .await?
        .into_iter()
        .map(|p| {
            let source = all_sources.iter().find(|s| s.id == p.target_source_id);
            json!({
                "preset_name": p.preset_name,
                "version": p.version,
                "source_id": p.target_source_id,
                "source_name": source.map(|s| s.name.clone()),
                "scope": match source {
                    Some(s) if s.kind == "team" => "team",
                    Some(_) => "public",
                    None => "private",
                },
                "published_at": p.published_at,
                "unpublished_at": p.unpublished_at,
            })
        })
        .collect();
    let backups: Vec<Value> = db
        .assistant_backups(&a.id)
        .await?
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id, "version": s.version, "reason": s.reason,
                "created_at": s.created_at,
            })
        })
        .collect();

    let mut versions: Vec<Value> = Vec::new();
    let mut origin_json = Value::Null;
    let mut error = None;
    if a.origin_slug.is_some() {
        match origin_of(db, a).await {
            Ok(origin) => {
                origin_json = json!({
                    "name": origin.slug,
                    "source_id": origin.source.as_ref().map(|s| s.id.clone()),
                    "source_name": origin.source.as_ref().and_then(|s| source_name(&s.id)),
                    "scope": match &origin.source {
                        Some(s) if s.kind == "team" => "team",
                        Some(_) => "public",
                        None => "private",
                    },
                });
                match offered(db, data_dir, &origin).await {
                    Ok(list) => {
                        // The changelogs are separate fetches: a few at a time,
                        // in the order listed.
                        use futures_util::StreamExt as _;
                        let origin = &origin;
                        let rows: Vec<Value> =
                            futures_util::stream::iter(list.into_iter().take(MAX_LISTED))
                                .map(|v| async move {
                                    let changes = match &origin.source {
                                        Some(source) => sources::fetch_text(
                                            db,
                                            data_dir,
                                            source,
                                            Kind::Assistant,
                                            &origin.slug,
                                            &v,
                                        )
                                        .await
                                        .ok()
                                        .and_then(|t| format::changelog(&t).ok())
                                        .unwrap_or_default(),
                                        None => Vec::new(),
                                    };
                                    json!({
                                        "version": v,
                                        "changes": changes,
                                        "current": v == origin.version,
                                        "newer": newer(&v, &origin.version),
                                    })
                                })
                                .buffered(FETCH_AT_ONCE)
                                .collect()
                                .await;
                        versions.extend(rows);
                    }
                    Err(e) => error = Some(e.to_string()),
                }
            }
            Err(e) => error = Some(e.to_string()),
        }
    }
    let status = status(db, data_dir, a).await?;
    let mut out = serde_json::to_value(&status).unwrap_or_default();
    out["origin"] = origin_json;
    out["checked_at"] = status.checked_at.into();
    out["versions"] = versions.into();
    out["backups"] = backups.into();
    out["publications"] = publications.into();
    out["error"] = error.into();
    Ok(out)
}

// ── Update ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct JobChange {
    /// As installed, when that is on record.
    pub base: Option<String>,
    pub mine: String,
    pub theirs: String,
    pub mine_edited: bool,
    pub theirs_changed: bool,
    /// `mine` or `theirs`.
    pub default: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkillChange {
    pub name: String,
    /// `update` (choose `update`/`keep`), `add` (`add`/`skip`), `drop`
    /// (`keep`/`detach`) or `unavailable` (nothing to choose).
    pub kind: &'static str,
    pub from: Option<String>,
    pub to: Option<String>,
    pub note: Option<String>,
    pub default: &'static str,
    #[serde(skip)]
    part: Option<PlanPart>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NewNote {
    pub category: String,
    pub text: String,
    /// `memory:<name>@<version>`.
    pub origin: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdatePlan {
    pub title: String,
    pub source_name: Option<String>,
    pub from_version: String,
    pub to_version: String,
    pub job: JobChange,
    pub skills: Vec<SkillChange>,
    pub notes: Vec<NewNote>,
    #[serde(skip)]
    bundle: BundlePlan,
}

/// What moving `assistant` to `version` (else the newest) would change.
pub async fn update_plan(
    db: &Db,
    data_dir: &Path,
    assistant: &AssistantRef,
    version: Option<&str>,
) -> SkillResult<UpdatePlan> {
    let a = assistant.assistant();
    let origin = origin_of(db, a).await?;
    let versions = offered(db, data_dir, &origin).await?;
    let target = match version.filter(|v| !v.is_empty()) {
        Some(v) => versions
            .iter()
            .find(|x| *x == v)
            .cloned()
            .ok_or_else(|| missing(format!("version {v} is not published any more")))?,
        None => versions
            .first()
            .cloned()
            .ok_or_else(|| missing("it has no published version"))?,
    };
    let source_id = origin.source.as_ref().map(|s| s.id.as_str());
    let bundle = bundles::plan(db, data_dir, source_id, &origin.slug, Some(&target)).await?;

    // What it was installed as: the record, else the old version again.
    let base = db.assistant_base(&a.id).await?;
    let (base_job, base_parts): (Option<String>, Vec<(String, bool)>) = match &base {
        Some(b) => (
            Some(b.row.job.trim().to_string()),
            b.skills
                .iter()
                .filter(|s| s.from_preset)
                .map(|s| (s.name.clone(), s.attached))
                .collect(),
        ),
        None => match bundles::plan(db, data_dir, source_id, &origin.slug, Some(&origin.version))
            .await
        {
            Ok(old) if old.version == origin.version => (
                Some(old.job.trim().to_string()),
                old.parts
                    .iter()
                    .filter(|p| p.kind == DepKind::Skill)
                    .map(|p| (p.name.clone(), true))
                    .collect(),
            ),
            _ => (None, Vec::new()),
        },
    };
    let mine = a.job.trim().to_string();
    let theirs = bundle.job.trim().to_string();
    // Unknown base: assume it was edited, so nothing is overwritten.
    let mine_edited = base_job.as_ref().is_none_or(|b| *b != mine);
    let theirs_changed = base_job.as_ref().is_none_or(|b| *b != theirs);
    let job = JobChange {
        default: if mine_edited { "mine" } else { "theirs" },
        base: base_job,
        mine,
        theirs,
        mine_edited,
        theirs_changed,
    };

    let attached = direct_skills(db, assistant.session_id()).await?;
    let mut skills = Vec::new();
    for part in bundle.parts.iter().filter(|p| p.kind == DepKind::Skill) {
        let unavailable = matches!(part.status, "not_included" | "missing");
        let had = base_parts.iter().find(|(n, _)| n == &part.name);
        let change = match attached.get(&part.name) {
            Some((row, have)) => {
                // `differs` = same name, another version or other text.
                if have == &part.version && part.status != "differs" {
                    continue;
                }
                if unavailable || part.source_id.is_none() {
                    SkillChange {
                        name: part.name.clone(),
                        kind: "unavailable",
                        from: Some(have.clone()),
                        to: Some(part.version.clone()),
                        note: part.note.clone().or_else(|| {
                            Some("It is your own skill here; it stays as it is.".into())
                        }),
                        default: "keep",
                        part: None,
                    }
                } else {
                    let same_source = row.source_id == part.source_id;
                    SkillChange {
                        name: part.name.clone(),
                        kind: "update",
                        from: Some(have.clone()),
                        to: Some(part.version.clone()),
                        note: (!same_source)
                            .then(|| "Yours comes from somewhere else.".to_string()),
                        default: if same_source { "update" } else { "keep" },
                        part: Some(part.clone()),
                    }
                }
            }
            None if unavailable => SkillChange {
                name: part.name.clone(),
                kind: "unavailable",
                from: None,
                to: Some(part.version.clone()),
                note: part.note.clone(),
                default: "skip",
                part: None,
            },
            None => SkillChange {
                name: part.name.clone(),
                kind: "add",
                from: None,
                to: Some(part.version.clone()),
                note: had
                    .filter(|(_, was)| !was)
                    .map(|_| "You left it out before.".to_string()),
                // Left out or detached before: stays out unless asked.
                default: if had.is_some() { "skip" } else { "add" },
                part: Some(part.clone()),
            },
        };
        skills.push(change);
    }
    for (name, _) in &base_parts {
        let still = bundle
            .parts
            .iter()
            .any(|p| p.kind == DepKind::Skill && &p.name == name);
        if let Some((_, have)) = attached.get(name)
            && !still
        {
            skills.push(SkillChange {
                name: name.clone(),
                kind: "drop",
                from: Some(have.clone()),
                to: None,
                note: Some(format!("No longer part of {target}")),
                default: "keep",
                part: None,
            });
        }
    }

    let mut have: HashSet<String> = notes_of(db, a)
        .await?
        .into_iter()
        .map(|m| m.content)
        .collect();
    // What the user already removed is not offered again.
    if let Some(b) = &base {
        have.extend(b.notes.iter().map(|n| n.content.clone()));
    }
    let mut notes = Vec::new();
    for part in bundle.parts.iter().filter(|p| p.kind == DepKind::Memory) {
        let origin = format!("memory:{}@{}", part.name, part.version);
        for n in part.notes.iter().flatten() {
            let note = MemoryNote::new(&n.category, &n.text);
            if have.insert(note.text.clone()) {
                notes.push(NewNote {
                    category: note.category,
                    text: note.text,
                    origin: origin.clone(),
                });
            }
        }
    }
    Ok(UpdatePlan {
        title: bundle.title.clone(),
        source_name: bundle.source_name.clone(),
        from_version: origin.version,
        to_version: target,
        job,
        skills,
        notes,
        bundle,
    })
}

/// The user's answers in the update dialog. Anything not answered takes the
/// plan's default.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateInput {
    #[serde(default)]
    pub version: Option<String>,
    /// `mine` or `theirs`.
    #[serde(default)]
    pub job: Option<String>,
    /// Skill name → `update`/`keep`/`add`/`skip`/`detach`.
    #[serde(default)]
    pub skills: HashMap<String, String>,
    /// The new notes to add, by text; `None` = all.
    #[serde(default)]
    pub notes: Option<Vec<String>>,
}

/// Move `assistant` to another version: a backup first, then skills, job
/// and the new notes. Nothing it learned is removed.
pub async fn apply(
    state: &Arc<AppState>,
    actor: &Actor,
    assistant: &AssistantRef,
    input: &UpdateInput,
) -> SkillResult<Value> {
    actor.require_admin("updating an assistant is")?;
    let db = &state.db;
    let data_dir = state.config.data_dir.clone();
    let a = assistant.assistant();
    let plan = update_plan(db, &data_dir, assistant, input.version.as_deref()).await?;
    let choice = |s: &SkillChange| {
        input
            .skills
            .get(&s.name)
            .map(String::as_str)
            .unwrap_or(s.default)
            .to_string()
    };
    let switching_back = newer(&plan.from_version, &plan.to_version);
    let verb = if switching_back {
        "switching"
    } else {
        "updating"
    };
    let backup_id = backup(
        db,
        assistant,
        &format!("Before {verb} to {}", plan.to_version),
    )
    .await?;

    // Fetch every skill first: a source that can't be reached stops the
    // update before the assistant changes.
    let mut attached = direct_skills(db, assistant.session_id())
        .await?
        .into_iter()
        .map(|(name, (row, _))| (name, row.id))
        .collect::<HashMap<_, _>>();
    let (mut updated, mut added, mut detached) = (Vec::new(), Vec::new(), Vec::new());
    for s in &plan.skills {
        let wanted = choice(s);
        match (s.kind, wanted.as_str()) {
            ("update", "update") | ("add", "add") => {
                let Some(part) = &s.part else { continue };
                let id = match (&part.source_id, &part.local_id) {
                    (Some(source), _) => {
                        super::subscribe(
                            db,
                            &data_dir,
                            actor,
                            Kind::Skill,
                            source,
                            &part.name,
                            Some(part.version.clone()),
                        )
                        .await?
                        .id
                    }
                    (None, local) => local.clone(),
                };
                let Some(id) = id else { continue };
                attached.insert(part.name.clone(), id);
                if s.kind == "add" {
                    added.push(part.name.clone());
                } else {
                    updated.push(part.name.clone());
                }
            }
            ("drop", "detach") => {
                attached.remove(&s.name);
                detached.push(s.name.clone());
            }
            _ => {}
        }
    }

    let take_theirs = input.job.as_deref().unwrap_or(plan.job.default) == "theirs";
    if take_theirs && !plan.job.theirs.is_empty() {
        db.update_assistant(
            &a.id,
            AssistantPatch {
                job: Some(plan.job.theirs.clone()),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| SkillError::BadRequest(e.to_string()))?;
    }
    let groups = db
        .list_session_skills(assistant.session_id())
        .await?
        .into_iter()
        .filter_map(|r| r.group_id)
        .collect();
    db.set_session_skills(
        assistant.session_id(),
        attached.into_values().collect(),
        groups,
    )
    .await?;

    let mut warnings = Vec::new();
    let mut memory_added = 0;
    let mut by_origin: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for n in plan
        .notes
        .iter()
        .filter(|n| input.notes.as_ref().is_none_or(|t| t.contains(&n.text)))
    {
        match by_origin.iter_mut().find(|(o, _)| o == &n.origin) {
            Some((_, list)) => list.push((n.category.clone(), n.text.clone())),
            None => by_origin.push((n.origin.clone(), vec![(n.category.clone(), n.text.clone())])),
        }
    }
    for (origin, notes) in by_origin {
        match db
            .add_installed_memories(assistant.session_id(), &notes, &origin)
            .await
        {
            Ok(n) => memory_added += n,
            Err(e) => warnings.push(format!("The new notes could not be added: {e}")),
        }
    }
    db.set_assistant_origin(
        &a.id,
        plan.bundle.source_id.as_deref(),
        &plan.bundle.name,
        &plan.to_version,
    )
    .await?;
    record_base(db, &a.id, &plan.bundle).await?;
    announce(state).await;
    Ok(json!({
        "version": plan.to_version,
        "job": if take_theirs { "taken" } else { "kept" },
        "updated": updated,
        "added": added,
        "detached": detached,
        "memory_added": memory_added,
        "backup_id": backup_id,
        "warnings": warnings,
    }))
}

/// The roster, the prompts and the skill lists changed.
async fn announce(state: &Arc<AppState>) {
    crate::routes::assistants::notify_roster_changed(state).await;
    if let Err(r) = crate::routes::assistants::refresh_prompts(state).await {
        tracing::warn!("assistant update: refreshing prompts: {}", r.status());
    }
    state
        .broadcaster
        .broadcast(crate::ws::broadcaster::WsEvent {
            event_type: crate::service::website::SKILLS_CHANGED_EVENT.into(),
            session_id: String::new(),
            data: json!({}),
        });
}

// ── Restore ─────────────────────────────────────────────────────────────

/// Go back to a backup: its job, skills and version. Notes it had then are
/// brought back; notes a later update added go; notes it learned stay.
pub async fn restore(
    state: &Arc<AppState>,
    actor: &Actor,
    assistant: &AssistantRef,
    backup_id: &str,
) -> SkillResult<Value> {
    actor.require_admin("restoring an assistant is")?;
    let db = &state.db;
    let a = assistant.assistant();
    let snap = db
        .assistant_snapshot(backup_id)
        .await?
        .filter(|s| s.row.assistant_id == a.id && s.row.kind == "backup")
        .ok_or_else(|| missing("no such backup"))?;
    let base = match &snap.row.base_id {
        Some(id) => db.assistant_snapshot(id).await?,
        None => None,
    };
    backup(db, assistant, "Before restoring a backup").await?;
    let current_base = db.assistant_base(&a.id).await?;

    let mut warnings = Vec::new();
    let skills = db.list_skills(Kind::Skill).await?;
    let subs = db.list_skill_subscriptions().await?;
    let mut ids = Vec::new();
    for s in &snap.skills {
        let Some(row) = s
            .skill_id
            .as_ref()
            .and_then(|id| skills.iter().find(|r| &r.id == id))
        else {
            warnings.push(format!("The skill {} is no longer installed.", s.name));
            continue;
        };
        let now = super::effective_version(row, subs.iter().find(|x| x.skill_id == row.id));
        if now != s.version && row.source_id.is_some() {
            if db.get_skill_version(&row.id, &s.version).await?.is_some() {
                db.upsert_skill_subscription(&row.id, Some(s.version.clone()))
                    .await?;
            } else {
                warnings.push(format!(
                    "{} {} is not stored here any more; {now} stays.",
                    s.name, s.version
                ));
            }
        }
        ids.push(row.id.clone());
    }
    let groups = db
        .list_session_skills(assistant.session_id())
        .await?
        .into_iter()
        .filter_map(|r| r.group_id)
        .collect();
    db.set_session_skills(assistant.session_id(), ids, groups)
        .await?;
    db.update_assistant(
        &a.id,
        AssistantPatch {
            job: Some(snap.row.job.clone()),
            ..Default::default()
        },
    )
    .await
    .map_err(|e| SkillError::BadRequest(e.to_string()))?;

    // Notes a later update brought go. Only the preset's own memory parts
    // count (their names are on record in the base copies, now and then): a
    // memory item the user installed on top is a note they chose, and stays.
    let then: HashSet<&str> = snap.notes.iter().map(|n| n.content.as_str()).collect();
    let own_parts: HashSet<&str> = current_base
        .iter()
        .chain(base.iter())
        .flat_map(|b| b.notes.iter())
        .filter_map(|n| n.origin.as_deref())
        .map(memory_part_name)
        .collect();
    let added_since: Vec<String> = notes_of(db, a)
        .await?
        .into_iter()
        .filter(|m| {
            m.origin
                .as_deref()
                .is_some_and(|o| own_parts.contains(memory_part_name(o)))
                && !then.contains(m.content.as_str())
        })
        .map(|m| m.id)
        .collect();
    if !added_since.is_empty() {
        db.remove_session_memories(assistant.session_id(), &added_since)
            .await?;
    }
    let have: HashSet<String> = notes_of(db, a)
        .await?
        .into_iter()
        .map(|m| m.content)
        .collect();
    for n in snap.notes.iter().filter(|n| !have.contains(&n.content)) {
        let r = match &n.origin {
            Some(origin) => db
                .add_installed_memories(
                    assistant.session_id(),
                    &[(n.category.clone().unwrap_or_default(), n.content.clone())],
                    origin,
                )
                .await
                .map(|_| ()),
            None => db
                .add_session_memory(assistant.session_id(), &n.content)
                .await
                .map(|_| ()),
        };
        if let Err(e) = r {
            warnings.push(format!("A note could not be brought back: {e}"));
        }
    }
    if let (Some(slug), Some(version)) = (&snap.row.slug, &snap.row.version) {
        db.set_assistant_origin(&a.id, snap.row.source_id.as_deref(), slug, version)
            .await?;
    }
    db.set_assistant_base(&a.id, base).await?;
    announce(state).await;
    Ok(json!({ "version": snap.row.version, "warnings": warnings }))
}

// ── Unpublish ───────────────────────────────────────────────────────────

/// Take `name@version` out of `source`: installs keep working, nobody new
/// can install it.
pub async fn unpublish(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    source_id: &str,
    kind: Kind,
    name: &str,
    version: &str,
) -> SkillResult<()> {
    actor.require_admin("unpublishing is")?;
    if !format::valid_name(name) || semver::Version::parse(version).is_err() {
        return Err(bad("invalid name or version"));
    }
    let source = super::source_or_404(db, source_id).await?;
    if source.kind == "team" {
        let rel = format!("{}/{name}/{version}", kind.dir());
        let message = format!("Unpublish {} {name} {version}", kind.as_str());
        sources::team_write(db, data_dir, &source, move |repo| {
            let dir = repo.join(&rel);
            if !dir.is_dir() {
                return Ok(None);
            }
            std::fs::remove_dir_all(&dir)?;
            if let Some(parent) = dir.parent()
                && std::fs::read_dir(parent)?.next().is_none()
            {
                std::fs::remove_dir(parent)?;
            }
            Ok(Some(message.clone()))
        })
        .await
        .map_err(|e| SkillError::Upstream(e.to_string()))?;
    } else {
        let identity = hub::identity(db, data_dir).await?;
        hub::HubClient::new(&sources::hub_base_url(&source))?
            .yank(&identity, name, version)
            .await?;
    }
    db.mark_assistant_unpublished(name, version, &source.id)
        .await?;
    Ok(())
}

/// Unpublish `name` from the public marketplace: `version`, or every
/// listed one. Returns the versions taken out.
pub async fn unpublish_public(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    kind: Kind,
    name: &str,
    version: Option<&str>,
) -> SkillResult<Vec<String>> {
    let source = super::collab::public_source(db).await?;
    let versions = match version {
        Some(v) => vec![v.to_string()],
        None => remote_index(db, data_dir, &source, kind)
            .await?
            .skills
            .into_iter()
            .find(|s| s.name == name)
            .map(|s| s.versions)
            .ok_or_else(|| missing(format!("'{name}' is not published")))?,
    };
    for v in &versions {
        unpublish(db, data_dir, actor, &source.id, kind, name, v).await?;
    }
    Ok(versions)
}
/// The published (not private, not yet unpublished) versions of `a`.
async fn live_publications(
    db: &Db,
    a: &Assistant,
) -> anyhow::Result<Vec<crate::db::crud::assistant_versions::Publication>> {
    Ok(db
        .assistant_publications(&a.id)
        .await?
        .into_iter()
        .filter(|p| !p.target_source_id.is_empty() && p.unpublished_at.is_none())
        .collect())
}
// ── Delete ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct DeleteSkill {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeletePlan {
    /// Installed skills only this assistant uses.
    pub skills_remove: Vec<DeleteSkill>,
    /// Skills that stay, and why.
    pub skills_stay: Vec<Value>,
    pub notes: usize,
    /// Versions this server published that can be unpublished.
    pub published: usize,
}

/// What deleting `a` could also remove.
pub async fn delete_plan(db: &Db, a: &Assistant) -> SkillResult<DeletePlan> {
    let mut skills_remove = Vec::new();
    let mut skills_stay = Vec::new();
    if let Some(sid) = a.session_id.as_deref() {
        let assigned = db.list_all_session_skills().await?;
        let groups = db.list_skill_groups().await?;
        let members = super::group_members(&groups, &db.list_skill_group_members().await?);
        let mut here: Vec<(String, (SkillRow, String))> =
            direct_skills(db, sid).await?.into_iter().collect();
        here.sort_by(|x, y| x.0.cmp(&y.0));
        for (name, (row, _)) in here {
            let others = assigned
                .iter()
                .filter(|r| r.session_id != sid && r.skill_id.as_deref() == Some(&row.id))
                .count();
            let why = if others > 0 {
                Some(format!(
                    "{others} other session{} use it",
                    if others == 1 { "" } else { "s" }
                ))
            } else if members.values().any(|m| m.contains(&name)) {
                Some("it is in a skill group".into())
            } else if row.source_id.is_none() {
                Some("it is your own skill".into())
            } else {
                None
            };
            match why {
                Some(why) => skills_stay.push(json!({ "name": name, "why": why })),
                None => skills_remove.push(DeleteSkill { id: row.id, name }),
            }
        }
    }
    Ok(DeletePlan {
        skills_remove,
        skills_stay,
        notes: notes_of(db, a).await?.len(),
        published: live_publications(db, a).await?.len(),
    })
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeleteOptions {
    #[serde(default)]
    pub remove_skills: bool,
    /// Keep its memory as a private memory item.
    #[serde(default)]
    pub keep_memory: bool,
    #[serde(default)]
    pub unpublish: bool,
}

/// What deleting an assistant also does, collected while the assistant is
/// still there ([`before_delete`]) and done once it is gone
/// ([`after_delete`]).
#[derive(Debug, Default)]
pub struct Leaving {
    /// Skills to remove once its session no longer uses them.
    pub skills: Vec<DeleteSkill>,
    /// The private memory item its notes were saved as.
    pub memory_item: Option<String>,
    pub unpublished: usize,
    /// What could not be done after the delete, in plain words.
    pub warnings: Vec<String>,
    /// Its notes, read before they go with the assistant.
    notes: Vec<MemoryNote>,
    /// Its name, for the memory item's description.
    name: String,
    /// The published versions to take out.
    live: Vec<crate::db::crud::assistant_versions::Publication>,
}

/// What deleting must read while the assistant is still there. It changes
/// nothing: a failure here (or a delete that then fails) leaves the
/// assistant, its notes and everything it published exactly as they were.
/// Unpublishing a version at the hub can't be undone, so [`after_delete`]
/// does it only once the assistant is gone.
pub async fn before_delete(
    db: &Db,
    actor: &Actor,
    a: &Assistant,
    options: &DeleteOptions,
) -> SkillResult<Leaving> {
    actor.require_admin("deleting an assistant is")?;
    if a.is_default {
        return Err(bad(
            "the default assistant can't be deleted; make another one the default first",
        ));
    }
    let mut out = Leaving {
        name: a.name.clone(),
        ..Default::default()
    };
    if options.remove_skills {
        out.skills = delete_plan(db, a).await?.skills_remove;
    }
    if options.keep_memory
        && let Some(sid) = a.session_id.as_deref()
        && let Some(assistant) = crate::service::assistants::resolve(db, Some(&a.id)).await?
        && assistant.session_id() == sid
    {
        out.notes = memory_items::export_preview(db, &assistant)
            .await?
            .into_iter()
            .map(|n| MemoryNote::new(&n.category, &n.text))
            .collect();
        out.notes.truncate(format::MAX_MEMORY_NOTES);
    }
    if options.unpublish {
        out.live = live_publications(db, a).await?;
    }
    Ok(out)
}

/// After the assistant is gone: save its memory as an item, take its
/// published versions out, remove the skills picked before the delete (if
/// still unused). Returns the skills removed. A step that fails is a
/// warning in `leaving`, not an error: the assistant is already deleted.
pub async fn after_delete(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    leaving: &mut Leaving,
) -> Vec<String> {
    if !leaving.notes.is_empty() {
        let item = memory_items::create(
            db,
            actor,
            memory_items::MemoryItemInput {
                name: String::new(),
                description: format!("{} memory", leaving.name),
                notes: std::mem::take(&mut leaving.notes),
            },
        )
        .await;
        match item {
            Ok(item) => leaving.memory_item = Some(item.name),
            Err(e) => leaving
                .warnings
                .push(format!("Its memory could not be saved as an item: {e}")),
        }
    }
    for p in std::mem::take(&mut leaving.live) {
        match unpublish(
            db,
            data_dir,
            actor,
            &p.target_source_id,
            Kind::Assistant,
            &p.preset_name,
            &p.version,
        )
        .await
        {
            Ok(()) => leaving.unpublished += 1,
            Err(e) => leaving.warnings.push(format!(
                "{}@{} could not be unpublished: {e}",
                p.preset_name, p.version
            )),
        }
    }
    let mut removed = Vec::new();
    let assigned = match db.list_all_session_skills().await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("assistant delete: listing skill use: {e:#}");
            return removed;
        }
    };
    for s in &leaving.skills {
        if assigned
            .iter()
            .any(|r| r.skill_id.as_deref() == Some(&s.id))
        {
            continue;
        }
        match super::unsubscribe(db, actor, Kind::Skill, &s.id).await {
            Ok(()) => removed.push(s.name.clone()),
            Err(e) => tracing::warn!("assistant delete: removing {}: {e}", s.name),
        }
    }
    removed
}

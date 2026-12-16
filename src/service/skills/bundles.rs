//! Assistant bundles: an assistant published together with the skills and
//! memory it brings, and installed with them. Contract:
//! `peckboard-skills-hub/API.md` → "Dependencies (Per-Part Scope)".
//!
//! - **Publishing** ([`publish_plan`], [`check`], [`publish`]) turns an
//!   assistant into a preset whose `requires:` lines pin each part to a
//!   version and a source, and that source is also the part's scope: `hub`
//!   (everyone), `team:<id>` (that team's skill source, never the public
//!   hub) or `local` (private presets only). No part is shared more widely
//!   than the assistant. Parts go out first and the preset last, so a
//!   failure half-way never leaves a preset pointing at parts that are not
//!   there.
//! - **Installing** ([`plan`], [`install`]) resolves each part for *this*
//!   server: a team part only if this server is a verified member of that
//!   team (its own team list, never the hub's word) and has a skill source
//!   linked to it. One confirmation covers the assistant, its skills and its
//!   memory.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::format::{self, DepKind, DepSource, MemoryNote, PresetBody, PresetDependency, Scope};
use super::{
    Actor, CreateSkill, Kind, SkillError, SkillResult, UpdateSkill, bad, collab, fetch_remote,
    guard, memory_items, missing, remote_index, row_kind, sources,
};
use crate::db::Db;
use crate::db::crud::assistants::{
    AssistantError, DEFAULT_SPEECH_RATE, MAX_ASSISTANT_NAME_CHARS, NewAssistant,
};
use crate::db::models::{Assistant, SkillRow, SkillSourceRow};
use crate::service::assistants::AssistantRef;
use crate::state::AppState;

// ── Teams and their sources ─────────────────────────────────────────────

/// The teams this server is a verified member of: `(id, name)`. The local
/// list is the authority, never the hub.
pub async fn member_teams(db: &Db) -> anyhow::Result<Vec<(String, String)>> {
    Ok(db
        .list_teams()
        .await?
        .into_iter()
        .filter(|t| t.state == "member")
        .map(|t| (t.id, t.name))
        .collect())
}

/// Whether this server is a verified member of `team_id`.
pub async fn is_member(db: &Db, team_id: &str) -> anyhow::Result<bool> {
    Ok(member_teams(db).await?.iter().any(|(id, _)| id == team_id))
}

fn linked_source<'a>(all: &'a [SkillSourceRow], team_id: &str) -> Option<&'a SkillSourceRow> {
    all.iter()
        .find(|s| s.kind == "team" && s.team_id.as_deref() == Some(team_id))
}

/// Bring a team source's clone up to date before reading it; a source that
/// cannot be reached is read as it was last synced.
async fn refresh_clone(db: &Db, data_dir: &Path, source: &SkillSourceRow) {
    if source.kind == "team"
        && let Err(e) = sources::sync_team(db, data_dir, source).await
    {
        tracing::warn!("bundle: syncing {} failed: {e:#}", source.name);
    }
}

fn version_gt(a: &str, b: &str) -> bool {
    match (semver::Version::parse(a), semver::Version::parse(b)) {
        (Ok(a), Ok(b)) => a > b,
        _ => false,
    }
}

/// What `target` holds at `name@version`: `Some(true)` exactly this content,
/// `Some(false)` something else, `None` nothing.
#[allow(clippy::too_many_arguments)]
async fn holds(
    db: &Db,
    data_dir: &Path,
    target: &SkillSourceRow,
    kind: Kind,
    name: &str,
    version: &str,
    description: &str,
    body: &str,
) -> SkillResult<Option<bool>> {
    let index = remote_index(db, data_dir, target, kind).await?;
    let listed = index
        .skills
        .iter()
        .any(|s| s.name == name && s.versions.iter().any(|v| v == version));
    if !listed {
        return Ok(None);
    }
    let doc = fetch_remote(db, data_dir, target, kind, name, version).await?;
    Ok(Some(
        doc.body.trim_end() == body.trim_end() && doc.description.trim() == description.trim(),
    ))
}

// ── Publish: what can go where ──────────────────────────────────────────

/// A skill attached to the assistant, as the wizard lists it.
#[derive(Debug, Clone, Serialize)]
pub struct PublishSkill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    /// The text that goes out when it is published now.
    pub body: String,
    /// `local`, `team` or `public`.
    pub origin: &'static str,
    /// For a team skill: the team its source is linked to.
    pub team_id: Option<String>,
    pub source_name: Option<String>,
    /// Why it can't be shared as it is (it can still be left out).
    pub problem: Option<String>,
}

/// The skills the assistant uses, each with where it comes from.
async fn attached_skills(db: &Db, assistant: &AssistantRef) -> SkillResult<Vec<PublishSkill>> {
    let all_sources = db.list_skill_sources().await?;
    let hub_id = collab::public_source(db).await.ok().map(|s| s.id);
    let mine = member_teams(db).await?;
    let mut out = Vec::new();
    for r in super::session::resolve(db, assistant.session_id()).await? {
        let row = r.skill;
        let body = db
            .get_skill_version(&row.id, &r.version)
            .await?
            .map(|v| v.body)
            .unwrap_or_default();
        let source = row
            .source_id
            .as_deref()
            .and_then(|id| all_sources.iter().find(|s| s.id == id));
        let (origin, team_id, problem) = match source {
            None => ("local", None, None),
            Some(s) if s.kind == "team" => {
                let team = s
                    .team_id
                    .clone()
                    .filter(|t| mine.iter().any(|(id, _)| id == t));
                let problem = team.is_none().then(|| {
                    format!(
                        "Link the source “{}” to one of your teams in Marketplace → Installed → Sources to share it.",
                        s.name
                    )
                });
                ("team", team, problem)
            }
            Some(s) => {
                let problem = (hub_id.as_deref() != Some(s.id.as_str()))
                    .then(|| format!("It comes from “{}”, not the public hub.", s.name));
                ("public", None, problem)
            }
        };
        out.push(PublishSkill {
            id: row.id,
            name: row.name,
            description: row.description,
            version: r.version,
            body,
            origin,
            team_id,
            source_name: source.map(|s| s.name.clone()),
            problem,
        });
    }
    Ok(out)
}

/// `GET /api/assistants/{id}/publish-plan`: what the wizard shows.
pub async fn publish_plan(db: &Db, assistant: &AssistantRef) -> SkillResult<Value> {
    let a = assistant.assistant();
    let all_sources = db.list_skill_sources().await?;
    let previous = previous_publish(db, assistant, &all_sources).await?;
    let teams: Vec<Value> = member_teams(db)
        .await?
        .into_iter()
        .map(|(id, name)| {
            let s = linked_source(&all_sources, &id);
            json!({
                "id": id,
                "name": name,
                "source_id": s.map(|s| s.id.clone()),
                "source_name": s.map(|s| s.name.clone()),
            })
        })
        .collect();
    let public = collab::public_source(db)
        .await
        .ok()
        .map(|s| json!({ "id": s.id, "name": s.name }));
    Ok(json!({
        "assistant": { "id": a.id, "name": a.name, "job": a.job, "color": a.color },
        "teams": teams,
        "public_source": public,
        "skills": attached_skills(db, assistant).await?,
        "memory": memory_items::export_preview(db, assistant).await?,
        "previous": previous,
    }))
}

/// The choices of the last publish of this assistant (so "Publish new
/// version" starts from them) with suggested changelog lines; `null` when
/// it was never published.
async fn previous_publish(
    db: &Db,
    assistant: &AssistantRef,
    all: &[SkillSourceRow],
) -> SkillResult<Value> {
    let a = assistant.assistant();
    let Some(last) = db
        .assistant_publications(&a.id)
        .await?
        .into_iter()
        .find(|p| p.unpublished_at.is_none())
    else {
        return Ok(Value::Null);
    };
    let (mut body, mut summary) = (PresetBody::default(), String::new());
    if let Some(row) = db
        .find_skill(None, &last.preset_name)
        .await?
        .filter(|r| row_kind(r) == Kind::Assistant)
        && let Some(v) = db.get_skill_version(&row.id, &last.version).await?
    {
        body = format::parse_preset_body(&v.body);
        summary = row.description;
    }
    let (scope, team_id) = match all.iter().find(|s| s.id == last.target_source_id) {
        Some(s) if s.kind == "team" => ("team", s.team_id.clone()),
        Some(_) => ("public", None),
        None => ("private", None),
    };
    let share = |source: &DepSource| match source {
        DepSource::Hub => ("public", None),
        DepSource::Team(t) => ("team", Some(t.clone())),
        DepSource::Local => ("private", None),
    };
    let deps = body.dependencies().unwrap_or_default();
    let attached = attached_skills(db, assistant).await?;
    let skills: Vec<Value> = attached
        .iter()
        .map(|s| {
            match deps
                .iter()
                .find(|d| d.kind == DepKind::Skill && d.name == s.name)
            {
                Some(d) => {
                    let (scope, team) = share(&d.source);
                    json!({ "id": s.id, "scope": scope, "team_id": team })
                }
                None => json!({ "id": s.id, "scope": "out" }),
            }
        })
        .collect();
    let memory = match deps.iter().find(|d| d.kind == DepKind::Memory) {
        Some(d) => {
            let (scope, team) = share(&d.source);
            json!({ "scope": scope, "team_id": team })
        }
        None => json!({ "scope": "out" }),
    };
    let mut changes = Vec::new();
    if !body.job.trim().is_empty() && body.job.trim() != a.job.trim() {
        changes.push("New job text".to_string());
    }
    for s in &attached {
        match deps
            .iter()
            .find(|d| d.kind == DepKind::Skill && d.name == s.name)
        {
            None => changes.push(format!("Adds skill {} {}", s.name, s.version)),
            Some(d) if d.version != s.version => {
                changes.push(format!("{} {} → {}", s.name, d.version, s.version))
            }
            Some(_) => {}
        }
    }
    for d in deps.iter().filter(|d| d.kind == DepKind::Skill) {
        if !attached.iter().any(|s| s.name == d.name) {
            changes.push(format!("Drops skill {}", d.name));
        }
    }
    changes.truncate(format::MAX_CHANGES);
    Ok(json!({
        "preset_name": last.preset_name,
        "version": last.version,
        "scope": scope,
        "team_id": team_id,
        "summary": summary,
        "skills": skills,
        "memory": memory,
        "changes": changes,
    }))
}

/// Who an assistant or one of its parts is shared with. `Out` = not part of
/// the published bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Share {
    Public,
    Team,
    #[default]
    Private,
    Out,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SkillChoice {
    pub id: String,
    pub scope: Share,
    #[serde(default)]
    pub team_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MemoryChoice {
    pub scope: Share,
    #[serde(default)]
    pub team_id: Option<String>,
    /// The notes the user kept after reading them.
    #[serde(default)]
    pub notes: Vec<MemoryNote>,
}

/// The wizard's answers.
#[derive(Debug, Clone, Deserialize)]
pub struct PublishInput {
    pub scope: Share,
    #[serde(default)]
    pub team_id: Option<String>,
    /// One line saying what the assistant is for.
    #[serde(default)]
    pub summary: String,
    /// One per attached skill; an attached skill not listed is left out.
    #[serde(default)]
    pub skills: Vec<SkillChoice>,
    #[serde(default)]
    pub memory: Option<MemoryChoice>,
    /// The changelog lines of this version.
    #[serde(default)]
    pub changes: Vec<String>,
}

/// A local skill that has to be published before the preset.
struct Upload {
    id: String,
    name: String,
    version: String,
    target: SkillSourceRow,
}

struct MemoryOut {
    notes: Vec<MemoryNote>,
    /// `None` = saved on this server only.
    target: Option<SkillSourceRow>,
    /// How the preset refers to it; `None` = it does not.
    source: Option<DepSource>,
}

/// A checked publish: everything that will happen, in order.
struct Planned {
    scope: Scope,
    preset_target: Option<SkillSourceRow>,
    uploads: Vec<Upload>,
    skills: Vec<PresetDependency>,
    memory: Option<MemoryOut>,
    left_out: Vec<String>,
    title: String,
    slug: String,
    summary: String,
    preset: PresetBody,
    changes: Vec<String>,
    /// Why it can't go out as chosen.
    problems: Vec<Value>,
}

fn problem(part: &str, message: impl Into<String>) -> Value {
    json!({ "part": part, "message": message.into() })
}

fn dep_where(source: &DepSource) -> String {
    source.to_string()
}

/// The verified team `team_id` and the source linked to it.
fn team_target(
    teams: &[(String, String)],
    all: &[SkillSourceRow],
    team_id: Option<&str>,
) -> Result<(String, SkillSourceRow), String> {
    let id = team_id.ok_or_else(|| "Choose which team.".to_string())?;
    let (_, name) = teams
        .iter()
        .find(|(t, _)| t == id)
        .ok_or_else(|| "This PeckBoard is not a member of that team.".to_string())?;
    let source = linked_source(all, id).ok_or_else(|| {
        format!(
            "No skill source is linked to {name}. Link one in Marketplace → Installed → Sources."
        )
    })?;
    Ok((id.to_string(), source.clone()))
}

/// The name `a`'s preset is filed under: its name as a slug, so a rename or
/// a republish keeps the same preset. A name with no ASCII letter or digit
/// (`Ångström`, `日本語`) has no slug of its own and gets `assistant-<id>`; a
/// slug another assistant already published under, or a preset of this
/// server that is not this assistant's, gets `-<id>` added. Either way one
/// assistant's publish never adds a version to another's preset.
pub(super) async fn preset_slug(db: &Db, a: &Assistant, title: &str) -> SkillResult<String> {
    let short: String =
        a.id.chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
    let base = super::presets::slugify_or(title, "");
    if base.is_empty() {
        return Ok(format!("assistant-{short}"));
    }
    let publishers = db.assistants_publishing(&base).await?;
    let mine = publishers.contains(&a.id);
    let taken = if publishers.iter().any(|id| id != &a.id) {
        true
    } else if mine {
        false
    } else {
        db.find_skill(None, &base)
            .await?
            .is_some_and(|row| row_kind(&row) == Kind::Assistant)
    };
    if !taken {
        return Ok(base);
    }
    let stem: String = base.chars().take(47).collect();
    Ok(format!("{}-{short}", stem.trim_end_matches('-')))
}
async fn plan_publish(
    db: &Db,
    data_dir: &Path,
    assistant: &AssistantRef,
    input: &PublishInput,
) -> SkillResult<Planned> {
    let a = assistant.assistant();
    let all_sources = db.list_skill_sources().await?;
    let teams = member_teams(db).await?;
    let mut problems = Vec::new();

    let (scope, preset_target) = match input.scope {
        Share::Private => (Scope::Private, None),
        Share::Team => {
            let (id, source) =
                team_target(&teams, &all_sources, input.team_id.as_deref()).map_err(bad)?;
            (Scope::Team(id), Some(source))
        }
        Share::Public => (Scope::Public, Some(collab::public_source(db).await?)),
        Share::Out => return Err(bad("choose who the assistant is shared with")),
    };
    if a.job.trim().is_empty() {
        return Err(bad(format!(
            "{} has no job yet. Write one under General first.",
            a.name
        )));
    }

    let attached = attached_skills(db, assistant).await?;
    if let Some(unknown) = input
        .skills
        .iter()
        .find(|c| !attached.iter().any(|s| s.id == c.id))
    {
        return Err(bad(format!(
            "{} does not use the skill {}",
            a.name, unknown.id
        )));
    }
    let mut uploads = Vec::new();
    let mut skills = Vec::new();
    let mut left_out = Vec::new();
    for skill in &attached {
        let choice = input.skills.iter().find(|c| c.id == skill.id);
        let want = choice.map_or(Share::Out, |c| c.scope);
        // "Only me" in a shared assistant: it stays here, so it is not part
        // of what is published.
        if want == Share::Out || (want == Share::Private && scope != Scope::Private) {
            left_out.push(skill.name.clone());
            continue;
        }
        let dep = |source: DepSource| PresetDependency {
            kind: DepKind::Skill,
            name: skill.name.clone(),
            version: skill.version.clone(),
            source,
        };
        // Already public: a pinned requirement, nothing to upload.
        if skill.origin == "public" && skill.problem.is_none() {
            skills.push(dep(DepSource::Hub));
            continue;
        }
        if scope == Scope::Private {
            skills.push(dep(DepSource::Local));
            continue;
        }
        if skill.origin == "public" {
            problems.push(problem(
                &skill.name,
                skill.problem.clone().unwrap_or_default(),
            ));
            continue;
        }
        match want {
            Share::Public => {
                if skill.origin == "team" {
                    problems.push(problem(
                        &skill.name,
                        "A team skill can be shared with its team at most.",
                    ));
                    continue;
                }
                if scope != Scope::Public {
                    problems.push(problem(
                        &skill.name,
                        "A part can't be shared more widely than the assistant.",
                    ));
                    continue;
                }
                let Some(target) = preset_target.clone() else {
                    continue;
                };
                uploads.push(Upload {
                    id: skill.id.clone(),
                    name: skill.name.clone(),
                    version: skill.version.clone(),
                    target,
                });
                skills.push(dep(DepSource::Hub));
            }
            Share::Team => {
                let wanted = choice
                    .and_then(|c| c.team_id.clone())
                    .or_else(|| skill.team_id.clone());
                let (team, source) = match team_target(&teams, &all_sources, wanted.as_deref()) {
                    Ok(t) => t,
                    Err(m) => {
                        problems.push(problem(&skill.name, m));
                        continue;
                    }
                };
                if let Scope::Team(own) = &scope
                    && own != &team
                {
                    problems.push(problem(
                        &skill.name,
                        "A team assistant can only bring parts from its own team.",
                    ));
                    continue;
                }
                if skill.origin == "team" {
                    if skill.team_id.as_deref() != Some(team.as_str()) {
                        problems.push(problem(
                            &skill.name,
                            skill
                                .problem
                                .clone()
                                .unwrap_or_else(|| "It belongs to another team.".into()),
                        ));
                        continue;
                    }
                } else {
                    uploads.push(Upload {
                        id: skill.id.clone(),
                        name: skill.name.clone(),
                        version: skill.version.clone(),
                        target: source,
                    });
                }
                skills.push(dep(DepSource::Team(team)));
            }
            Share::Private | Share::Out => {}
        }
    }

    let mut memory = None;
    if let Some(m) = &input.memory
        && m.scope != Share::Out
    {
        let notes: Vec<MemoryNote> = m
            .notes
            .iter()
            .map(|n| MemoryNote::new(&n.category, &n.text))
            .filter(|n| !n.text.is_empty())
            .collect();
        if !notes.is_empty() {
            format::validate_memory_notes(&notes).map_err(bad)?;
            match m.scope {
                Share::Public => match preset_target.clone() {
                    Some(target) if scope == Scope::Public => {
                        memory = Some(MemoryOut {
                            notes,
                            target: Some(target),
                            source: Some(DepSource::Hub),
                        });
                    }
                    _ => problems.push(problem(
                        "Memory",
                        "Memory can't be shared more widely than the assistant.",
                    )),
                },
                Share::Private => {
                    memory = Some(MemoryOut {
                        notes,
                        target: None,
                        source: (scope == Scope::Private).then_some(DepSource::Local),
                    });
                }
                Share::Team => match team_target(&teams, &all_sources, m.team_id.as_deref()) {
                    Ok((team, source)) => {
                        let allowed = match &scope {
                            Scope::Public => true,
                            Scope::Team(own) => own == &team,
                            Scope::Private => false,
                        };
                        if allowed {
                            memory = Some(MemoryOut {
                                notes,
                                target: Some(source),
                                source: Some(DepSource::Team(team)),
                            });
                        } else {
                            problems.push(problem(
                                "Memory",
                                "Memory can't be shared more widely than the assistant.",
                            ));
                        }
                    }
                    Err(m) => problems.push(problem("Memory", m)),
                },
                Share::Out => {}
            }
        }
    }

    let title: String = a.name.trim().to_string();
    let slug = preset_slug(db, a, &title).await?;
    let changes: Vec<String> = input
        .changes
        .iter()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect();
    format::changelog(&sources::with_changes("---\n---\n", &changes)).map_err(bad)?;
    let summary = match input.summary.trim() {
        "" => format!("The assistant {title}."),
        s => s.to_string(),
    };
    let mut requires: Vec<String> = skills.iter().map(PresetDependency::line).collect();
    if let Some(source) = memory.as_ref().and_then(|m| m.source.clone()) {
        requires.push(
            PresetDependency {
                kind: DepKind::Memory,
                name: format!("{slug}-memory"),
                version: "1.0.0".into(),
                source,
            }
            .line(),
        );
    }
    let preset = PresetBody {
        title: title.clone(),
        assistant_name: title.clone(),
        color: a
            .color
            .clone()
            .filter(|c| format::valid_color(c))
            .unwrap_or_else(|| format::DEFAULT_PRESET_COLOR.to_string()),
        job: a.job.trim().to_string(),
        requires,
    };
    format::validate_preset(&preset).map_err(bad)?;
    format::check_part_scopes(&preset, &scope).map_err(bad)?;

    // The content check on everything that leaves this server, before any of
    // it does: a refusal half-way would leave some parts out in the open.
    for up in &uploads {
        refresh_clone(db, data_dir, &up.target).await;
        let skill = attached
            .iter()
            .find(|s| s.id == up.id)
            .ok_or_else(|| missing("the skill went away"))?;
        let meta = format!("{}\n{}", skill.name, skill.description);
        let findings = guard::check_document(db, &meta, &skill.body).await;
        if !findings.is_empty() {
            problems.push(json!({
                "part": skill.name,
                "message": "The content check found something to remove before sharing.",
                "findings": findings,
            }));
        }
        if holds(
            db,
            data_dir,
            &up.target,
            Kind::Skill,
            &up.name,
            &up.version,
            &skill.description,
            &skill.body,
        )
        .await?
            == Some(false)
        {
            problems.push(problem(
                &up.name,
                format!(
                    "{}@{} is already published in {} with different content. Change the skill's version first.",
                    up.name, up.version, up.target.name
                ),
            ));
        }
    }
    if let Some(m) = &memory
        && m.target.is_some()
    {
        // The hub also refuses personal details (phone numbers, passwords
        // said in words, addresses): find them before any part goes out.
        let findings = if m.source == Some(DepSource::Hub) {
            let texts: Vec<String> = m.notes.iter().map(|n| n.text.clone()).collect();
            guard::check_notes(db, &texts)
                .await
                .into_iter()
                .enumerate()
                .flat_map(|(i, found)| {
                    found
                        .into_iter()
                        .map(move |f| guard::Finding { line: i + 1, ..f })
                })
                .collect()
        } else {
            guard::check_document(db, &title, &format::serialize_memory_notes(&m.notes)).await
        };
        if !findings.is_empty() {
            problems.push(json!({
                "part": "Memory",
                "message": "The content check found something in the notes. Untick that note.",
                "findings": findings,
            }));
        }
    }
    if preset_target.is_some() {
        let meta = format!("{slug}\n{summary}\n{title}\n{}", changes.join("\n"));
        let findings = guard::check_document(db, &meta, &preset.job).await;
        if !findings.is_empty() {
            problems.push(json!({
                "part": title,
                "message": "The content check found something in the job text.",
                "findings": findings,
            }));
        }
    }

    Ok(Planned {
        scope,
        preset_target,
        uploads,
        skills,
        memory,
        left_out,
        title,
        slug,
        summary,
        preset,
        changes,
        problems,
    })
}

fn where_of(scope: &Scope) -> String {
    match scope {
        Scope::Public => "hub".into(),
        Scope::Team(id) => format!("team:{id}"),
        Scope::Private => "local".into(),
    }
}

/// `POST /api/assistants/{id}/publish/check`: the same checks as
/// [`publish`] without sending anything. `{ok, problems, parts, left_out}`.
pub async fn check(
    db: &Db,
    data_dir: &Path,
    assistant: &AssistantRef,
    input: &PublishInput,
) -> SkillResult<Value> {
    let p = plan_publish(db, data_dir, assistant, input).await?;
    let mut parts: Vec<Value> = p
        .skills
        .iter()
        .map(|d| {
            json!({
                "kind": "skill", "name": d.name, "version": d.version,
                "where": dep_where(&d.source),
            })
        })
        .collect();
    if let Some(m) = &p.memory {
        parts.push(json!({
            "kind": "memory",
            "name": format!("{}-memory", p.slug),
            "notes": m.notes.len(),
            "where": m.source.as_ref().map(dep_where)
                .unwrap_or_else(|| "local".into()),
        }));
    }
    Ok(json!({
        "ok": p.problems.is_empty(),
        "problems": p.problems,
        "preset": { "name": p.slug, "title": p.title, "where": where_of(&p.scope) },
        "parts": parts,
        "left_out": p.left_out,
    }))
}

/// A publish that stopped: why, and what had already gone out (the preset is
/// published last, so nothing points at a missing part).
pub struct PublishError {
    pub error: SkillError,
    pub published: Vec<Value>,
    pub problems: Vec<Value>,
}

impl From<SkillError> for PublishError {
    fn from(error: SkillError) -> Self {
        PublishError {
            error,
            published: Vec::new(),
            problems: Vec::new(),
        }
    }
}

/// Save `body` as the newest version of this server's own item `base`
/// (a preset or memory item), at a version `target` does not already hold
/// with other content. Returns `(row id, name, version)`.
#[allow(clippy::too_many_arguments)]
async fn save_item(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    kind: Kind,
    base: &str,
    description: &str,
    body: &str,
    target: Option<&SkillSourceRow>,
) -> SkillResult<(String, String, String)> {
    // The name: `base`, unless something of another kind has it here.
    let mut name = base.to_string();
    let mut n = 2;
    let existing = loop {
        match db.find_skill(None, &name).await? {
            Some(row) if row_kind(&row) != kind => {
                name = format!("{base}-{n}");
                n += 1;
            }
            other => break other,
        }
    };
    let remote_latest = match target {
        Some(t) => {
            refresh_clone(db, data_dir, t).await;
            remote_index(db, data_dir, t, kind)
                .await?
                .skills
                .iter()
                .find(|s| s.name == name)
                .and_then(|s| s.latest_version())
        }
        None => None,
    };
    let unchanged = match &existing {
        Some(row) => {
            row.description.trim() == description.trim()
                && db
                    .get_skill_version(&row.id, &row.version)
                    .await?
                    .is_some_and(|v| v.body.trim_end() == body.trim_end())
        }
        None => false,
    };
    // The newest version anyone has under this name.
    let mut newest = existing.as_ref().map(|r| r.version.clone());
    if let Some(r) = &remote_latest
        && newest.as_deref().is_none_or(|v| version_gt(r, v))
    {
        newest = Some(r.clone());
    }
    let next = |v: &str| format::bump_version(v, "patch").map_err(bad);
    let version = match (&existing, unchanged) {
        (Some(row), true) => {
            let taken = match target {
                Some(t) => {
                    holds(
                        db,
                        data_dir,
                        t,
                        kind,
                        &name,
                        &row.version,
                        description,
                        body,
                    )
                    .await?
                        == Some(false)
                }
                None => false,
            };
            if taken {
                next(newest.as_deref().unwrap_or(&row.version))?
            } else {
                row.version.clone()
            }
        }
        (Some(_), false) => next(newest.as_deref().unwrap_or("1.0.0"))?,
        (None, _) => match &remote_latest {
            None => "1.0.0".to_string(),
            Some(latest) => {
                let same = match target {
                    Some(t) => {
                        holds(db, data_dir, t, kind, &name, latest, description, body).await?
                            == Some(true)
                    }
                    None => false,
                };
                if same { latest.clone() } else { next(latest)? }
            }
        },
    };
    let id = match existing {
        None => super::create(
            db,
            actor,
            kind,
            CreateSkill {
                name: name.clone(),
                description: description.to_string(),
                body: body.to_string(),
                version: Some(version.clone()),
                ..Default::default()
            },
        )
        .await?
        .id
        .unwrap_or_default(),
        Some(row) => {
            if version != row.version {
                super::update(
                    db,
                    actor,
                    kind,
                    &row.id,
                    UpdateSkill {
                        description: Some(description.to_string()),
                        body: Some(body.to_string()),
                        version: Some(version.clone()),
                        ..Default::default()
                    },
                )
                .await?;
            }
            row.id
        }
    };
    Ok((id, name, version))
}

/// Publish item `id` to `target` unless it already holds exactly this.
#[allow(clippy::too_many_arguments)]
async fn push(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    kind: Kind,
    id: &str,
    name: &str,
    version: &str,
    target: &SkillSourceRow,
    changes: &[String],
) -> SkillResult<Option<String>> {
    let row = db
        .get_skill(id, kind)
        .await?
        .ok_or_else(|| missing(format!("{name} went away")))?;
    let body = db
        .get_skill_version(id, version)
        .await?
        .map(|v| v.body)
        .unwrap_or_default();
    if holds(
        db,
        data_dir,
        target,
        kind,
        name,
        version,
        &row.description,
        &body,
    )
    .await?
        == Some(true)
    {
        return Ok(None);
    }
    let out =
        super::publish_with_changes(db, data_dir, actor, kind, id, &target.id, changes).await?;
    Ok(out["url"].as_str().map(str::to_string))
}

/// `POST /api/assistants/{id}/publish`: skills, then memory, then the preset.
pub async fn publish(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    assistant: &AssistantRef,
    input: &PublishInput,
) -> Result<Value, PublishError> {
    let p = plan_publish(db, data_dir, assistant, input).await?;
    if let Some(first) = p.problems.first() {
        let message = format!(
            "{}: {}",
            first["part"].as_str().unwrap_or("Check"),
            first["message"].as_str().unwrap_or("can't be shared")
        );
        return Err(PublishError {
            error: SkillError::BadRequest(message),
            published: Vec::new(),
            problems: p.problems,
        });
    }
    let mut published: Vec<Value> = Vec::new();
    macro_rules! step {
        ($e:expr) => {
            match $e {
                Ok(v) => v,
                Err(error) => {
                    return Err(PublishError {
                        error,
                        published,
                        problems: Vec::new(),
                    })
                }
            }
        };
    }
    for up in &p.uploads {
        step!(
            push(
                db,
                data_dir,
                actor,
                Kind::Skill,
                &up.id,
                &up.name,
                &up.version,
                &up.target,
                &[],
            )
            .await
        );
        published.push(json!({
            "kind": "skill", "name": up.name, "version": up.version, "to": up.target.name,
        }));
    }

    let mut requires: Vec<String> = p.skills.iter().map(PresetDependency::line).collect();
    if let Some(m) = &p.memory {
        let (id, name, version) = step!(
            save_item(
                db,
                data_dir,
                actor,
                Kind::Memory,
                &format!("{}-memory", p.slug),
                &format!("What {} remembers", p.title),
                &format::serialize_memory_notes(&m.notes),
                m.target.as_ref(),
            )
            .await
        );
        if let Some(target) = &m.target {
            step!(
                push(
                    db,
                    data_dir,
                    actor,
                    Kind::Memory,
                    &id,
                    &name,
                    &version,
                    target,
                    &[],
                )
                .await
            );
            published.push(json!({
                "kind": "memory", "name": name, "version": version, "to": target.name,
            }));
        }
        if let Some(source) = &m.source {
            requires.push(
                PresetDependency {
                    kind: DepKind::Memory,
                    name,
                    version,
                    source: source.clone(),
                }
                .line(),
            );
        }
    }

    let preset = PresetBody {
        requires,
        ..p.preset.clone()
    };
    step!(format::check_part_scopes(&preset, &p.scope).map_err(bad));
    let (id, name, version) = step!(
        save_item(
            db,
            data_dir,
            actor,
            Kind::Assistant,
            &p.slug,
            &p.summary,
            &format::serialize_preset_body(&preset),
            p.preset_target.as_ref(),
        )
        .await
    );
    let mut url = None;
    if let Some(target) = &p.preset_target {
        url = step!(
            push(
                db,
                data_dir,
                actor,
                Kind::Assistant,
                &id,
                &name,
                &version,
                target,
                &p.changes,
            )
            .await
        );
        published.push(json!({
            "kind": "assistant", "name": name, "version": version, "to": target.name,
        }));
    }
    // What this server published for the assistant, for its Versions tab.
    let record = crate::db::crud::assistant_versions::Publication {
        assistant_id: assistant.assistant().id.clone(),
        preset_name: name.clone(),
        version: version.clone(),
        target_source_id: p
            .preset_target
            .as_ref()
            .map(|t| t.id.clone())
            .unwrap_or_default(),
        published_at: chrono::Utc::now().to_rfc3339(),
        unpublished_at: None,
    };
    if let Err(e) = db.add_assistant_publication(record).await {
        tracing::warn!("publish: recording the publication failed: {e:#}");
    }
    Ok(json!({
        "preset": {
            "id": id, "name": name, "version": version, "title": p.title,
            "where": where_of(&p.scope), "url": url,
        },
        "published": published,
        "left_out": p.left_out,
    }))
}

// ── Install ─────────────────────────────────────────────────────────────

/// One part of a bundle, resolved for this server.
#[derive(Debug, Clone, Serialize)]
pub struct PlanPart {
    pub kind: DepKind,
    pub name: String,
    /// The pinned version.
    pub version: String,
    pub source: DepSource,
    pub source_name: Option<String>,
    /// `new` (will be installed), `installed` (already here), `differs`
    /// (here at another version or with other text: keep or take),
    /// `not_included` (team members only) or `missing`.
    pub status: &'static str,
    pub installed_version: Option<String>,
    /// The source of the copy already here, when it is another one.
    pub installed_via: Option<String>,
    /// Plain words for `not_included` / `missing`.
    pub note: Option<String>,
    /// A skill's instructions, as they would be installed.
    pub text: Option<String>,
    /// A memory part's notes.
    pub notes: Option<Vec<MemoryNote>>,
    /// The skill already here (what "keep" attaches).
    #[serde(skip)]
    pub(crate) local_id: Option<String>,
    /// Where to subscribe from.
    #[serde(skip)]
    pub(crate) source_id: Option<String>,
}

/// What installing a preset would do here.
#[derive(Debug, Clone, Serialize)]
pub struct BundlePlan {
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    pub name: String,
    pub version: String,
    pub title: String,
    pub description: String,
    /// A free name to start with (the user may change it).
    pub assistant_name: String,
    pub color: String,
    pub job: String,
    pub parts: Vec<PlanPart>,
}

/// The preset `name` (from `source_id`, or this server's own) at `version`,
/// else its newest: `(version, description, body, source)`.
async fn preset_doc(
    db: &Db,
    data_dir: &Path,
    source_id: Option<&str>,
    name: &str,
    version: Option<&str>,
) -> SkillResult<(String, String, PresetBody, Option<SkillSourceRow>)> {
    let Some(source_id) = source_id else {
        let row = db
            .find_skill(None, name)
            .await?
            .filter(|r| row_kind(r) == Kind::Assistant)
            .ok_or_else(|| missing(format!("there is no preset named '{name}'")))?;
        let version = version.unwrap_or(&row.version).to_string();
        let body = db
            .get_skill_version(&row.id, &version)
            .await?
            .ok_or_else(|| missing(format!("{name}@{version} is not stored")))?
            .body;
        return Ok((
            version,
            row.description,
            format::parse_preset_body(&body),
            None,
        ));
    };
    let source = super::source_or_404(db, source_id).await?;
    refresh_clone(db, data_dir, &source).await;
    let index = remote_index(db, data_dir, &source, Kind::Assistant).await?;
    let entry = index
        .skills
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| missing(format!("'{name}' is not in {}", source.name)))?;
    // A version asked for that is no longer listed is an error, never the
    // newest one in its place: what the user was shown is what is installed.
    let version = match version.filter(|v| !v.is_empty()) {
        Some(v) if entry.versions.iter().any(|e| e == v) => v.to_string(),
        Some(v) => {
            return Err(missing(format!(
                "{name}@{v} is no longer listed in {}. Look at the preset again.",
                source.name
            )));
        }
        None => entry
            .latest_version()
            .ok_or_else(|| SkillError::Upstream(format!("'{name}' lists no versions")))?,
    };
    let doc = fetch_remote(db, data_dir, &source, Kind::Assistant, name, &version).await?;
    Ok((
        version,
        doc.description,
        format::parse_preset_body(&doc.body),
        Some(source),
    ))
}

/// The copy of skill `name` already here: the one from `source_id` first,
/// else any (local ones before others). `(row, effective version, body)`.
async fn local_copy(
    db: &Db,
    name: &str,
    source_id: Option<&str>,
) -> SkillResult<Option<(SkillRow, String, String)>> {
    let mut named: Vec<SkillRow> = db
        .list_skills(Kind::Skill)
        .await?
        .into_iter()
        .filter(|s| s.name == name)
        .collect();
    named.sort_by_key(|s| (s.source_id.as_deref() != source_id, s.source_id.is_some()));
    let Some(row) = named.into_iter().next() else {
        return Ok(None);
    };
    let sub = db.get_skill_subscription(&row.id).await?;
    let version = super::effective_version(&row, sub.as_ref());
    let body = db
        .get_skill_version(&row.id, &version)
        .await?
        .map(|v| v.body)
        .unwrap_or_default();
    Ok(Some((row, version, body)))
}

/// A name the assistant rules accept, from a preset's suggestion.
fn usable_name(suggested: &str, title: &str) -> String {
    for raw in [suggested, title] {
        let cleaned: String = raw
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\''))
            .skip_while(|c| !c.is_alphabetic())
            .take(MAX_ASSISTANT_NAME_CHARS)
            .collect();
        let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    "Helper".into()
}

/// `GET /api/assistant-presets/bundle`: the preset and each part resolved
/// for this server.
pub async fn plan(
    db: &Db,
    data_dir: &Path,
    source_id: Option<&str>,
    name: &str,
    version: Option<&str>,
) -> SkillResult<BundlePlan> {
    let (version, description, body, source) =
        preset_doc(db, data_dir, source_id, name, version).await?;
    let all_sources = db.list_skill_sources().await?;
    let teams = member_teams(db).await?;
    let known_teams = db.list_teams().await?;
    let source_name = |id: Option<&str>| id.and_then(|id| all_sources.iter().find(|s| s.id == id));
    let mut synced: HashSet<String> = source.iter().map(|s| s.id.clone()).collect();
    let mut parts = Vec::new();
    for dep in body.dependencies().map_err(bad)? {
        // `local` is this server's own item; only a private preset on this
        // server may name one. A shared preset (the hub refuses it, a team
        // source does not check) must never attach the installer's own
        // skills or copy its own memory into the new assistant.
        if dep.source == DepSource::Local && source.is_some() {
            parts.push(PlanPart {
                kind: dep.kind,
                name: dep.name.clone(),
                version: dep.version.clone(),
                source: dep.source.clone(),
                source_name: None,
                status: "missing",
                installed_version: None,
                installed_via: None,
                note: Some("a shared assistant can't use this server's own parts".into()),
                text: None,
                notes: None,
                local_id: None,
                source_id: None,
            });
            continue;
        }
        // Where this server would read the part from, or why it can't.
        let mut unavailable: Option<(&'static str, String)> = None;
        let mut from: Option<SkillSourceRow> = None;
        match &dep.source {
            DepSource::Hub => match collab::public_source(db).await {
                Ok(s) => from = Some(s),
                Err(e) => unavailable = Some(("missing", e.to_string())),
            },
            DepSource::Team(team) => {
                let team_name = known_teams
                    .iter()
                    .find(|t| &t.id == team)
                    .map(|t| t.name.as_str());
                if !teams.iter().any(|(id, _)| id == team) {
                    unavailable = Some(("not_included", format::members_only_label(team_name)));
                } else {
                    match linked_source(&all_sources, team) {
                        Some(s) => from = Some(s.clone()),
                        None => {
                            unavailable = Some((
                                "missing",
                                format!(
                                    "no skill source here is linked to {}",
                                    team_name.unwrap_or("that team")
                                ),
                            ));
                        }
                    }
                }
            }
            DepSource::Local => {}
        }
        if let Some(s) = &from
            && synced.insert(s.id.clone())
        {
            refresh_clone(db, data_dir, s).await;
        }
        let kind = match dep.kind {
            DepKind::Skill => Kind::Skill,
            DepKind::Memory => Kind::Memory,
        };
        // The part's text as it would be installed.
        let mut text: Option<String> = None;
        if let Some(s) = &from {
            let listed = match remote_index(db, data_dir, s, kind).await {
                Ok(index) => index
                    .skills
                    .iter()
                    .any(|e| e.name == dep.name && e.versions.contains(&dep.version)),
                Err(e) => {
                    unavailable = Some(("missing", e.to_string()));
                    false
                }
            };
            if listed {
                match fetch_remote(db, data_dir, s, kind, &dep.name, &dep.version).await {
                    Ok(doc) => text = Some(doc.body),
                    Err(e) => unavailable = Some(("missing", e.to_string())),
                }
            } else if unavailable.is_none() {
                unavailable = Some((
                    "missing",
                    format!("version {} is no longer published", dep.version),
                ));
            }
        } else if dep.source == DepSource::Local {
            if let Some(row) = db
                .find_skill(None, &dep.name)
                .await?
                .filter(|r| row_kind(r) == kind)
            {
                text = db
                    .get_skill_version(&row.id, &dep.version)
                    .await?
                    .map(|v| v.body);
            }
            if text.is_none() && dep.kind == DepKind::Memory {
                unavailable = Some(("missing", "it is not on this server".into()));
            }
        }

        let mut part = PlanPart {
            kind: dep.kind,
            name: dep.name.clone(),
            version: dep.version.clone(),
            source: dep.source.clone(),
            source_name: from.as_ref().map(|s| s.name.clone()),
            status: "new",
            installed_version: None,
            installed_via: None,
            note: None,
            text: None,
            notes: None,
            local_id: None,
            source_id: from.as_ref().map(|s| s.id.clone()),
        };
        match dep.kind {
            DepKind::Skill => {
                let wanted_source = from.as_ref().map(|s| s.id.as_str());
                let here = local_copy(db, &dep.name, wanted_source).await?;
                if let Some((row, have, have_body)) = &here {
                    part.local_id = Some(row.id.clone());
                    part.installed_version = Some(have.clone());
                    if row.source_id.as_deref() != wanted_source {
                        part.installed_via =
                            source_name(row.source_id.as_deref()).map(|s| s.name.clone());
                    }
                    let same = have == &dep.version
                        && text
                            .as_deref()
                            .is_none_or(|t| t.trim_end() == have_body.trim_end());
                    part.status = if dep.source == DepSource::Local {
                        // A local part is this server's own skill: use it.
                        "installed"
                    } else if unavailable.is_some() {
                        // Can't be fetched, but the same version is here.
                        if have == &dep.version {
                            "installed"
                        } else {
                            "not_included"
                        }
                    } else if same {
                        "installed"
                    } else {
                        "differs"
                    };
                    part.text = text.clone().or_else(|| Some(have_body.clone()));
                } else if dep.source == DepSource::Local {
                    part.status = "missing";
                    part.note = Some("it is not on this server".into());
                } else {
                    part.text = text.clone();
                }
                if let Some((status, note)) = unavailable
                    && part.status != "installed"
                {
                    part.status = status;
                    part.note = Some(note);
                    part.text = None;
                }
            }
            DepKind::Memory => match (text, unavailable) {
                (_, Some((status, note))) => {
                    part.status = status;
                    part.note = Some(note);
                }
                (Some(t), None) => {
                    part.notes = Some(format::parse_memory_notes(&t).map_err(bad)?);
                }
                (None, None) => {
                    part.status = "missing";
                    part.note = Some("it is not on this server".into());
                }
            },
        }
        parts.push(part);
    }
    let title = match body.title.trim() {
        "" => name.to_string(),
        t => t.to_string(),
    };
    let assistant_name = db
        .free_assistant_name(&usable_name(body.assistant_name.trim(), &title))
        .await?;
    Ok(BundlePlan {
        source_id: source.as_ref().map(|s| s.id.clone()),
        source_name: source.map(|s| s.name),
        name: name.to_string(),
        version,
        title,
        description,
        assistant_name,
        color: if format::valid_color(&body.color) {
            body.color.clone()
        } else {
            format::DEFAULT_PRESET_COLOR.to_string()
        },
        job: body.job.trim().to_string(),
        parts,
    })
}

/// "Install all".
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InstallInput {
    /// `None` = a private preset on this server.
    #[serde(default)]
    pub source_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    /// The new assistant's name; the plan's suggestion when empty.
    #[serde(default)]
    pub assistant_name: Option<String>,
    /// For every part that `differs`: skill name → `keep` or `take`.
    #[serde(default)]
    pub choices: HashMap<String, String>,
}

fn assistant_refused(e: AssistantError) -> SkillError {
    match e {
        AssistantError::Db(e) => SkillError::Internal(e),
        other => SkillError::Refused {
            status: if matches!(other, AssistantError::Invalid(_)) {
                400
            } else {
                409
            },
            code: other.code().to_string(),
            message: other.to_string(),
        },
    }
}

/// Install a bundle: its skills, a new assistant that uses them, its memory
/// as that assistant's notes, and where it came from. `keep_unasked`: a part
/// that differs and has no choice keeps the copy already here (a website
/// request, confirmed without a chooser); otherwise it is refused (`choose`).
pub async fn install(
    state: &Arc<AppState>,
    actor: &Actor,
    input: InstallInput,
    keep_unasked: bool,
) -> SkillResult<Value> {
    install_with(state, actor, input, keep_unasked, Overrides::default()).await
}

/// What a form may change about the assistant a preset makes: the rest comes
/// from the preset.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub job: Option<String>,
    pub voice: Option<String>,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub speech_rate: Option<f64>,
}

/// [`install`] with the form's own job, voice, colour and icon.
pub async fn install_with(
    state: &Arc<AppState>,
    actor: &Actor,
    input: InstallInput,
    keep_unasked: bool,
    overrides: Overrides,
) -> SkillResult<Value> {
    actor.require_admin("adding an assistant is")?;
    let db = &state.db;
    let data_dir = state.config.data_dir.clone();
    let plan = plan(
        db,
        &data_dir,
        input.source_id.as_deref().filter(|s| !s.is_empty()),
        &input.name,
        input.version.as_deref(),
    )
    .await?;
    let choice = |name: &str| input.choices.get(name).map(String::as_str);
    if !keep_unasked
        && let Some(p) = plan
            .parts
            .iter()
            .find(|p| p.status == "differs" && !matches!(choice(&p.name), Some("keep" | "take")))
    {
        return Err(SkillError::Refused {
            status: 409,
            code: "choose".into(),
            message: format!(
                "Your version of {} differs: choose whether to keep it or take the one the assistant brings.",
                p.name
            ),
        });
    }
    // The name is settled before anything is installed.
    let name = match input
        .assistant_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        Some(n) => n.to_string(),
        None => plan.assistant_name.clone(),
    };
    let name = db
        .check_new_assistant(&name)
        .await
        .map_err(assistant_refused)?;

    let mut skill_ids = Vec::new();
    let mut installed = Vec::new();
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    for part in plan.parts.iter().filter(|p| p.kind == DepKind::Skill) {
        let take = part.status == "new"
            || (part.status == "differs" && choice(&part.name) == Some("take"));
        if take && let Some(source) = &part.source_id {
            let v = super::subscribe(
                db,
                &data_dir,
                actor,
                Kind::Skill,
                source,
                &part.name,
                Some(part.version.clone()),
            )
            .await?;
            skill_ids.extend(v.id);
            installed.push(part.name.clone());
        } else if let Some(id) = &part.local_id
            && matches!(part.status, "installed" | "differs")
        {
            skill_ids.push(id.clone());
            kept.push(part.name.clone());
        } else {
            skipped.push(json!({ "name": part.name, "note": part.note }));
        }
    }

    // The origin goes in with the row: an assistant can't exist without
    // it, so a failure leaves nothing for a retry to duplicate.
    let assistant = db
        .create_assistant_from(
            NewAssistant {
                name,
                job: overrides.job.unwrap_or_else(|| plan.job.clone()),
                voice: overrides.voice,
                color: overrides.color.or_else(|| Some(plan.color.clone())),
                icon: overrides.icon,
                template: Some(plan.name.clone()),
                speech_rate: overrides.speech_rate.unwrap_or(DEFAULT_SPEECH_RATE),
                wake_phrase: None,
            },
            Some((
                plan.source_id.clone(),
                plan.name.clone(),
                plan.version.clone(),
            )),
        )
        .await
        .map_err(assistant_refused)?;
    // Skills and memory live on its conversation, so it needs one now.
    let session = {
        let lock = crate::routes::voice::lock_voice_sessions().await;
        crate::routes::voice::create_assistant_session(
            &lock,
            state,
            &assistant,
            actor.user_id.as_deref(),
            None,
        )
        .await
    };
    let session = match session {
        Ok(s) => s,
        Err(e) => {
            if let Err(e) = db.delete_assistant(&assistant.id).await {
                tracing::warn!("bundle install: dropping {}: {e}", assistant.name);
            }
            return Err(SkillError::Conflict(format!(
                "{} can't be added: its conversation could not be started ({}).",
                assistant.name,
                crate::routes::voice::error_text(&e)
            )));
        }
    };

    let mut warnings = Vec::new();
    if !skill_ids.is_empty()
        && let Err(e) = super::set_session_skills(db, &session.id, skill_ids, Vec::new()).await
    {
        warnings.push(format!("Its skills could not be attached: {e}"));
    }
    let mut memory_added = 0;
    for part in plan.parts.iter().filter(|p| p.kind == DepKind::Memory) {
        match &part.notes {
            Some(notes) => {
                let notes: Vec<(String, String)> = notes
                    .iter()
                    .map(|n| (n.category.clone(), n.text.clone()))
                    .collect();
                let origin = format!("memory:{}@{}", part.name, part.version);
                match db
                    .add_installed_memories(&session.id, &notes, &origin)
                    .await
                {
                    Ok(n) => memory_added += n,
                    Err(e) => warnings.push(format!("Its memory could not be added: {e}")),
                }
            }
            None => skipped.push(json!({ "name": part.name, "note": part.note })),
        }
    }
    // What it was installed from, for "edited here" and the next update.
    if let Err(e) = super::versions::record_base(db, &assistant.id, &plan).await {
        tracing::warn!("bundle install: recording the base version: {e}");
    }
    crate::routes::assistants::notify_roster_changed(state).await;
    if let Err(r) = crate::routes::assistants::refresh_prompts(state).await {
        tracing::warn!("bundle install: refreshing prompts: {}", r.status());
    }
    state
        .broadcaster
        .broadcast(crate::ws::broadcaster::WsEvent {
            event_type: crate::service::website::SKILLS_CHANGED_EVENT.into(),
            session_id: String::new(),
            data: json!({}),
        });
    Ok(json!({
        "assistant_id": assistant.id,
        "assistant_name": assistant.name,
        "version": plan.version,
        "installed": installed,
        "kept": kept,
        "memory_added": memory_added,
        "skipped": skipped,
        "warnings": warnings,
    }))
}

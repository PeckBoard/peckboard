//! Assistant presets: the ready-made jobs "Add assistant" starts from.
//!
//! A preset is an item of the skills system with [`Kind::Assistant`]: it is
//! stored, versioned, subscribed to and published by the same code as a
//! skill, so it has the same three scopes — private (this install), team (a
//! team source) and public (the hosted registry). What differs is the body
//! (a [`format::PresetBody`]: title, suggested name, colour, job) and where
//! it is filed (`assistants/…`), which keeps it out of every skill list.
//!
//! Using a preset copies its job into the new assistant. Nothing links the
//! two afterwards, so a later change to a shared preset never rewrites the
//! instructions of an assistant that is already running.
//!
//! The built-in presets (`service::assistants::TEMPLATES`) stay in code:
//! they work offline and on a fresh install, and are listed first.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::format::{self, PresetBody};
use super::{
    Actor, CreateSkill, Kind, SkillError, SkillResult, SkillView, UpdateSkill, bad, fetch_remote,
    matches_q, missing, remote_index, row_or_404, source_or_404,
};
use crate::db::Db;
use crate::db::models::SkillSourceRow;
use crate::service::assistants::TEMPLATES;

/// A preset as the gallery shows it. `id`, `title`, `summary`, `name`,
/// `job`, `icon` and `color` are the shape the built-in templates always
/// had; the rest says where it came from.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PresetView {
    /// What the UI keys on and `assistants.template` records: a built-in's
    /// id, an installed preset's row id, or `<source>:<slug>` for one that
    /// is only in a catalog.
    pub id: String,
    pub title: String,
    pub summary: String,
    /// The name a new assistant starts with (may be empty).
    pub name: String,
    /// `None` for a catalog entry that is not installed: the job is fetched
    /// when it is previewed or added.
    pub job: Option<String>,
    pub icon: String,
    pub color: String,
    /// `builtin`, `private`, `team` or `public`.
    pub origin: String,
    /// The preset's name in the skills system; `None` for a built-in.
    pub slug: Option<String>,
    pub source_id: Option<String>,
    /// The team or registry it came from, for the origin tag.
    pub source_name: Option<String>,
    /// The publisher's handle (public catalog entries only).
    pub author: Option<String>,
    pub version: Option<String>,
    /// Whether it is in this install's gallery.
    pub installed: bool,
    /// Whether it can be edited here (private presets only).
    pub editable: bool,
}

fn origin_of(scope: &str) -> &'static str {
    match scope {
        "local" => "private",
        "team" => "team",
        _ => "public",
    }
}

fn color_or_default(c: &str) -> String {
    if format::valid_color(c) {
        c.to_string()
    } else {
        format::DEFAULT_PRESET_COLOR.to_string()
    }
}

fn builtins() -> Vec<PresetView> {
    TEMPLATES
        .iter()
        .map(|t| PresetView {
            id: t.id.into(),
            title: t.title.into(),
            summary: t.summary.into(),
            name: t.name.into(),
            job: Some(t.job.into()),
            icon: t.icon.into(),
            color: t.color.into(),
            origin: "builtin".into(),
            slug: None,
            source_id: None,
            source_name: None,
            author: None,
            version: None,
            installed: true,
            editable: false,
        })
        .collect()
}

fn installed_view(v: &SkillView, sources: &[SkillSourceRow]) -> PresetView {
    let body = format::parse_preset_body(v.body.as_deref().unwrap_or(""));
    PresetView {
        id: v.id.clone().unwrap_or_default(),
        title: if body.title.trim().is_empty() {
            v.name.clone()
        } else {
            body.title.trim().to_string()
        },
        summary: v.description.clone(),
        name: body.assistant_name.trim().to_string(),
        job: Some(body.job.trim().to_string()),
        icon: "user".into(),
        color: color_or_default(&body.color),
        origin: origin_of(&v.scope).into(),
        slug: Some(v.name.clone()),
        source_id: v.source_id.clone(),
        source_name: v
            .source_id
            .as_deref()
            .and_then(|id| sources.iter().find(|s| s.id == id))
            .map(|s| s.name.clone()),
        author: None,
        version: Some(v.version.clone()),
        installed: true,
        editable: v.scope == "local",
    }
}

/// The presets in this install's gallery besides the built-ins: private
/// ones and the team / public ones that were added. Newest first within a
/// scope would reorder the gallery on every edit, so the order is by title.
pub async fn installed(db: &Db) -> SkillResult<Vec<PresetView>> {
    let sources = db.list_skill_sources().await?;
    let mut out: Vec<PresetView> = super::list(db, Kind::Assistant, None, None, None)
        .await?
        .iter()
        .map(|v| installed_view(v, &sources))
        .collect();
    out.sort_by(|a, b| {
        a.title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

/// What "Add assistant → Start from" shows: the built-ins, then this
/// install's presets. A database problem leaves the built-ins standing.
pub async fn gallery(db: &Db) -> Vec<PresetView> {
    let mut out = builtins();
    match installed(db).await {
        Ok(mine) => out.extend(mine),
        Err(e) => tracing::warn!("assistant presets: listing installed ones failed: {e}"),
    }
    out
}

/// The catalogs of every source (or just `source_id`'s): team and public
/// presets, each marked with whether it is already in the gallery. A source
/// that cannot be read is reported in `errors`, not fatal.
pub async fn browse(
    db: &Db,
    data_dir: &Path,
    q: Option<&str>,
    source_id: Option<&str>,
) -> SkillResult<serde_json::Value> {
    browse_filtered(db, data_dir, q, source_id, None, None).await
}

/// Faceted catalog browse used by the grouped MCP hub.
pub async fn browse_filtered(
    db: &Db,
    data_dir: &Path,
    q: Option<&str>,
    source_id: Option<&str>,
    category: Option<&str>,
    works_with: Option<&str>,
) -> SkillResult<serde_json::Value> {
    let q = q.unwrap_or("").trim();
    let category = category.map(str::trim).filter(|v| !v.is_empty());
    let works_with = works_with.map(str::trim).filter(|v| !v.is_empty());
    let mine = installed(db).await?;
    let mut items: Vec<serde_json::Value> = Vec::new();
    let mut errors: Vec<serde_json::Value> = Vec::new();
    for source in db.list_skill_sources().await? {
        if source_id.is_some_and(|f| !f.is_empty() && f != source.id) {
            continue;
        }
        let index = match remote_index(db, data_dir, &source, Kind::Assistant).await {
            Ok(i) => i,
            Err(e) => {
                errors.push(serde_json::json!({
                    "source_id": source.id, "source_name": source.name, "error": e.to_string(),
                }));
                continue;
            }
        };
        for entry in &index.skills {
            let category_matches = category.is_none_or(|wanted| {
                entry
                    .category
                    .as_deref()
                    .is_some_and(|value| value == wanted)
            });
            let works_matches = works_with.is_none_or(|wanted| {
                entry
                    .works_with
                    .iter()
                    .any(|value| value == wanted || value == "any")
            });
            if !format::valid_name(&entry.name) || !category_matches || !works_matches {
                continue;
            }
            let title = entry
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or(&entry.name)
                .to_string();
            if !matches_q(q, &entry.name, &entry.description, &entry.tags)
                && !title.to_lowercase().contains(&q.to_lowercase())
            {
                continue;
            }
            let have = mine.iter().find(|p| {
                p.source_id.as_deref() == Some(&source.id) && p.slug.as_deref() == Some(&entry.name)
            });
            let preset = match have {
                Some(p) => p.clone(),
                None => PresetView {
                    id: format!("{}:{}", source.id, entry.name),
                    title,
                    summary: entry.description.clone(),
                    name: entry.assistant_name.clone().unwrap_or_default(),
                    job: None,
                    icon: "user".into(),
                    color: color_or_default(entry.color.as_deref().unwrap_or("")),
                    origin: origin_of(&source.kind).into(),
                    slug: Some(entry.name.clone()),
                    source_id: Some(source.id.clone()),
                    source_name: Some(source.name.clone()),
                    author: entry.author.clone(),
                    version: entry.latest_version(),
                    installed: false,
                    editable: false,
                },
            };
            let mut item =
                serde_json::to_value(preset).map_err(|e| SkillError::BadRequest(e.to_string()))?;
            if let Some(object) = item.as_object_mut() {
                object.insert("kind".into(), serde_json::json!("assistant"));
                object.insert("category".into(), serde_json::json!(entry.category));
                object.insert("works_with".into(), serde_json::json!(entry.works_with));
            }
            items.push(item);
        }
    }
    Ok(serde_json::json!({ "items": items, "errors": errors }))
}

/// One catalog preset in full (its job included) without adding it, so the
/// job can be read before it is used.
pub async fn preview(
    db: &Db,
    data_dir: &Path,
    source_id: &str,
    slug: &str,
) -> SkillResult<PresetView> {
    let source = source_or_404(db, source_id).await?;
    let index = remote_index(db, data_dir, &source, Kind::Assistant).await?;
    let entry = index
        .skills
        .iter()
        .find(|s| s.name == slug)
        .ok_or_else(|| missing(format!("'{slug}' is not in {}", source.name)))?;
    let version = entry
        .latest_version()
        .ok_or_else(|| SkillError::Upstream(format!("'{slug}' lists no versions")))?;
    let doc = fetch_remote(db, data_dir, &source, Kind::Assistant, slug, &version).await?;
    let body = format::parse_preset_body(&doc.body);
    Ok(PresetView {
        id: format!("{}:{slug}", source.id),
        title: body.title.trim().to_string(),
        summary: doc.description.clone(),
        name: body.assistant_name.trim().to_string(),
        job: Some(body.job.trim().to_string()),
        icon: "user".into(),
        color: color_or_default(&body.color),
        origin: origin_of(&source.kind).into(),
        slug: Some(slug.to_string()),
        source_id: Some(source.id.clone()),
        source_name: Some(source.name.clone()),
        author: entry.author.clone(),
        version: Some(version),
        installed: false,
        editable: false,
    })
}

/// What the user types to make or change a private preset.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PresetInput {
    pub title: String,
    #[serde(default)]
    pub summary: String,
    /// The name a new assistant starts with.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub color: String,
    pub job: String,
}

impl PresetInput {
    fn body(&self) -> SkillResult<String> {
        let body = PresetBody {
            title: self.title.trim().to_string(),
            assistant_name: self.name.split_whitespace().collect::<Vec<_>>().join(" "),
            color: if self.color.trim().is_empty() {
                format::DEFAULT_PRESET_COLOR.to_string()
            } else {
                self.color.trim().to_string()
            },
            job: self.job.trim().to_string(),
            // Picking parts is not in the form yet.
            requires: Vec::new(),
        };
        format::validate_preset(&body).map_err(bad)?;
        Ok(format::serialize_preset_body(&body))
    }
}

/// `Project Manager!` → `project-manager`: the name the skills system files
/// the preset under.
fn slugify(title: &str) -> String {
    slugify_or(title, "assistant")
}

/// [`slugify`] with `fallback` for a title with no ASCII letter or digit
/// (memory items use it too).
pub(super) fn slugify_or(title: &str, fallback: &str) -> String {
    let mut out = String::new();
    for c in title.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(56).collect();
    let out = out.trim_matches('-').to_string();
    if out.is_empty() { fallback.into() } else { out }
}

async fn one(db: &Db, id: &str) -> SkillResult<PresetView> {
    let v = super::get(db, Kind::Assistant, id).await?;
    Ok(installed_view(&v, &db.list_skill_sources().await?))
}

/// Save a new private preset. Its slug comes from the title; a taken slug
/// gets a number, so two presets may share a title.
pub async fn create(db: &Db, actor: &Actor, input: PresetInput) -> SkillResult<PresetView> {
    let body = input.body()?;
    let base = slugify(&input.title);
    let mut name = base.clone();
    let mut n = 2;
    while db.find_skill(None, &name).await?.is_some() {
        name = format!("{base}-{n}");
        n += 1;
    }
    let v = super::create(
        db,
        actor,
        Kind::Assistant,
        CreateSkill {
            name,
            description: input.summary.trim().to_string(),
            body,
            ..Default::default()
        },
    )
    .await?;
    one(db, v.id.as_deref().unwrap_or_default()).await
}

/// Change a private preset (stored as a new version, like a skill edit).
pub async fn update(
    db: &Db,
    actor: &Actor,
    id: &str,
    input: PresetInput,
) -> SkillResult<PresetView> {
    let body = input.body()?;
    super::update(
        db,
        actor,
        Kind::Assistant,
        id,
        UpdateSkill {
            description: Some(input.summary.trim().to_string()),
            body: Some(body),
            ..Default::default()
        },
    )
    .await?;
    one(db, id).await
}

/// Take a preset out of the gallery: a private one is deleted, a team or
/// public one is only removed from this install.
pub async fn remove(db: &Db, actor: &Actor, id: &str) -> SkillResult<()> {
    let row = row_or_404(db, Kind::Assistant, id).await?;
    if row.source_id.is_some() {
        super::unsubscribe(db, actor, Kind::Assistant, id).await
    } else {
        super::delete(db, actor, Kind::Assistant, id).await
    }
}

/// Add a team or public preset to the gallery (it follows the newest
/// version on every sync of its source).
pub async fn add(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    source_id: &str,
    slug: &str,
) -> SkillResult<PresetView> {
    let v = super::subscribe(db, data_dir, actor, Kind::Assistant, source_id, slug, None).await?;
    one(db, v.id.as_deref().unwrap_or_default()).await
}

/// Share a preset's newest version with a team source or the public
/// registry. The content guard runs first, as for a skill.
pub async fn share(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    id: &str,
    target_source_id: &str,
) -> SkillResult<serde_json::Value> {
    super::publish(db, data_dir, actor, Kind::Assistant, id, target_source_id).await
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::skills;

    fn admin() -> Actor {
        Actor {
            user_id: None,
            is_admin: true,
        }
    }

    fn input(title: &str) -> PresetInput {
        PresetInput {
            title: title.into(),
            summary: "Keeps the release train moving".into(),
            name: "Rel".into(),
            color: "#10b981".into(),
            job: "You look after releases.".into(),
        }
    }

    #[tokio::test]
    async fn a_private_preset_joins_the_gallery_and_never_the_skills() {
        let db = Db::in_memory().unwrap();
        let before = gallery(&db).await;
        assert_eq!(before.len(), TEMPLATES.len());
        assert!(before.iter().all(|p| p.origin == "builtin"));

        let made = create(&db, &admin(), input("Release Manager!"))
            .await
            .unwrap();
        assert_eq!(made.slug.as_deref(), Some("release-manager"));
        assert_eq!(made.origin, "private");
        assert_eq!(made.name, "Rel");
        assert_eq!(made.job.as_deref(), Some("You look after releases."));
        assert!(made.editable);
        // Same title again: a second preset, not a refusal.
        let twin = create(&db, &admin(), input("Release Manager"))
            .await
            .unwrap();
        assert_eq!(twin.slug.as_deref(), Some("release-manager-2"));

        let after = gallery(&db).await;
        assert_eq!(after.len(), TEMPLATES.len() + 2);
        // Built-ins lead.
        assert_eq!(after[0].origin, "builtin");

        // The skills side cannot see it, by list, by id or by name, so it
        // can never be attached to a session as a skill.
        assert!(
            skills::list(&db, Kind::Skill, None, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(skills::get(&db, Kind::Skill, &made.id).await.is_err());
        assert!(skills::find_ref(&db, "release-manager").await.is_err());
        assert!(skills::find_ref(&db, &made.id).await.is_err());
        // …and a skill may not take its name while it exists.
        let clash = skills::create(
            &db,
            &admin(),
            Kind::Skill,
            CreateSkill {
                name: "release-manager".into(),
                body: "b".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(clash.to_string().contains("assistant preset"), "{clash}");

        // An edit is a new version; a bad colour or an empty job is refused.
        let mut changed = input("Release Manager");
        changed.job = "You look after releases and hotfixes.".into();
        let edited = update(&db, &admin(), &made.id, changed).await.unwrap();
        assert_eq!(edited.version.as_deref(), Some("1.0.1"));
        assert!(edited.job.unwrap().ends_with("hotfixes."));
        let mut bad_color = input("X");
        bad_color.color = "red".into();
        assert!(create(&db, &admin(), bad_color).await.is_err());
        let mut no_job = input("X");
        no_job.job = "  ".into();
        assert!(create(&db, &admin(), no_job).await.is_err());

        remove(&db, &admin(), &made.id).await.unwrap();
        assert_eq!(gallery(&db).await.len(), TEMPLATES.len() + 1);
    }

    #[test]
    fn slugs_are_valid_names() {
        for (title, want) in [
            ("Project Manager", "project-manager"),
            ("  Ops / On-Call  ", "ops-on-call"),
            ("Übersetzer", "bersetzer"),
            ("日本語", "assistant"),
            ("---", "assistant"),
        ] {
            let got = slugify(title);
            assert_eq!(got, want);
            assert!(format::valid_name(&got));
        }
        assert!(format::valid_name(&slugify(&"a b".repeat(60))));
    }
}

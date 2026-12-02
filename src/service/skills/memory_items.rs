//! Memory items: notes an assistant starts with, shared like skills.
//!
//! A memory item is an item of the skills system with [`Kind::Memory`]: it
//! is stored, versioned, subscribed to and published by the same code as a
//! skill, so it has the same three scopes — private (this install), team (a
//! team source) and public (the hosted registry, once it takes them). The
//! body is one note per line (`format::parse_memory_notes`), filed at
//! `memory/<name>/<version>/MEMORY.md`.
//!
//! - **Export** reads what an assistant remembers — its Recent Memory ring
//!   (`assistant_memories`) and its conversation's own notes
//!   (`session_memories`) — and lists every note with the findings of the
//!   note screen (`guard::check_notes`: credentials, configured secrets,
//!   phone numbers, passwords in words, street addresses). A flagged note is
//!   proposed unticked; what the user keeps is saved with [`create`]. The
//!   folder's long-term notes are not the assistant's (every session in the
//!   folder shares them), so they are never exported.
//! - **Install** copies an item's notes into an assistant's own notes
//!   ([`install_into`]): they never expire and carry their origin
//!   (`memory:<name>@<version>`). Nothing links them afterwards, so a newer
//!   version of a shared item never rewrites what an assistant knows.

use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use super::format::{self, MemoryNote};
use super::{
    Actor, CreateSkill, Kind, SkillError, SkillResult, SkillView, bad, guard, matches_q, missing,
    remote_index, row_or_404,
};
use crate::db::Db;
use crate::db::models::SkillSourceRow;
use crate::service::assistant_memory;
use crate::service::assistants::AssistantRef;

/// A memory item as the app shows it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MemoryItemView {
    /// An installed item's row id, or `<source>:<name>` for one that is only
    /// in a catalog.
    pub id: String,
    pub name: String,
    /// What it is about (the description, else the name).
    pub title: String,
    pub description: String,
    /// `private`, `team` or `public`.
    pub origin: String,
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    pub version: Option<String>,
    /// `None` for a catalog entry that is not installed.
    pub notes: Option<Vec<MemoryNote>>,
    pub installed: bool,
    /// Private items only.
    pub editable: bool,
}

fn origin_of(scope: &str) -> &'static str {
    match scope {
        "local" => "private",
        "team" => "team",
        _ => "public",
    }
}

fn title_of(name: &str, description: &str) -> String {
    let d = description.trim();
    if d.is_empty() {
        name.to_string()
    } else {
        d.to_string()
    }
}

fn installed_view(v: &SkillView, sources: &[SkillSourceRow]) -> MemoryItemView {
    MemoryItemView {
        id: v.id.clone().unwrap_or_default(),
        name: v.name.clone(),
        title: title_of(&v.name, &v.description),
        description: v.description.clone(),
        origin: origin_of(&v.scope).into(),
        source_id: v.source_id.clone(),
        source_name: v
            .source_id
            .as_deref()
            .and_then(|id| sources.iter().find(|s| s.id == id))
            .map(|s| s.name.clone()),
        version: Some(v.version.clone()),
        // Stored bodies were validated on the way in; a broken one shows as
        // empty rather than failing the whole list.
        notes: Some(
            format::parse_memory_notes(v.body.as_deref().unwrap_or("")).unwrap_or_default(),
        ),
        installed: true,
        editable: v.scope == "local",
    }
}

/// This install's memory items: private ones and the team / public ones
/// that were added, by title.
pub async fn installed(db: &Db) -> SkillResult<Vec<MemoryItemView>> {
    let sources = db.list_skill_sources().await?;
    let mut out: Vec<MemoryItemView> = super::list(db, Kind::Memory, None, None, None)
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

pub async fn get(db: &Db, id: &str) -> SkillResult<MemoryItemView> {
    let v = super::get(db, Kind::Memory, id).await?;
    Ok(installed_view(&v, &db.list_skill_sources().await?))
}

/// The catalogs of every source (or just `source_id`'s), each entry marked
/// with whether it is installed. A source that cannot be read is reported
/// in `errors`, not fatal.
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
        let index = match remote_index(db, data_dir, &source, Kind::Memory).await {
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
            if !format::valid_name(&entry.name)
                || !matches_q(q, &entry.name, &entry.description, &entry.tags)
                || !category_matches
                || !works_matches
            {
                continue;
            }
            let have = mine
                .iter()
                .find(|m| m.source_id.as_deref() == Some(&source.id) && m.name == entry.name);
            let memory = match have {
                Some(m) => m.clone(),
                None => MemoryItemView {
                    id: format!("{}:{}", source.id, entry.name),
                    name: entry.name.clone(),
                    title: title_of(&entry.name, &entry.description),
                    description: entry.description.clone(),
                    origin: origin_of(&source.kind).into(),
                    source_id: Some(source.id.clone()),
                    source_name: Some(source.name.clone()),
                    version: entry.latest_version(),
                    notes: None,
                    installed: false,
                    editable: false,
                },
            };
            let mut item =
                serde_json::to_value(memory).map_err(|e| SkillError::BadRequest(e.to_string()))?;
            if let Some(object) = item.as_object_mut() {
                object.insert("kind".into(), serde_json::json!("memory"));
                object.insert("category".into(), serde_json::json!(entry.category));
                object.insert("works_with".into(), serde_json::json!(entry.works_with));
            }
            items.push(item);
        }
    }
    Ok(serde_json::json!({ "items": items, "errors": errors }))
}

/// A new private memory item: a name (made from the title when empty), what
/// it is about, and its notes. Export saves the notes the user kept with
/// this.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MemoryItemInput {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub notes: Vec<MemoryNote>,
}

pub async fn create(db: &Db, actor: &Actor, input: MemoryItemInput) -> SkillResult<MemoryItemView> {
    let notes: Vec<MemoryNote> = input
        .notes
        .iter()
        .map(|n| MemoryNote::new(&n.category, &n.text))
        .collect();
    format::validate_memory_notes(&notes).map_err(bad)?;
    let description = input.description.trim().to_string();
    let wanted = input.name.trim();
    let name = if wanted.is_empty() {
        // A free name from the title: a taken one gets a number.
        let base = super::presets::slugify_or(&description, "memory");
        let mut name = base.clone();
        let mut n = 2;
        while db.find_skill(None, &name).await?.is_some() {
            name = format!("{base}-{n}");
            n += 1;
        }
        name
    } else {
        // A name the user chose is theirs to fix if it is taken.
        wanted.to_string()
    };
    let v = super::create(
        db,
        actor,
        Kind::Memory,
        CreateSkill {
            name,
            description,
            body: format::serialize_memory_notes(&notes),
            ..Default::default()
        },
    )
    .await?;
    get(db, v.id.as_deref().unwrap_or_default()).await
}

/// Take an item out of this install: a private one is deleted, a team or
/// public one only unsubscribed. Notes already installed into an assistant
/// stay there.
pub async fn remove(db: &Db, actor: &Actor, id: &str) -> SkillResult<()> {
    let row = row_or_404(db, Kind::Memory, id).await?;
    if row.source_id.is_some() {
        super::unsubscribe(db, actor, Kind::Memory, id).await
    } else {
        super::delete(db, actor, Kind::Memory, id).await
    }
}

/// Add a team or public memory item to this install.
pub async fn add(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    source_id: &str,
    name: &str,
) -> SkillResult<MemoryItemView> {
    let v = super::subscribe(db, data_dir, actor, Kind::Memory, source_id, name, None).await?;
    get(db, v.id.as_deref().unwrap_or_default()).await
}

/// Share a private item's newest version with a team source or the public
/// registry. Only an item made on this PeckBoard can be shared: a team or
/// public one stays with the people it was shared with. Every target gets
/// the personal-details screen (`guard::check_notes`), then the content
/// guard runs in `publish`, as for a skill.
pub async fn share(
    db: &Db,
    data_dir: &Path,
    actor: &Actor,
    id: &str,
    target_source_id: &str,
) -> SkillResult<serde_json::Value> {
    let item = get(db, id).await?;
    if item.source_id.is_some() {
        return Err(bad(
            "Only a memory item made on this PeckBoard can be shared. This one came from a team or the public registry.",
        ));
    }
    let texts: Vec<String> = item
        .notes
        .unwrap_or_default()
        .into_iter()
        .map(|n| n.text)
        .collect();
    if guard::check_notes(db, &texts)
        .await
        .iter()
        .any(|found| !found.is_empty())
    {
        return Err(bad(
            "The content check found personal details in a note. Remove that note, then share again.",
        ));
    }
    super::publish(db, data_dir, actor, Kind::Memory, id, target_source_id).await
}

// ── Export ──────────────────────────────────────────────────────────────

/// One note an export would carry, with what the note screen found in it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ExportNote {
    /// `recent` (the Recent Memory ring) or `note` (its own notes).
    pub from: &'static str,
    pub category: String,
    pub text: String,
    /// Each finding's kind (`phone`, `password`, `email`, …), deduplicated.
    pub flags: Vec<String>,
    /// The finding excerpts, with the matched value redacted.
    pub excerpts: Vec<String>,
    /// Whether it is ticked to start with: never when something was found.
    pub include: bool,
}

/// The Recent Memory ring's kinds, read as note categories.
fn ring_category(kind: &str) -> &'static str {
    match kind {
        "pending" => "pending",
        _ => "fact",
    }
}

/// Everything `assistant` remembers, as notes an export would carry, each
/// screened. The ring first (oldest first), then its own notes; a text that
/// appears in both is listed once.
pub async fn export_preview(db: &Db, assistant: &AssistantRef) -> SkillResult<Vec<ExportNote>> {
    let voice_id = assistant.session_id();
    let mut raw: Vec<(&'static str, MemoryNote)> = Vec::new();
    for m in assistant_memory::list_live(db, voice_id, Utc::now()).await? {
        raw.push((
            "recent",
            MemoryNote::new(ring_category(&m.kind), &m.summary),
        ));
    }
    for m in db.list_session_memories(voice_id).await? {
        // An installed note keeps its item's category; one the agent or the
        // user wrote is a fact.
        let category = m.category.as_deref().unwrap_or("fact");
        raw.push(("note", MemoryNote::new(category, &m.content)));
    }
    let mut seen = std::collections::HashSet::new();
    raw.retain(|(_, n)| !n.text.is_empty() && seen.insert(n.text.clone()));
    let texts: Vec<String> = raw.iter().map(|(_, n)| n.text.clone()).collect();
    let findings = guard::check_notes(db, &texts).await;
    Ok(raw
        .into_iter()
        .zip(findings)
        .map(|((from, note), found)| {
            let mut flags: Vec<String> = Vec::new();
            for f in &found {
                if !flags.contains(&f.kind) {
                    flags.push(f.kind.clone());
                }
            }
            ExportNote {
                from,
                category: note.category,
                text: note.text,
                include: found.is_empty(),
                excerpts: found.into_iter().map(|f| f.excerpt).collect(),
                flags,
            }
        })
        .collect())
}

// ── Install ─────────────────────────────────────────────────────────────

/// What [`install_into`] did.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct InstallResult {
    /// Notes added to the assistant.
    pub added: usize,
    /// Notes it already had, left as they were.
    pub skipped: usize,
    /// The origin the added notes carry.
    pub origin: String,
}

/// Add an installed memory item's notes to `assistant`'s own notes. They
/// never expire and carry `memory:<name>@<version>`; one the assistant
/// already has is skipped. Applies from the assistant's next turn (the
/// notes ride its system prompt).
pub async fn install_into(
    db: &Db,
    item_id: &str,
    assistant: &AssistantRef,
) -> SkillResult<InstallResult> {
    let item = get(db, item_id).await?;
    let notes = item
        .notes
        .filter(|n| !n.is_empty())
        .ok_or_else(|| missing(format!("the memory item '{}' has no notes", item.name)))?;
    let version = item.version.unwrap_or_default();
    let origin = format!("memory:{}@{version}", item.name);
    let total = notes.len();
    let notes: Vec<(String, String)> = notes.into_iter().map(|n| (n.category, n.text)).collect();
    let added = db
        .add_installed_memories(assistant.session_id(), &notes, &origin)
        .await
        .map_err(|e| {
            // The pool's limits are the user's to act on, not a server fault.
            SkillError::BadRequest(format!(
                "{} can't take these notes: {e}",
                assistant.assistant().name
            ))
        })?;
    Ok(InstallResult {
        added,
        skipped: total - added,
        origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{NewFolder, NewSession};
    use crate::service::assistant_memory::{self, TopicRef};
    use crate::service::assistant_settings::AssistantSettings;
    use crate::service::skills;

    fn admin() -> Actor {
        Actor {
            user_id: None,
            is_admin: true,
        }
    }

    /// An in-memory DB whose default assistant has a conversation.
    async fn db_with_assistant() -> (Db, AssistantRef) {
        let db = Db::in_memory().unwrap();
        db.create_folder(NewFolder {
            id: "f".into(),
            name: "f".into(),
            path: ".".into(),
            created_at: "now".into(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: "voice".into(),
            name: "Home".into(),
            folder_id: "f".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            last_activity: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let default = db.default_assistant().await.unwrap();
        db.set_assistant_session(&default.id, Some("voice"))
            .await
            .unwrap();
        let a = crate::service::assistants::resolve(&db, None)
            .await
            .unwrap()
            .unwrap();
        (db, a)
    }

    #[tokio::test]
    async fn export_lists_every_note_and_unticks_the_ones_with_personal_details() {
        let (db, a) = db_with_assistant().await;
        let ring = assistant_memory::parse_item(&serde_json::json!({
            "kind": "pending", "summary": "Order new bulbs for the hall."
        }))
        .unwrap();
        assistant_memory::write_items(
            &db,
            "voice",
            &AssistantSettings::default(),
            &TopicRef {
                id: None,
                title: "Lights".into(),
            },
            vec![ring],
            Utc::now(),
        )
        .await
        .unwrap();
        for note in [
            "Living room lights are three Hue bulbs called sofa, window, shelf.",
            "Dana's phone is +44 7700 900123.",
            "The wifi password is tangerine-42-otter.",
            // Said twice: listed once.
            "Order new bulbs for the hall.",
        ] {
            db.add_session_memory("voice", note).await.unwrap();
        }

        let notes = export_preview(&db, &a).await.unwrap();
        assert_eq!(notes.len(), 4, "{notes:#?}");
        assert_eq!(notes[0].from, "recent");
        assert_eq!(notes[0].category, "pending");
        let by_text = |t: &str| notes.iter().find(|n| n.text.starts_with(t)).unwrap();
        let lights = by_text("Living room");
        assert!(lights.include && lights.flags.is_empty());
        let phone = by_text("Dana's phone");
        assert!(!phone.include);
        assert_eq!(phone.flags, ["phone"]);
        assert!(
            !phone.excerpts[0].contains("900123"),
            "{:?}",
            phone.excerpts
        );
        let wifi = by_text("The wifi");
        assert!(!wifi.include);
        assert_eq!(wifi.flags, ["password"]);

        // What the user kept becomes a private memory item, kind memory:
        // never a skill.
        let kept: Vec<MemoryNote> = notes
            .iter()
            .filter(|n| n.include)
            .map(|n| MemoryNote::new(&n.category, &n.text))
            .collect();
        let item = create(
            &db,
            &admin(),
            MemoryItemInput {
                name: String::new(),
                description: "Home memory".into(),
                notes: kept,
            },
        )
        .await
        .unwrap();
        assert_eq!(item.name, "home-memory");
        assert_eq!(item.origin, "private");
        assert_eq!(item.notes.as_ref().unwrap().len(), 2);
        assert!(
            skills::list(&db, Kind::Skill, None, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(skills::find_ref(&db, "home-memory").await.is_err());
        assert_eq!(installed(&db).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn installing_a_memory_item_gives_the_assistant_notes_that_never_expire() {
        let (db, a) = db_with_assistant().await;
        db.add_session_memory("voice", "Reminders are read out at 08:00.")
            .await
            .unwrap();
        let item = create(
            &db,
            &admin(),
            MemoryItemInput {
                name: "home-notes".into(),
                description: "How the house is set up".into(),
                notes: vec![
                    MemoryNote::new("fact", "Reminders are read out at 08:00."),
                    MemoryNote::new("convention", "Ask before turning off the kids' lights."),
                ],
            },
        )
        .await
        .unwrap();

        let r = install_into(&db, &item.id, &a).await.unwrap();
        assert_eq!((r.added, r.skipped), (1, 1));
        assert_eq!(r.origin, "memory:home-notes@1.0.0");
        let pool = db.list_session_memories("voice").await.unwrap();
        let added = pool
            .iter()
            .find(|m| m.content.starts_with("Ask before"))
            .unwrap();
        assert_eq!(added.origin.as_deref(), Some("memory:home-notes@1.0.0"));
        assert!(added.expires_at.is_none());
        assert_eq!(added.category.as_deref(), Some("convention"));
        // Exporting again keeps the category it came with.
        let exported = export_preview(&db, &a).await.unwrap();
        let back = exported
            .iter()
            .find(|n| n.text.starts_with("Ask before"))
            .unwrap();
        assert_eq!(back.category, "convention");
        // The note it already had is untouched.
        assert!(
            pool.iter()
                .any(|m| m.content.starts_with("Reminders") && m.origin.is_none())
        );
        // Installing again adds nothing.
        let again = install_into(&db, &item.id, &a).await.unwrap();
        assert_eq!((again.added, again.skipped), (0, 2));
        assert_eq!(db.list_session_memories("voice").await.unwrap().len(), 2);

        // A skill id is not a memory item.
        let skill = skills::create(
            &db,
            &admin(),
            Kind::Skill,
            CreateSkill {
                name: "plain-words".into(),
                body: "Write plainly.".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(
            install_into(&db, skill.id.as_deref().unwrap(), &a)
                .await
                .is_err()
        );
    }
}

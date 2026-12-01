//! Rows behind `service::skills::versions`: the base and backup copies of an
//! assistant installed from a preset, and the preset versions this server
//! published for an assistant.

use diesel::prelude::*;
use serde::Serialize;

use crate::db::Db;
use crate::db::schema::{
    assistant_publications, assistant_snapshot_notes, assistant_snapshot_skills,
    assistant_snapshots,
};

pub const SNAPSHOT_BASE: &str = "base";
pub const SNAPSHOT_BACKUP: &str = "backup";
pub const SNAPSHOT_BACKUP_BASE: &str = "backup_base";

#[derive(Queryable, Selectable, Insertable, Debug, Clone, Default, Serialize)]
#[diesel(table_name = assistant_snapshots)]
pub struct SnapshotRow {
    pub id: String,
    pub assistant_id: String,
    pub kind: String,
    pub base_id: Option<String>,
    pub source_id: Option<String>,
    pub slug: Option<String>,
    pub version: Option<String>,
    pub job: String,
    pub reason: String,
    pub created_at: String,
}

#[derive(Queryable, Selectable, Insertable, Debug, Clone, PartialEq, Eq)]
#[diesel(table_name = assistant_snapshot_skills)]
pub struct SnapshotSkill {
    pub snapshot_id: String,
    pub name: String,
    pub skill_id: Option<String>,
    pub version: String,
    pub from_preset: bool,
    pub attached: bool,
}

#[derive(Queryable, Selectable, Insertable, Debug, Clone, PartialEq, Eq)]
#[diesel(table_name = assistant_snapshot_notes)]
pub struct SnapshotNote {
    pub snapshot_id: String,
    pub position: i32,
    pub category: Option<String>,
    pub content: String,
    pub origin: Option<String>,
}

/// A snapshot with its parts. The `snapshot_id` / `position` of the parts
/// are filled in on save.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub row: SnapshotRow,
    pub skills: Vec<SnapshotSkill>,
    pub notes: Vec<SnapshotNote>,
}

#[derive(Queryable, Selectable, Insertable, Debug, Clone, Serialize)]
#[diesel(table_name = assistant_publications)]
pub struct Publication {
    pub assistant_id: String,
    pub preset_name: String,
    pub version: String,
    /// Empty = a private preset on this server only.
    pub target_source_id: String,
    pub published_at: String,
    pub unpublished_at: Option<String>,
}

fn insert_snapshot(conn: &mut SqliteConnection, snap: &Snapshot) -> QueryResult<()> {
    diesel::insert_into(assistant_snapshots::table)
        .values(&snap.row)
        .execute(conn)?;
    for s in &snap.skills {
        let mut s = s.clone();
        s.snapshot_id = snap.row.id.clone();
        diesel::insert_into(assistant_snapshot_skills::table)
            .values(&s)
            .on_conflict_do_nothing()
            .execute(conn)?;
    }
    for (i, n) in snap.notes.iter().enumerate() {
        let mut n = n.clone();
        n.snapshot_id = snap.row.id.clone();
        n.position = i as i32;
        diesel::insert_into(assistant_snapshot_notes::table)
            .values(&n)
            .execute(conn)?;
    }
    Ok(())
}

fn load_parts(conn: &mut SqliteConnection, row: SnapshotRow) -> QueryResult<Snapshot> {
    let skills = assistant_snapshot_skills::table
        .filter(assistant_snapshot_skills::snapshot_id.eq(&row.id))
        .order(assistant_snapshot_skills::name.asc())
        .select(SnapshotSkill::as_select())
        .load(conn)?;
    let notes = assistant_snapshot_notes::table
        .filter(assistant_snapshot_notes::snapshot_id.eq(&row.id))
        .order(assistant_snapshot_notes::position.asc())
        .select(SnapshotNote::as_select())
        .load(conn)?;
    Ok(Snapshot { row, skills, notes })
}

impl Db {
    /// Replace `assistant_id`'s base snapshot (`None` removes it).
    pub async fn set_assistant_base(
        &self,
        assistant_id: &str,
        base: Option<Snapshot>,
    ) -> anyhow::Result<()> {
        let assistant_id = assistant_id.to_string();
        self.with_conn(move |conn| {
            conn.transaction::<_, anyhow::Error, _>(|conn| {
                diesel::delete(
                    assistant_snapshots::table
                        .filter(assistant_snapshots::assistant_id.eq(&assistant_id))
                        .filter(assistant_snapshots::kind.eq(SNAPSHOT_BASE)),
                )
                .execute(conn)?;
                if let Some(mut base) = base {
                    base.row.id = uuid::Uuid::new_v4().to_string();
                    base.row.assistant_id = assistant_id.clone();
                    base.row.kind = SNAPSHOT_BASE.into();
                    base.row.base_id = None;
                    insert_snapshot(conn, &base)?;
                }
                Ok(())
            })
        })
        .await
    }

    pub async fn assistant_base(&self, assistant_id: &str) -> anyhow::Result<Option<Snapshot>> {
        let assistant_id = assistant_id.to_string();
        self.with_conn(move |conn| {
            let row = assistant_snapshots::table
                .filter(assistant_snapshots::assistant_id.eq(&assistant_id))
                .filter(assistant_snapshots::kind.eq(SNAPSHOT_BASE))
                .select(SnapshotRow::as_select())
                .first(conn)
                .optional()?;
            Ok(row.map(|r| load_parts(conn, r)).transpose()?)
        })
        .await
    }

    /// Save a backup (with a copy of the base as it is now) and keep only
    /// the newest `keep` backups. Returns the backup's id.
    pub async fn add_assistant_backup(
        &self,
        mut backup: Snapshot,
        keep: usize,
    ) -> anyhow::Result<String> {
        self.with_conn(move |conn| {
            conn.transaction::<_, anyhow::Error, _>(|conn| {
                let assistant_id = backup.row.assistant_id.clone();
                let base = assistant_snapshots::table
                    .filter(assistant_snapshots::assistant_id.eq(&assistant_id))
                    .filter(assistant_snapshots::kind.eq(SNAPSHOT_BASE))
                    .select(SnapshotRow::as_select())
                    .first(conn)
                    .optional()?;
                let base_id = match base {
                    Some(row) => {
                        let mut copy = load_parts(conn, row)?;
                        copy.row.id = uuid::Uuid::new_v4().to_string();
                        copy.row.kind = SNAPSHOT_BACKUP_BASE.into();
                        copy.row.base_id = None;
                        insert_snapshot(conn, &copy)?;
                        Some(copy.row.id)
                    }
                    None => None,
                };
                backup.row.id = uuid::Uuid::new_v4().to_string();
                backup.row.kind = SNAPSHOT_BACKUP.into();
                backup.row.base_id = base_id;
                insert_snapshot(conn, &backup)?;
                let old: Vec<(String, Option<String>)> = assistant_snapshots::table
                    .filter(assistant_snapshots::assistant_id.eq(&assistant_id))
                    .filter(assistant_snapshots::kind.eq(SNAPSHOT_BACKUP))
                    .order((
                        assistant_snapshots::created_at.desc(),
                        assistant_snapshots::id.desc(),
                    ))
                    .select((assistant_snapshots::id, assistant_snapshots::base_id))
                    .load::<(String, Option<String>)>(conn)?
                    .into_iter()
                    .skip(keep)
                    .collect();
                for (id, base_id) in old {
                    diesel::delete(assistant_snapshots::table.find(&id)).execute(conn)?;
                    if let Some(b) = base_id {
                        diesel::delete(assistant_snapshots::table.find(&b)).execute(conn)?;
                    }
                }
                Ok(backup.row.id.clone())
            })
        })
        .await
    }

    /// Newest first.
    pub async fn assistant_backups(&self, assistant_id: &str) -> anyhow::Result<Vec<SnapshotRow>> {
        let assistant_id = assistant_id.to_string();
        self.with_conn(move |conn| {
            assistant_snapshots::table
                .filter(assistant_snapshots::assistant_id.eq(&assistant_id))
                .filter(assistant_snapshots::kind.eq(SNAPSHOT_BACKUP))
                .order((
                    assistant_snapshots::created_at.desc(),
                    assistant_snapshots::id.desc(),
                ))
                .select(SnapshotRow::as_select())
                .load(conn)
                .map_err(Into::into)
        })
        .await
    }

    /// A snapshot of any kind, with its parts.
    pub async fn assistant_snapshot(&self, id: &str) -> anyhow::Result<Option<Snapshot>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let row = assistant_snapshots::table
                .find(&id)
                .select(SnapshotRow::as_select())
                .first(conn)
                .optional()?;
            Ok(row.map(|r| load_parts(conn, r)).transpose()?)
        })
        .await
    }

    pub async fn add_assistant_publication(&self, row: Publication) -> anyhow::Result<()> {
        self.with_conn(move |conn| {
            diesel::insert_into(assistant_publications::table)
                .values(&row)
                .on_conflict((
                    assistant_publications::assistant_id,
                    assistant_publications::preset_name,
                    assistant_publications::version,
                    assistant_publications::target_source_id,
                ))
                .do_update()
                .set((
                    assistant_publications::published_at.eq(&row.published_at),
                    assistant_publications::unpublished_at.eq(None::<String>),
                ))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Newest publication first.
    pub async fn assistant_publications(
        &self,
        assistant_id: &str,
    ) -> anyhow::Result<Vec<Publication>> {
        let assistant_id = assistant_id.to_string();
        self.with_conn(move |conn| {
            assistant_publications::table
                .filter(assistant_publications::assistant_id.eq(&assistant_id))
                .order(assistant_publications::published_at.desc())
                .select(Publication::as_select())
                .load(conn)
                .map_err(Into::into)
        })
        .await
    }

    /// The assistants that ever published a preset under `preset_name`
    /// (any version, any target, unpublished ones too).
    pub async fn assistants_publishing(&self, preset_name: &str) -> anyhow::Result<Vec<String>> {
        let name = preset_name.to_string();
        self.read(move |conn| {
            assistant_publications::table
                .filter(assistant_publications::preset_name.eq(name))
                .select(assistant_publications::assistant_id)
                .distinct()
                .load(conn)
                .map_err(Into::into)
        })
        .await
    }

    /// Mark `name@version` at `target` unpublished, for every assistant that
    /// recorded it. A row already marked keeps its first time.
    pub async fn mark_assistant_unpublished(
        &self,
        preset_name: &str,
        version: &str,
        target_source_id: &str,
    ) -> anyhow::Result<()> {
        let (name, version, target) = (
            preset_name.to_string(),
            version.to_string(),
            target_source_id.to_string(),
        );
        let at = chrono::Utc::now().to_rfc3339();
        self.with_conn(move |conn| {
            diesel::update(
                assistant_publications::table
                    .filter(assistant_publications::preset_name.eq(name))
                    .filter(assistant_publications::version.eq(version))
                    .filter(assistant_publications::target_source_id.eq(target))
                    .filter(assistant_publications::unpublished_at.is_null()),
            )
            .set(assistant_publications::unpublished_at.eq(Some(at)))
            .execute(conn)?;
            Ok(())
        })
        .await
    }
}

use diesel::prelude::*;

use crate::db::Db;
use crate::db::models::*;
use crate::db::schema::*;

impl Db {
    /// Persist one held voice relay.
    pub async fn insert_voice_relay(&self, item: VoiceRelayItem) -> anyhow::Result<()> {
        self.with_conn(move |conn| {
            diesel::insert_into(voice_relay_queue::table)
                .values(&item)
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Every held voice relay, oldest first (boot-time reload).
    pub async fn list_voice_relays(&self) -> anyhow::Result<Vec<VoiceRelayItem>> {
        self.read(move |conn| {
            voice_relay_queue::table
                .select(VoiceRelayItem::as_select())
                .order((
                    voice_relay_queue::created_at.asc(),
                    voice_relay_queue::id.asc(),
                ))
                .load(conn)
                .map_err(Into::into)
        })
        .await
    }

    /// Drop delivered (or obsolete) relays. Missing ids are ignored.
    pub async fn delete_voice_relays(&self, ids: Vec<String>) -> anyhow::Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.with_conn(move |conn| {
            diesel::delete(voice_relay_queue::table.filter(voice_relay_queue::id.eq_any(&ids)))
                .execute(conn)
                .map_err(Into::into)
        })
        .await
    }

    /// Mark relays as handed to the assistant at `at` (they stay until the
    /// turn that received them ends).
    pub async fn mark_voice_relays_delivered(
        &self,
        ids: Vec<String>,
        at: String,
    ) -> anyhow::Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.with_conn(move |conn| {
            diesel::update(voice_relay_queue::table.filter(voice_relay_queue::id.eq_any(&ids)))
                .set(voice_relay_queue::delivered_at.eq(Some(at)))
                .execute(conn)
                .map_err(Into::into)
        })
        .await
    }

    /// Queue a relay again (a restart cut the turn that received it): new
    /// `text`, no longer marked delivered.
    pub async fn requeue_voice_relay(&self, id: String, text: String) -> anyhow::Result<()> {
        self.with_conn(move |conn| {
            diesel::update(voice_relay_queue::table.find(&id))
                .set((
                    voice_relay_queue::text.eq(text),
                    voice_relay_queue::delivered_at.eq(None::<String>),
                ))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Hand everything held for voice session `from` to voice session `to`,
    /// in one transaction: rows keep their ids and `created_at` (so their
    /// order), and are no longer marked delivered (the turn that had them
    /// is going away with `from`). Relays whose source is `from` itself
    /// (hand-offs it sent before sources were dropped for them) become
    /// source-less `scheduled` rows named `from_name`, so deleting `from`
    /// does not cascade them away. → how many rows now wait for `to`.
    pub async fn move_voice_relays(
        &self,
        from: String,
        to: String,
        from_name: String,
    ) -> anyhow::Result<usize> {
        self.with_conn(move |conn| {
            conn.transaction::<usize, anyhow::Error, _>(|conn| {
                diesel::update(
                    voice_relay_queue::table
                        .filter(voice_relay_queue::source_session_id.eq(&from))
                        .filter(voice_relay_queue::kind.ne("question")),
                )
                .set((
                    voice_relay_queue::source_session_id.eq(None::<String>),
                    voice_relay_queue::kind.eq("scheduled"),
                    voice_relay_queue::source_name.eq(Some(from_name.clone())),
                ))
                .execute(conn)?;
                let moved = diesel::update(
                    voice_relay_queue::table.filter(voice_relay_queue::voice_session_id.eq(&from)),
                )
                .set((
                    voice_relay_queue::voice_session_id.eq(&to),
                    voice_relay_queue::delivered_at.eq(None::<String>),
                ))
                .execute(conn)?;
                Ok(moved)
            })
        })
        .await
    }

    /// Persist "`voice_session_id` sent work to `target_session_id`"
    /// (replacing an earlier link for that target).
    pub async fn upsert_voice_session_link(
        &self,
        target_session_id: String,
        voice_session_id: String,
    ) -> anyhow::Result<()> {
        let row = VoiceSessionLink {
            target_session_id,
            voice_session_id,
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        self.with_conn(move |conn| {
            diesel::replace_into(voice_session_links::table)
                .values(&row)
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Drop every link to `voice_session_id`.
    pub async fn delete_voice_session_links(&self, voice_session_id: String) -> anyhow::Result<()> {
        self.with_conn(move |conn| {
            diesel::delete(
                voice_session_links::table
                    .filter(voice_session_links::voice_session_id.eq(&voice_session_id)),
            )
            .execute(conn)?;
            Ok(())
        })
        .await
    }
    /// Re-point every link to voice session `from` at `to` (which never
    /// links to itself). → how many.
    pub async fn move_voice_session_links(
        &self,
        from: String,
        to: String,
    ) -> anyhow::Result<usize> {
        self.with_conn(move |conn| {
            diesel::update(
                voice_session_links::table
                    .filter(voice_session_links::voice_session_id.eq(&from))
                    .filter(voice_session_links::target_session_id.ne(&to)),
            )
            .set(voice_session_links::voice_session_id.eq(&to))
            .execute(conn)
            .map_err(Into::into)
        })
        .await
    }

    /// Every persisted link (boot-time reload).
    pub async fn list_voice_session_links(&self) -> anyhow::Result<Vec<VoiceSessionLink>> {
        self.read(move |conn| {
            voice_session_links::table
                .select(VoiceSessionLink::as_select())
                .load(conn)
                .map_err(Into::into)
        })
        .await
    }
}

//! Admin-managed network speakers. Standalone devices: a reply plays on the
//! speaker whose microphone heard the turn (`service::audio_outputs::routing`).

use diesel::prelude::*;

use crate::db::Db;
use crate::db::models::AudioOutput;
use crate::db::schema::audio_outputs;

impl Db {
    pub async fn list_audio_outputs(&self) -> anyhow::Result<Vec<AudioOutput>> {
        self.read(|conn| {
            Ok(audio_outputs::table
                .order(audio_outputs::name.asc())
                .select(AudioOutput::as_select())
                .load(conn)?)
        })
        .await
    }

    pub async fn get_audio_output(&self, id: &str) -> anyhow::Result<Option<AudioOutput>> {
        let id = id.to_string();
        self.read(move |conn| {
            Ok(audio_outputs::table
                .find(id)
                .select(AudioOutput::as_select())
                .first(conn)
                .optional()?)
        })
        .await
    }

    pub async fn create_audio_output(&self, row: AudioOutput) -> anyhow::Result<AudioOutput> {
        self.with_conn(move |conn| {
            diesel::insert_into(audio_outputs::table)
                .values(&row)
                .execute(conn)?;
            Ok(row)
        })
        .await
    }

    pub async fn update_audio_output(&self, row: AudioOutput) -> anyhow::Result<bool> {
        self.with_conn(move |conn| {
            let count = diesel::update(audio_outputs::table.find(&row.id))
                .set((
                    audio_outputs::name.eq(&row.name),
                    audio_outputs::kind.eq(&row.kind),
                    audio_outputs::address.eq(&row.address),
                    audio_outputs::allow_public_address.eq(row.allow_public_address),
                    audio_outputs::sample_rate.eq(row.sample_rate),
                    audio_outputs::volume.eq(row.volume),
                    audio_outputs::updated_at.eq(&row.updated_at),
                    audio_outputs::mic_enabled.eq(row.mic_enabled),
                    audio_outputs::hub_url.eq(&row.hub_url),
                    audio_outputs::hub_token.eq(&row.hub_token),
                    audio_outputs::eq_bass_db.eq(row.eq_bass_db),
                    audio_outputs::eq_mid_db.eq(row.eq_mid_db),
                    audio_outputs::eq_treble_db.eq(row.eq_treble_db),
                ))
                .execute(conn)?;
            Ok(count > 0)
        })
        .await
    }

    pub async fn delete_audio_output(&self, id: &str) -> anyhow::Result<bool> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let count = diesel::delete(audio_outputs::table.find(id)).execute(conn)?;
            Ok(count > 0)
        })
        .await
    }
}

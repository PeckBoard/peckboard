//! Speaker listening settings (Settings → Assistant → Speakers): how long a
//! pause ends a phrase, how long the speaker keeps listening after a reply,
//! and whether a wrap-up ("that's it", "thanks, bye") ends the conversation.
//! Stored as JSON under `core.settings/app/speaker_listening`.

use serde::{Deserialize, Serialize};

use crate::db::Db;
use crate::routes::settings::{SETTINGS_COLLECTION, SETTINGS_NS};

const KEY: &str = "speaker_listening";

pub const END_SILENCE_MIN_MS: u32 = 800;
pub const END_SILENCE_MAX_MS: u32 = 5000;
pub const FOLLOW_UP_MAX_SECS: u32 = 30;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Listening {
    /// Quiet that ends a phrase, in ms (0.8 s cut people off mid-sentence).
    pub end_silence_ms: u32,
    /// How long the speaker listens for a follow-up without the wake
    /// phrase once a reply finishes; 0 = always say the wake phrase.
    pub follow_up_secs: u32,
    /// A wrap-up ends the conversation: the speaker stops listening until
    /// the wake phrase is said again.
    pub end_on_wrap_up: bool,
}

impl Default for Listening {
    fn default() -> Self {
        Self {
            end_silence_ms: 1800,
            follow_up_secs: 12,
            end_on_wrap_up: true,
        }
    }
}

impl Listening {
    /// Values pulled into range.
    pub fn clamped(mut self) -> Self {
        self.end_silence_ms = self
            .end_silence_ms
            .clamp(END_SILENCE_MIN_MS, END_SILENCE_MAX_MS);
        self.follow_up_secs = self.follow_up_secs.min(FOLLOW_UP_MAX_SECS);
        self
    }

    /// Quiet frames that end a phrase.
    pub(crate) fn end_frames(&self) -> u32 {
        self.end_silence_ms.div_ceil(super::vad::FRAME_MS).max(1)
    }

    /// Follow-up window in mic frames.
    pub(crate) fn follow_up_frames(&self) -> u32 {
        self.follow_up_secs * 1000 / super::vad::FRAME_MS
    }
}

/// The stored settings, defaults for anything missing or unreadable.
pub async fn load(db: &Db) -> Listening {
    let db = db.clone();
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, KEY)
    })
    .await;
    match raw {
        Ok(Ok(Some(json))) => serde_json::from_str::<Listening>(&json)
            .unwrap_or_default()
            .clamped(),
        _ => Listening::default(),
    }
}

/// Store `value` (clamped); returns what was stored.
pub async fn save(db: &Db, value: Listening) -> anyhow::Result<Listening> {
    let value = value.clamped();
    let json = serde_json::to_string(&value)?;
    let db = db.clone();
    tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, KEY, &json)
    })
    .await??;
    Ok(value)
}

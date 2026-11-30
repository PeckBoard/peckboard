-- "This assistant sent work to that session: report back when it finishes"
-- (`service::voice_relay` links), kept across a restart. One row per target
-- session (a newer link replaces the older one). Both ends cascade: a link
-- means nothing once either session is gone.
CREATE TABLE IF NOT EXISTS voice_session_links (
    target_session_id  TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    voice_session_id   TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    created_at         TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_voice_session_links_voice
    ON voice_session_links (voice_session_id);

-- Held relays (`service::voice_gate`). Defensive ADD COLUMNs: each is
-- matched by ensure_voice_relay_queue_columns() in repair.rs.
--
-- `delivered_at`: the relay was handed to the assistant in a turn that has
-- not ended yet. The row is deleted when that turn ends; a row still
-- marked at boot was cut by a restart and is queued again.
ALTER TABLE voice_relay_queue ADD COLUMN delivered_at TEXT;
-- `source_name`: who sent a source-less relay (a hand-off from another
-- assistant is stored without a source session, so it outlives its sender).
ALTER TABLE voice_relay_queue ADD COLUMN source_name TEXT;
-- `run_id`: the repeating-task run a `scheduled` relay belongs to, so a
-- relay that never starts can mark that run failed. No FK: run history is
-- trimmed independently, and a missing run is simply not updated.
ALTER TABLE voice_relay_queue ADD COLUMN run_id TEXT;

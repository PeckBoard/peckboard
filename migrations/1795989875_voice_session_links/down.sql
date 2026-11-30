DROP INDEX IF EXISTS idx_voice_session_links_voice;
DROP TABLE IF EXISTS voice_session_links;
ALTER TABLE voice_relay_queue DROP COLUMN run_id;
ALTER TABLE voice_relay_queue DROP COLUMN source_name;
ALTER TABLE voice_relay_queue DROP COLUMN delivered_at;

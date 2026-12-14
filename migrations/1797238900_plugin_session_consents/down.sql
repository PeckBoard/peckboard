-- The consents stay in `plugin_data` (copied, never moved), so the
-- previous version reads them again from there.
DROP TABLE IF EXISTS plugin_session_consents;

DROP INDEX IF EXISTS idx_plugin_audit_at;
DROP INDEX IF EXISTS idx_plugin_audit_plugin_outcome_id;
DROP INDEX IF EXISTS idx_plugin_audit_plugin_id;
ALTER TABLE plugin_audit DROP COLUMN last_at_ms;
ALTER TABLE plugin_audit DROP COLUMN count;

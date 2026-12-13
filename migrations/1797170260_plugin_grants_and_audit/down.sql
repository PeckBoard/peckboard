-- Reverses up.sql. `plugin_approvals` was never touched, so nothing to restore.
DROP INDEX IF EXISTS idx_plugin_audit_plugin_at;
DROP TABLE IF EXISTS plugin_audit;
DROP TABLE IF EXISTS plugin_grants;

-- Bounded growth of `plugin_audit` (branch review 2, finding M4).
--
-- `count`: how many identical denials one row stands for. The audit writer
-- (`src/plugin/audit.rs`) collapses repeated identical denials of one plugin
-- (same import, capability and detail) within `DENIAL_COALESCE_WINDOW` into
-- the row of the first one. Every existing row stands for one event.
-- `last_at_ms`: when the last of them happened (NULL: only `at_ms`).
--
-- Indexes: `(plugin_id, id)` and `(plugin_id, outcome, id)` serve the
-- viewer's paging (`GET /api/plugins/{id}/audit`, newest first, optional
-- outcome filter) and the per-plugin row cap; `(at_ms)` the retention
-- sweep. The older `idx_plugin_audit_plugin_at` stays.
ALTER TABLE plugin_audit ADD COLUMN count INTEGER NOT NULL DEFAULT 1;
ALTER TABLE plugin_audit ADD COLUMN last_at_ms BIGINT;

CREATE INDEX IF NOT EXISTS idx_plugin_audit_plugin_id ON plugin_audit (plugin_id, id);
CREATE INDEX IF NOT EXISTS idx_plugin_audit_plugin_outcome_id ON plugin_audit (plugin_id, outcome, id);
CREATE INDEX IF NOT EXISTS idx_plugin_audit_at ON plugin_audit (at_ms);

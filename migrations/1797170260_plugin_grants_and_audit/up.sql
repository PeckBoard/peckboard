-- Capability grants and the audit log of the component plugin runtime.
--
-- `plugin_grants` replaces `plugin_approvals` (which stays in place, no
-- longer read: its rows are keyed on the retired hook / permission strings).
-- One row per plugin id: the operator's decision, the SHA-256 of the exact
-- component bytes it was made for, and the grant itself (the JSON of
-- `peckboard_plugin_manifest::Grant`: capabilities, network hosts, programs,
-- paths, SSH hosts, secrets, pool size). A component whose bytes no longer
-- match `sha256` loads as pending: a grant never carries over to bytes the
-- operator did not install.
--
-- `plugin_audit` receives every denied host call and every allowed network,
-- program, SSH, path and session-control call (`peckboard_plugin_runtime::
-- AuditEvent`). `at_ms` is milliseconds since the Unix epoch.
--
-- Both tables are core-owned; no plugin host function reaches them.
CREATE TABLE IF NOT EXISTS plugin_grants (
    plugin_id   TEXT NOT NULL PRIMARY KEY,
    sha256      TEXT NOT NULL,
    status      TEXT NOT NULL CHECK (status IN ('granted', 'denied')),
    grant_json  TEXT NOT NULL,
    decided_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS plugin_audit (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    plugin_id   TEXT NOT NULL,
    call_id     BIGINT NOT NULL,
    hook        TEXT NOT NULL,
    import      TEXT NOT NULL,
    capability  TEXT,
    outcome     TEXT NOT NULL CHECK (outcome IN ('allowed', 'denied')),
    detail      TEXT NOT NULL,
    at_ms       BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_plugin_audit_plugin_at ON plugin_audit (plugin_id, at_ms);

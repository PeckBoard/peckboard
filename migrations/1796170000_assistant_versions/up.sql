-- Versions of an assistant installed from a preset (`service::skills::versions`).
-- Brand-new tables only: no existing table is touched. Each hangs off
-- `assistants` with a cascading foreign key, so deleting an assistant
-- takes its history with it (no `db_maintenance` rule needed).

-- A copy of an assistant at one moment:
--   base        what it was installed or last updated from (the "theirs"
--               side of the next update, and the "edited here" yardstick);
--               at most one per assistant.
--   backup      the assistant as it was before an update, switch or restore.
--   backup_base the base as it was when that backup was taken.
CREATE TABLE IF NOT EXISTS assistant_snapshots (
    id           TEXT PRIMARY KEY NOT NULL,
    assistant_id TEXT NOT NULL REFERENCES assistants(id) ON DELETE CASCADE,
    kind         TEXT NOT NULL CHECK (kind IN ('base', 'backup', 'backup_base')),
    -- For a backup: its backup_base copy.
    base_id      TEXT REFERENCES assistant_snapshots(id) ON DELETE SET NULL,
    -- The origin at that time (see `assistants.origin_*`).
    source_id    TEXT,
    slug         TEXT,
    version      TEXT,
    job          TEXT NOT NULL,
    reason       TEXT NOT NULL DEFAULT '',
    created_at   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_assistant_snapshots_assistant
    ON assistant_snapshots (assistant_id, kind, created_at);

CREATE UNIQUE INDEX IF NOT EXISTS idx_assistant_snapshots_one_base
    ON assistant_snapshots (assistant_id) WHERE kind = 'base';

CREATE TABLE IF NOT EXISTS assistant_snapshot_skills (
    snapshot_id  TEXT NOT NULL REFERENCES assistant_snapshots(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    -- NULL when the part was never installed (e.g. members only).
    skill_id     TEXT,
    version      TEXT NOT NULL,
    -- The preset brought it (not something the user attached).
    from_preset  BOOLEAN NOT NULL,
    -- It was attached to the assistant at that time.
    attached     BOOLEAN NOT NULL,
    PRIMARY KEY (snapshot_id, name)
);

CREATE TABLE IF NOT EXISTS assistant_snapshot_notes (
    snapshot_id TEXT NOT NULL REFERENCES assistant_snapshots(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    category    TEXT,
    content     TEXT NOT NULL,
    origin      TEXT,
    PRIMARY KEY (snapshot_id, position)
);

-- The preset versions this server published for an assistant. An empty
-- `target_source_id` is a private preset saved on this server only.
CREATE TABLE IF NOT EXISTS assistant_publications (
    assistant_id     TEXT NOT NULL REFERENCES assistants(id) ON DELETE CASCADE,
    preset_name      TEXT NOT NULL,
    version          TEXT NOT NULL,
    target_source_id TEXT NOT NULL,
    published_at     TEXT NOT NULL,
    unpublished_at   TEXT,
    PRIMARY KEY (assistant_id, preset_name, version, target_source_id)
);

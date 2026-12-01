-- Where a session note came from. NULL = written by the agent or the user
-- (every note before this column existed). A note installed from a memory
-- item records `memory:<name>@<version>`; such notes never expire.
-- `category` is that item's note category (fact, preference, convention,
-- decision, pending), so exporting the assistant's memory again keeps it;
-- NULL for notes the agent or the user wrote.
-- ADD COLUMN can't be IF NOT EXISTS in SQLite; `db::repair` adds them on
-- startup when this migration was missed.
ALTER TABLE session_memories ADD COLUMN origin TEXT;
ALTER TABLE session_memories ADD COLUMN category TEXT;

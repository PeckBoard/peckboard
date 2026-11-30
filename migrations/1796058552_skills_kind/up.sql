-- The skills system now carries a second kind of item: assistant presets
-- (ready-made voice-assistant jobs), stored, versioned, subscribed to and
-- published exactly like a skill. `kind` tells the two apart; every row
-- that exists today is a skill.
--
-- ADD COLUMN is not idempotent in SQLite: src/db/repair.rs
-- (ensure_skills_kind_column) adds it on startup when it is missing.
ALTER TABLE skills ADD COLUMN kind TEXT NOT NULL DEFAULT 'skill';

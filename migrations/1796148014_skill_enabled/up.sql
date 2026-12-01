-- Whether an installed skill is switched on. A switched-off skill stays
-- installed but no agent session gets it. Every existing row starts on.
ALTER TABLE skills ADD COLUMN enabled BOOLEAN NOT NULL DEFAULT 1;

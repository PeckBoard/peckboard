-- Which published preset an assistant was installed from: the skill source
-- (NULL = a private preset on this server), the preset's name and the
-- version installed. All NULL for an assistant made by hand. Nothing is
-- synced from it; it lets a later version be offered.
ALTER TABLE assistants ADD COLUMN origin_source_id TEXT;
ALTER TABLE assistants ADD COLUMN origin_slug TEXT;
ALTER TABLE assistants ADD COLUMN origin_version TEXT;

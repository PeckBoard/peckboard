-- Which Team (`teams.id`) a team skill source belongs to. NULL = not linked.
-- A preset part written `team:<team_id>` is read from the source linked to
-- that team, and only when this server is a verified member of it. No
-- foreign key: a team that is left or removed keeps the link, which the
-- membership check then ignores. At most one source per team.
ALTER TABLE skill_sources ADD COLUMN team_id TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_skill_sources_team
    ON skill_sources (team_id) WHERE team_id IS NOT NULL;

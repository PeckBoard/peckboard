-- Plugin registry v2: component plugins are listed in `registry-v2.json`
-- of PeckBoard/plugins; `registry.json` stays frozen for releases before
-- the component runtime. Only the seeded default repository row is
-- rewritten. Every other stored repository is left exactly as it is (the
-- Plugins screen reports it as "old format" when it serves no v2 index).
-- Skipped when the v2 row already exists (an operator added it), so the
-- primary key never collides; no row is deleted.
UPDATE plugin_repositories
SET url = 'https://raw.githubusercontent.com/PeckBoard/plugins/main/registry-v2.json'
WHERE url = 'https://raw.githubusercontent.com/PeckBoard/plugins/main/registry.json'
  AND NOT EXISTS (
    SELECT 1 FROM plugin_repositories
    WHERE url = 'https://raw.githubusercontent.com/PeckBoard/plugins/main/registry-v2.json'
  );

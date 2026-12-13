-- Point the default repository row back at the frozen v1 `registry.json`
-- (skipped when a v1 row already exists).
UPDATE plugin_repositories
SET url = 'https://raw.githubusercontent.com/PeckBoard/plugins/main/registry.json'
WHERE url = 'https://raw.githubusercontent.com/PeckBoard/plugins/main/registry-v2.json'
  AND NOT EXISTS (
    SELECT 1 FROM plugin_repositories
    WHERE url = 'https://raw.githubusercontent.com/PeckBoard/plugins/main/registry.json'
  );

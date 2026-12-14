-- Cross-folder session-control consents (Approve always / Approve once)
-- in a core table no plugin can write. They used to live in the calling
-- plugin's own document store (`plugin_data`, collections
-- `cross_folder_always` / `cross_folder_once`), where any plugin granted
-- `store` could write its own "Always" record.
--
-- `kind` 'always': `caller_session_id` may control sessions in other
-- folders; `target_session_id` is ''. `kind` 'once': one-shot for
-- (`caller_session_id`, `target_session_id`), deleted when consumed.
CREATE TABLE IF NOT EXISTS plugin_session_consents (
    plugin_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('always', 'once')),
    caller_session_id TEXT NOT NULL,
    target_session_id TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    PRIMARY KEY (plugin_id, kind, caller_session_id, target_session_id)
);

-- Keep the consents the operator gave through the embedded
-- `session-control` plugin (the only writer that was core-trusted: its id
-- cannot be taken by an installed plugin). A record counts unless its
-- JSON says `"approved": false`, as `session_control_auth::grant_flag` read
-- it. The `plugin_data` rows stay where they are, unread.
INSERT OR IGNORE INTO plugin_session_consents
    (plugin_id, kind, caller_session_id, target_session_id, created_at)
SELECT plugin_id, 'always', key, '', created_at
FROM plugin_data
WHERE plugin_id = 'session-control'
  AND collection = 'cross_folder_always'
  AND key <> ''
  AND (json_valid(data) = 0 OR COALESCE(json_extract(data, '$.approved'), 1) <> 0);

INSERT OR IGNORE INTO plugin_session_consents
    (plugin_id, kind, caller_session_id, target_session_id, created_at)
SELECT plugin_id,
       'once',
       substr(key, 1, instr(key, '|') - 1),
       substr(key, instr(key, '|') + 1),
       created_at
FROM plugin_data
WHERE plugin_id = 'session-control'
  AND collection = 'cross_folder_once'
  AND instr(key, '|') > 1
  AND (json_valid(data) = 0 OR COALESCE(json_extract(data, '$.approved'), 1) <> 0);

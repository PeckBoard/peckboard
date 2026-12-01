-- Website sign-ins approved for actions, and the audit log of every action a
-- hub website asked this server to run (`service::website`).
-- Brand-new tables only: no existing table is touched. Neither table has a
-- parent row, so `service::db_maintenance` has a rule for each.

-- One sign-in whose browser key the admin approved together with the code.
-- Actions are checked against this row, never against what the hub says.
-- Times are Unix seconds.
CREATE TABLE IF NOT EXISTS website_approvals (
    -- The hub's id for the approval (24 hex).
    approval_id TEXT PRIMARY KEY NOT NULL,
    browser_alg TEXT NOT NULL CHECK (browser_alg IN ('es256', 'ed25519')),
    -- base64url of the raw public key.
    browser_key TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    -- Hub hostname the sign-in started on.
    host        TEXT NOT NULL,
    -- Browser label, e.g. "Firefox on Linux".
    browser     TEXT NOT NULL,
    -- The admin (users.id) who approved it.
    approved_by TEXT NOT NULL,
    approved_at BIGINT NOT NULL,
    last_used   BIGINT NOT NULL,
    -- When the website session ends.
    expires_at  BIGINT NOT NULL,
    revoked_at  BIGINT
);

CREATE TABLE IF NOT EXISTS website_actions (
    id          TEXT PRIMARY KEY NOT NULL,
    -- The hub's id for the action; results quote it.
    action_id   TEXT NOT NULL,
    approval_id TEXT NOT NULL,
    site        TEXT NOT NULL,
    browser     TEXT NOT NULL,
    -- Action kind, '' when the payload was never opened.
    kind        TEXT NOT NULL,
    -- The verified action as JSON (re-read to run it on confirm), '' when the
    -- payload was never opened.
    params      TEXT NOT NULL,
    -- The signed nonce; NULL for a refused payload.
    nonce       TEXT,
    signature   TEXT NOT NULL CHECK (signature IN ('ok', 'bad', 'unchecked')),
    status      TEXT NOT NULL CHECK (status IN
                    ('waiting_confirm', 'running', 'done', 'declined', 'refused', 'failed')),
    code        TEXT,
    message     TEXT,
    created_at  BIGINT NOT NULL,
    decided_at  BIGINT,
    -- users.id of the admin who confirmed or declined it; NULL for a direct
    -- or refused action.
    decided_by  TEXT
);

-- A signed nonce is accepted once per approval, across restarts too.
CREATE UNIQUE INDEX IF NOT EXISTS idx_website_actions_nonce
    ON website_actions (approval_id, nonce) WHERE nonce IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_website_actions_created
    ON website_actions (created_at);

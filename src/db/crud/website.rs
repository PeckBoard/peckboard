//! Website sign-in approvals and the website action audit log
//! (`website_approvals`, `website_actions`). Rules live in
//! `crate::service::website`; this is only storage.

use diesel::prelude::*;
use diesel::sql_types::{BigInt, Nullable, Text};

use crate::db::Db;

/// One approved sign-in with its browser key. Times are Unix seconds.
#[derive(QueryableByName, Debug, Clone, PartialEq, Eq)]
pub struct WebsiteApproval {
    #[diesel(sql_type = Text)]
    pub approval_id: String,
    #[diesel(sql_type = Text)]
    pub browser_alg: String,
    #[diesel(sql_type = Text)]
    pub browser_key: String,
    #[diesel(sql_type = Text)]
    pub fingerprint: String,
    #[diesel(sql_type = Text)]
    pub host: String,
    #[diesel(sql_type = Text)]
    pub browser: String,
    #[diesel(sql_type = Text)]
    pub approved_by: String,
    #[diesel(sql_type = BigInt)]
    pub approved_at: i64,
    #[diesel(sql_type = BigInt)]
    pub last_used: i64,
    #[diesel(sql_type = BigInt)]
    pub expires_at: i64,
    #[diesel(sql_type = Nullable<BigInt>)]
    pub revoked_at: Option<i64>,
}

const APPROVAL_COLUMNS: &str = "approval_id, browser_alg, browser_key, fingerprint, host, \
     browser, approved_by, approved_at, last_used, expires_at, revoked_at";

/// One line of the audit log.
#[derive(QueryableByName, Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WebsiteActionRow {
    #[diesel(sql_type = Text)]
    pub id: String,
    #[diesel(sql_type = Text)]
    pub action_id: String,
    #[diesel(sql_type = Text)]
    pub approval_id: String,
    #[diesel(sql_type = Text)]
    pub site: String,
    #[diesel(sql_type = Text)]
    pub browser: String,
    #[diesel(sql_type = Text)]
    pub kind: String,
    #[diesel(sql_type = Text)]
    pub params: String,
    #[diesel(sql_type = Nullable<Text>)]
    pub nonce: Option<String>,
    #[diesel(sql_type = Text)]
    pub signature: String,
    #[diesel(sql_type = Text)]
    pub status: String,
    #[diesel(sql_type = Nullable<Text>)]
    pub code: Option<String>,
    #[diesel(sql_type = Nullable<Text>)]
    pub message: Option<String>,
    #[diesel(sql_type = BigInt)]
    pub created_at: i64,
    #[diesel(sql_type = Nullable<BigInt>)]
    pub decided_at: Option<i64>,
    #[diesel(sql_type = Nullable<Text>)]
    pub decided_by: Option<String>,
}

const ACTION_COLUMNS: &str = "id, action_id, approval_id, site, browser, kind, params, nonce, \
     signature, status, code, message, created_at, decided_at, decided_by";

impl Db {
    /// Record an approval. An id already on file is never replaced: a hub
    /// answering with a used id must not revive a revoked sign-in, swap its
    /// key or restart its hard cap. The same approval recorded again (same
    /// key, still live) is accepted unchanged.
    ///
    /// One browser key, one live approval: the site's script keeps its key
    /// (IndexedDB), so signing in again from the same browser brings the same
    /// key. The new approval supersedes the old one (revoked here), so the
    /// windows never overlap; the replay guard (see `insert_website_action`)
    /// follows the key across both.
    pub async fn put_website_approval(&self, a: WebsiteApproval) -> anyhow::Result<()> {
        self.with_conn(move |conn| {
            conn.transaction::<_, anyhow::Error, _>(|conn| {
                let n = diesel::sql_query(format!(
                    "INSERT INTO website_approvals ({APPROVAL_COLUMNS}) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                     ON CONFLICT (approval_id) DO NOTHING"
                ))
                .bind::<Text, _>(&a.approval_id)
                .bind::<Text, _>(&a.browser_alg)
                .bind::<Text, _>(&a.browser_key)
                .bind::<Text, _>(&a.fingerprint)
                .bind::<Text, _>(&a.host)
                .bind::<Text, _>(&a.browser)
                .bind::<Text, _>(&a.approved_by)
                .bind::<BigInt, _>(a.approved_at)
                .bind::<BigInt, _>(a.last_used)
                .bind::<BigInt, _>(a.expires_at)
                .bind::<Nullable<BigInt>, _>(a.revoked_at)
                .execute(conn)?;
                if n == 1 {
                    diesel::sql_query(
                        "UPDATE website_approvals SET revoked_at = ?3 \
                         WHERE fingerprint = ?1 AND approval_id != ?2 \
                         AND revoked_at IS NULL",
                    )
                    .bind::<Text, _>(&a.fingerprint)
                    .bind::<Text, _>(&a.approval_id)
                    .bind::<BigInt, _>(a.approved_at)
                    .execute(conn)?;
                    return Ok(());
                }
                let existing: Vec<WebsiteApproval> = diesel::sql_query(format!(
                    "SELECT {APPROVAL_COLUMNS} FROM website_approvals WHERE approval_id = ?1"
                ))
                .bind::<Text, _>(&a.approval_id)
                .load(conn)?;
                match existing.first() {
                    Some(e) if e.revoked_at.is_none() && e.fingerprint == a.fingerprint => Ok(()),
                    _ => anyhow::bail!("that sign-in id was already used; sign in again"),
                }
            })
        })
        .await
    }

    pub async fn website_approval(&self, id: &str) -> anyhow::Result<Option<WebsiteApproval>> {
        let id = id.to_string();
        self.read(move |conn| {
            diesel::sql_query(format!(
                "SELECT {APPROVAL_COLUMNS} FROM website_approvals WHERE approval_id = ?1"
            ))
            .bind::<Text, _>(id)
            .load(conn)
            .map(|rows: Vec<WebsiteApproval>| rows.into_iter().next())
            .map_err(Into::into)
        })
        .await
    }

    /// Every approval not revoked and whose website session has not ended,
    /// newest first (Settings → Website account).
    pub async fn live_website_approvals(&self, now: i64) -> anyhow::Result<Vec<WebsiteApproval>> {
        self.read(move |conn| {
            diesel::sql_query(format!(
                "SELECT {APPROVAL_COLUMNS} FROM website_approvals \
                 WHERE revoked_at IS NULL AND expires_at > ?1 ORDER BY approved_at DESC"
            ))
            .bind::<BigInt, _>(now)
            .load(conn)
            .map_err(Into::into)
        })
        .await
    }

    /// Move an approval's `last_used` (a verified action inside its window).
    pub async fn touch_website_approval(&self, id: &str, at: i64) -> anyhow::Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            diesel::sql_query(
                "UPDATE website_approvals SET last_used = ?2 \
                 WHERE approval_id = ?1 AND revoked_at IS NULL",
            )
            .bind::<Text, _>(id)
            .bind::<BigInt, _>(at)
            .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Revoke every live approval, or only those of one `host` and browser
    /// label (ending one website session). Returns how many were revoked.
    pub async fn revoke_website_approvals(
        &self,
        only: Option<(String, String)>,
        at: i64,
    ) -> anyhow::Result<usize> {
        self.with_conn(move |conn| {
            let n = match only {
                None => diesel::sql_query(
                    "UPDATE website_approvals SET revoked_at = ?1 WHERE revoked_at IS NULL",
                )
                .bind::<BigInt, _>(at)
                .execute(conn)?,
                Some((host, browser)) => diesel::sql_query(
                    "UPDATE website_approvals SET revoked_at = ?1 \
                     WHERE revoked_at IS NULL AND host = ?2 AND browser = ?3",
                )
                .bind::<BigInt, _>(at)
                .bind::<Text, _>(host)
                .bind::<Text, _>(browser)
                .execute(conn)?,
            };
            Ok(n)
        })
        .await
    }

    /// Append an audit row. `Ok(false)` when its nonce was already used under
    /// this approval **or any approval with the same browser key**: the
    /// nonce is signed, the approval id is not, so a signed action must not
    /// run twice by being relayed under another approval that shares the
    /// key. (The unique index on `(approval_id, nonce)` stays as a second
    /// guard.) Only uniqueness conflicts are ignored; a CHECK or NOT NULL
    /// violation is an error.
    pub async fn insert_website_action(&self, r: WebsiteActionRow) -> anyhow::Result<bool> {
        self.with_conn(move |conn| {
            let n = diesel::sql_query(format!(
                "INSERT INTO website_actions ({ACTION_COLUMNS}) \
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15 \
                 WHERE NOT EXISTS (\
                     SELECT 1 FROM website_actions a \
                     JOIN website_approvals p ON p.approval_id = a.approval_id \
                     WHERE a.nonce = ?8 AND p.fingerprint = \
                         (SELECT fingerprint FROM website_approvals WHERE approval_id = ?3)) \
                 ON CONFLICT DO NOTHING"
            ))
            .bind::<Text, _>(r.id)
            .bind::<Text, _>(r.action_id)
            .bind::<Text, _>(r.approval_id)
            .bind::<Text, _>(r.site)
            .bind::<Text, _>(r.browser)
            .bind::<Text, _>(r.kind)
            .bind::<Text, _>(r.params)
            .bind::<Nullable<Text>, _>(r.nonce)
            .bind::<Text, _>(r.signature)
            .bind::<Text, _>(r.status)
            .bind::<Nullable<Text>, _>(r.code)
            .bind::<Nullable<Text>, _>(r.message)
            .bind::<BigInt, _>(r.created_at)
            .bind::<Nullable<BigInt>, _>(r.decided_at)
            .bind::<Nullable<Text>, _>(r.decided_by)
            .execute(conn)?;
            Ok(n == 1)
        })
        .await
    }

    pub async fn website_action(&self, id: &str) -> anyhow::Result<Option<WebsiteActionRow>> {
        let id = id.to_string();
        self.read(move |conn| {
            diesel::sql_query(format!(
                "SELECT {ACTION_COLUMNS} FROM website_actions WHERE id = ?1"
            ))
            .bind::<Text, _>(id)
            .load(conn)
            .map(|rows: Vec<WebsiteActionRow>| rows.into_iter().next())
            .map_err(Into::into)
        })
        .await
    }

    /// Take a held action for deciding: only one caller wins, so it cannot
    /// run twice.
    pub async fn claim_website_action(&self, id: &str, user_id: &str) -> anyhow::Result<bool> {
        let id = id.to_string();
        let user_id = user_id.to_string();
        self.with_conn(move |conn| {
            let n = diesel::sql_query(
                "UPDATE website_actions SET status = 'running', decided_by = ?2 \
                 WHERE id = ?1 AND status = 'waiting_confirm'",
            )
            .bind::<Text, _>(id)
            .bind::<Text, _>(user_id)
            .execute(conn)?;
            Ok(n == 1)
        })
        .await
    }

    /// Record an action's outcome.
    pub async fn finish_website_action(
        &self,
        id: &str,
        status: &str,
        code: Option<&str>,
        message: Option<&str>,
        at: i64,
    ) -> anyhow::Result<()> {
        let id = id.to_string();
        let status = status.to_string();
        let code = code.map(str::to_string);
        let message = message.map(str::to_string);
        self.with_conn(move |conn| {
            diesel::sql_query(
                "UPDATE website_actions \
                 SET status = ?2, code = ?3, message = ?4, decided_at = ?5 WHERE id = ?1",
            )
            .bind::<Text, _>(id)
            .bind::<Text, _>(status)
            .bind::<Nullable<Text>, _>(code)
            .bind::<Nullable<Text>, _>(message)
            .bind::<BigInt, _>(at)
            .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Refuse a held action, but only while it is still held: a row an
    /// admin already claimed (`running`) or decided is left alone. `true`
    /// when this call refused it.
    pub async fn refuse_held_website_action(
        &self,
        id: &str,
        code: &str,
        message: &str,
        at: i64,
    ) -> anyhow::Result<bool> {
        let id = id.to_string();
        let code = code.to_string();
        let message = message.to_string();
        self.with_conn(move |conn| {
            let n = diesel::sql_query(
                "UPDATE website_actions \
                 SET status = 'refused', code = ?2, message = ?3, decided_at = ?4 \
                 WHERE id = ?1 AND status = 'waiting_confirm'",
            )
            .bind::<Text, _>(id)
            .bind::<Text, _>(code)
            .bind::<Text, _>(message)
            .bind::<BigInt, _>(at)
            .execute(conn)?;
            Ok(n == 1)
        })
        .await
    }

    /// The newest `limit` audit rows, newest first.
    pub async fn list_website_actions(&self, limit: i64) -> anyhow::Result<Vec<WebsiteActionRow>> {
        self.read(move |conn| {
            diesel::sql_query(format!(
                "SELECT {ACTION_COLUMNS} FROM website_actions \
                 ORDER BY created_at DESC LIMIT ?1"
            ))
            .bind::<BigInt, _>(limit)
            .load(conn)
            .map_err(Into::into)
        })
        .await
    }

    /// Actions held for a confirmation, newest first (the newest 200: stale
    /// ones sink to the end and are expired by
    /// [`Self::expire_held_website_actions`]).
    pub async fn held_website_actions(&self) -> anyhow::Result<Vec<WebsiteActionRow>> {
        self.read(move |conn| {
            diesel::sql_query(format!(
                "SELECT {ACTION_COLUMNS} FROM website_actions \
                 WHERE status = 'waiting_confirm' ORDER BY created_at DESC LIMIT 200"
            ))
            .load(conn)
            .map_err(Into::into)
        })
        .await
    }

    /// Refuse every held action created before `before`: nobody answered it
    /// in time. Only rows still held change (one an admin claimed meanwhile
    /// is left alone). Returns the rows as they now stand.
    pub async fn expire_held_website_actions(
        &self,
        before: i64,
        code: &str,
        message: &str,
        at: i64,
    ) -> anyhow::Result<Vec<WebsiteActionRow>> {
        let code = code.to_string();
        let message = message.to_string();
        self.with_conn(move |conn| {
            let stale: Vec<WebsiteActionRow> = diesel::sql_query(format!(
                "SELECT {ACTION_COLUMNS} FROM website_actions \
                 WHERE status = 'waiting_confirm' AND created_at < ?1"
            ))
            .bind::<BigInt, _>(before)
            .load(conn)?;
            let mut expired = Vec::new();
            for row in stale {
                let n = diesel::sql_query(
                    "UPDATE website_actions \
                     SET status = 'refused', code = ?2, message = ?3, decided_at = ?4 \
                     WHERE id = ?1 AND status = 'waiting_confirm'",
                )
                .bind::<Text, _>(&row.id)
                .bind::<Text, _>(&code)
                .bind::<Text, _>(&message)
                .bind::<BigInt, _>(at)
                .execute(conn)?;
                if n == 1 {
                    expired.push(WebsiteActionRow {
                        status: "refused".into(),
                        code: Some(code.clone()),
                        message: Some(message.clone()),
                        decided_at: Some(at),
                        ..row
                    });
                }
            }
            Ok(expired)
        })
        .await
    }

    /// Mark every action still `running` as failed: the process that was
    /// running it is gone (call at boot, before anything can run one).
    /// Returns the rows as they now stand.
    pub async fn fail_running_website_actions(
        &self,
        code: &str,
        message: &str,
        at: i64,
    ) -> anyhow::Result<Vec<WebsiteActionRow>> {
        let code = code.to_string();
        let message = message.to_string();
        self.with_conn(move |conn| {
            let running: Vec<WebsiteActionRow> = diesel::sql_query(format!(
                "SELECT {ACTION_COLUMNS} FROM website_actions WHERE status = 'running'"
            ))
            .load(conn)?;
            diesel::sql_query(
                "UPDATE website_actions \
                 SET status = 'failed', code = ?1, message = ?2, decided_at = ?3 \
                 WHERE status = 'running'",
            )
            .bind::<Text, _>(&code)
            .bind::<Text, _>(&message)
            .bind::<BigInt, _>(at)
            .execute(conn)?;
            Ok(running
                .into_iter()
                .map(|row| WebsiteActionRow {
                    status: "failed".into(),
                    code: Some(code.clone()),
                    message: Some(message.clone()),
                    decided_at: Some(at),
                    ..row
                })
                .collect())
        })
        .await
    }

    /// Actions decided at or after `since` (their results are re-sent when
    /// the live channel reconnects).
    pub async fn website_actions_decided_since(
        &self,
        since: i64,
    ) -> anyhow::Result<Vec<WebsiteActionRow>> {
        self.read(move |conn| {
            diesel::sql_query(format!(
                "SELECT {ACTION_COLUMNS} FROM website_actions \
                 WHERE created_at >= ?1 - 3600 AND decided_at >= ?1 ORDER BY created_at LIMIT 100"
            ))
            .bind::<BigInt, _>(since)
            .load(conn)
            .map_err(Into::into)
        })
        .await
    }
}

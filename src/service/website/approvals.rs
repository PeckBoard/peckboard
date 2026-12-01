//! Website sign-ins whose browser key an admin approved here (API.md,
//! "Binding at Sign-In"). This record, not anything the hub says later, is
//! what actions are checked against.

use peckboard_skill_format::actions::{BrowserKey, BrowserKeyAlg, valid_hex};
use serde_json::Value;

use crate::db::Db;
use crate::db::crud::{WebsiteActionRow, WebsiteApproval};
use crate::db::models::User;

/// The browser key a sign-in lookup carries, if it is a well-formed one.
pub fn browser_key(lookup: &Value) -> Option<BrowserKey> {
    let key: BrowserKey = serde_json::from_value(lookup.get("browser_key")?.clone()).ok()?;
    key.validate().ok()?;
    Some(key)
}

/// What is known about a sign-in the admin just approved.
pub struct NewApproval<'a> {
    pub approval_id: &'a str,
    pub key: &'a BrowserKey,
    /// Hub hostname the sign-in started on.
    pub host: &'a str,
    pub browser: &'a str,
    pub admin_id: &'a str,
    /// Unix seconds when the website session ends.
    pub expires_at: i64,
}

pub async fn record(db: &Db, new: NewApproval<'_>) -> anyhow::Result<()> {
    anyhow::ensure!(valid_hex(new.approval_id, 24), "malformed approval id");
    let now = chrono::Utc::now().timestamp();
    db.put_website_approval(WebsiteApproval {
        approval_id: new.approval_id.to_string(),
        browser_alg: new.key.alg.as_str().to_string(),
        browser_key: new.key.public_key.clone(),
        fingerprint: new.key.fingerprint(),
        host: new.host.to_ascii_lowercase(),
        browser: new.browser.to_string(),
        approved_by: new.admin_id.to_string(),
        approved_at: now,
        last_used: now,
        expires_at: new.expires_at,
        revoked_at: None,
    })
    .await
}

/// The stored key of an approval, as the format crate's type.
pub fn stored_key(a: &WebsiteApproval) -> Option<BrowserKey> {
    let alg = match a.browser_alg.as_str() {
        "es256" => BrowserKeyAlg::Es256,
        "ed25519" => BrowserKeyAlg::Ed25519,
        _ => return None,
    };
    let key = BrowserKey {
        alg,
        public_key: a.browser_key.clone(),
    };
    key.validate().ok()?;
    Some(key)
}

/// The admin who approved `a`, while they are still an admin.
pub async fn still_admin(db: &Db, a: &WebsiteApproval) -> anyhow::Result<Option<User>> {
    Ok(db
        .get_user(&a.approved_by)
        .await?
        .filter(|u| u.role == "admin"))
}
/// "End all website sessions": revoke every approval and refuse everything
/// still waiting. Takes effect before the hub is even told. Returns the
/// rows it refused, so the caller can tell the hub (`gate::send_results`).
pub async fn revoke_all(db: &Db) -> anyhow::Result<Vec<WebsiteActionRow>> {
    let now = chrono::Utc::now().timestamp();
    db.revoke_website_approvals(None, now).await?;
    refuse_held(db, |_| true).await
}

/// Ending one website session: revoke the approvals of that site and
/// browser (the hub's session id does not name an approval, so this errs on
/// the side of revoking more). Returns the rows it refused.
pub async fn revoke_matching(
    db: &Db,
    host: &str,
    browser: &str,
) -> anyhow::Result<Vec<WebsiteActionRow>> {
    let now = chrono::Utc::now().timestamp();
    let host = host.to_ascii_lowercase();
    db.revoke_website_approvals(Some((host.clone(), browser.to_string())), now)
        .await?;
    refuse_held(db, |r| {
        r.site.eq_ignore_ascii_case(&host) && r.browser == browser
    })
    .await
}

/// Refuse the held rows `pick` chooses. A row an admin claimed in the
/// meantime (`running`) is left alone, so a refusal is never recorded for
/// an action that ran.
async fn refuse_held(
    db: &Db,
    pick: impl Fn(&WebsiteActionRow) -> bool,
) -> anyhow::Result<Vec<WebsiteActionRow>> {
    const CODE: &str = "not_allowed";
    const MESSAGE: &str = "The website session was ended.";
    let now = chrono::Utc::now().timestamp();
    let mut refused = Vec::new();
    for row in db
        .held_website_actions()
        .await?
        .into_iter()
        .filter(|r| pick(r))
    {
        if db
            .refuse_held_website_action(&row.id, CODE, MESSAGE, now)
            .await?
        {
            refused.push(WebsiteActionRow {
                status: "refused".into(),
                code: Some(CODE.into()),
                message: Some(MESSAGE.into()),
                decided_at: Some(now),
                ..row
            });
        }
    }
    Ok(refused)
}

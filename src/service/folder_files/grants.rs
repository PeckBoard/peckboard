//! Opaque, in-memory media grants for the file browser.
//!
//! `<img>`, `<video>` and `<audio>` cannot send the bearer token, so
//! `POST .../grants` mints `/api/folder-files/raw/<id>`: a random 128-bit id
//! mapped, in server memory only, to `{folder, tree, path, auth session id,
//! generation, disposition, expiry}`. Nothing about the file is readable
//! from the URL. Expiry is the earlier of 5 minutes and the auth session's
//! own expiry; at most 20 000 grants live at once (the oldest are evicted).
//! Serving re-checks everything on every request, range requests included
//! ([`authorize`]): the grant must be unexpired, its auth session row must
//! exist and be unexpired, and its user must still be an admin. A restart
//! forgets every grant; clients ask again on 403 or 409.

use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use super::FilesError;
use crate::state::AppState;

pub const GRANT_TTL_MS: i64 = 5 * 60 * 1000;
pub const MAX_GRANTS: usize = 20_000;
/// Route template of the raw route (what logs may carry instead of the id).
pub const RAW_ROUTE: &str = "/api/folder-files/raw/{grant}";
pub const RAW_PREFIX: &str = "/api/folder-files/raw/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Inline,
    Attachment,
}

#[derive(Debug, Clone)]
pub struct Grant {
    pub folder_id: String,
    pub tree: String,
    pub path: String,
    pub auth_session_id: String,
    pub generation: String,
    pub disposition: Disposition,
    /// Unix milliseconds.
    pub expires_ms: i64,
}

#[derive(Default)]
struct Store {
    by_id: HashMap<String, (u64, Grant)>,
    order: BTreeMap<u64, String>,
    next: u64,
}

impl Store {
    fn remove(&mut self, id: &str) {
        if let Some((seq, _)) = self.by_id.remove(id) {
            self.order.remove(&seq);
        }
    }
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(Store::default()));

fn store() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The earlier of 5 minutes from `now_ms` and the auth session's expiry
/// (`session_expires_at` is in seconds, as stored on the row).
pub fn expiry_ms(now_ms: i64, session_expires_at: i64) -> i64 {
    (now_ms.saturating_add(GRANT_TTL_MS)).min(session_expires_at.saturating_mul(1000))
}

fn is_grant_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Store a grant; returns its id.
pub fn issue(grant: Grant) -> String {
    let id = hex::encode(rand::random::<[u8; 16]>());
    let mut s = store();
    if s.by_id.len() >= MAX_GRANTS {
        let now = now_ms();
        let expired: Vec<String> = s
            .by_id
            .iter()
            .filter(|(_, (_, g))| g.expires_ms <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for k in expired {
            s.remove(&k);
        }
        while s.by_id.len() >= MAX_GRANTS {
            let Some((_, oldest)) = s.order.pop_first() else {
                break;
            };
            s.by_id.remove(&oldest);
        }
    }
    let seq = s.next;
    s.next += 1;
    s.order.insert(seq, id.clone());
    s.by_id.insert(id.clone(), (seq, grant));
    id
}

pub fn url(id: &str) -> String {
    format!("{RAW_PREFIX}{id}")
}

/// The grant behind `id`, if it exists and has not expired.
pub fn lookup(id: &str) -> Option<Grant> {
    if !is_grant_id(id) {
        return None;
    }
    let mut s = store();
    let (_, g) = s.by_id.get(id)?;
    if g.expires_ms <= now_ms() {
        s.remove(id);
        return None;
    }
    Some(g.clone())
}

/// Number of live grants (tests, diagnostics).
pub fn len() -> usize {
    store().by_id.len()
}

/// Make a grant expired (tests).
#[cfg(test)]
pub(crate) fn force_expire(id: &str) {
    if let Some((_, g)) = store().by_id.get_mut(id) {
        g.expires_ms = 0;
    }
}

/// The checks every raw request repeats after `lookup`: the auth session
/// row exists and is unexpired, and its user is still an admin.
pub async fn authorize(state: &AppState, grant: &Grant) -> Result<(), FilesError> {
    let denied = || FilesError::Forbidden("This media link is no longer valid".into());
    let session = state
        .db
        .get_auth_session(&grant.auth_session_id)
        .await
        .map_err(|e| FilesError::Internal(e.to_string()))?
        .ok_or_else(denied)?;
    if session.expires_at.saturating_mul(1000) <= now_ms() {
        return Err(denied());
    }
    let user = state
        .db
        .get_user(&session.user_id)
        .await
        .map_err(|e| FilesError::Internal(e.to_string()))?
        .ok_or_else(denied)?;
    if user.role != "admin" {
        return Err(denied());
    }
    Ok(())
}

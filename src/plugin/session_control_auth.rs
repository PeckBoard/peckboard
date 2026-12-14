//! Cross-folder authorization for the `session_control` host functions.
//!
//! Same-folder control is free. Cross-folder control requires a persisted
//! **Always** grant for the caller session, or a one-shot **Once** grant the
//! session-control plugin writes after the user answers Approve once.
//!
//! Grants live in the core table `plugin_session_consents`, which no plugin
//! can write (branch review 2, L4; before, they lived in the calling
//! plugin's own document store, so any plugin with `store` could write its
//! own "Always"). The embedded `session-control` plugin still records the
//! user's answer through its document store under the old names; core
//! redirects exactly those collections of exactly that plugin here
//! ([`redirected`]); for every other plugin they are ordinary data with no
//! effect:
//!
//! | Store collection (`session-control`) | Key | Meaning |
//! |---|---|---|
//! | `cross_folder_always` | `{caller_session_id}` | Always allow cross-folder from this caller |
//! | `cross_folder_once` | `{caller}\|{target}` | One-shot; deleted when consumed |

use crate::db::Db;
use crate::db::crud::plugin_session_consents::{CONSENT_ALWAYS, CONSENT_ONCE};
use crate::db::models::Session;
use crate::plugin::api::InvocationContext;

pub(crate) const ALWAYS_COLLECTION: &str = "cross_folder_always";
pub(crate) const ONCE_COLLECTION: &str = "cross_folder_once";

/// The only plugin whose store writes record consents: the embedded
/// `session-control` (an installed plugin cannot take a first-party id).
const CONSENT_WRITER: &str = "session-control";

/// A consent as the embedded plugin addresses it in its store.
pub(crate) struct ConsentKey {
    kind: &'static str,
    caller: String,
    target: String,
}

/// When `plugin_id`'s store access to `collection` / `key` is a consent
/// record (embedded `session-control`, one of the two collections), the
/// consent it names; `None` for every other store access.
pub(crate) fn redirected(plugin_id: &str, collection: &str, key: &str) -> Option<ConsentKey> {
    if plugin_id != CONSENT_WRITER {
        return None;
    }
    match collection {
        ALWAYS_COLLECTION if !key.is_empty() => Some(ConsentKey {
            kind: CONSENT_ALWAYS,
            caller: key.to_string(),
            target: String::new(),
        }),
        ONCE_COLLECTION => {
            let (caller, target) = key.split_once('|')?;
            (!caller.is_empty()).then(|| ConsentKey {
                kind: CONSENT_ONCE,
                caller: caller.to_string(),
                target: target.to_string(),
            })
        }
        _ => None,
    }
}

/// Whether `collection` of `plugin_id` is a consent collection core keeps
/// (for listing).
pub(crate) fn redirected_collection(plugin_id: &str, collection: &str) -> Option<&'static str> {
    if plugin_id != CONSENT_WRITER {
        return None;
    }
    match collection {
        ALWAYS_COLLECTION => Some(CONSENT_ALWAYS),
        ONCE_COLLECTION => Some(CONSENT_ONCE),
        _ => None,
    }
}

/// Store `put` of a consent record: `{"approved": false}` withdraws it.
pub(crate) fn put_redirected(
    db: &Db,
    plugin_id: &str,
    k: &ConsentKey,
    data: &serde_json::Value,
) -> anyhow::Result<()> {
    let approved = data
        .get("approved")
        .and_then(|a| a.as_bool())
        .unwrap_or(true);
    if approved {
        db.session_consent_put_blocking(plugin_id, k.kind, &k.caller, &k.target)
    } else {
        db.session_consent_delete_blocking(plugin_id, k.kind, &k.caller, &k.target)
            .map(|_| ())
    }
}

/// Store `get` of a consent record: `{"approved": true}` or nothing.
pub(crate) fn get_redirected(
    db: &Db,
    plugin_id: &str,
    k: &ConsentKey,
) -> anyhow::Result<Option<serde_json::Value>> {
    Ok(db
        .session_consent_exists_blocking(plugin_id, k.kind, &k.caller, &k.target)?
        .then(|| serde_json::json!({ "approved": true })))
}

/// Store `delete` of a consent record.
pub(crate) fn delete_redirected(db: &Db, plugin_id: &str, k: &ConsentKey) -> anyhow::Result<bool> {
    db.session_consent_delete_blocking(plugin_id, k.kind, &k.caller, &k.target)
}

/// Store `list` of a consent collection: its keys as the plugin wrote them.
pub(crate) fn list_redirected(
    db: &Db,
    plugin_id: &str,
    kind: &str,
) -> anyhow::Result<Vec<(String, serde_json::Value)>> {
    Ok(db
        .session_consent_list_blocking(plugin_id, kind)?
        .into_iter()
        .map(|(caller, target)| {
            let key = if kind == CONSENT_ONCE {
                once_key(&caller, &target)
            } else {
                caller
            };
            (key, serde_json::json!({ "approved": true }))
        })
        .collect())
}

const CROSS_FOLDER_REFUSAL: &str = "cross-folder control requires user approval \
    (Approve once / Approve always)";

/// Authorize a mutating session-control action against `target`.
pub(crate) fn authorize(
    db: &Db,
    plugin_id: &str,
    inv: &InvocationContext,
    target: &Session,
) -> Result<(), String> {
    // Controlling yourself is never cross-folder.
    if inv.session_id.as_deref() == Some(target.id.as_str()) {
        return Ok(());
    }
    // Same folder → free.
    if let Some(caller_folder) = inv.folder_id.as_deref()
        && !caller_folder.is_empty()
        && caller_folder == target.folder_id
    {
        return Ok(());
    }

    let Some(caller_id) = inv.session_id.as_deref().filter(|s| !s.is_empty()) else {
        return Err("cross-folder session control requires a caller session \
             (call during an MCP tool invocation)"
            .into());
    };

    if has_always(db, plugin_id, caller_id)? {
        return Ok(());
    }
    if consume_once(db, plugin_id, caller_id, &target.id)? {
        return Ok(());
    }
    Err(CROSS_FOLDER_REFUSAL.into())
}

/// True when the caller session has a persisted Always grant.
pub(crate) fn has_always(
    db: &Db,
    plugin_id: &str,
    caller_session_id: &str,
) -> Result<bool, String> {
    db.session_consent_exists_blocking(plugin_id, CONSENT_ALWAYS, caller_session_id, "")
        .map_err(|e| e.to_string())
}

/// Persist an Always grant for `caller_session_id` (core: the voice route,
/// tests).
pub fn grant_always(db: &Db, plugin_id: &str, caller_session_id: &str) -> Result<(), String> {
    db.session_consent_put_blocking(plugin_id, CONSENT_ALWAYS, caller_session_id, "")
        .map_err(|e| e.to_string())
}

/// Persist a one-shot grant the next authorize for `(caller, target)` will consume.
pub fn grant_once(
    db: &Db,
    plugin_id: &str,
    caller_session_id: &str,
    target_session_id: &str,
) -> Result<(), String> {
    db.session_consent_put_blocking(
        plugin_id,
        CONSENT_ONCE,
        caller_session_id,
        target_session_id,
    )
    .map_err(|e| e.to_string())
}

fn consume_once(
    db: &Db,
    plugin_id: &str,
    caller_session_id: &str,
    target_session_id: &str,
) -> Result<bool, String> {
    db.session_consent_delete_blocking(
        plugin_id,
        CONSENT_ONCE,
        caller_session_id,
        target_session_id,
    )
    .map_err(|e| e.to_string())
}

fn once_key(caller: &str, target: &str) -> String {
    format!("{caller}|{target}")
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::NewFolder;
    use crate::plugin::api::InvocationContext;

    fn seed() -> (Db, Session, Session) {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            db.create_folder(NewFolder {
                id: "fa".into(),
                name: "A".into(),
                path: "/tmp/a".into(),
                created_at: ts.clone(),
            })
            .await
            .unwrap();
            db.create_folder(NewFolder {
                id: "fb".into(),
                name: "B".into(),
                path: "/tmp/b".into(),
                created_at: ts.clone(),
            })
            .await
            .unwrap();
            db.create_session(crate::db::models::NewSession {
                id: "caller".into(),
                name: "caller".into(),
                folder_id: "fa".into(),
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
            db.create_session(crate::db::models::NewSession {
                id: "same".into(),
                name: "same".into(),
                folder_id: "fa".into(),
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
            db.create_session(crate::db::models::NewSession {
                id: "other".into(),
                name: "other".into(),
                folder_id: "fb".into(),
                created_at: ts.clone(),
                last_activity: ts,
                ..Default::default()
            })
            .await
            .unwrap();
        });
        let same = db.get_session_blocking("same").unwrap().unwrap();
        let other = db.get_session_blocking("other").unwrap().unwrap();
        (db, same, other)
    }

    fn caller_inv() -> InvocationContext {
        InvocationContext {
            session_id: Some("caller".into()),
            project_id: None,
            folder_id: Some("fa".into()),
            authority: false,
            user_id: None,
        }
    }

    #[test]
    fn same_folder_is_free() {
        let (db, same, _) = seed();
        assert!(authorize(&db, "session-control", &caller_inv(), &same).is_ok());
    }

    #[test]
    fn cross_folder_refused_without_grant() {
        let (db, _, other) = seed();
        let err = authorize(&db, "session-control", &caller_inv(), &other).unwrap_err();
        assert!(err.contains("user approval"), "{err}");
    }

    #[test]
    fn once_grant_is_consumed() {
        let (db, _, other) = seed();
        grant_once(&db, "session-control", "caller", "other").unwrap();
        assert!(authorize(&db, "session-control", &caller_inv(), &other).is_ok());
        let err = authorize(&db, "session-control", &caller_inv(), &other).unwrap_err();
        assert!(err.contains("user approval"), "{err}");
    }

    #[test]
    fn always_grant_persists() {
        let (db, _, other) = seed();
        grant_always(&db, "session-control", "caller").unwrap();
        assert!(authorize(&db, "session-control", &caller_inv(), &other).is_ok());
        assert!(authorize(&db, "session-control", &caller_inv(), &other).is_ok());
    }

    #[test]
    fn self_control_is_always_ok() {
        let (db, _, _) = seed();
        let self_sess = db.get_session_blocking("caller").unwrap().unwrap();
        let inv = InvocationContext {
            session_id: Some("caller".into()),
            project_id: None,
            folder_id: Some("fb".into()), // even a mismatched folder_id
            authority: false,
            user_id: None,
        };
        assert!(authorize(&db, "session-control", &inv, &self_sess).is_ok());
    }

    /// L4: a plugin writing the old store records in its own namespace no
    /// longer creates a consent; only core (and the embedded
    /// `session-control`, through the redirect) does.
    #[test]
    fn a_plugin_cannot_write_its_own_always_consent() {
        let (db, _, other) = seed();
        for (collection, key) in [
            (ALWAYS_COLLECTION, "caller"),
            (ONCE_COLLECTION, "caller|other"),
        ] {
            db.plugin_store_put_blocking("evil", collection, key, r#"{"approved":true}"#)
                .unwrap();
            // A third-party plugin's store write is not redirected.
            assert!(redirected("evil", collection, key).is_none());
        }
        let err = authorize(&db, "evil", &caller_inv(), &other).unwrap_err();
        assert!(err.contains("user approval"), "{err}");
        assert!(!has_always(&db, "evil", "caller").unwrap());
    }

    /// The embedded plugin's store writes of the consent collections land in
    /// the core table, read back through its store, and withdraw.
    #[test]
    fn session_control_store_writes_are_redirected_to_core() {
        let (db, _, other) = seed();
        let k = redirected("session-control", ALWAYS_COLLECTION, "caller").unwrap();
        put_redirected(
            &db,
            "session-control",
            &k,
            &serde_json::json!({"approved": true}),
        )
        .unwrap();
        assert!(has_always(&db, "session-control", "caller").unwrap());
        assert!(
            db.plugin_store_get_blocking("session-control", ALWAYS_COLLECTION, "caller")
                .unwrap()
                .is_none(),
            "nothing in the plugin's own store"
        );
        assert!(
            get_redirected(&db, "session-control", &k)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            list_redirected(&db, "session-control", CONSENT_ALWAYS).unwrap()[0].0,
            "caller"
        );
        put_redirected(
            &db,
            "session-control",
            &k,
            &serde_json::json!({"approved": false}),
        )
        .unwrap();
        assert!(!has_always(&db, "session-control", "caller").unwrap());

        let once = redirected("session-control", ONCE_COLLECTION, "caller|other").unwrap();
        put_redirected(
            &db,
            "session-control",
            &once,
            &serde_json::json!({"approved": true}),
        )
        .unwrap();
        assert_eq!(
            list_redirected(&db, "session-control", CONSENT_ONCE).unwrap()[0].0,
            "caller|other"
        );
        assert!(authorize(&db, "session-control", &caller_inv(), &other).is_ok());
        assert!(
            get_redirected(&db, "session-control", &once)
                .unwrap()
                .is_none()
        );
        assert!(redirected("session-control", ONCE_COLLECTION, "no-separator").is_none());
        assert!(redirected("session-control", "other", "caller").is_none());
    }
}

//! Cross-folder session-control consents (`plugin_session_consents`): the
//! operator's "Approve always" / "Approve once" answers, kept by core where
//! no plugin can write them (branch review 2, L4). Read and written only
//! through `crate::plugin::session_control_auth`.

use diesel::prelude::*;

use crate::db::Db;
use crate::db::schema::plugin_session_consents;

/// `kind` of a standing consent for a caller session.
pub(crate) const CONSENT_ALWAYS: &str = "always";
/// `kind` of a one-shot consent for one (caller, target) pair.
pub(crate) const CONSENT_ONCE: &str = "once";

impl Db {
    /// Record a consent (idempotent). `target_session_id` is `""` for
    /// [`CONSENT_ALWAYS`].
    pub(crate) fn session_consent_put_blocking(
        &self,
        plugin_id: &str,
        kind: &str,
        caller_session_id: &str,
        target_session_id: &str,
    ) -> anyhow::Result<()> {
        let row = (
            plugin_session_consents::plugin_id.eq(plugin_id.to_string()),
            plugin_session_consents::kind.eq(kind.to_string()),
            plugin_session_consents::caller_session_id.eq(caller_session_id.to_string()),
            plugin_session_consents::target_session_id.eq(target_session_id.to_string()),
            plugin_session_consents::created_at.eq(chrono::Utc::now().to_rfc3339()),
        );
        self.with_conn_blocking(move |conn| {
            diesel::insert_or_ignore_into(plugin_session_consents::table)
                .values(row)
                .execute(conn)?;
            Ok(())
        })
    }

    /// Whether a consent exists.
    pub(crate) fn session_consent_exists_blocking(
        &self,
        plugin_id: &str,
        kind: &str,
        caller_session_id: &str,
        target_session_id: &str,
    ) -> anyhow::Result<bool> {
        let key = (
            plugin_id.to_string(),
            kind.to_string(),
            caller_session_id.to_string(),
            target_session_id.to_string(),
        );
        self.with_conn_blocking(move |conn| {
            let n: i64 = plugin_session_consents::table
                .find(key)
                .count()
                .get_result(conn)?;
            Ok(n > 0)
        })
    }

    /// Delete a consent; whether one was there (a one-shot consent is
    /// consumed by whoever deletes it first).
    pub(crate) fn session_consent_delete_blocking(
        &self,
        plugin_id: &str,
        kind: &str,
        caller_session_id: &str,
        target_session_id: &str,
    ) -> anyhow::Result<bool> {
        let key = (
            plugin_id.to_string(),
            kind.to_string(),
            caller_session_id.to_string(),
            target_session_id.to_string(),
        );
        self.with_conn_blocking(move |conn| {
            let n = diesel::delete(plugin_session_consents::table.find(key)).execute(conn)?;
            Ok(n > 0)
        })
    }

    /// Every consent of `plugin_id` of `kind`, as `(caller, target)`.
    pub(crate) fn session_consent_list_blocking(
        &self,
        plugin_id: &str,
        kind: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let (plugin_id, kind) = (plugin_id.to_string(), kind.to_string());
        self.with_conn_blocking(move |conn| {
            Ok(plugin_session_consents::table
                .filter(plugin_session_consents::plugin_id.eq(&plugin_id))
                .filter(plugin_session_consents::kind.eq(&kind))
                .order((
                    plugin_session_consents::caller_session_id.asc(),
                    plugin_session_consents::target_session_id.asc(),
                ))
                .select((
                    plugin_session_consents::caller_session_id,
                    plugin_session_consents::target_session_id,
                ))
                .load(conn)?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consents_are_keyed_by_plugin_kind_and_pair() {
        let db = Db::in_memory().unwrap();
        db.session_consent_put_blocking("p", CONSENT_ALWAYS, "c", "")
            .unwrap();
        // Idempotent.
        db.session_consent_put_blocking("p", CONSENT_ALWAYS, "c", "")
            .unwrap();
        assert!(
            db.session_consent_exists_blocking("p", CONSENT_ALWAYS, "c", "")
                .unwrap()
        );
        assert!(
            !db.session_consent_exists_blocking("other", CONSENT_ALWAYS, "c", "")
                .unwrap()
        );
        db.session_consent_put_blocking("p", CONSENT_ONCE, "c", "t")
            .unwrap();
        assert_eq!(
            db.session_consent_list_blocking("p", CONSENT_ONCE).unwrap(),
            vec![("c".to_string(), "t".to_string())]
        );
        assert!(
            db.session_consent_delete_blocking("p", CONSENT_ONCE, "c", "t")
                .unwrap()
        );
        assert!(
            !db.session_consent_delete_blocking("p", CONSENT_ONCE, "c", "t")
                .unwrap()
        );
    }
}

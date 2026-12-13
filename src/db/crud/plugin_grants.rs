//! Operator decisions on component plugins (table `plugin_grants`).

use diesel::prelude::*;

use crate::db::Db;
use crate::db::models::*;
use crate::db::schema::*;

/// `status` of a row whose grant is in force.
pub const GRANT_GRANTED: &str = "granted";
/// `status` of a row the operator denied.
pub const GRANT_DENIED: &str = "denied";

impl Db {
    /// The stored decision for `plugin_id`, or `None` when the operator has
    /// never decided on it.
    pub async fn get_plugin_grant(
        &self,
        plugin_id: &str,
    ) -> anyhow::Result<Option<PluginGrantRow>> {
        let plugin_id = plugin_id.to_string();
        self.with_conn(move |conn| {
            Ok(plugin_grants::table
                .find(&plugin_id)
                .select(PluginGrantRow::as_select())
                .first(conn)
                .optional()?)
        })
        .await
    }

    /// Record a decision for the component with SHA-256 `sha256`. `status`
    /// is [`GRANT_GRANTED`] or [`GRANT_DENIED`]; `grant_json` the serialized
    /// grant (`{}` for a denial). Upserts: a new decision replaces the old.
    pub async fn set_plugin_grant(
        &self,
        plugin_id: &str,
        sha256: &str,
        status: &str,
        grant_json: &str,
    ) -> anyhow::Result<()> {
        let row = PluginGrantRow {
            plugin_id: plugin_id.to_string(),
            sha256: sha256.to_string(),
            status: status.to_string(),
            grant_json: grant_json.to_string(),
            decided_at: chrono::Utc::now().to_rfc3339(),
        };
        self.with_conn(move |conn| {
            diesel::insert_into(plugin_grants::table)
                .values(&row)
                .on_conflict(plugin_grants::plugin_id)
                .do_update()
                .set((
                    plugin_grants::sha256.eq(&row.sha256),
                    plugin_grants::status.eq(&row.status),
                    plugin_grants::grant_json.eq(&row.grant_json),
                    plugin_grants::decided_at.eq(&row.decided_at),
                ))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Drop the decision for `plugin_id` (uninstall), so a reinstall starts
    /// pending. A no-op when there is none.
    pub async fn delete_plugin_grant(&self, plugin_id: &str) -> anyhow::Result<()> {
        let plugin_id = plugin_id.to_string();
        self.with_conn(move |conn| {
            diesel::delete(plugin_grants::table.find(&plugin_id)).execute(conn)?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn grant_rows_upsert_and_delete() {
        let db = Db::in_memory().unwrap();
        assert!(db.get_plugin_grant("echo").await.unwrap().is_none());
        db.set_plugin_grant("echo", "aa", GRANT_GRANTED, r#"{"capabilities":["store"]}"#)
            .await
            .unwrap();
        let row = db.get_plugin_grant("echo").await.unwrap().unwrap();
        assert_eq!(
            (row.sha256.as_str(), row.status.as_str()),
            ("aa", GRANT_GRANTED)
        );
        db.set_plugin_grant("echo", "bb", GRANT_DENIED, "{}")
            .await
            .unwrap();
        let row = db.get_plugin_grant("echo").await.unwrap().unwrap();
        assert_eq!(
            (row.sha256.as_str(), row.status.as_str()),
            ("bb", GRANT_DENIED)
        );
        db.delete_plugin_grant("echo").await.unwrap();
        assert!(db.get_plugin_grant("echo").await.unwrap().is_none());
        db.delete_plugin_grant("echo").await.unwrap();
    }

    /// The table refuses a status outside the two decisions.
    #[tokio::test]
    async fn grant_status_is_checked() {
        let db = Db::in_memory().unwrap();
        assert!(
            db.set_plugin_grant("echo", "aa", "approved", "{}")
                .await
                .is_err()
        );
    }

    /// The `1797170260_plugin_grants_and_audit` migration, up and down, on a
    /// database that already holds plugin rows: existing tables keep every
    /// row (including the retired `plugin_approvals`), the new tables come
    /// and go.
    #[test]
    fn grants_migration_up_and_down_on_a_seeded_database() {
        use diesel::connection::SimpleConnection;
        use diesel::migration::MigrationSource;
        use diesel::sqlite::Sqlite;
        use diesel_migrations::MigrationHarness;

        const VERSION: &str = "1797170260";
        let mut conn = SqliteConnection::establish(":memory:").unwrap();
        conn.run_pending_migrations(crate::db::MIGRATIONS).unwrap();
        let all = MigrationSource::<Sqlite>::migrations(&crate::db::MIGRATIONS).unwrap();
        let ours = all
            .iter()
            .find(|m| m.name().version().to_string() == VERSION)
            .expect("migration is embedded");
        conn.revert_migration(ours.as_ref()).unwrap();

        let table_exists = |conn: &mut SqliteConnection, name: &str| -> bool {
            #[derive(QueryableByName)]
            struct N {
                #[diesel(sql_type = diesel::sql_types::BigInt)]
                n: i64,
            }
            diesel::sql_query(format!(
                "SELECT COUNT(*) AS n FROM sqlite_master WHERE type='table' AND name='{name}'"
            ))
            .get_result::<N>(conn)
            .unwrap()
            .n == 1
        };
        let count = |conn: &mut SqliteConnection, table: &str| -> i64 {
            #[derive(QueryableByName)]
            struct N {
                #[diesel(sql_type = diesel::sql_types::BigInt)]
                n: i64,
            }
            diesel::sql_query(format!("SELECT COUNT(*) AS n FROM {table}"))
                .get_result::<N>(conn)
                .unwrap()
                .n
        };
        assert!(!table_exists(&mut conn, "plugin_grants"));
        assert!(!table_exists(&mut conn, "plugin_audit"));

        // A database from the previous release: approvals, settings, store
        // documents and session metadata of installed plugins.
        conn.batch_execute(
            "INSERT INTO plugin_approvals (plugin_id, hooks, status, decided_at)
                 VALUES ('notifier', 'card.step.after', 'approved', '2026-01-01T00:00:00Z'),
                        ('ssh-fleet', 'mcp.tool.invoke', 'denied', '2026-01-01T00:00:00Z');
             INSERT INTO plugin_settings (plugin_id, key, value, updated_at)
                 VALUES ('notifier', 'ntfy_url', '\"https://ntfy.sh\"', '2026-01-01T00:00:00Z');
             INSERT INTO plugin_data (plugin_id, collection, key, data, created_at, updated_at)
                 VALUES ('session-control', 'orchestrators', 'o1', '{}', '2026-01-01', '2026-01-01'),
                        ('core.settings', 'app', 'default_model', '\"claude:x\"', '2026-01-01', '2026-01-01');",
        )
        .unwrap();
        let before: Vec<(&str, i64)> = ["plugin_approvals", "plugin_settings", "plugin_data"]
            .into_iter()
            .map(|t| (t, count(&mut conn, t)))
            .collect();
        assert_eq!(
            before,
            [
                ("plugin_approvals", 2),
                ("plugin_settings", 1),
                ("plugin_data", 2)
            ]
        );

        conn.run_migration(ours.as_ref()).unwrap();
        assert!(table_exists(&mut conn, "plugin_grants"));
        assert!(table_exists(&mut conn, "plugin_audit"));
        for (t, n) in &before {
            assert_eq!(count(&mut conn, t), *n, "{t} lost rows on up");
        }
        conn.batch_execute(
            "INSERT INTO plugin_grants (plugin_id, sha256, status, grant_json, decided_at)
                 VALUES ('notifier', 'ab', 'granted', '{}', '2026-12-13T00:00:00Z');
             INSERT INTO plugin_audit (plugin_id, call_id, hook, import, capability, outcome, detail, at_ms)
                 VALUES ('notifier', 1, 'card.step.after', 'http#http-request', 'http', 'denied', 'x', 1);",
        )
        .unwrap();
        assert_eq!(count(&mut conn, "plugin_grants"), 1);
        assert_eq!(count(&mut conn, "plugin_audit"), 1);

        conn.revert_migration(ours.as_ref()).unwrap();
        assert!(!table_exists(&mut conn, "plugin_grants"));
        assert!(!table_exists(&mut conn, "plugin_audit"));
        for (t, n) in &before {
            assert_eq!(count(&mut conn, t), *n, "{t} lost rows on down");
        }
        // And up again after a down.
        conn.run_migration(ours.as_ref()).unwrap();
        assert_eq!(count(&mut conn, "plugin_grants"), 0);
    }
}

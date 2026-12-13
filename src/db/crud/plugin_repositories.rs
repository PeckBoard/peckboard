use diesel::prelude::*;

use crate::db::Db;
use crate::db::models::*;
use crate::db::schema::*;

impl Db {
    /// List every configured registry repository, newest first.
    pub async fn list_plugin_repositories(&self) -> anyhow::Result<Vec<PluginRepositoryRow>> {
        self.with_conn(move |conn| {
            let rows = plugin_repositories::table
                .order(plugin_repositories::added_at.desc())
                .select(PluginRepositoryRow::as_select())
                .load(conn)?;
            Ok(rows)
        })
        .await
    }

    /// Add a registry repository. `url` is the resolved registry.json URL
    /// (the unique key); `label` is the operator's input (slug or URL).
    /// Idempotent — re-adding the same resolved URL refreshes its label.
    pub async fn add_plugin_repository(&self, url: &str, label: &str) -> anyhow::Result<()> {
        let row = PluginRepositoryRow {
            url: url.to_string(),
            label: label.to_string(),
            added_at: chrono::Utc::now().to_rfc3339(),
        };
        self.with_conn(move |conn| {
            diesel::insert_into(plugin_repositories::table)
                .values(&row)
                .on_conflict(plugin_repositories::url)
                .do_update()
                .set(plugin_repositories::label.eq(&row.label))
                .execute(conn)?;
            Ok(())
        })
        .await
    }

    /// Remove a registry repository by its resolved URL. Returns whether a
    /// row was deleted.
    pub async fn remove_plugin_repository(&self, url: &str) -> anyhow::Result<bool> {
        let url = url.to_string();
        self.with_conn(move |conn| {
            let n = diesel::delete(plugin_repositories::table.find(url)).execute(conn)?;
            Ok(n > 0)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repositories_crud_roundtrip() {
        let db = Db::in_memory().unwrap();
        // Migrations seed the default PeckBoard/plugins repo, pointed at
        // the v2 index by `1797192737_plugin_registry_v2`.
        let seeded = db.list_plugin_repositories().await.unwrap();
        assert_eq!(seeded.len(), 1);
        assert_eq!(seeded[0].label, "PeckBoard/plugins");
        assert_eq!(seeded[0].url, V2);

        db.add_plugin_repository("https://example.com/registry.json", "example/repo")
            .await
            .unwrap();
        let after = db.list_plugin_repositories().await.unwrap();
        assert_eq!(after.len(), 2);

        // Re-add same url updates the label, doesn't duplicate.
        db.add_plugin_repository("https://example.com/registry.json", "renamed")
            .await
            .unwrap();
        let rows = db.list_plugin_repositories().await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|r| r.label == "renamed"));

        // Remove, and removing the default stays removed.
        assert!(
            db.remove_plugin_repository("https://example.com/registry.json")
                .await
                .unwrap()
        );
        assert!(
            !db.remove_plugin_repository("https://example.com/registry.json")
                .await
                .unwrap()
        );
        assert_eq!(db.list_plugin_repositories().await.unwrap().len(), 1);
    }

    const V1: &str = "https://raw.githubusercontent.com/PeckBoard/plugins/main/registry.json";
    const V2: &str = "https://raw.githubusercontent.com/PeckBoard/plugins/main/registry-v2.json";

    /// `1797192737_plugin_registry_v2` on a database with several stored
    /// repositories: only the seeded v1 row moves to v2 (label and date
    /// kept), other rows stay as they are; down moves it back; an existing
    /// v2 row is never collided with.
    #[test]
    fn registry_v2_migration_rewrites_only_the_seeded_row() {
        use diesel::connection::SimpleConnection;
        use diesel::migration::MigrationSource;
        use diesel::prelude::*;
        use diesel::sqlite::Sqlite;
        use diesel_migrations::MigrationHarness;

        #[derive(QueryableByName, Debug, PartialEq)]
        struct R {
            #[diesel(sql_type = diesel::sql_types::Text)]
            url: String,
            #[diesel(sql_type = diesel::sql_types::Text)]
            label: String,
            #[diesel(sql_type = diesel::sql_types::Text)]
            added_at: String,
        }
        let rows = |conn: &mut SqliteConnection| -> Vec<(String, String, String)> {
            diesel::sql_query("SELECT url, label, added_at FROM plugin_repositories ORDER BY label")
                .load::<R>(conn)
                .unwrap()
                .into_iter()
                .map(|r| (r.url, r.label, r.added_at))
                .collect()
        };
        let mut conn = SqliteConnection::establish(":memory:").unwrap();
        conn.run_pending_migrations(crate::db::MIGRATIONS).unwrap();
        let all = MigrationSource::<Sqlite>::migrations(&crate::db::MIGRATIONS).unwrap();
        let ours = all
            .iter()
            .find(|m| m.name().version().to_string() == "1797192737")
            .expect("migration is embedded");
        conn.revert_migration(ours.as_ref()).unwrap();
        conn.batch_execute(
            "INSERT INTO plugin_repositories (url, label, added_at) VALUES
                 ('https://raw.githubusercontent.com/acme/plugins/main/registry.json', 'acme/plugins', '2026-02-02'),
                 ('http://127.0.0.1:3398/registry.json', 'local', '2026-03-03');",
        )
        .unwrap();
        let before = rows(&mut conn);
        assert!(before.contains(&(
            V1.into(),
            "PeckBoard/plugins".into(),
            "2026-01-01T00:00:00Z".into()
        )));

        conn.run_migration(ours.as_ref()).unwrap();
        let after = rows(&mut conn);
        assert_eq!(after.len(), 3);
        for (url, label, added) in &before {
            let want = if url == V1 { V2 } else { url.as_str() };
            assert!(
                after.contains(&(want.into(), label.clone(), added.clone())),
                "{url} after up: {after:?}"
            );
        }

        conn.revert_migration(ours.as_ref()).unwrap();
        assert_eq!(rows(&mut conn), before);

        // An operator who already added the v2 URL keeps both rows; nothing
        // collides or is deleted.
        conn.batch_execute(&format!(
            "INSERT INTO plugin_repositories (url, label, added_at) VALUES ('{V2}', 'mine', '2026-04-04');"
        ))
        .unwrap();
        conn.run_migration(ours.as_ref()).unwrap();
        let both = rows(&mut conn);
        assert_eq!(both.len(), 4);
        assert!(both.iter().any(|(u, _, _)| u == V1));
        assert!(both.iter().any(|(u, l, _)| u == V2 && l == "mine"));
    }
}

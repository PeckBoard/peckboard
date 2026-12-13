//! Plugin audit log (table `plugin_audit`).
//!
//! Rows are written in batches by the plugin manager's audit writer thread
//! (`plugin::audit`), never on a plugin call's path, and pruned by the
//! retention sweeper (`plugin_audit_max_age_days`).

use diesel::prelude::*;

use crate::db::Db;
use crate::db::models::*;
use crate::db::schema::*;

/// Largest page [`Db::list_plugin_audit`] returns.
pub const PLUGIN_AUDIT_MAX_PAGE: i64 = 500;

impl Db {
    /// Insert a batch of audit rows in one transaction, on the calling
    /// thread (the audit writer thread). Returns the number written.
    pub fn insert_plugin_audit_blocking(&self, rows: &[NewPluginAudit]) -> anyhow::Result<usize> {
        if rows.is_empty() {
            return Ok(0);
        }
        self.with_conn_blocking(|conn| {
            conn.transaction(|conn| {
                let mut n = 0;
                // SQLite caps bound parameters per statement; 8 columns per
                // row, so chunks of 100 stay far below it.
                for chunk in rows.chunks(100) {
                    n += diesel::insert_into(plugin_audit::table)
                        .values(chunk)
                        .execute(conn)?;
                }
                Ok(n)
            })
        })
    }

    /// One page of `plugin_id`'s audit log, newest first. `before` is the id
    /// of the last row of the previous page (exclusive); `outcome` filters
    /// to `allowed` or `denied`. `limit` is clamped to
    /// 1..=[`PLUGIN_AUDIT_MAX_PAGE`].
    pub async fn list_plugin_audit(
        &self,
        plugin_id: &str,
        before: Option<i32>,
        outcome: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<PluginAuditRow>> {
        let plugin_id = plugin_id.to_string();
        let outcome = outcome.map(str::to_string);
        let limit = limit.clamp(1, PLUGIN_AUDIT_MAX_PAGE);
        self.with_conn(move |conn| {
            let mut q = plugin_audit::table
                .filter(plugin_audit::plugin_id.eq(&plugin_id))
                .into_boxed();
            if let Some(b) = before {
                q = q.filter(plugin_audit::id.lt(b));
            }
            if let Some(o) = &outcome {
                q = q.filter(plugin_audit::outcome.eq(o));
            }
            Ok(q.order(plugin_audit::id.desc())
                .limit(limit)
                .select(PluginAuditRow::as_select())
                .load(conn)?)
        })
        .await
    }

    /// Delete audit rows recorded before `cutoff_ms` (Unix milliseconds).
    /// Returns the number deleted.
    pub async fn prune_plugin_audit(&self, cutoff_ms: i64) -> anyhow::Result<usize> {
        self.with_conn(move |conn| {
            Ok(
                diesel::delete(plugin_audit::table.filter(plugin_audit::at_ms.lt(cutoff_ms)))
                    .execute(conn)?,
            )
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(plugin: &str, outcome: &str, at_ms: i64) -> NewPluginAudit {
        NewPluginAudit {
            plugin_id: plugin.into(),
            call_id: 1,
            hook: "mcp.tool.invoke".into(),
            import: "http#http-request".into(),
            capability: Some("http".into()),
            outcome: outcome.into(),
            detail: format!("at {at_ms}"),
            at_ms,
        }
    }

    #[tokio::test]
    async fn audit_rows_page_newest_first_filter_and_prune() {
        let db = Db::in_memory().unwrap();
        let mut rows: Vec<NewPluginAudit> = (0..250)
            .map(|i| row("echo", if i % 2 == 0 { "allowed" } else { "denied" }, i))
            .collect();
        rows.push(row("other", "denied", 1));
        assert_eq!(db.insert_plugin_audit_blocking(&rows).unwrap(), 251);

        let first = db.list_plugin_audit("echo", None, None, 100).await.unwrap();
        assert_eq!(first.len(), 100);
        assert_eq!(first[0].at_ms, 249);
        assert!(first.windows(2).all(|w| w[0].id > w[1].id));
        let second = db
            .list_plugin_audit("echo", Some(first[99].id), None, 100)
            .await
            .unwrap();
        assert_eq!(second[0].at_ms, 149);
        let denied = db
            .list_plugin_audit("echo", None, Some("denied"), 500)
            .await
            .unwrap();
        assert_eq!(denied.len(), 125);
        assert!(denied.iter().all(|r| r.outcome == "denied"));
        assert_eq!(
            db.list_plugin_audit("echo", None, None, 0)
                .await
                .unwrap()
                .len(),
            1
        );

        assert_eq!(db.prune_plugin_audit(100).await.unwrap(), 101);
        let left = db.list_plugin_audit("echo", None, None, 500).await.unwrap();
        assert_eq!(left.len(), 150);
        assert!(left.iter().all(|r| r.at_ms >= 100));
    }

    #[test]
    fn audit_outcome_is_checked() {
        let db = Db::in_memory().unwrap();
        assert!(
            db.insert_plugin_audit_blocking(&[row("echo", "maybe", 1)])
                .is_err()
        );
    }
}

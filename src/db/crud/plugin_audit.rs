//! Plugin audit log (table `plugin_audit`).
//!
//! Rows are written in batches by the plugin manager's audit writer thread
//! (`plugin::audit`), never on a plugin call's path, and pruned by the
//! retention sweeper (`plugin_audit_max_age_days`).
//!
//! Growth is bounded three ways: repeated identical denials of one plugin
//! within [`DENIAL_COALESCE_WINDOW_MS`] are folded into one row (`count`,
//! `last_at_ms`); a plugin keeps at most [`PLUGIN_AUDIT_MAX_ROWS_PER_PLUGIN`]
//! rows (oldest pruned first); rows older than the retention age are
//! deleted. Operator rows (`hook` = [`PLUGIN_AUDIT_OPERATOR_HOOK`]) are
//! never folded, never counted against the cap and never pruned by it.

use std::collections::{BTreeSet, HashMap};

use diesel::prelude::*;
use diesel::sql_query;
use diesel::sql_types::{BigInt, Integer, Text};

use crate::db::Db;
use crate::db::models::*;
use crate::db::schema::*;

/// Largest page [`Db::list_plugin_audit`] returns.
pub const PLUGIN_AUDIT_MAX_PAGE: i64 = 500;

/// Rows one plugin keeps at most, its operator rows not counted. When a
/// write takes a plugin over it, its oldest rows are deleted. Ten thousand
/// rows are about 20 pages of the viewer and a few MB of database.
pub const PLUGIN_AUDIT_MAX_ROWS_PER_PLUGIN: i64 = 10_000;

/// A denial identical to one written less than this long before (same
/// plugin, import, capability and detail) is folded into that row.
pub const DENIAL_COALESCE_WINDOW_MS: i64 = 60_000;

/// The `hook` of an operator row (an action of the operator, not a plugin
/// call).
pub const PLUGIN_AUDIT_OPERATOR_HOOK: &str = "operator";

/// One record for [`Db::write_plugin_audit_blocking`]: the row and how many
/// identical events it stands for (at least 1).
#[derive(Debug, Clone)]
pub struct CountedAudit {
    pub row: NewPluginAudit,
    pub count: i32,
}

/// (plugin, import, capability, detail) of a denial row.
type DenialKey = (String, String, Option<String>, String);

/// Denial rows written recently, which later identical denials are folded
/// into. Kept by the audit writer thread across batches.
#[derive(Debug, Default)]
pub struct RecentDenials {
    /// Key → (row id, `at_ms` of the row's first denial).
    rows: HashMap<DenialKey, (i32, i64)>,
}

impl RecentDenials {
    /// Forget rows whose window ended before `now_ms`.
    fn expire(&mut self, now_ms: i64) {
        self.rows
            .retain(|_, (_, first)| now_ms - *first < DENIAL_COALESCE_WINDOW_MS);
    }
}

fn insert_counted(
    conn: &mut SqliteConnection,
    row: &NewPluginAudit,
    count: i32,
) -> QueryResult<i32> {
    let last = (count > 1).then_some(row.at_ms);
    diesel::insert_into(plugin_audit::table)
        .values((
            row,
            plugin_audit::count.eq(count),
            plugin_audit::last_at_ms.eq(last),
        ))
        .returning(plugin_audit::id)
        .get_result(conn)
}

/// Delete `plugin_id`'s oldest non-operator rows beyond the cap.
fn prune_over_cap(conn: &mut SqliteConnection, plugin_id: &str) -> QueryResult<usize> {
    sql_query(
        "DELETE FROM plugin_audit WHERE plugin_id = ?1 AND hook != ?2 AND id <= (
             SELECT id FROM plugin_audit WHERE plugin_id = ?1 AND hook != ?2
             ORDER BY id DESC LIMIT 1 OFFSET ?3)",
    )
    .bind::<Text, _>(plugin_id)
    .bind::<Text, _>(PLUGIN_AUDIT_OPERATOR_HOOK)
    .bind::<BigInt, _>(PLUGIN_AUDIT_MAX_ROWS_PER_PLUGIN)
    .execute(conn)
}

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

    /// Write a batch of audit records in one transaction, on the calling
    /// thread (the audit writer thread): a denial identical to one in
    /// `recent` whose window is still open adds its count to that row
    /// (`last_at_ms` moves on); every other record is a new row. Then every
    /// plugin that got a new row is pruned to
    /// [`PLUGIN_AUDIT_MAX_ROWS_PER_PLUGIN`]. Returns the number of new rows.
    pub fn write_plugin_audit_blocking(
        &self,
        batch: &[CountedAudit],
        recent: &mut RecentDenials,
    ) -> anyhow::Result<usize> {
        if batch.is_empty() {
            return Ok(0);
        }
        let newest = batch.iter().map(|c| c.row.at_ms).max().unwrap_or(0);
        recent.expire(newest);
        let result = self.with_conn_blocking(|conn| {
            conn.transaction(|conn| {
                let mut inserted = 0;
                let mut grown = BTreeSet::new();
                for c in batch {
                    let r = &c.row;
                    let count = c.count.max(1);
                    let key = (r.outcome == "denied" && r.hook != PLUGIN_AUDIT_OPERATOR_HOOK).then(
                        || {
                            (
                                r.plugin_id.clone(),
                                r.import.clone(),
                                r.capability.clone(),
                                r.detail.clone(),
                            )
                        },
                    );
                    if let Some(k) = &key
                        && let Some(&(id, first)) = recent.rows.get(k)
                        && r.at_ms - first < DENIAL_COALESCE_WINDOW_MS
                    {
                        let n = sql_query(
                            "UPDATE plugin_audit SET count = count + ?1, \
                             last_at_ms = MAX(COALESCE(last_at_ms, at_ms), ?2) WHERE id = ?3",
                        )
                        .bind::<Integer, _>(count)
                        .bind::<BigInt, _>(r.at_ms)
                        .bind::<Integer, _>(id)
                        .execute(conn)?;
                        if n == 1 {
                            continue;
                        }
                    }
                    let id = insert_counted(conn, r, count)?;
                    inserted += 1;
                    if r.hook != PLUGIN_AUDIT_OPERATOR_HOOK {
                        grown.insert(r.plugin_id.as_str());
                    }
                    if let Some(k) = key {
                        recent.rows.insert(k, (id, r.at_ms));
                    }
                }
                for plugin in grown {
                    prune_over_cap(conn, plugin)?;
                }
                Ok(inserted)
            })
        });
        if result.is_err() {
            // The rows the map names may have been rolled back.
            recent.rows.clear();
        }
        result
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

    /// Insert one operator row now (the caller awaits it). Never folded,
    /// never pruned by the per-plugin cap.
    pub fn insert_plugin_audit_operator_blocking(
        &self,
        row: &NewPluginAudit,
    ) -> anyhow::Result<()> {
        self.with_conn_blocking(|conn| {
            insert_counted(conn, row, 1)?;
            Ok(())
        })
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

    fn denial(plugin: &str, detail: &str, at_ms: i64, count: i32) -> CountedAudit {
        CountedAudit {
            row: NewPluginAudit {
                outcome: "denied".into(),
                detail: detail.into(),
                ..row(plugin, "denied", at_ms)
            },
            count,
        }
    }

    #[derive(QueryableByName)]
    struct N {
        #[diesel(sql_type = BigInt)]
        n: i64,
    }

    fn count_rows(db: &Db, sql: &str) -> i64 {
        db.with_conn_blocking(|c| Ok(sql_query(sql).get_result::<N>(c)?.n))
            .unwrap()
    }

    /// M4: a plugin repeating one denial gets one row with a count and the
    /// time of the last repeat, within the window; a different denial, an
    /// allowed row and a repeat after the window get rows of their own.
    #[tokio::test]
    async fn identical_denials_fold_into_one_counted_row() {
        let db = Db::in_memory().unwrap();
        let mut recent = RecentDenials::default();
        let batch = vec![
            denial("echo", "capability 'exec' is not granted", 1_000, 1),
            denial("echo", "capability 'exec' is not granted", 1_100, 1),
            denial("echo", "capability 'ssh' is not granted", 1_100, 1),
            denial("other", "capability 'exec' is not granted", 1_100, 1),
        ];
        assert_eq!(
            db.write_plugin_audit_blocking(&batch, &mut recent).unwrap(),
            3
        );
        // The guard's summary of a 1 s window: 40 more of the first.
        let batch = vec![denial(
            "echo",
            "capability 'exec' is not granted",
            2_000,
            40,
        )];
        assert_eq!(
            db.write_plugin_audit_blocking(&batch, &mut recent).unwrap(),
            0
        );
        let rows = db.list_plugin_audit("echo", None, None, 500).await.unwrap();
        assert_eq!(rows.len(), 2, "{rows:?}");
        let exec = rows.iter().find(|r| r.detail.contains("'exec'")).unwrap();
        assert_eq!(
            (exec.count, exec.at_ms, exec.last_at_ms),
            (42, 1_000, Some(2_000))
        );
        let ssh = rows.iter().find(|r| r.detail.contains("'ssh'")).unwrap();
        assert_eq!((ssh.count, ssh.last_at_ms), (1, None));

        // Allowed rows are never folded.
        let mut allowed = denial("echo", "GET https://a.example:443/", 2_100, 1);
        allowed.row.outcome = "allowed".into();
        db.write_plugin_audit_blocking(&[allowed.clone(), allowed], &mut recent)
            .unwrap();
        assert_eq!(
            count_rows(
                &db,
                "SELECT count(*) AS n FROM plugin_audit WHERE outcome = 'allowed'"
            ),
            2
        );

        // After the window the same denial starts a new row.
        let later = 1_000 + DENIAL_COALESCE_WINDOW_MS;
        let batch = vec![denial("echo", "capability 'exec' is not granted", later, 1)];
        assert_eq!(
            db.write_plugin_audit_blocking(&batch, &mut recent).unwrap(),
            1
        );
        let exec_rows = count_rows(
            &db,
            "SELECT count(*) AS n FROM plugin_audit WHERE plugin_id = 'echo' AND detail LIKE '%''exec''%'",
        );
        assert_eq!(exec_rows, 2);
    }

    /// M4: a plugin over the row cap loses its oldest rows; its operator
    /// rows and other plugins' rows stay and do not count.
    #[tokio::test]
    async fn the_row_cap_prunes_oldest_first_and_spares_operator_rows() {
        let db = Db::in_memory().unwrap();
        let mut recent = RecentDenials::default();
        let mut op = row("flood", "allowed", 0);
        op.hook = PLUGIN_AUDIT_OPERATOR_HOOK.into();
        op.detail = "secret setting 'token' changed by operator admin".into();
        db.insert_plugin_audit_operator_blocking(&op).unwrap();
        db.write_plugin_audit_blocking(
            &[CountedAudit {
                row: row("quiet", "allowed", 0),
                count: 1,
            }],
            &mut recent,
        )
        .unwrap();
        let over = 50;
        let batch: Vec<CountedAudit> = (1..=PLUGIN_AUDIT_MAX_ROWS_PER_PLUGIN + over)
            .map(|i| CountedAudit {
                row: row("flood", "allowed", i),
                count: 1,
            })
            .collect();
        for chunk in batch.chunks(256) {
            db.write_plugin_audit_blocking(chunk, &mut recent).unwrap();
        }
        let plugin_rows = count_rows(
            &db,
            "SELECT count(*) AS n FROM plugin_audit WHERE plugin_id = 'flood' AND hook != 'operator'",
        );
        assert_eq!(plugin_rows, PLUGIN_AUDIT_MAX_ROWS_PER_PLUGIN);
        let oldest = count_rows(
            &db,
            "SELECT min(at_ms) AS n FROM plugin_audit WHERE plugin_id = 'flood' AND hook != 'operator'",
        );
        assert_eq!(oldest, over + 1);
        assert_eq!(
            count_rows(
                &db,
                "SELECT count(*) AS n FROM plugin_audit WHERE hook = 'operator'"
            ),
            1
        );
        assert_eq!(
            count_rows(
                &db,
                "SELECT count(*) AS n FROM plugin_audit WHERE plugin_id = 'quiet'"
            ),
            1
        );
    }

    #[derive(QueryableByName)]
    struct Plan {
        #[diesel(sql_type = Text)]
        detail: String,
    }

    fn plan(db: &Db, sql: &str) -> String {
        db.with_conn_blocking(|c| {
            Ok(sql_query(format!("EXPLAIN QUERY PLAN {sql}"))
                .load::<Plan>(c)?
                .into_iter()
                .map(|p| p.detail)
                .collect::<Vec<_>>()
                .join("; "))
        })
        .unwrap()
    }

    /// M4: the viewer's paging (with and without the outcome filter) and
    /// the retention sweep are served by indexes, not a scan and sort.
    #[test]
    fn paging_and_retention_use_indexes() {
        let db = Db::in_memory().unwrap();
        let p = plan(
            &db,
            "SELECT id FROM plugin_audit WHERE plugin_id = 'x' AND id < 5 ORDER BY id DESC LIMIT 100",
        );
        assert!(p.contains("idx_plugin_audit_plugin_id"), "{p}");
        assert!(!p.contains("TEMP B-TREE"), "{p}");
        let p = plan(
            &db,
            "SELECT id FROM plugin_audit WHERE plugin_id = 'x' AND outcome = 'denied' \
             ORDER BY id DESC LIMIT 100",
        );
        assert!(p.contains("idx_plugin_audit_plugin_outcome_id"), "{p}");
        assert!(!p.contains("TEMP B-TREE"), "{p}");
        let p = plan(&db, "DELETE FROM plugin_audit WHERE at_ms < 5");
        assert!(p.contains("idx_plugin_audit_at"), "{p}");
    }
}

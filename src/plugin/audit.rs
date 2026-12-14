//! The plugin audit writer: the server's [`AuditSink`].
//!
//! The capability guard calls [`AuditSink::record`] on a plugin call's path,
//! so [`AuditWriter::record`] only enqueues the event (never blocks). The
//! queue is bounded **per plugin and per kind**: at most
//! [`PER_PLUGIN_ALLOWED`] allowed and [`PER_PLUGIN_DENIED`] denied events of
//! one plugin wait at a time, so one plugin flooding denials can neither
//! evict another plugin's records nor its own allowed ones. A denial over
//! the cap is counted and dropped (the guard already collapses and
//! rate-limits denials). An allowed operation is queued through
//! [`AuditSink::try_record_required`] before it runs; when its plugin's
//! allowed queue is full that returns the event and the guard refuses the
//! operation.
//!
//! Operator records (grant decisions, setting changes) are never dropped and
//! never count against a cap: [`AuditWriter::record_operator_now`] returns
//! once the row is written (after everything queued before it).
//!
//! A dedicated thread drains the queue and writes `plugin_audit` rows in
//! batches: as soon as [`BATCH_SIZE`] events are queued, or
//! [`FLUSH_INTERVAL`] after the first event of a batch. Repeated identical
//! denials of a plugin are folded into one counted row and each plugin's
//! rows are capped (`Db::write_plugin_audit_blocking`). Every detail is
//! passed through [`clean_detail`] (no URL query or user information, at
//! most [`peckboard_plugin_runtime::MAX_DETAIL_BYTES`] bytes) before it is
//! written or logged. A batch whose database write fails is not silent:
//! every required record in it (an allowed program, SSH, HTTP, path or
//! session-control operation, which already ran) is logged at error with
//! its fields and counted per plugin ([`AuditWriter::lost_records`],
//! `lost_records` in the audit API). The thread ends when the last handle
//! to the writer (the manager and every loaded plugin) is dropped, after
//! writing what is still queued.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peckboard_plugin_runtime::{AuditEvent, AuditSink, LogAudit, Outcome, clean_detail};

use crate::db::Db;
use crate::db::crud::{CountedAudit, PLUGIN_AUDIT_OPERATOR_HOOK, RecentDenials};
use crate::db::models::NewPluginAudit;

/// Events written per transaction at most.
pub const BATCH_SIZE: usize = 256;
/// Longest time an event waits in the queue before it is written.
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// Allowed events of one plugin waiting to be written at most.
pub const PER_PLUGIN_ALLOWED: usize = 4096;
/// Plugin-supplied text (a guest error, a refusal reason) as it may appear
/// in a log line: URLs scrubbed and at most
/// [`peckboard_plugin_runtime::MAX_DETAIL_BYTES`] bytes, like an audit
/// detail (a guest error can be megabytes long).
pub(crate) fn log_text(text: impl std::fmt::Display) -> String {
    clean_detail(&text.to_string())
}
/// Denied events of one plugin waiting to be written at most.
pub const PER_PLUGIN_DENIED: usize = 1024;

/// The `hook` of an audit row recorded for an operator action (not a
/// plugin call).
pub const OPERATOR_HOOK: &str = PLUGIN_AUDIT_OPERATOR_HOOK;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Allowed,
    Denied,
    /// Never counted, never dropped.
    Operator,
}

type OperatorReply = tokio::sync::oneshot::Sender<anyhow::Result<()>>;

enum Msg {
    /// An event and how many identical events it stands for.
    Event(AuditEvent, Kind, u64),
    /// An operator record: write everything queued so far and the record,
    /// then answer.
    Operator(AuditEvent, OperatorReply),
    /// Write everything queued so far, then answer.
    Flush(std::sync::mpsc::Sender<()>),
}

/// Events of each plugin waiting in the queue.
#[derive(Default)]
struct Waiting {
    allowed: usize,
    denied: usize,
}

type Queued = Arc<Mutex<HashMap<String, Waiting>>>;

/// Required records lost to a failed database write, per plugin.
type Lost = Arc<Mutex<HashMap<String, u64>>>;

/// Batched `plugin_audit` writer. Cheap to clone through its `Arc`.
pub struct AuditWriter {
    tx: Sender<Msg>,
    queued: Queued,
    dropped: AtomicU64,
    lost: Lost,
    /// Writes an operator record itself when the thread is gone.
    db: Option<Db>,
}

fn operator_event(plugin_id: &str, import: &str, detail: String) -> AuditEvent {
    AuditEvent {
        plugin_id: plugin_id.to_string(),
        call_id: 0,
        hook: OPERATOR_HOOK.into(),
        import: import.into(),
        capability: None,
        outcome: Outcome::Allowed,
        detail,
        at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
    }
}

impl AuditWriter {
    /// Start the writer thread for `db`.
    pub fn start(db: Db) -> Arc<AuditWriter> {
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = Arc::new(AuditWriter {
            tx,
            queued: Arc::default(),
            dropped: AtomicU64::new(0),
            lost: Arc::default(),
            db: Some(db.clone()),
        });
        let queued = writer.queued.clone();
        let lost = writer.lost.clone();
        let spawned = std::thread::Builder::new()
            .name("plugin-audit".into())
            .spawn(move || run(db, rx, queued, lost));
        if let Err(e) = spawned {
            tracing::error!("plugin audit writer did not start: {e}");
        }
        writer
    }

    /// A writer and its queue, without the thread draining it.
    #[cfg(test)]
    fn unstarted() -> (Arc<AuditWriter>, Receiver<Msg>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            Arc::new(AuditWriter {
                tx,
                queued: Arc::default(),
                dropped: AtomicU64::new(0),
                lost: Arc::default(),
                db: None,
            }),
            rx,
        )
    }

    /// Events dropped because their plugin's queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Required records of plugin `id` (allowed operations, recorded before
    /// they ran) that were queued but could not be written to the database
    /// since the server started.
    pub fn lost_records(&self, id: &str) -> u64 {
        self.lost
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .copied()
            .unwrap_or(0)
    }

    /// Wait until every event recorded before this call is written (at most
    /// five seconds). Used before reading the log, so a reader sees what
    /// already happened.
    pub async fn flush(&self) {
        let tx = self.tx.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            if tx.send(Msg::Flush(done_tx)).is_ok() {
                let _ = done_rx.recv_timeout(Duration::from_secs(5));
            }
        })
        .await;
    }

    /// Record an operator action on a plugin (a grant decision, an origin or
    /// secret setting written through the admin settings API) and wait until
    /// its row is written, after every event queued before it. Never dropped,
    /// never counted against a queue or row cap. `Err` when the row could
    /// not be written.
    pub async fn record_operator_now(
        &self,
        plugin_id: &str,
        import: &str,
        detail: String,
    ) -> anyhow::Result<()> {
        let event = operator_event(plugin_id, import, detail);
        LogAudit.record(event.clone());
        let (reply, answer) = tokio::sync::oneshot::channel();
        if self.tx.send(Msg::Operator(event.clone(), reply)).is_ok()
            && let Ok(written) = answer.await
        {
            return written;
        }
        // The writer thread is gone: write the row here.
        let Some(db) = self.db.clone() else {
            anyhow::bail!("plugin audit writer is gone: operator record not written");
        };
        let r = row(event, 1).row;
        tokio::task::spawn_blocking(move || db.insert_plugin_audit_operator_blocking(&r)).await?
    }

    /// Queue an operator record without waiting for it. Never dropped.
    /// Prefer [`Self::record_operator_now`], which returns once it is
    /// written.
    pub fn record_operator(&self, plugin_id: &str, import: &str, detail: String) {
        let event = operator_event(plugin_id, import, detail);
        LogAudit.record(event.clone());
        if self.tx.send(Msg::Event(event, Kind::Operator, 1)).is_err() {
            tracing::error!("plugin audit writer is gone: operator record not written");
        }
    }

    /// Take a place in `plugin`'s queue for one event of `kind`.
    fn reserve(&self, plugin: &str, kind: Kind) -> bool {
        let mut q = self.queued.lock().unwrap_or_else(|e| e.into_inner());
        let w = q.entry(plugin.to_string()).or_default();
        let (n, cap) = match kind {
            Kind::Allowed => (&mut w.allowed, PER_PLUGIN_ALLOWED),
            Kind::Denied => (&mut w.denied, PER_PLUGIN_DENIED),
            Kind::Operator => return true,
        };
        if *n >= cap {
            return false;
        }
        *n += 1;
        true
    }

    fn enqueue(&self, event: AuditEvent, kind: Kind, count: u64) -> Result<(), Box<AuditEvent>> {
        if !self.reserve(&event.plugin_id, kind) {
            return Err(Box::new(event));
        }
        let plugin = event.plugin_id.clone();
        match self.tx.send(Msg::Event(event, kind, count)) {
            Ok(()) => Ok(()),
            Err(std::sync::mpsc::SendError(msg)) => {
                release(&self.queued, &plugin, kind);
                match msg {
                    Msg::Event(e, _, _) | Msg::Operator(e, _) => Err(Box::new(e)),
                    Msg::Flush(_) => unreachable!("an event was sent"),
                }
            }
        }
    }

    fn enqueue_best_effort(&self, event: AuditEvent, count: u64) {
        let kind = match event.outcome {
            Outcome::Allowed => Kind::Allowed,
            Outcome::Denied => Kind::Denied,
        };
        if self.enqueue(event, kind, count).is_err() {
            let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!("plugin audit queue full: {n} event(s) dropped so far");
            }
        }
    }
}

fn release(queued: &Queued, plugin: &str, kind: Kind) {
    let mut q = queued.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = q.get_mut(plugin) {
        match kind {
            Kind::Allowed => w.allowed = w.allowed.saturating_sub(1),
            Kind::Denied => w.denied = w.denied.saturating_sub(1),
            Kind::Operator => {}
        }
        if w.allowed == 0 && w.denied == 0 {
            q.remove(plugin);
        }
    }
}

impl AuditSink for AuditWriter {
    fn record(&self, event: AuditEvent) {
        // Keep the log line the runtime always wrote (detail scrubbed).
        LogAudit.record(event.clone());
        self.enqueue_best_effort(event, 1);
    }

    fn try_record_required(&self, event: AuditEvent) -> Result<(), Box<AuditEvent>> {
        let logged = event.clone();
        self.enqueue(event, Kind::Allowed, 1)?;
        LogAudit.record(logged);
        Ok(())
    }

    /// A collapsed denial: logged in its text form, stored as the denial's
    /// own detail with its count, so the writer folds it into that row.
    fn record_repeated(&self, event: AuditEvent, base_detail: &str, count: u64) {
        LogAudit.record(event.clone());
        let event = AuditEvent {
            detail: base_detail.to_string(),
            ..event
        };
        self.enqueue_best_effort(event, count);
    }
}

fn row(e: AuditEvent, count: u64) -> CountedAudit {
    CountedAudit {
        row: NewPluginAudit {
            plugin_id: e.plugin_id,
            call_id: e.call_id.min(i64::MAX as u64) as i64,
            hook: e.hook,
            import: e.import,
            capability: e.capability,
            outcome: match e.outcome {
                Outcome::Allowed => "allowed",
                Outcome::Denied => "denied",
            }
            .into(),
            detail: clean_detail(&e.detail),
            at_ms: e.at_ms.min(i64::MAX as u64) as i64,
        },
        count: count.clamp(1, i32::MAX as u64) as i32,
    }
}

fn write(db: &Db, batch: &mut Vec<CountedAudit>, recent: &mut RecentDenials, lost: &Lost) {
    if batch.is_empty() {
        return;
    }
    let r = db.write_plugin_audit_blocking(batch, recent);
    settle(r, batch, lost);
}

/// After a batch write: on failure, every required record of the batch
/// (allowed, not an operator record) is logged at error with its fields
/// and counted as lost for its plugin; then the batch is cleared.
fn settle<T, E: std::fmt::Display>(r: Result<T, E>, batch: &mut Vec<CountedAudit>, lost: &Lost) {
    if let Err(e) = r {
        tracing::warn!("writing {} plugin audit row(s) failed: {e}", batch.len());
        let mut l = lost.lock().unwrap_or_else(|p| p.into_inner());
        for c in batch.iter() {
            let r = &c.row;
            if r.outcome != "allowed" || r.hook == OPERATOR_HOOK {
                continue;
            }
            tracing::error!(
                target: "peckboard::plugin::audit",
                plugin = %r.plugin_id,
                call_id = r.call_id,
                hook = %r.hook,
                import = %r.import,
                capability = r.capability.as_deref().unwrap_or(""),
                detail = %r.detail,
                at_ms = r.at_ms,
                "required plugin audit record lost (database write failed: {e}); the operation already ran"
            );
            *l.entry(r.plugin_id.clone()).or_default() += 1;
        }
    }
    batch.clear();
}

/// The writer thread: block for the first event, then gather more until the
/// batch is full or [`FLUSH_INTERVAL`] has passed, and write. An event's
/// place in its plugin's queue is given back when it leaves the queue.
fn run(db: Db, rx: Receiver<Msg>, queued: Queued, lost: Lost) {
    let mut batch: Vec<CountedAudit> = Vec::with_capacity(BATCH_SIZE);
    let mut recent = RecentDenials::default();
    loop {
        let first = match rx.recv() {
            Ok(m) => m,
            Err(_) => return,
        };
        let deadline = Instant::now() + FLUSH_INTERVAL;
        let mut next = Some(first);
        let mut closed = false;
        while let Some(msg) = next.take() {
            match msg {
                Msg::Event(e, kind, count) => {
                    release(&queued, &e.plugin_id, kind);
                    batch.push(row(e, count));
                }
                Msg::Operator(e, reply) => {
                    write(&db, &mut batch, &mut recent, &lost);
                    let r = row(e, 1);
                    let _ = reply.send(db.insert_plugin_audit_operator_blocking(&r.row));
                }
                Msg::Flush(done) => {
                    write(&db, &mut batch, &mut recent, &lost);
                    let _ = done.send(());
                }
            }
            if batch.len() >= BATCH_SIZE {
                write(&db, &mut batch, &mut recent, &lost);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if batch.is_empty() && left.is_zero() {
                break;
            }
            match rx.recv_timeout(left) {
                Ok(m) => next = Some(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => closed = true,
            }
        }
        write(&db, &mut batch, &mut recent, &lost);
        if closed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {

    /// A13 follow-up, Low 3: a batch whose database write fails loses its
    /// rows, but never silently: each required (allowed, non-operator)
    /// record is logged at error and counted per plugin, which the audit
    /// API reports as `lost_records`. Denials and operator records are not
    /// counted as lost required records.
    #[test]
    fn a_failed_write_of_required_records_is_counted_as_lost() {
        let (w, _rx) = AuditWriter::unstarted();
        let mut batch = vec![
            row(event("p1", Outcome::Allowed, 1), 1),
            row(event("p1", Outcome::Allowed, 2), 1),
            row(event("p1", Outcome::Denied, 3), 1),
            row(event("p2", Outcome::Allowed, 4), 1),
            row(operator_event("p2", "grants#decision", "granted".into()), 1),
        ];
        settle::<usize, _>(Err("database is locked"), &mut batch, &w.lost);
        assert!(batch.is_empty());
        assert_eq!(w.lost_records("p1"), 2);
        assert_eq!(w.lost_records("p2"), 1);
        assert_eq!(w.lost_records("p3"), 0);
        // A successful write loses nothing.
        let mut batch = vec![row(event("p1", Outcome::Allowed, 5), 1)];
        settle::<usize, &str>(Ok(1), &mut batch, &w.lost);
        assert_eq!(w.lost_records("p1"), 2);
    }

    /// A13 follow-up, Medium 3: the writer caps every stored detail at 512
    /// bytes (a backstop behind the guard's own cap).
    #[test]
    fn stored_details_are_capped_at_512_bytes() {
        let mut e = event("p", Outcome::Denied, 1);
        e.detail = format!("setting '{}' is not declared", "x".repeat(4 * 1024 * 1024));
        let r = row(e, 1);
        assert!(
            r.row.detail.len() <= peckboard_plugin_runtime::MAX_DETAIL_BYTES,
            "{}",
            r.row.detail.len()
        );
        assert!(r.row.detail.contains("[truncated, "));
    }
    use super::*;

    fn event(plugin: &str, outcome: Outcome, n: u64) -> AuditEvent {
        AuditEvent {
            plugin_id: plugin.into(),
            call_id: n,
            hook: "mcp.tool.invoke".into(),
            import: "store#store-put".into(),
            capability: Some("store".into()),
            outcome,
            detail: format!("event {n}"),
            at_ms: 1_000 + n,
        }
    }

    /// One plugin flooding denials cannot evict another plugin's records or
    /// its own allowed ones; a plugin whose allowed queue is full gets its
    /// required record refused (the guard then refuses the operation);
    /// operator records always get in.
    #[test]
    fn the_queue_is_bounded_per_plugin_and_kind() {
        // No thread drains the queue: it only fills.
        let (w, _rx) = AuditWriter::unstarted();
        for n in 0..(PER_PLUGIN_DENIED as u64 + 500) {
            w.record(event("flood", Outcome::Denied, n));
        }
        assert_eq!(w.dropped(), 500);
        // The flooder's own allowed records and another plugin's still fit.
        assert!(
            w.try_record_required(event("flood", Outcome::Allowed, 1))
                .is_ok()
        );
        assert!(
            w.try_record_required(event("other", Outcome::Allowed, 1))
                .is_ok()
        );
        w.record(event("other", Outcome::Denied, 1));
        assert_eq!(w.dropped(), 500);
        // Fill the flooder's allowed queue: its next required record is
        // refused, the other plugin's is not.
        for n in 1..PER_PLUGIN_ALLOWED as u64 {
            assert!(
                w.try_record_required(event("flood", Outcome::Allowed, n))
                    .is_ok()
            );
        }
        let back = w
            .try_record_required(event("flood", Outcome::Allowed, 9))
            .unwrap_err();
        assert_eq!(back.call_id, 9);
        assert!(
            w.try_record_required(event("other", Outcome::Allowed, 2))
                .is_ok()
        );
        // Operator records are never refused.
        for _ in 0..10 {
            w.record_operator("flood", "settings#admin-write", "x".into());
        }
        assert_eq!(w.dropped(), 500);
    }

    /// `flush` gives up after five seconds, which a writer thread starved by
    /// the rest of a parallel test run can exceed. Flush until every queued
    /// event is written (a hang guard only), then once more so a record sent
    /// after the last counted event is in too.
    async fn flush_until_written(w: &AuditWriter) {
        let guard = Instant::now() + Duration::from_secs(120);
        loop {
            w.flush().await;
            if w.queued.lock().unwrap().is_empty() || Instant::now() > guard {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        w.flush().await;
    }

    #[tokio::test]
    async fn places_are_given_back_when_events_are_written() {
        let db = Db::in_memory().unwrap();
        let w = AuditWriter::start(db.clone());
        for round in 0..3u64 {
            for n in 0..PER_PLUGIN_ALLOWED as u64 {
                // Never refused for long: the thread drains as it goes.
                let mut e = event("busy", Outcome::Allowed, round * 10_000 + n);
                loop {
                    match w.try_record_required(e) {
                        Ok(()) => break,
                        Err(back) => {
                            e = *back;
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    }
                }
            }
        }
        flush_until_written(&w).await;
        assert!(w.queued.lock().unwrap().is_empty());
        assert_eq!(w.dropped(), 0);
    }

    #[tokio::test]
    async fn events_are_written_in_batches_and_flush_waits_for_them() {
        let db = Db::in_memory().unwrap();
        let w = AuditWriter::start(db.clone());
        for n in 0..600 {
            w.record(event("echo", Outcome::Denied, n));
        }
        w.record_operator("echo", "settings#admin-write", "base_url set".into());
        flush_until_written(&w).await;
        let rows = db.list_plugin_audit("echo", None, None, 500).await.unwrap();
        assert_eq!(rows.len(), 500);
        assert_eq!(rows[0].hook, OPERATOR_HOOK);
        assert_eq!(rows[0].outcome, "allowed");
        assert_eq!(rows[1].detail, "event 599");
        let rest = db
            .list_plugin_audit("echo", Some(rows[499].id), None, 500)
            .await
            .unwrap();
        assert_eq!(rest.len(), 101);
        assert_eq!(w.dropped(), 0);
    }

    /// M4 (c): an operator record is written when `record_operator_now`
    /// returns (no flush), after the events queued before it, and gets in
    /// while the plugin's denied queue is full.
    #[tokio::test]
    async fn an_operator_record_is_written_before_record_operator_now_returns() {
        let db = Db::in_memory().unwrap();
        let w = AuditWriter::start(db.clone());
        for n in 0..(PER_PLUGIN_DENIED as u64 * 3) {
            w.record(event("flood", Outcome::Denied, n));
        }
        w.record_operator_now("flood", "grants#decide", "granted by operator admin".into())
            .await
            .unwrap();
        let rows = db.list_plugin_audit("flood", None, None, 1).await.unwrap();
        assert_eq!(rows[0].hook, OPERATOR_HOOK);
        assert_eq!(rows[0].detail, "granted by operator admin");
        // Every event queued before it is already written.
        let all = db
            .list_plugin_audit("flood", None, None, 500)
            .await
            .unwrap();
        assert!(all.iter().skip(1).all(|r| r.hook != OPERATOR_HOOK));
        assert!(all.len() > 1);

        // With the thread gone the record is still written.
        let (gone, rx) = AuditWriter::unstarted();
        drop(rx);
        assert!(
            gone.record_operator_now("p", "settings#admin-write", "x".into())
                .await
                .is_err(),
            "no database to fall back on"
        );
        let fallback = AuditWriter {
            db: Some(db.clone()),
            ..Arc::into_inner(AuditWriter::unstarted().0).unwrap()
        };
        fallback
            .record_operator_now("p", "settings#admin-write", "fallback".into())
            .await
            .unwrap();
        let rows = db.list_plugin_audit("p", None, None, 10).await.unwrap();
        assert_eq!(rows[0].detail, "fallback");
    }

    /// M4 (a): a denial the guard collapsed (`record_repeated`) is folded
    /// into the row of its first occurrence: one row, counted.
    #[tokio::test]
    async fn a_collapsed_denial_is_folded_into_one_counted_row() {
        let db = Db::in_memory().unwrap();
        let w = AuditWriter::start(db.clone());
        let first = AuditEvent {
            detail: "capability 'exec' is not granted".into(),
            ..event("loop", Outcome::Denied, 1)
        };
        w.record(first.clone());
        for _ in 0..3 {
            w.record_repeated(
                AuditEvent {
                    detail: format!("{} (repeated 99 more times within 1.0 s)", first.detail),
                    hook: String::new(),
                    call_id: 0,
                    ..first.clone()
                },
                &first.detail,
                99,
            );
        }
        w.flush().await;
        let rows = db.list_plugin_audit("loop", None, None, 10).await.unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].count, 1 + 3 * 99);
        assert_eq!(rows[0].detail, first.detail);
        assert!(rows[0].last_at_ms.is_some());
    }

    /// M3: whatever wrote it, a stored detail keeps no URL query string or
    /// user information.
    #[tokio::test]
    async fn stored_details_hold_no_url_query_or_userinfo() {
        let db = Db::in_memory().unwrap();
        let w = AuditWriter::start(db.clone());
        w.record(AuditEvent {
            detail: "resolved to https://u:SECRET@h.example:8443/p?key=SECRET".into(),
            ..event("echo", Outcome::Denied, 1)
        });
        w.record_operator_now(
            "echo",
            "settings#admin-write",
            "origin setting 'base' set to https://h.example/?token=SECRET by operator a".into(),
        )
        .await
        .unwrap();
        w.flush().await;
        let rows = db.list_plugin_audit("echo", None, None, 10).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].detail,
            "origin setting 'base' set to https://h.example:443/ by operator a"
        );
        assert_eq!(rows[1].detail, "resolved to https://h.example:8443/p");
    }

    /// How long the polls below wait for the writer thread before giving up:
    /// a hang guard only (the thread writes within [`FLUSH_INTERVAL`] on an
    /// idle machine), generous so a loaded machine does not fail them.
    const WRITE_GUARD: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn a_lone_event_is_written_without_a_flush() {
        let db = Db::in_memory().unwrap();
        let w = AuditWriter::start(db.clone());
        w.record(event("echo", Outcome::Allowed, 1));
        let started = Instant::now();
        loop {
            let rows = db.list_plugin_audit("echo", None, None, 10).await.unwrap();
            if rows.len() == 1 {
                assert_eq!(rows[0].outcome, "allowed");
                break;
            }
            assert!(
                started.elapsed() < WRITE_GUARD,
                "the event was never written"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn the_thread_writes_what_is_queued_when_the_writer_is_dropped() {
        let db = Db::in_memory().unwrap();
        let w = AuditWriter::start(db.clone());
        w.record(event("echo", Outcome::Denied, 7));
        drop(w);
        let started = Instant::now();
        while db
            .list_plugin_audit("echo", None, None, 10)
            .await
            .unwrap()
            .is_empty()
        {
            assert!(
                started.elapsed() < WRITE_GUARD,
                "the event was never written"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

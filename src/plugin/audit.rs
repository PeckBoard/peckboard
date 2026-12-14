//! The plugin audit writer: the server's [`AuditSink`].
//!
//! The capability guard calls [`AuditSink::record`] on a plugin call's path,
//! so [`AuditWriter::record`] only enqueues the event on a bounded channel
//! (never blocks; when the queue is full the event is counted and dropped).
//! A dedicated thread drains the queue and writes `plugin_audit` rows in
//! batches: as soon as [`BATCH_SIZE`] events are queued, or
//! [`FLUSH_INTERVAL`] after the first event of a batch. The thread ends when
//! the last handle to the writer (the manager and every loaded plugin) is
//! dropped, after writing what is still queued.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use peckboard_plugin_runtime::{AuditEvent, AuditSink, LogAudit, Outcome};

use crate::db::Db;
use crate::db::models::NewPluginAudit;

/// Events written per transaction at most.
pub const BATCH_SIZE: usize = 256;
/// Longest time an event waits in the queue before it is written.
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// Events the queue holds before new ones are dropped.
const QUEUE_CAPACITY: usize = 16_384;

/// The `hook` of an audit row recorded for an operator action (not a
/// plugin call).
pub const OPERATOR_HOOK: &str = "operator";

enum Msg {
    Event(AuditEvent),
    /// Write everything queued so far, then answer.
    Flush(std::sync::mpsc::Sender<()>),
}

/// Batched `plugin_audit` writer. Cheap to clone through its `Arc`.
pub struct AuditWriter {
    tx: SyncSender<Msg>,
    dropped: AtomicU64,
}

impl AuditWriter {
    /// Start the writer thread for `db`.
    pub fn start(db: Db) -> Arc<AuditWriter> {
        let (tx, rx) = std::sync::mpsc::sync_channel(QUEUE_CAPACITY);
        let spawned = std::thread::Builder::new()
            .name("plugin-audit".into())
            .spawn(move || run(db, rx));
        if let Err(e) = spawned {
            tracing::error!("plugin audit writer did not start: {e}");
        }
        Arc::new(AuditWriter {
            tx,
            dropped: AtomicU64::new(0),
        })
    }

    /// Events dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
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

    /// Record an operator action on a plugin (an origin or secret setting
    /// written through the admin settings API).
    pub fn record_operator(&self, plugin_id: &str, import: &str, detail: String) {
        self.record(AuditEvent {
            plugin_id: plugin_id.to_string(),
            call_id: 0,
            hook: OPERATOR_HOOK.into(),
            import: import.into(),
            capability: None,
            outcome: Outcome::Allowed,
            detail,
            at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        });
    }
}

impl AuditSink for AuditWriter {
    fn record(&self, event: AuditEvent) {
        // Keep the log line the runtime always wrote.
        LogAudit.record(event.clone());
        match self.tx.try_send(Msg::Event(event)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::warn!("plugin audit queue full: {n} event(s) dropped so far");
                }
            }
        }
    }
}

fn row(e: AuditEvent) -> NewPluginAudit {
    NewPluginAudit {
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
        detail: e.detail,
        at_ms: e.at_ms.min(i64::MAX as u64) as i64,
    }
}

fn write(db: &Db, batch: &mut Vec<NewPluginAudit>) {
    if batch.is_empty() {
        return;
    }
    if let Err(e) = db.insert_plugin_audit_blocking(batch) {
        tracing::warn!("writing {} plugin audit row(s) failed: {e}", batch.len());
    }
    batch.clear();
}

/// The writer thread: block for the first event, then gather more until the
/// batch is full or [`FLUSH_INTERVAL`] has passed, and write.
fn run(db: Db, rx: Receiver<Msg>) {
    let mut batch: Vec<NewPluginAudit> = Vec::with_capacity(BATCH_SIZE);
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
                Msg::Event(e) => batch.push(row(e)),
                Msg::Flush(done) => {
                    write(&db, &mut batch);
                    let _ = done.send(());
                }
            }
            if batch.len() >= BATCH_SIZE {
                write(&db, &mut batch);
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
        write(&db, &mut batch);
        if closed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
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

    #[tokio::test]
    async fn events_are_written_in_batches_and_flush_waits_for_them() {
        let db = Db::in_memory().unwrap();
        let w = AuditWriter::start(db.clone());
        for n in 0..600 {
            w.record(event("echo", Outcome::Denied, n));
        }
        w.record_operator("echo", "settings#admin-write", "base_url set".into());
        w.flush().await;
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

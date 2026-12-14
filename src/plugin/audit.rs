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
//! operation. Operator records are never dropped.
//!
//! A dedicated thread drains the queue and writes `plugin_audit` rows in
//! batches: as soon as [`BATCH_SIZE`] events are queued, or
//! [`FLUSH_INTERVAL`] after the first event of a batch. The thread ends when
//! the last handle to the writer (the manager and every loaded plugin) is
//! dropped, after writing what is still queued.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peckboard_plugin_runtime::{AuditEvent, AuditSink, LogAudit, Outcome};

use crate::db::Db;
use crate::db::models::NewPluginAudit;

/// Events written per transaction at most.
pub const BATCH_SIZE: usize = 256;
/// Longest time an event waits in the queue before it is written.
pub const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// Allowed events of one plugin waiting to be written at most.
pub const PER_PLUGIN_ALLOWED: usize = 4096;
/// Denied events of one plugin waiting to be written at most.
pub const PER_PLUGIN_DENIED: usize = 1024;

/// The `hook` of an audit row recorded for an operator action (not a
/// plugin call).
pub const OPERATOR_HOOK: &str = "operator";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Allowed,
    Denied,
    /// Never counted, never dropped.
    Operator,
}

enum Msg {
    Event(AuditEvent, Kind),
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

/// Batched `plugin_audit` writer. Cheap to clone through its `Arc`.
pub struct AuditWriter {
    tx: Sender<Msg>,
    queued: Queued,
    dropped: AtomicU64,
}

impl AuditWriter {
    /// Start the writer thread for `db`.
    pub fn start(db: Db) -> Arc<AuditWriter> {
        let (writer, rx) = AuditWriter::unstarted();
        let queued = writer.queued.clone();
        let spawned = std::thread::Builder::new()
            .name("plugin-audit".into())
            .spawn(move || run(db, rx, queued));
        if let Err(e) = spawned {
            tracing::error!("plugin audit writer did not start: {e}");
        }
        writer
    }

    /// A writer and its queue, without the thread draining it.
    fn unstarted() -> (Arc<AuditWriter>, Receiver<Msg>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            Arc::new(AuditWriter {
                tx,
                queued: Arc::default(),
                dropped: AtomicU64::new(0),
            }),
            rx,
        )
    }

    /// Events dropped because their plugin's queue was full.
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
    /// written through the admin settings API). Never dropped.
    pub fn record_operator(&self, plugin_id: &str, import: &str, detail: String) {
        let event = AuditEvent {
            plugin_id: plugin_id.to_string(),
            call_id: 0,
            hook: OPERATOR_HOOK.into(),
            import: import.into(),
            capability: None,
            outcome: Outcome::Allowed,
            detail,
            at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        };
        LogAudit.record(event.clone());
        if self.tx.send(Msg::Event(event, Kind::Operator)).is_err() {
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

    fn enqueue(&self, event: AuditEvent, kind: Kind) -> Result<(), Box<AuditEvent>> {
        if !self.reserve(&event.plugin_id, kind) {
            return Err(Box::new(event));
        }
        let plugin = event.plugin_id.clone();
        match self.tx.send(Msg::Event(event, kind)) {
            Ok(()) => Ok(()),
            Err(std::sync::mpsc::SendError(msg)) => {
                release(&self.queued, &plugin, kind);
                match msg {
                    Msg::Event(e, _) => Err(Box::new(e)),
                    Msg::Flush(_) => unreachable!("an event was sent"),
                }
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
        // Keep the log line the runtime always wrote.
        LogAudit.record(event.clone());
        let kind = match event.outcome {
            Outcome::Allowed => Kind::Allowed,
            Outcome::Denied => Kind::Denied,
        };
        if self.enqueue(event, kind).is_err() {
            let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!("plugin audit queue full: {n} event(s) dropped so far");
            }
        }
    }

    fn try_record_required(&self, event: AuditEvent) -> Result<(), Box<AuditEvent>> {
        let logged = event.clone();
        self.enqueue(event, Kind::Allowed)?;
        LogAudit.record(logged);
        Ok(())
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
/// batch is full or [`FLUSH_INTERVAL`] has passed, and write. An event's
/// place in its plugin's queue is given back when it leaves the queue.
fn run(db: Db, rx: Receiver<Msg>, queued: Queued) {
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
                Msg::Event(e, kind) => {
                    release(&queued, &e.plugin_id, kind);
                    batch.push(row(e));
                }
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
        w.flush().await;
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

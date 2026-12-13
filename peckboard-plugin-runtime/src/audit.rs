//! Audit records written by the capability guard.
//!
//! The guard records every denial and every allowed network, program, SSH,
//! path and session-control call. [`AuditSink::record`] is called on the
//! plugin call's path, so a sink must only enqueue (the server batches the
//! writes to `plugin_audit` off the call path).

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// Whether the guard let a call through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// The host operation was called.
    Allowed,
    /// Refused before the host operation.
    Denied,
}

/// One audit record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuditEvent {
    /// Plugin id.
    pub plugin_id: String,
    /// Runtime call id (unique per plugin load).
    pub call_id: u64,
    /// Hook the call was delivering.
    pub hook: String,
    /// Import, as `interface#function`.
    pub import: String,
    /// Capability the import needs, if any.
    pub capability: Option<String>,
    /// Allowed or denied.
    pub outcome: Outcome,
    /// What was asked for (allowed) or why it was refused (denied).
    pub detail: String,
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
}

impl AuditEvent {
    pub(crate) fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// Receives audit records. Must not block.
pub trait AuditSink: Send + Sync + 'static {
    /// Record one event.
    fn record(&self, event: AuditEvent);
}

/// Keeps every event in memory (tests, the `load` example).
#[derive(Debug, Default)]
pub struct MemoryAudit(Mutex<Vec<AuditEvent>>);

impl MemoryAudit {
    /// An empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// All events so far.
    pub fn events(&self) -> Vec<AuditEvent> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Denied events so far.
    pub fn denials(&self) -> Vec<AuditEvent> {
        self.events()
            .into_iter()
            .filter(|e| e.outcome == Outcome::Denied)
            .collect()
    }
}

impl AuditSink for MemoryAudit {
    fn record(&self, event: AuditEvent) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
}

/// Writes events to the `tracing` log.
#[derive(Debug, Default)]
pub struct LogAudit;

impl AuditSink for LogAudit {
    fn record(&self, e: AuditEvent) {
        match e.outcome {
            Outcome::Allowed => tracing::info!(
                target: "peckboard::plugin::audit",
                plugin = %e.plugin_id, import = %e.import, detail = %e.detail, "allowed"
            ),
            Outcome::Denied => tracing::warn!(
                target: "peckboard::plugin::audit",
                plugin = %e.plugin_id, import = %e.import, detail = %e.detail, "denied"
            ),
        }
    }
}

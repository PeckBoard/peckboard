//! Manifest schedules, delivered as hook `schedule.fire` with payload
//! `{"name": …}`.
//!
//! A firing is skipped while the same schedule is still running, and when
//! no instance is free right now: schedules never wait for an instance.
//! Schedules use at most pool size minus one instances (one when the pool
//! is 1, and then only while it is idle). They stop when the plugin is
//! unloaded.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use peckboard_plugin_manifest::hooks::SCHEDULE_FIRE;
use tokio::time::MissedTickBehavior;

use crate::plugin::{CallOptions, Plugin};

/// One running schedule.
#[derive(Debug)]
pub struct ScheduleHandle {
    /// Schedule name.
    pub name: String,
    /// Period.
    pub period: Duration,
    running: AtomicBool,
    fired: AtomicU64,
    skipped: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
}

impl ScheduleHandle {
    /// Firings delivered.
    pub fn fired(&self) -> u64 {
        self.fired.load(Ordering::Acquire)
    }
    /// Firings skipped (still running, or no free instance).
    pub fn skipped(&self) -> u64 {
        self.skipped.load(Ordering::Acquire)
    }
    /// Firings that finished (successfully or not).
    pub fn completed(&self) -> u64 {
        self.completed.load(Ordering::Acquire)
    }
    /// Firings that returned an error.
    pub fn failed(&self) -> u64 {
        self.failed.load(Ordering::Acquire)
    }
    /// Whether a firing is running now.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}

impl Plugin {
    /// Start the manifest's schedules.
    pub fn start_schedules(self: &Arc<Self>) -> Vec<Arc<ScheduleHandle>> {
        let list = self
            .manifest()
            .schedules
            .iter()
            .map(|s| (s.name.clone(), Duration::from_secs(s.every_secs as u64)))
            .collect();
        self.start_schedules_with(list)
    }

    /// Start schedules with explicit periods (tests use short ones). The
    /// plugin must subscribe to `schedule.fire`.
    pub fn start_schedules_with(
        self: &Arc<Self>,
        list: Vec<(String, Duration)>,
    ) -> Vec<Arc<ScheduleHandle>> {
        if !self.manifest().hooks.iter().any(|h| h == SCHEDULE_FIRE) {
            return Vec::new();
        }
        list.into_iter()
            .map(|(name, period)| {
                let h = Arc::new(ScheduleHandle {
                    name,
                    period,
                    running: AtomicBool::new(false),
                    fired: AtomicU64::new(0),
                    skipped: AtomicU64::new(0),
                    completed: AtomicU64::new(0),
                    failed: AtomicU64::new(0),
                });
                self.spawn_schedule(h.clone());
                h
            })
            .collect()
    }

    fn spawn_schedule(self: &Arc<Self>, h: Arc<ScheduleHandle>) {
        let weak = Arc::downgrade(self);
        let token = self.unload_token().clone();
        let rt = self.runtime().clone();
        rt.spawn(async move {
            let mut iv = tokio::time::interval(h.period);
            iv.set_missed_tick_behavior(MissedTickBehavior::Skip);
            iv.tick().await;
            loop {
                tokio::select! {
                    _ = token.as_tokio().cancelled() => break,
                    _ = iv.tick() => {}
                }
                let Some(plugin) = weak.upgrade() else { break };
                if plugin.is_unloaded() {
                    break;
                }
                if h.running.load(Ordering::Acquire) {
                    h.skipped.fetch_add(1, Ordering::AcqRel);
                    continue;
                }
                let Ok(slot) = plugin.schedule_slots.clone().try_acquire_owned() else {
                    h.skipped.fetch_add(1, Ordering::AcqRel);
                    continue;
                };
                let Some(permit) = plugin.try_permit() else {
                    h.skipped.fetch_add(1, Ordering::AcqRel);
                    continue;
                };
                h.running.store(true, Ordering::Release);
                h.fired.fetch_add(1, Ordering::AcqRel);
                let payload = serde_json::json!({ "name": h.name }).to_string();
                let (join, _cancel) = plugin.spawn_call(
                    SCHEDULE_FIRE.to_string(),
                    payload,
                    CallOptions::default(),
                    Some(permit),
                );
                let h2 = h.clone();
                tokio::spawn(async move {
                    let r = join.await;
                    drop(slot);
                    if !matches!(r, Ok(Ok(_))) {
                        h2.failed.fetch_add(1, Ordering::AcqRel);
                        tracing::warn!(schedule = %h2.name, "schedule firing failed: {r:?}");
                    }
                    h2.completed.fetch_add(1, Ordering::AcqRel);
                    h2.running.store(false, Ordering::Release);
                });
            }
        });
    }
}

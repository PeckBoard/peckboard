//! Slot accounting for a card handed on from inside a live worker turn.
//!
//! The terminal MCP tools (`complete_step`, `finish_card`, `wont_do_card`)
//! clear the card's `worker_session_id` while the implementer's agent run is
//! still streaming its last words. The orchestrator counts workers by
//! `worker_session_id`, so in that window the slot looks free and a backlog
//! card starts even though the project is at its `worker_count`.
//!
//! A [`Handoff`] keeps counting that card once, until the ORIGINAL automatic
//! foreground turn is over. Only the orchestrator's own launch of a worker
//! ([`launching`]) is remembered as a [`Launch`]; any other dispatch into the
//! session (a manual turn, a worker follow-up, a replay) forgets it, so such
//! a turn can neither open nor hold a handoff. A handoff is captured BEFORE
//! the assignment is cleared and dropped when any of these holds:
//!
//! - the run is no longer running (foreground exit),
//! - the run only lingers for background work,
//! - its launch was replaced or forgotten (a later dispatch, a failed one),
//! - [`HANDOFF_TTL`] passed on the monotonic clock since the closure, so a
//!   hung run cannot hold the slot forever.
//!
//! Records are bounded: a launch exists only for a running automatic run and
//! [`prune`] (every orchestrator pass, all projects) removes the rest. In
//! memory only: a restart ends every run. The clock is the monotonic
//! `std::time::Instant` ([`now`]). Tests use a frozen per-scope clock
//! instead (no real time passes) that they move with
//! `advance_clock_for_tests`, so parallel load cannot expire a handoff.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::provider::manager::SessionManager;

/// How long a closed card keeps its slot while its run winds down.
pub const HANDOFF_TTL: Duration = Duration::from_secs(60);

/// Who the orchestrator is launching a worker for.
#[derive(Debug, Clone)]
struct LaunchOwner {
    project_id: String,
    card_id: String,
}

tokio::task_local! {
    static AUTOMATIC_LAUNCH: LaunchOwner;
}

/// The orchestrator's automatic dispatch of a worker run. Wrap exactly the
/// `send_message_locked` call: the manager reads the scope when it allocates
/// the run id and remembers the run as this card's original launch.
pub async fn launching<F: Future>(project_id: &str, card_id: &str, fut: F) -> F::Output {
    AUTOMATIC_LAUNCH
        .scope(
            LaunchOwner {
                project_id: project_id.to_string(),
                card_id: card_id.to_string(),
            },
            fut,
        )
        .await
}

/// Which orchestrator the records belong to: the address of its provider
/// registry, which an `AppState`, its `SessionManager` (and the watchdog's
/// copy) and the MCP tool context all share. The registries below are
/// process-global, so without it one instance's [`prune`] would judge
/// another instance's sessions "not running" and delete their records.
pub type Scope = usize;

/// The [`Scope`] of a provider registry.
pub fn scope_of(registry: &std::sync::Arc<crate::provider::registry::ProviderRegistry>) -> Scope {
    std::sync::Arc::as_ptr(registry) as Scope
}

/// The original automatic launch of a session's current run.
#[derive(Debug, Clone)]
struct Launch {
    project_id: String,
    card_id: String,
    run_id: u64,
}

/// One closed card whose implementer run has not ended yet.
#[derive(Debug, Clone)]
pub struct Handoff {
    scope: Scope,
    pub project_id: String,
    pub card_id: String,
    pub session_id: String,
    /// The launch (`next_run_id`) that was live at closure.
    pub run_id: u64,
    pub deadline: Instant,
    /// Distinguishes this record from a later one for the same card.
    generation: u64,
}

static GENERATION: AtomicU64 = AtomicU64::new(1);
/// Automatic launches by (scope, session id).
static LAUNCHES: LazyLock<Mutex<HashMap<(Scope, String), Launch>>> =
    LazyLock::new(Default::default);
/// Open handoffs by (scope, card id) (a card is counted once).
static HANDOFFS: LazyLock<Mutex<HashMap<(Scope, String), Handoff>>> =
    LazyLock::new(Default::default);

fn launches() -> MutexGuard<'static, HashMap<(Scope, String), Launch>> {
    LAUNCHES.lock().unwrap_or_else(|e| e.into_inner())
}

fn handoffs() -> MutexGuard<'static, HashMap<(Scope, String), Handoff>> {
    HANDOFFS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The handoff clock for `scope`. Production: the monotonic system clock.
#[cfg(not(test))]
fn now(_scope: Scope) -> Instant {
    Instant::now()
}

/// The handoff clock for `scope` under test: frozen at a fixed base plus the
/// scope's skew, so it moves only through [`advance_clock_for_tests`].
#[cfg(test)]
fn now(scope: Scope) -> Instant {
    static BASE: LazyLock<Instant> = LazyLock::new(Instant::now);
    *BASE + clock_skew().get(&scope).copied().unwrap_or_default()
}

#[cfg(test)]
fn clock_skew() -> MutexGuard<'static, HashMap<Scope, Duration>> {
    static SKEW: LazyLock<Mutex<HashMap<Scope, Duration>>> = LazyLock::new(Default::default);
    SKEW.lock().unwrap_or_else(|e| e.into_inner())
}

/// Move `scope`'s frozen test clock forward by `by`.
#[cfg(test)]
pub(crate) fn advance_clock_for_tests(scope: Scope, by: Duration) {
    *clock_skew().entry(scope).or_default() += by;
}
/// Called by `SessionManager` for every dispatch into `session_id`. Inside
/// [`launching`] the run becomes the card's original launch; any other
/// dispatch forgets the previous launch (replacement).
pub(crate) fn on_dispatch(scope: Scope, session_id: &str, run_id: u64) {
    let key = (scope, session_id.to_string());
    match AUTOMATIC_LAUNCH.try_with(Clone::clone) {
        Ok(owner) => {
            launches().insert(
                key,
                Launch {
                    project_id: owner.project_id,
                    card_id: owner.card_id,
                    run_id,
                },
            );
        }
        Err(_) => {
            launches().remove(&key);
        }
    }
}

/// Called by `SessionManager` when handing run `run_id` to the provider
/// failed: nothing ran, so the launch it just recorded must not linger.
pub(crate) fn on_dispatch_failed(scope: Scope, session_id: &str, run_id: u64) {
    let key = (scope, session_id.to_string());
    let mut map = launches();
    if map.get(&key).is_some_and(|l| l.run_id == run_id) {
        map.remove(&key);
    }
}

/// Capture the caller's original launch for `card_id` ahead of the write
/// that clears the assignment. The guard cancels exactly this record again on
/// drop unless [`HandoffGuard::keep`] is called, so a refused or failed
/// write leaves nothing behind, and a newer record for the card is never
/// removed by an older guard. Inert unless `session_id` is running the
/// orchestrator's automatic launch for `card_id` in the same `scope`.
pub fn open(scope: Scope, project_id: &str, card_id: &str, session_id: &str) -> HandoffGuard {
    let run_id = match launches().get(&(scope, session_id.to_string())) {
        Some(l) if l.card_id == card_id && l.project_id == project_id => l.run_id,
        _ => return HandoffGuard::none(),
    };
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    handoffs().insert(
        (scope, card_id.to_string()),
        Handoff {
            scope,
            project_id: project_id.to_string(),
            card_id: card_id.to_string(),
            session_id: session_id.to_string(),
            run_id,
            deadline: now(scope) + HANDOFF_TTL,
            generation,
        },
    );
    HandoffGuard {
        key: Some((scope, card_id.to_string())),
        generation,
    }
}

/// See [`open`].
pub struct HandoffGuard {
    key: Option<(Scope, String)>,
    generation: u64,
}

impl HandoffGuard {
    /// A guard that holds nothing (the caller did not hold the card).
    pub fn none() -> Self {
        Self {
            key: None,
            generation: 0,
        }
    }

    /// The write went through: leave the handoff open.
    pub fn keep(mut self) {
        self.key = None;
    }
}

impl Drop for HandoffGuard {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let mut map = handoffs();
            if map
                .get(&key)
                .is_some_and(|h| h.generation == self.generation)
            {
                map.remove(&key);
            }
        }
    }
}

/// The reviewer (or any next worker) of `card_id` started: the handoff has
/// done its job.
pub fn release(scope: Scope, card_id: &str) {
    handoffs().remove(&(scope, card_id.to_string()));
}

/// Whether `h` still holds its slot.
async fn holds(manager: &SessionManager, h: &Handoff) -> bool {
    // Not one `&&` chain with the awaits: the guard must be gone first.
    let launched = launches()
        .get(&(h.scope, h.session_id.clone()))
        .is_some_and(|l| l.card_id == h.card_id && l.run_id == h.run_id);
    launched
        && now(h.scope) < h.deadline
        && manager.is_running(&h.session_id).await
        && !manager.is_lingering(&h.session_id).await
}

/// Drop every record of `manager`'s scope that no longer means anything,
/// across all its projects (paused and deleted ones included): launches
/// whose run is gone, and handoffs that expired or lost their launch.
/// Records of other scopes are never touched. The registry locks are never
/// held across an await.
pub async fn prune(manager: &SessionManager) {
    let scope = manager.handoff_scope();
    let sessions: Vec<(String, u64)> = launches()
        .iter()
        .filter(|((s, _), _)| *s == scope)
        .map(|((_, session), l)| (session.clone(), l.run_id))
        .collect();
    for (session, run_id) in sessions {
        if !manager.is_running(&session).await {
            let key = (scope, session);
            let mut map = launches();
            if map.get(&key).is_some_and(|l| l.run_id == run_id) {
                map.remove(&key);
            }
        }
    }
    let all: Vec<Handoff> = handoffs()
        .values()
        .filter(|h| h.scope == scope)
        .cloned()
        .collect();
    for h in all {
        if !holds(manager, &h).await {
            remove_if_same(&h);
        }
    }
}

fn remove_if_same(h: &Handoff) {
    let key = (h.scope, h.card_id.clone());
    let mut map = handoffs();
    if map
        .get(&key)
        .is_some_and(|cur| cur.generation == h.generation)
    {
        map.remove(&key);
    }
}

/// Card ids of `project_id` (in `manager`'s scope) whose handoff still holds
/// a slot, judged now.
pub async fn live_card_ids(manager: &SessionManager, project_id: &str) -> HashSet<String> {
    let scope = manager.handoff_scope();
    let candidates: Vec<Handoff> = handoffs()
        .values()
        .filter(|h| h.scope == scope && h.project_id == project_id)
        .cloned()
        .collect();
    let mut live = HashSet::new();
    for h in candidates {
        if holds(manager, &h).await {
            live.insert(h.card_id);
        } else {
            remove_if_same(&h);
        }
    }
    live
}

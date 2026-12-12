//! Pure change coalescer: raw change hints in, one batch per key out.
//!
//! No I/O and no clock of its own: every call takes `now`, so tests drive
//! it with `tokio::time::pause` / `advance`. A key's batch is due after a
//! quiet window of [`QUIET`] since its last hint, or [`MAX_WAIT`] after its
//! first one, whichever comes first — so a steady stream still produces a
//! batch at least every second.

use std::collections::{BTreeSet, HashMap};
use std::hash::Hash;

use tokio::time::{Duration, Instant};

/// Quiet window after the last hint before a batch is emitted.
pub const QUIET: Duration = Duration::from_millis(250);
/// Longest a batch waits after its first hint.
pub const MAX_WAIT: Duration = Duration::from_secs(1);
/// A batch with more raw hints than this is marked `stale` (refetch all).
pub const MAX_HINTS: usize = 2_000;

/// One raw change hint for a key (a lease).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hint {
    /// Something changed in this leased directory (the label the client
    /// leased, never a path the OS reported).
    Dir(String),
    /// The repository's git metadata changed.
    Git,
    /// Refetch everything: a watch was lost, the queue overflowed, or a
    /// polled directory was replaced.
    Stale,
    /// The tree root disappeared.
    TreeGone,
}

/// What one frame reports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Batch {
    pub dirs: BTreeSet<String>,
    pub git: bool,
    /// Directory change hints folded into this batch.
    pub count: usize,
    pub stale: bool,
    pub tree_gone: bool,
    /// Every hint folded in, git and stale included (the `stale` threshold).
    pub raw: usize,
}

impl Batch {
    fn add(&mut self, hint: Hint) {
        self.raw += 1;
        match hint {
            Hint::Dir(d) => {
                self.count += 1;
                self.dirs.insert(d);
            }
            Hint::Git => self.git = true,
            Hint::Stale => self.stale = true,
            Hint::TreeGone => self.tree_gone = true,
        }
        if self.raw > MAX_HINTS {
            self.stale = true;
        }
    }
}

struct Pending {
    first: Instant,
    last: Instant,
    batch: Batch,
}

impl Pending {
    fn due_at(&self) -> Instant {
        (self.last + QUIET).min(self.first + MAX_WAIT)
    }
}

/// Per-key batching of hints.
pub struct Coalescer<K> {
    pending: HashMap<K, Pending>,
}

impl<K: Eq + Hash + Clone> Default for Coalescer<K> {
    fn default() -> Self {
        Self {
            pending: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Clone> Coalescer<K> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one hint into `key`'s pending batch.
    pub fn push(&mut self, now: Instant, key: K, hint: Hint) {
        let p = self.pending.entry(key).or_insert_with(|| Pending {
            first: now,
            last: now,
            batch: Batch::default(),
        });
        p.last = now;
        p.batch.add(hint);
    }

    /// The earliest moment a pending batch becomes due.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending.values().map(Pending::due_at).min()
    }

    /// Remove and return every batch due at `now`.
    pub fn take_due(&mut self, now: Instant) -> Vec<(K, Batch)> {
        let due: Vec<K> = self
            .pending
            .iter()
            .filter(|(_, p)| p.due_at() <= now)
            .map(|(k, _)| k.clone())
            .collect();
        due.into_iter()
            .filter_map(|k| self.pending.remove(&k).map(|p| (k, p.batch)))
            .collect()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

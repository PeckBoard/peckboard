//! Live updates for the file browser: per-tab leases, kernel watches on
//! jailed directory handles, a polling fallback, and coalesced push frames.
//!
//! Three parts:
//!
//! - [`coalesce`]: a pure coalescer (hints in, one batch per lease out,
//!   driven by the caller's clock).
//! - [`os`]: inotify on `/proc/self/fd/<n>` of each directory's jail handle.
//! - The lease registry here: a lease names a tree and up to
//!   [`MAX_LEASE_DIRS`] tree-relative directories. Every directory is
//!   covered natively, by polling, or not at all, reference-counted across
//!   leases. Each leased tree also covers its git directories (never
//!   reported by path) so commits and staging set `git:true`.
//!
//! Frames go out through the ordinary subscribed-event path:
//! `WsEvent { event_type: "folder-files-changed", session_id:
//! "files-lease:<id>", data }`. The WebSocket handler lets a connection
//! subscribe to that topic only when the lease belongs to its own auth
//! session, and before each frame the auth session is re-checked (present,
//! unexpired, still an admin), so a subscription outliving its lease, login
//! or role receives nothing further.
//!
//! `start` runs at boot regardless of `PECKBOARD_NO_RESUME` (it starts no
//! agents and contacts nothing). `PECKBOARD_FOLDER_WATCH_FORCE_POLLING=1`
//! makes every directory polled. No shutdown hook: tasks end with the
//! runtime, like the existing loops.

mod coalesce;
mod os;

pub use coalesce::{Batch, Coalescer, Hint};

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::jail::{FolderRoot, JailedDir, Resolved, TreeOrigin, ValidatedTree};
use super::{discovery, git, grants};
use crate::state::AppState;
use crate::ws::broadcaster::WsEvent;

/// WebSocket topic prefix of a lease (`files-lease:<lease_id>`).
pub const TOPIC_PREFIX: &str = "files-lease:";
/// Event type of a change frame.
pub const FRAME_EVENT: &str = "folder-files-changed";
/// Frame type the WebSocket handler sends once a lease subscription is in.
pub const READY_EVENT: &str = "files-lease-ready";
/// Set to `1` at server start to poll every directory.
pub const FORCE_POLLING_ENV: &str = "PECKBOARD_FOLDER_WATCH_FORCE_POLLING";
/// A lease not renewed for this long is swept.
pub const LEASE_TTL: Duration = Duration::from_secs(75);
pub const MAX_LEASES_PER_USER: usize = 16;
pub const MAX_LEASE_DIRS: usize = 64;
/// Server-wide budgets, git directories included.
pub const NATIVE_BUDGET: usize = 4_096;
pub const POLL_BUDGET: usize = 256;
pub const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// How long an auth-session check before a frame is trusted.
pub const AUTH_CACHE_TTL: Duration = Duration::from_secs(10);
/// Entries fingerprinted per polled directory.
const POLL_MAX_ENTRIES: usize = 20_000;
/// Git files whose mtimes stand for a polled git directory.
const GIT_POLL_FILES: [&[u8]; 3] = [b"HEAD", b"index", b"packed-refs"];

const POLLING_REASON: &str =
    "Some folders cannot be watched directly, so they are checked for changes every few seconds.";
const FORCED_POLLING_REASON: &str =
    "This server checks folders for changes every few seconds instead of watching them.";
const OFF_REASON: &str = "The server is already watching as many folders as it can, so changes here show only when you refresh.";

/// The lease topic for `lease_id`.
pub fn topic(lease_id: &str) -> String {
    format!("{TOPIC_PREFIX}{lease_id}")
}

/// Whether a WebSocket subscription id is a lease topic.
pub fn is_lease_topic(id: &str) -> bool {
    id.starts_with(TOPIC_PREFIX)
}

/// `PECKBOARD_FOLDER_WATCH_FORCE_POLLING` value → forced polling.
pub fn force_polling_value(v: &str) -> bool {
    matches!(v.trim(), "1" | "true" | "yes")
}

/// Coverage of a lease as one word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Every directory has a kernel watch.
    Live,
    /// At least one directory is polled.
    Polling,
    /// At least one directory is not covered at all.
    Off,
}

/// Who holds a lease: the auth session (JWT `jti`) that created it.
#[derive(Debug, Clone)]
pub struct Owner {
    pub user_id: String,
    pub auth_session_id: String,
}

/// `POST .../watch` body.
#[derive(Debug, Clone, Deserialize)]
pub struct LeaseRequest {
    #[serde(default)]
    pub lease_id: Option<String>,
    pub epoch: i64,
    #[serde(default)]
    pub tree: String,
    #[serde(default)]
    pub dirs: Vec<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// `POST .../watch` reply.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LeaseReply {
    pub lease_id: String,
    pub epoch: i64,
    pub seq: u64,
    pub mode: Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub reset: bool,
}

/// One directory's coverage within a lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    Covered(u64),
    /// No budget left.
    Uncovered,
    /// Did not resolve to a directory (missing, reserved, a symlink).
    Missing,
    /// Its watch was lost; re-resolved at the next lease request.
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum GitWhich {
    /// The tree's own git directory.
    Tree,
    /// The repo's main `.git`.
    Main,
}

struct DirSlot {
    label: String,
    slot: Slot,
}

struct GitSlot {
    slot: Slot,
}

struct Lease {
    owner: Owner,
    folder_id: String,
    tree: ValidatedTree,
    /// Folder-relative repo path (git hints reach every lease of a repo).
    repo: Option<String>,
    epoch: i64,
    seq: u64,
    dirs: Vec<DirSlot>,
    git: Vec<GitSlot>,
    expires: Instant,
    renewed: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PollTarget {
    Dir(String),
    Git(GitWhich),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PollKey {
    folder_id: String,
    tree: String,
    target: PollTarget,
}

struct Poll {
    tree: ValidatedTree,
    target: PollTarget,
    ident: (u64, u64),
    fingerprint: Option<u64>,
    missing: bool,
}

enum CoverKind {
    Native(os::NativeId),
    Polled(Box<Poll>),
}

/// One covered directory and who leases it. `None` labels are git
/// directories (never reported by path).
struct Cover {
    kind: CoverKind,
    ident: (u64, u64),
    poll_key: Option<PollKey>,
    subs: Vec<(String, Option<String>)>,
}

struct Config {
    force_polling: bool,
    native_budget: usize,
    poll_budget: usize,
    auth_ttl: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            force_polling: false,
            native_budget: NATIVE_BUDGET,
            poll_budget: POLL_BUDGET,
            auth_ttl: AUTH_CACHE_TTL,
        }
    }
}

#[derive(Default)]
struct Registry {
    leases: HashMap<String, Lease>,
    covers: HashMap<u64, Cover>,
    native_by_ident: HashMap<(u64, u64), u64>,
    native_by_id: HashMap<os::NativeId, u64>,
    polled_by_key: HashMap<PollKey, u64>,
    next_cover: u64,
    native: Option<os::Native>,
    config: Config,
}

type Hints = Vec<(String, Hint)>;

fn ident_of(dir: &JailedDir) -> (u64, u64) {
    let m = dir.meta();
    (m.dev, m.ino)
}

fn repo_of(tree: &ValidatedTree) -> Option<String> {
    match tree.origin() {
        TreeOrigin::Plain => None,
        TreeOrigin::Main { repo } | TreeOrigin::Linked { repo, .. } => Some(repo.clone()),
    }
}

fn join_rel(base: &str, rel: &str) -> String {
    let rel = rel.trim_matches('/');
    match (base.is_empty(), rel.is_empty()) {
        (true, _) => rel.to_string(),
        (false, true) => base.to_string(),
        (false, false) => format!("{base}/{rel}"),
    }
}

/// Names, kinds, sizes and mtimes of a directory's entries, read through
/// its jail handle.
fn dir_fingerprint(dir: &JailedDir) -> Option<u64> {
    let (mut entries, more) = dir.read_entries(POLL_MAX_ENTRIES).ok()?;
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    more.hash(&mut h);
    for e in &entries {
        e.name.hash(&mut h);
        (e.meta.kind as u8).hash(&mut h);
        e.meta.size.hash(&mut h);
        e.meta.mtime_ns.hash(&mut h);
        e.meta.ino.hash(&mut h);
    }
    Some(h.finish())
}

/// Polled stand-in for a git directory's events: identity, size and mtime
/// of `HEAD`, `index` and `packed-refs`.
fn git_fingerprint(dir: &JailedDir) -> Option<u64> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for name in GIT_POLL_FILES {
        match dir.git_child(name) {
            Ok(r) => {
                let m = r.meta();
                (m.ino, m.size, m.mtime_ns, m.ctime_ns).hash(&mut h);
            }
            Err(_) => 0u8.hash(&mut h),
        }
    }
    Some(h.finish())
}

fn fingerprint(target: &PollTarget, dir: &JailedDir) -> Option<u64> {
    match target {
        PollTarget::Dir(_) => dir_fingerprint(dir),
        PollTarget::Git(_) => git_fingerprint(dir),
    }
}

/// Re-resolve a polled target by its leased path through the jail.
fn resolve_target(tree: &ValidatedTree, target: &PollTarget) -> Option<JailedDir> {
    match target {
        PollTarget::Dir(label) => match tree.folder_dir().resolve(&join_rel(tree.rel(), label)) {
            Ok(Resolved::Dir(d)) => Some(d),
            _ => None,
        },
        PollTarget::Git(which) => {
            let g = discovery::git_dirs(tree)?;
            Some(match which {
                GitWhich::Tree => g.tree_git_dir,
                GitWhich::Main => g.main_git_dir,
            })
        }
    }
}

/// Whether the tree's root still exists at its path as the same directory.
fn tree_present(tree: &ValidatedTree) -> bool {
    let want = tree.root().meta();
    let got = if tree.rel().is_empty() {
        FolderRoot::open(tree.folder_path())
            .ok()
            .map(|f| f.dir().meta())
    } else {
        match tree.folder_dir().resolve(tree.rel()) {
            Ok(Resolved::Dir(d)) => Some(d.meta()),
            _ => None,
        }
    };
    got.is_some_and(|m| m.dev == want.dev && m.ino == want.ino)
}

struct PollJob {
    cid: u64,
    tree: ValidatedTree,
    target: PollTarget,
    ident: (u64, u64),
    fingerprint: Option<u64>,
    missing: bool,
}

enum PollOutcome {
    Same,
    Changed(Option<u64>),
    Replaced((u64, u64), Option<u64>),
    Missing,
}

impl PollJob {
    fn check(&self) -> PollOutcome {
        let Some(dir) = resolve_target(&self.tree, &self.target) else {
            return PollOutcome::Missing;
        };
        let ident = ident_of(&dir);
        let fp = fingerprint(&self.target, &dir);
        if ident != self.ident || self.missing {
            PollOutcome::Replaced(ident, fp)
        } else if fp != self.fingerprint {
            PollOutcome::Changed(fp)
        } else {
            PollOutcome::Same
        }
    }
}

impl Registry {
    fn native_count(&self) -> usize {
        self.native_by_id.len()
    }

    fn polled_count(&self) -> usize {
        self.polled_by_key.len()
    }

    fn new_cover(&mut self, cover: Cover) -> u64 {
        self.next_cover += 1;
        let cid = self.next_cover;
        self.covers.insert(cid, cover);
        cid
    }

    /// Cover `dir` for `lease_id` (sub label `label`): share an existing
    /// cover of the same polled path or the same directory object, else add
    /// a native watch, else poll, else uncovered.
    fn acquire(
        &mut self,
        lease_id: &str,
        label: Option<String>,
        dir: JailedDir,
        tree: &ValidatedTree,
        target: PollTarget,
    ) -> Slot {
        let ident = ident_of(&dir);
        let key = PollKey {
            folder_id: tree.folder_id().to_string(),
            tree: tree.rel().to_string(),
            target: target.clone(),
        };
        let sub = (lease_id.to_string(), label);
        let existing = self
            .polled_by_key
            .get(&key)
            .or_else(|| self.native_by_ident.get(&ident))
            .copied();
        if let Some(cid) = existing
            && let Some(c) = self.covers.get_mut(&cid)
        {
            c.subs.push(sub);
            return Slot::Covered(cid);
        }
        if !self.config.force_polling
            && self.native_count() < self.config.native_budget
            && let Some(native) = self.native.as_mut()
            && let Ok(wd) = native.add(&dir.proc_path())
        {
            if let Some(&cid) = self.native_by_id.get(&wd)
                && let Some(c) = self.covers.get_mut(&cid)
            {
                c.subs.push(sub);
                return Slot::Covered(cid);
            }
            let cid = self.new_cover(Cover {
                kind: CoverKind::Native(wd.clone()),
                ident,
                poll_key: None,
                subs: vec![sub],
            });
            self.native_by_ident.insert(ident, cid);
            self.native_by_id.insert(wd, cid);
            return Slot::Covered(cid);
        }
        if self.polled_count() < self.config.poll_budget {
            let fp = fingerprint(&target, &dir);
            let cid = self.new_cover(Cover {
                kind: CoverKind::Polled(Box::new(Poll {
                    tree: tree.clone(),
                    target,
                    ident,
                    fingerprint: fp,
                    missing: false,
                })),
                ident,
                poll_key: Some(key.clone()),
                subs: vec![sub],
            });
            self.polled_by_key.insert(key, cid);
            return Slot::Covered(cid);
        }
        Slot::Uncovered
    }

    fn acquire_dir(&mut self, lease_id: &str, tree: &ValidatedTree, label: &str) -> Slot {
        let dir = match tree.root().resolve(label) {
            Ok(Resolved::Dir(d)) => d,
            _ => return Slot::Missing,
        };
        #[cfg(test)]
        seam::hit(label);
        self.acquire(
            lease_id,
            Some(label.to_string()),
            dir,
            tree,
            PollTarget::Dir(label.to_string()),
        )
    }

    fn acquire_git(&mut self, lease_id: &str, tree: &ValidatedTree) -> Vec<GitSlot> {
        let Some(g) = discovery::git_dirs(tree) else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (which, dir) in [
            (GitWhich::Tree, g.tree_git_dir),
            (GitWhich::Main, g.main_git_dir),
        ] {
            if !seen.insert(ident_of(&dir)) {
                continue;
            }
            let slot = self.acquire(lease_id, None, dir, tree, PollTarget::Git(which));
            out.push(GitSlot { slot });
        }
        out
    }

    fn remove_cover(&mut self, cid: u64) {
        let Some(c) = self.covers.remove(&cid) else {
            return;
        };
        match c.kind {
            CoverKind::Native(wd) => {
                self.native_by_id.remove(&wd);
                if self.native_by_ident.get(&c.ident) == Some(&cid) {
                    self.native_by_ident.remove(&c.ident);
                }
                if let Some(n) = self.native.as_mut() {
                    n.remove(wd);
                }
            }
            CoverKind::Polled(_) => {
                if let Some(k) = c.poll_key {
                    self.polled_by_key.remove(&k);
                }
            }
        }
    }

    fn release(&mut self, lease_id: &str, slot: Slot, label: Option<&str>) {
        let Slot::Covered(cid) = slot else {
            return;
        };
        let Some(c) = self.covers.get_mut(&cid) else {
            return;
        };
        if let Some(pos) = c
            .subs
            .iter()
            .position(|(l, lab)| l == lease_id && lab.as_deref() == label)
        {
            c.subs.remove(pos);
        }
        if c.subs.is_empty() {
            self.remove_cover(cid);
        }
    }

    /// Replace the lease's directory set (and its git coverage). New
    /// coverage is taken before the old is released, so a directory in
    /// both sets never loses its watch.
    fn assign(&mut self, lease_id: &str, labels: &[String]) {
        let Some(l) = self.leases.get_mut(lease_id) else {
            return;
        };
        let tree = l.tree.clone();
        let old_dirs = std::mem::take(&mut l.dirs);
        let old_git = std::mem::take(&mut l.git);
        let dirs: Vec<DirSlot> = labels
            .iter()
            .map(|label| DirSlot {
                label: label.clone(),
                slot: self.acquire_dir(lease_id, &tree, label),
            })
            .collect();
        let git = self.acquire_git(lease_id, &tree);
        for d in old_dirs {
            self.release(lease_id, d.slot, Some(&d.label));
        }
        for g in old_git {
            self.release(lease_id, g.slot, None);
        }
        if let Some(l) = self.leases.get_mut(lease_id) {
            l.dirs = dirs;
            l.git = git;
        }
    }

    /// Re-resolve every directory whose coverage was lost, missing or
    /// over budget, or whose kernel watch no longer sits on the directory
    /// at its leased path, so the reply's `mode` is the coverage that
    /// exists now.
    fn repair(&mut self, lease_id: &str) {
        let Some(l) = self.leases.get_mut(lease_id) else {
            return;
        };
        let tree = l.tree.clone();
        let mut dirs = std::mem::take(&mut l.dirs);
        let git_broken = l.git.iter().any(|g| !matches!(g.slot, Slot::Covered(_)))
            || (l.git.is_empty() && l.repo.is_some());
        let mut moved = Vec::new();
        for d in &mut dirs {
            let redo = match d.slot {
                Slot::Covered(cid) => self.native_moved(cid, &tree, &d.label),
                _ => true,
            };
            if redo {
                let old = d.slot;
                d.slot = self.acquire_dir(lease_id, &tree, &d.label);
                if matches!(old, Slot::Covered(_)) {
                    moved.push((old, d.label.clone()));
                }
            }
        }
        for (slot, label) in moved {
            self.release(lease_id, slot, Some(&label));
        }
        let new_git = git_broken.then(|| self.acquire_git(lease_id, &tree));
        let old_git = match (new_git, self.leases.get_mut(lease_id)) {
            (Some(g), Some(l)) => Some(std::mem::replace(&mut l.git, g)),
            _ => None,
        };
        if let Some(l) = self.leases.get_mut(lease_id) {
            l.dirs = dirs;
        }
        for g in old_git.into_iter().flatten() {
            self.release(lease_id, g.slot, None);
        }
    }

    /// Whether a native cover no longer sits on the directory at the
    /// leased path. Renaming an ancestor moves the watched directory
    /// without `IN_MOVE_SELF` on its own watch, so renewal checks the
    /// identity again. Polled covers re-resolve on every pass already.
    fn native_moved(&self, cid: u64, tree: &ValidatedTree, label: &str) -> bool {
        let Some(c) = self.covers.get(&cid) else {
            return true;
        };
        if !matches!(c.kind, CoverKind::Native(_)) {
            return false;
        }
        match tree.folder_dir().resolve(&join_rel(tree.rel(), label)) {
            Ok(Resolved::Dir(d)) => ident_of(&d) != c.ident,
            _ => true,
        }
    }

    fn drop_lease(&mut self, lease_id: &str) {
        let Some(l) = self.leases.remove(lease_id) else {
            return;
        };
        for d in l.dirs {
            self.release(lease_id, d.slot, Some(&d.label));
        }
        for g in l.git {
            self.release(lease_id, g.slot, None);
        }
    }

    fn sweep(&mut self, now: Instant) {
        let expired: Vec<String> = self
            .leases
            .iter()
            .filter(|(_, l)| l.expires <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.drop_lease(&id);
        }
    }

    /// Keep at most [`MAX_LEASES_PER_USER`] leases per user, dropping the
    /// least recently renewed (never `keep`).
    fn enforce_user_cap(&mut self, user_id: &str, keep: &str) {
        loop {
            let mine: Vec<(&String, &Lease)> = self
                .leases
                .iter()
                .filter(|(_, l)| l.owner.user_id == user_id)
                .collect();
            if mine.len() <= MAX_LEASES_PER_USER {
                return;
            }
            let Some(oldest) = mine
                .iter()
                .filter(|(id, _)| id.as_str() != keep)
                .min_by_key(|(_, l)| l.renewed)
                .map(|(id, _)| (*id).clone())
            else {
                return;
            };
            self.drop_lease(&oldest);
        }
    }

    fn mode_of(&self, l: &Lease) -> (Mode, Option<String>) {
        let mut polled = false;
        let mut off = false;
        for slot in l
            .dirs
            .iter()
            .map(|d| d.slot)
            .chain(l.git.iter().map(|g| g.slot))
        {
            match slot {
                Slot::Uncovered => off = true,
                Slot::Covered(cid) => {
                    if matches!(
                        self.covers.get(&cid).map(|c| &c.kind),
                        Some(CoverKind::Polled(_))
                    ) {
                        polled = true;
                    }
                }
                Slot::Missing | Slot::Lost => {}
            }
        }
        if off {
            (Mode::Off, Some(OFF_REASON.to_string()))
        } else if polled {
            let reason = if self.config.force_polling {
                FORCED_POLLING_REASON
            } else {
                POLLING_REASON
            };
            (Mode::Polling, Some(reason.to_string()))
        } else {
            (Mode::Live, None)
        }
    }

    fn reply(&self, lease_id: &str, reset: bool) -> Option<LeaseReply> {
        let l = self.leases.get(lease_id)?;
        let (mode, reason) = self.mode_of(l);
        Some(LeaseReply {
            lease_id: lease_id.to_string(),
            epoch: l.epoch,
            seq: l.seq,
            mode,
            reason,
            reset,
        })
    }

    /// Change hints for every lease of a cover: its leased label, or for a
    /// git directory `Git` on every lease of the same repository.
    fn change_hints(&self, cid: u64, out: &mut Hints) {
        let Some(c) = self.covers.get(&cid) else {
            return;
        };
        let mut git_leases = BTreeSet::new();
        for (lease, label) in &c.subs {
            match label {
                Some(l) => out.push((lease.clone(), Hint::Dir(l.clone()))),
                None => {
                    git_leases.insert(lease.clone());
                }
            }
        }
        let mut repos = HashSet::new();
        for lease in &git_leases {
            if let Some(l) = self.leases.get(lease)
                && let Some(r) = &l.repo
            {
                repos.insert((l.folder_id.clone(), r.clone()));
            }
        }
        for (id, l) in &self.leases {
            let same_repo = l
                .repo
                .as_ref()
                .is_some_and(|r| repos.contains(&(l.folder_id.clone(), r.clone())));
            if same_repo || git_leases.contains(id) {
                out.push((id.clone(), Hint::Git));
            }
        }
    }

    /// `Stale` for every lease of a cover.
    fn stale_hints(&self, cid: u64, out: &mut Hints) {
        let Some(c) = self.covers.get(&cid) else {
            return;
        };
        let leases: BTreeSet<&String> = c.subs.iter().map(|(l, _)| l).collect();
        for l in leases {
            out.push((l.clone(), Hint::Stale));
        }
    }

    fn on_native(&mut self, wd: Option<os::NativeId>, kind: os::RawKind) -> Hints {
        let mut out = Vec::new();
        if kind == os::RawKind::Overflow {
            for id in self.leases.keys() {
                out.push((id.clone(), Hint::Stale));
            }
            return out;
        }
        let Some(cid) = wd.and_then(|wd| self.native_by_id.get(&wd).copied()) else {
            return out;
        };
        match kind {
            os::RawKind::Change => self.change_hints(cid, &mut out),
            os::RawKind::Lost => {
                self.stale_hints(cid, &mut out);
                for l in self.leases.values_mut() {
                    for s in l
                        .dirs
                        .iter_mut()
                        .map(|d| &mut d.slot)
                        .chain(l.git.iter_mut().map(|g| &mut g.slot))
                    {
                        if *s == Slot::Covered(cid) {
                            *s = Slot::Lost;
                        }
                    }
                }
                self.remove_cover(cid);
            }
            os::RawKind::Overflow => {}
        }
        out
    }

    fn poll_jobs(&self) -> Vec<PollJob> {
        self.covers
            .iter()
            .filter_map(|(cid, c)| match &c.kind {
                CoverKind::Polled(p) => Some(PollJob {
                    cid: *cid,
                    tree: p.tree.clone(),
                    target: p.target.clone(),
                    ident: p.ident,
                    fingerprint: p.fingerprint,
                    missing: p.missing,
                }),
                CoverKind::Native(_) => None,
            })
            .collect()
    }

    fn apply_poll(&mut self, results: Vec<(u64, PollOutcome)>) -> Hints {
        let mut out = Vec::new();
        for (cid, outcome) in results {
            let Some(c) = self.covers.get_mut(&cid) else {
                continue;
            };
            let CoverKind::Polled(p) = &mut c.kind else {
                continue;
            };
            let (changed, stale) = match outcome {
                PollOutcome::Same => (false, false),
                PollOutcome::Changed(fp) => {
                    p.fingerprint = fp;
                    (true, false)
                }
                PollOutcome::Replaced(ident, fp) => {
                    p.ident = ident;
                    p.fingerprint = fp;
                    p.missing = false;
                    c.ident = ident;
                    (true, true)
                }
                PollOutcome::Missing => {
                    let first = !p.missing;
                    p.missing = true;
                    (false, first)
                }
            };
            if stale {
                self.stale_hints(cid, &mut out);
            }
            if changed {
                self.change_hints(cid, &mut out);
            }
        }
        out
    }
}

/// Test seam between resolving a leased directory and adding its watch.
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::RefCell;

    type Hook = Box<dyn FnMut(&str)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            HOOK.with(|h| *h.borrow_mut() = None);
        }
    }

    pub fn set(f: impl FnMut(&str) + 'static) -> Guard {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
        Guard
    }

    pub(super) fn hit(label: &str) {
        HOOK.with(|h| {
            if let Some(f) = h.borrow_mut().as_mut() {
                f(label);
            }
        });
    }
}

/// Lease registry, kernel watches, polling and frame emission. Lives in
/// `AppState::folder_watch`.
pub struct FolderWatch {
    reg: Mutex<Registry>,
    hints_tx: mpsc::UnboundedSender<(String, Hint)>,
    hints_rx: Mutex<Option<mpsc::UnboundedReceiver<(String, Hint)>>>,
    auth_cache: Mutex<HashMap<String, (Instant, bool)>>,
    started: AtomicBool,
}

impl std::fmt::Debug for FolderWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderWatch").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The auth session row exists, is unexpired, and its user is an admin.
pub async fn auth_session_is_live_admin(state: &AppState, auth_session_id: &str) -> bool {
    let Ok(Some(s)) = state.db.get_auth_session(auth_session_id).await else {
        return false;
    };
    if s.expires_at.saturating_mul(1000) <= grants::now_ms() {
        return false;
    }
    matches!(state.db.get_user(&s.user_id).await, Ok(Some(u)) if u.role == "admin")
}

impl FolderWatch {
    pub fn new() -> Arc<Self> {
        let (hints_tx, hints_rx) = mpsc::unbounded_channel();
        Arc::new(Self {
            reg: Mutex::new(Registry::default()),
            hints_tx,
            hints_rx: Mutex::new(Some(hints_rx)),
            auth_cache: Mutex::new(HashMap::new()),
            started: AtomicBool::new(false),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Registry> {
        lock(&self.reg)
    }

    fn send(&self, hints: Hints) {
        for h in hints {
            let _ = self.hints_tx.send(h);
        }
    }

    /// Start the watcher's tasks: the inotify reader, the coalescer driver
    /// and the poller / sweeper. Called once from `server.rs` at boot.
    pub fn start(self: &Arc<Self>, state: Arc<AppState>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        if std::env::var(FORCE_POLLING_ENV).is_ok_and(|v| force_polling_value(&v)) {
            tracing::info!("{FORCE_POLLING_ENV} set: file browser folders are polled");
            self.lock().config.force_polling = true;
        }
        #[cfg(target_os = "linux")]
        match os::init() {
            Ok((native, stream)) => {
                self.lock().native = Some(native);
                tokio::spawn(self.clone().native_loop(stream));
            }
            Err(e) => {
                tracing::warn!("file browser: inotify unavailable ({e}); folders are polled");
            }
        }
        if let Some(rx) = lock(&self.hints_rx).take() {
            tokio::spawn(self.clone().drive(state, rx));
        }
        tokio::spawn(self.clone().poll_loop());
    }

    /// Create, renew or re-target a lease (`POST .../watch`). Does blocking
    /// jail work: call it off the async runtime. Watches are registered
    /// before it returns.
    pub fn lease(&self, owner: &Owner, req: &LeaseRequest, tree: ValidatedTree) -> LeaseReply {
        let now = Instant::now();
        let mut reg = self.lock();
        reg.sweep(now);
        let folder_id = tree.folder_id().to_string();
        let mut labels: Vec<String> = Vec::new();
        for d in &req.dirs {
            if !labels.contains(d) {
                labels.push(d.clone());
            }
        }
        let known = req
            .lease_id
            .as_deref()
            .filter(|id| {
                reg.leases.get(*id).is_some_and(|l| {
                    l.owner.auth_session_id == owner.auth_session_id && l.folder_id == folder_id
                })
            })
            .map(str::to_string);
        let Some(id) = known else {
            let id = uuid::Uuid::new_v4().simple().to_string();
            reg.leases.insert(
                id.clone(),
                Lease {
                    owner: owner.clone(),
                    folder_id,
                    repo: repo_of(&tree),
                    tree,
                    epoch: req.epoch,
                    seq: 0,
                    dirs: Vec::new(),
                    git: Vec::new(),
                    expires: now + LEASE_TTL,
                    renewed: now,
                },
            );
            reg.enforce_user_cap(&owner.user_id, &id);
            reg.assign(&id, &labels);
            return reg.reply(&id, true).expect("lease just inserted");
        };
        let current = reg.leases.get(&id).map(|l| l.epoch).unwrap_or_default();
        if req.epoch < current {
            return reg.reply(&id, false).expect("lease exists");
        }
        if let Some(l) = reg.leases.get_mut(&id) {
            l.expires = now + LEASE_TTL;
            l.renewed = now;
            if req.epoch > current {
                l.epoch = req.epoch;
                l.repo = repo_of(&tree);
                l.tree = tree;
            }
        }
        if req.epoch > current {
            reg.assign(&id, &labels);
        } else {
            reg.repair(&id);
        }
        reg.reply(&id, false).expect("lease exists")
    }

    /// `DELETE .../watch/{lease_id}`: drop the lease if `auth_session_id`
    /// holds it; anything else is silently ignored.
    pub fn remove_lease(&self, lease_id: &str, auth_session_id: &str) {
        let mut reg = self.lock();
        let owned = reg
            .leases
            .get(lease_id)
            .is_some_and(|l| l.owner.auth_session_id == auth_session_id);
        if owned {
            reg.drop_lease(lease_id);
        }
    }

    /// WebSocket gate for a `files-lease:<id>` topic: the lease exists, is
    /// unexpired, and was created by this auth session.
    pub fn may_subscribe(&self, topic_id: &str, auth_session_id: &str) -> bool {
        let Some(id) = topic_id.strip_prefix(TOPIC_PREFIX) else {
            return false;
        };
        let now = Instant::now();
        self.lock()
            .leases
            .get(id)
            .is_some_and(|l| l.owner.auth_session_id == auth_session_id && l.expires > now)
    }

    /// The lease's current `seq` (for the `files-lease-ready` frame).
    pub fn seq_of(&self, topic_id: &str) -> Option<u64> {
        let id = topic_id.strip_prefix(TOPIC_PREFIX)?;
        self.lock().leases.get(id).map(|l| l.seq)
    }

    #[cfg(target_os = "linux")]
    async fn native_loop(self: Arc<Self>, mut stream: os::EventStream) {
        use futures_util::StreamExt;
        while let Some(ev) = stream.next().await {
            match ev {
                Ok(ev) => {
                    let kind = os::classify(ev.mask);
                    let hints = self.lock().on_native(Some(ev.wd), kind);
                    self.send(hints);
                }
                Err(e) => {
                    tracing::warn!("file browser: inotify read failed: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    async fn drive(
        self: Arc<Self>,
        state: Arc<AppState>,
        mut rx: mpsc::UnboundedReceiver<(String, Hint)>,
    ) {
        let mut co: Coalescer<String> = Coalescer::new();
        loop {
            let wake = co
                .next_deadline()
                .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(3600));
            tokio::select! {
                m = rx.recv() => match m {
                    Some((lease, hint)) => co.push(tokio::time::Instant::now(), lease, hint),
                    None => return,
                },
                _ = tokio::time::sleep_until(wake) => {}
            }
            for (lease, batch) in co.take_due(tokio::time::Instant::now()) {
                self.emit(&state, &lease, batch).await;
            }
        }
    }

    async fn poll_loop(self: Arc<Self>) {
        let mut iv = tokio::time::interval(POLL_INTERVAL);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            iv.tick().await;
            self.lock().sweep(Instant::now());
            self.poll_pass().await;
        }
    }

    /// One polling pass: re-resolve and fingerprint every polled directory
    /// off the registry lock, then turn differences into hints.
    async fn poll_pass(&self) {
        let jobs = self.lock().poll_jobs();
        if jobs.is_empty() {
            return;
        }
        let results = tokio::task::spawn_blocking(move || {
            jobs.into_iter()
                .map(|j| (j.cid, j.check()))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let hints = self.lock().apply_poll(results);
        self.send(hints);
    }

    async fn auth_ok(&self, state: &AppState, auth_session_id: &str) -> bool {
        let ttl = self.lock().config.auth_ttl;
        if let Some(&(at, ok)) = lock(&self.auth_cache).get(auth_session_id)
            && at.elapsed() < ttl
        {
            return ok;
        }
        let ok = auth_session_is_live_admin(state, auth_session_id).await;
        let mut cache = lock(&self.auth_cache);
        if cache.len() > 1024 {
            cache.retain(|_, (at, _)| at.elapsed() < ttl);
        }
        cache.insert(auth_session_id.to_string(), (Instant::now(), ok));
        ok
    }

    /// Drop the git status cache of every tree of the repo.
    async fn invalidate_repo(
        &self,
        state: &AppState,
        folder_id: &str,
        repo: Option<&str>,
        tree: &str,
    ) {
        let mut trees: HashSet<String> = HashSet::from([tree.to_string()]);
        if let Some(repo) = repo {
            {
                let reg = self.lock();
                for l in reg.leases.values() {
                    if l.folder_id == folder_id && l.repo.as_deref() == Some(repo) {
                        trees.insert(l.tree.rel().to_string());
                    }
                }
            }
            if let Ok(snap) = discovery::snapshot(state, folder_id).await {
                for r in snap.repos.iter().filter(|r| r.path == repo) {
                    trees.insert(r.path.clone());
                    for t in &r.trees {
                        trees.insert(t.path.clone());
                    }
                }
            }
        }
        for t in trees {
            git::invalidate(folder_id, &t);
        }
    }

    /// Send one lease's batch, after confirming the lease still exists and
    /// its auth session is still a live admin login (else drop the lease).
    async fn emit(&self, state: &AppState, lease_id: &str, mut batch: Batch) {
        let info = self.lock().leases.get(lease_id).map(|l| {
            (
                l.owner.auth_session_id.clone(),
                l.folder_id.clone(),
                l.tree.clone(),
                l.repo.clone(),
            )
        });
        let Some((auth_session_id, folder_id, tree, repo)) = info else {
            return;
        };
        if !self.auth_ok(state, &auth_session_id).await {
            self.lock().drop_lease(lease_id);
            return;
        }
        if batch.stale && !batch.tree_gone {
            let t = tree.clone();
            let present = tokio::task::spawn_blocking(move || tree_present(&t))
                .await
                .unwrap_or(true);
            if !present {
                batch.tree_gone = true;
            }
        }
        if batch.count > 0 || batch.stale {
            git::invalidate(&folder_id, tree.rel());
        }
        if batch.git {
            self.invalidate_repo(state, &folder_id, repo.as_deref(), tree.rel())
                .await;
        }
        let data = {
            let mut reg = self.lock();
            let Some(l) = reg.leases.get(lease_id) else {
                return;
            };
            let (mode, _) = reg.mode_of(l);
            let leased: HashSet<&str> = l.dirs.iter().map(|d| d.label.as_str()).collect();
            let dirs: Vec<&String> = batch
                .dirs
                .iter()
                .filter(|d| leased.contains(d.as_str()))
                .collect();
            let mut data = serde_json::json!({
                "lease_id": lease_id,
                "epoch": l.epoch,
                "seq": l.seq + 1,
                "tree": l.tree.rel(),
                "dirs": dirs,
                "git": batch.git,
                "count": batch.count,
                "mode": mode,
            });
            if batch.stale {
                data["stale"] = serde_json::Value::Bool(true);
            }
            if batch.tree_gone {
                data["tree_gone"] = serde_json::Value::Bool(true);
            }
            if let Some(l) = reg.leases.get_mut(lease_id) {
                l.seq += 1;
            }
            data
        };
        state.broadcaster.broadcast(WsEvent {
            event_type: FRAME_EVENT.to_string(),
            session_id: topic(lease_id),
            data,
        });
    }
}

#[cfg(test)]
impl FolderWatch {
    pub(crate) fn set_force_polling(&self, on: bool) {
        self.lock().config.force_polling = on;
    }

    pub(crate) fn set_budgets(&self, native: usize, polled: usize) {
        let mut reg = self.lock();
        reg.config.native_budget = native;
        reg.config.poll_budget = polled;
    }

    pub(crate) fn set_auth_ttl(&self, ttl: Duration) {
        self.lock().config.auth_ttl = ttl;
    }

    /// (native watches, polled directories) in use.
    pub(crate) fn counts(&self) -> (usize, usize) {
        let reg = self.lock();
        (reg.native_count(), reg.polled_count())
    }

    pub(crate) fn has_lease(&self, lease_id: &str) -> bool {
        self.lock().leases.contains_key(lease_id)
    }

    pub(crate) fn force_expire(&self, lease_id: &str) {
        if let Some(l) = self.lock().leases.get_mut(lease_id) {
            l.expires = Instant::now();
        }
    }

    pub(crate) fn sweep_now(&self) {
        self.lock().sweep(Instant::now());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests;

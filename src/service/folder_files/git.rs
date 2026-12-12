//! Git status, worktree heads and change lists for the file browser.
//!
//! Git runs the way the Repos page already runs it (`service::repo_diff`):
//! through [`crate::sandbox::git_command_tokio`] (hooks, fsmonitor and pager
//! off, scrubbed environment). That is not a read-only sandbox: a repo's
//! own configuration (a filter) can still run a program — the accepted risk
//! D9 of `design/file-browser/BUILD-PLAN.md`. On top of the helper every
//! run here is bounded ([`run_bounded`]): 4 children at once, 2 s wait for
//! a slot, 5 s run time, its own process group (killed and reaped as a
//! whole on timeout, cut-off or cancellation), stdout cut at 8 MiB, stderr
//! capped at 64 KiB, `GIT_OPTIONAL_LOCKS=0`, and `--no-ext-diff
//! --no-textconv` on every diff.
//!
//! Git only ever runs in a tree discovery listed as an `inside` checkout of
//! a repo in the folder ([`ValidatedTree::git_eligible`]); its working
//! directory is the tree's jail handle (`/proc/self/fd/<n>`), so a rename
//! after validation cannot point it elsewhere. Git output is display data:
//! nothing is opened from it.
//!
//! [`tree_status`] (one `status --porcelain=v2` plus one `log -1` per tree)
//! is cached 2 s per `(folder_id, tree)` and dropped by [`invalidate`]. A
//! run that was started before an invalidation never repopulates the cache.

use std::collections::HashMap;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::AsyncReadExt;

use super::jail::ValidatedTree;
use super::{GitMark, GitStatusView};
use crate::state::AppState;

// ── Bounded runner ──────────────────────────────────────────────────────

/// Git children allowed to run at once, server-wide.
pub const MAX_CHILDREN: usize = 4;

static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(MAX_CHILDREN);

/// Bounds on one run (defaults = the plan's values).
#[derive(Debug, Clone, Copy)]
pub struct RunLimits {
    /// Longest wait for one of the [`MAX_CHILDREN`] slots.
    pub queue_wait: Duration,
    /// Longest run time; the whole process group is killed after it.
    pub timeout: Duration,
    /// Stdout is cut off (and the group killed) past this many bytes.
    pub max_stdout: usize,
    /// Stderr kept; the rest is drained and dropped.
    pub max_stderr: usize,
}

impl Default for RunLimits {
    fn default() -> Self {
        Self {
            queue_wait: Duration::from_secs(2),
            timeout: Duration::from_secs(5),
            max_stdout: 8 * 1024 * 1024,
            max_stderr: 64 * 1024,
        }
    }
}

#[derive(Debug)]
pub struct RunOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// True when stdout hit `max_stdout` and the group was killed.
    pub stdout_cut: bool,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// No slot within `queue_wait`.
    Busy,
    /// Ran longer than `timeout`; the group was killed.
    Timeout,
    /// `git` is missing or could not be started; a plain reason.
    Unavailable(String),
}

/// Kills the child's whole process group when dropped while armed. Built
/// right after spawn and dropped before the `Child`, so the unreaped leader
/// still pins the group id when the signal is sent.
struct GroupKill {
    pgid: Option<u32>,
    armed: AtomicBool,
}

impl GroupKill {
    fn kill_now(&self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid
            && let Ok(pgid) = i32::try_from(pgid)
            && pgid > 0
        {
            // SAFETY: plain syscall; a negative pid addresses the group
            // created by `process_group(0)`, pinned by the unreaped leader.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }

    fn disarm(&self) {
        self.armed.store(false, Ordering::SeqCst);
    }
}

impl Drop for GroupKill {
    fn drop(&mut self) {
        if self.armed.load(Ordering::SeqCst) {
            self.kill_now();
        }
    }
}

/// Read stdout up to `max` bytes; past that, kill the group and stop.
async fn read_capped(
    pipe: Option<tokio::process::ChildStdout>,
    max: usize,
    group: &GroupKill,
) -> (Vec<u8>, bool) {
    let Some(mut pipe) = pipe else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => return (out, false),
            Ok(n) => {
                let room = max - out.len();
                if n > room {
                    out.extend_from_slice(&buf[..room]);
                    group.kill_now();
                    return (out, true);
                }
                out.extend_from_slice(&buf[..n]);
            }
        }
    }
}

/// Drain stderr to EOF, keeping the first `max` bytes.
async fn drain_capped(pipe: Option<tokio::process::ChildStderr>, max: usize) -> String {
    let Some(mut pipe) = pipe else {
        return String::new();
    };
    let mut kept = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = max.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Run `cmd` under `limits`. The command is spawned in its own process
/// group; on timeout, stdout cut-off or when this future is dropped the
/// whole group is killed (the leader is then reaped by tokio).
pub async fn run_bounded(
    mut cmd: tokio::process::Command,
    limits: &RunLimits,
) -> Result<RunOutput, RunError> {
    let _permit = match tokio::time::timeout(limits.queue_wait, SLOTS.acquire()).await {
        Ok(Ok(p)) => p,
        _ => return Err(RunError::Busy),
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            RunError::Unavailable("Git is not installed on the server".into())
        } else {
            RunError::Unavailable(format!("Git could not be started: {e}"))
        }
    })?;
    // Declared after `child`, so it is dropped (and kills) first.
    let group = GroupKill {
        pgid: child.id(),
        armed: AtomicBool::new(true),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let work = async {
        let ((out, cut), err) = tokio::join!(
            read_capped(stdout, limits.max_stdout, &group),
            drain_capped(stderr, limits.max_stderr),
        );
        (out, cut, err, child.wait().await)
    };
    match tokio::time::timeout(limits.timeout, work).await {
        Ok((stdout, stdout_cut, stderr, Ok(status))) => {
            group.disarm();
            Ok(RunOutput {
                status,
                stdout,
                stdout_cut,
                stderr,
            })
        }
        Ok((_, _, _, Err(e))) => Err(RunError::Unavailable(format!("Git failed: {e}"))),
        Err(_) => Err(RunError::Timeout),
    }
}

/// Test seam: counts git runs, can delay them or hide the `git` binary.
/// Thread-local, so it only affects the test that set it (tokio tests run
/// on a current-thread runtime, spawned tasks included).
#[cfg(test)]
pub(crate) mod seam {
    use std::cell::RefCell;
    use std::time::Duration;

    #[derive(Default)]
    pub struct Seam {
        /// First git argument (the subcommand) of every run, in order.
        pub runs: Vec<String>,
        /// Sleep this long inside each run before starting git.
        pub delay: Option<Duration>,
        /// Make `git` unfindable (empty `PATH`).
        pub no_git: bool,
    }

    thread_local! {
        static SEAM: RefCell<Option<Seam>> = const { RefCell::new(None) };
    }

    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            SEAM.with(|s| *s.borrow_mut() = None);
        }
    }

    pub fn set(seam: Seam) -> Guard {
        SEAM.with(|s| *s.borrow_mut() = Some(seam));
        Guard
    }

    /// Subcommands run so far on this thread.
    pub fn runs() -> Vec<String> {
        SEAM.with(|s| {
            s.borrow()
                .as_ref()
                .map(|s| s.runs.clone())
                .unwrap_or_default()
        })
    }

    /// Record a run; returns (delay, no_git).
    pub(super) fn hit(sub: &str) -> (Option<Duration>, bool) {
        SEAM.with(|s| match s.borrow_mut().as_mut() {
            Some(s) => {
                s.runs.push(sub.to_string());
                (s.delay, s.no_git)
            }
            None => (None, false),
        })
    }
}

const NOT_A_CHECKOUT: &str = "This folder is not a git checkout";

/// One bounded git run in `tree`, which must be a discovered checkout.
async fn git(tree: &ValidatedTree, args: &[&str]) -> Result<RunOutput, RunError> {
    if !tree.git_eligible() {
        return Err(RunError::Unavailable(NOT_A_CHECKOUT.into()));
    }
    #[cfg(test)]
    let (delay, no_git) = seam::hit(args.first().copied().unwrap_or_default());
    let mut cmd = crate::sandbox::git_command_tokio(tree.abs_path());
    cmd.args(args)
        // The validated directory itself, not its path (see module doc).
        .current_dir(tree.root().proc_path())
        .env("GIT_OPTIONAL_LOCKS", "0");
    // A tree whose `.git` vanished must not fall through to a repository
    // above it.
    if let Some(parent) = tree.abs_path().parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    #[cfg(test)]
    {
        if no_git {
            cmd.env("PATH", "/nonexistent-peckboard-git-seam");
        }
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
    }
    run_bounded(cmd, &RunLimits::default()).await
}

fn run_error_reason(e: &RunError) -> String {
    match e {
        RunError::Busy => "Git is busy; try again in a moment".into(),
        RunError::Timeout => "Git took too long to answer".into(),
        RunError::Unavailable(r) => r.clone(),
    }
}

/// First stderr line, bounded, for a failed run's reason.
fn stderr_reason(prefix: &str, stderr: &str) -> String {
    let line: String = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    if line.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}: {line}")
    }
}

/// A full commit id (hex), else `None` (never passed to git otherwise).
fn commit_id(raw: &str) -> Option<String> {
    let s = raw.trim();
    (matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_string())
}

// ── Status parsing ──────────────────────────────────────────────────────

/// More status records than this → [`GitStatusView::TooMany`].
pub const MAX_MARK_RECORDS: usize = 20_000;
/// Files returned by `changes`.
pub const MAX_CHANGE_FILES: usize = 5_000;

/// One file of `GET .../changes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeStatus {
    Modified,
    Added,
    Untracked,
    Renamed,
    Deleted,
    Conflicted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    pub path: String,
    pub status: ChangeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
}

/// What one `status --porcelain=v2 --branch -z` run says.
#[derive(Debug, Default)]
pub struct ParsedStatus {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub unborn: bool,
    /// Changed-entry records (`1`, `2`, `u`, `?`).
    pub records: usize,
    /// `None` when there were more than [`MAX_MARK_RECORDS`] or the output
    /// was cut off.
    pub markers: Option<HashMap<String, GitMark>>,
    pub files: Vec<ChangedFile>,
    pub files_truncated: bool,
}

/// Status letter pair `XY` of a `1` record.
fn ordinary_status(xy: &[u8]) -> (ChangeStatus, Option<GitMark>) {
    let (x, y) = (xy.first().copied(), xy.get(1).copied());
    if x == Some(b'D') || y == Some(b'D') {
        // Not on disk (or only as a separate untracked record): no marker.
        return (ChangeStatus::Deleted, None);
    }
    if x == Some(b'A') {
        return (ChangeStatus::Added, Some(GitMark::Added));
    }
    (ChangeStatus::Modified, Some(GitMark::Modified))
}

/// Parse `git status --porcelain=v2 --branch -z --untracked-files=all`.
/// `cut`: the output was cut off, so the last record may be partial.
pub fn parse_status(out: &[u8], cut: bool) -> ParsedStatus {
    let mut p = ParsedStatus::default();
    let mut tokens: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    // Complete output ends with NUL (an empty last piece); a cut one ends
    // with a partial record.
    tokens.pop();
    let mut marks: HashMap<String, GitMark> = HashMap::new();
    let mut too_many = cut;
    let mut it = tokens.into_iter();
    fn file(p: &mut ParsedStatus, f: ChangedFile) {
        if p.files.len() < MAX_CHANGE_FILES {
            p.files.push(f);
        } else {
            p.files_truncated = true;
        }
    }
    while let Some(tok) = it.next() {
        let Some((&kind, rest)) = tok.split_first() else {
            continue;
        };
        let rest = rest.strip_prefix(b" ").unwrap_or(rest);
        let (path, mark, status, old): (&[u8], Option<GitMark>, ChangeStatus, Option<&[u8]>) =
            match kind {
                b'#' => {
                    let line = String::from_utf8_lossy(rest);
                    if let Some(oid) = line.strip_prefix("branch.oid ") {
                        if oid == "(initial)" {
                            p.unborn = true;
                        } else {
                            p.head = commit_id(oid);
                        }
                    } else if let Some(head) = line.strip_prefix("branch.head ") {
                        p.branch = (head != "(detached)").then(|| head.to_string());
                    }
                    continue;
                }
                b'1' => {
                    // `1 XY sub mH mI mW hH hI path`
                    let f: Vec<&[u8]> = rest.splitn(8, |b| *b == b' ').collect();
                    if f.len() < 8 {
                        continue;
                    }
                    let (status, mark) = ordinary_status(f[0]);
                    (f[7], mark, status, None)
                }
                b'2' => {
                    // `2 XY sub mH mI mW hH hI Xscore path` NUL `origPath`
                    let f: Vec<&[u8]> = rest.splitn(9, |b| *b == b' ').collect();
                    if f.len() < 9 {
                        continue;
                    }
                    let Some(orig) = it.next() else {
                        continue;
                    };
                    let (path, score) = (f[8], f[7]);
                    if score.first() == Some(&b'C') {
                        (path, Some(GitMark::Added), ChangeStatus::Added, None)
                    } else {
                        (
                            path,
                            Some(GitMark::Renamed),
                            ChangeStatus::Renamed,
                            Some(orig),
                        )
                    }
                }
                b'u' => {
                    // `u XY sub m1 m2 m3 mW h1 h2 h3 path`
                    let f: Vec<&[u8]> = rest.splitn(10, |b| *b == b' ').collect();
                    if f.len() < 10 {
                        continue;
                    }
                    (
                        f[9],
                        Some(GitMark::Conflicted),
                        ChangeStatus::Conflicted,
                        None,
                    )
                }
                b'?' => (
                    rest,
                    Some(GitMark::Untracked),
                    ChangeStatus::Untracked,
                    None,
                ),
                _ => continue,
            };
        p.records += 1;
        if p.records > MAX_MARK_RECORDS {
            too_many = true;
        }
        let display = String::from_utf8_lossy(path).into_owned();
        file(
            &mut p,
            ChangedFile {
                path: display.trim_end_matches('/').to_string(),
                status,
                old_path: old.map(|o| String::from_utf8_lossy(o).into_owned()),
            },
        );
        if too_many {
            continue;
        }
        let mut touched: Vec<&[u8]> = vec![path];
        touched.extend(old);
        for (i, t) in touched.into_iter().enumerate() {
            // Markers only for UTF-8 paths (listing keys are UTF-8 names).
            let Ok(t) = std::str::from_utf8(t) else {
                continue;
            };
            // A trailing `/` is an untracked nested repository: a directory.
            let (t, is_dir) = match t.strip_suffix('/') {
                Some(d) => (d, true),
                None => (t, false),
            };
            let mut prefix = 0;
            while let Some(pos) = t[prefix..].find('/') {
                let dir = &t[..prefix + pos];
                marks.entry(dir.to_string()).or_insert(GitMark::Changed);
                prefix += pos + 1;
            }
            if is_dir {
                marks.insert(t.to_string(), GitMark::Changed);
            } else if i == 0
                && let Some(m) = mark
            {
                marks.insert(t.to_string(), m);
            }
        }
    }
    if cut {
        p.files_truncated = true;
    }
    p.markers = (!too_many).then_some(marks);
    p
}

/// Parse `git diff --name-status -z -M`.
pub fn parse_name_status(out: &[u8], cut: bool) -> (Vec<ChangedFile>, bool) {
    let mut tokens: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    tokens.pop();
    let mut files = Vec::new();
    let mut truncated = cut;
    let mut it = tokens.into_iter();
    let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    while let Some(code) = it.next() {
        let Some(&c) = code.first() else {
            continue;
        };
        let file = match c {
            b'R' | b'C' => {
                let (Some(old), Some(new)) = (it.next(), it.next()) else {
                    break;
                };
                if c == b'R' {
                    ChangedFile {
                        path: s(new),
                        status: ChangeStatus::Renamed,
                        old_path: Some(s(old)),
                    }
                } else {
                    ChangedFile {
                        path: s(new),
                        status: ChangeStatus::Added,
                        old_path: None,
                    }
                }
            }
            _ => {
                let Some(path) = it.next() else {
                    break;
                };
                let status = match c {
                    b'A' => ChangeStatus::Added,
                    b'D' => ChangeStatus::Deleted,
                    b'U' => ChangeStatus::Conflicted,
                    _ => ChangeStatus::Modified,
                };
                ChangedFile {
                    path: s(path),
                    status,
                    old_path: None,
                }
            }
        };
        if files.len() >= MAX_CHANGE_FILES {
            truncated = true;
            break;
        }
        files.push(file);
    }
    (files, truncated)
}

// ── Tree status (cached) ────────────────────────────────────────────────

/// A worktree's state in `GET .../trees`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeState {
    Ok,
    Unborn,
    Missing,
    Timeout,
    Unavailable,
}

/// One tree's git state: heads from the status run itself (current, not
/// the discovery snapshot's), counts, markers and the change list.
#[derive(Debug, Clone)]
pub struct TreeStatus {
    pub state: TreeState,
    /// Plain sentence for `timeout` / `unavailable`.
    pub reason: Option<String>,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub changes: Option<usize>,
    pub last_commit_ms: Option<i64>,
    /// `None`: too many changes to mark (or no status).
    pub markers: Option<Arc<HashMap<String, GitMark>>>,
    pub files: Arc<Vec<ChangedFile>>,
    pub files_truncated: bool,
}

impl TreeStatus {
    fn failed(state: TreeState, reason: String) -> Self {
        Self {
            state,
            reason: Some(reason),
            branch: None,
            head: None,
            changes: None,
            last_commit_ms: None,
            markers: None,
            files: Arc::new(Vec::new()),
            files_truncated: false,
        }
    }

    fn from_run_error(e: &RunError) -> Self {
        let state = match e {
            RunError::Busy | RunError::Timeout => TreeState::Timeout,
            RunError::Unavailable(_) => TreeState::Unavailable,
        };
        Self::failed(state, run_error_reason(e))
    }

    /// Why a change list cannot be given for this tree, if it cannot.
    pub fn unusable_reason(&self, what: &str) -> Option<String> {
        match self.state {
            TreeState::Ok => None,
            TreeState::Unborn => Some(format!("The {what} has no commits yet")),
            TreeState::Missing => Some(format!("The {what}'s directory is missing")),
            TreeState::Timeout | TreeState::Unavailable => Some(
                self.reason
                    .clone()
                    .unwrap_or_else(|| "Git is not available".into()),
            ),
        }
    }
}

const STATUS_ARGS: &[&str] = &[
    "status",
    "--porcelain=v2",
    "--branch",
    "-z",
    "--untracked-files=all",
];

/// Run status (and the HEAD commit date) for `tree`. Never cached here.
async fn compute(tree: &ValidatedTree) -> TreeStatus {
    if !tree.git_eligible() {
        return TreeStatus::failed(TreeState::Unavailable, NOT_A_CHECKOUT.into());
    }
    let out = match git(tree, STATUS_ARGS).await {
        Ok(o) => o,
        Err(e) => return TreeStatus::from_run_error(&e),
    };
    if !out.status.success() && !out.stdout_cut {
        return TreeStatus::failed(
            TreeState::Unavailable,
            stderr_reason("Git could not read this worktree", &out.stderr),
        );
    }
    let p = parse_status(&out.stdout, out.stdout_cut);
    let state = if p.unborn {
        TreeState::Unborn
    } else {
        TreeState::Ok
    };
    // The commit date of exactly the HEAD this status run reported.
    let mut last_commit_ms = None;
    if let (TreeState::Ok, Some(head)) = (state, &p.head)
        && let Ok(o) = git(tree, &["log", "-1", "--format=%ct", head.as_str(), "--"]).await
        && o.status.success()
    {
        last_commit_ms = String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<i64>()
            .ok()
            .map(|s| s * 1000);
    }
    TreeStatus {
        state,
        reason: None,
        branch: p.branch,
        head: p.head,
        changes: (!out.stdout_cut).then_some(p.records),
        last_commit_ms,
        markers: p.markers.map(Arc::new),
        files: Arc::new(p.files),
        files_truncated: p.files_truncated,
    }
}

const CACHE_TTL: Duration = Duration::from_secs(2);
const CACHE_MAX: usize = 256;

type Key = (String, String);

enum Slot {
    Running {
        run: u64,
        rx: tokio::sync::watch::Receiver<Option<Arc<TreeStatus>>>,
    },
    Ready {
        at: Instant,
        value: Arc<TreeStatus>,
    },
}

static CACHE: LazyLock<Mutex<HashMap<Key, Slot>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static RUN_IDS: AtomicU64 = AtomicU64::new(1);

/// The tree's git state, cached 2 s per `(folder_id, tree)`. Concurrent
/// callers share one run, which continues when a caller stops waiting (so
/// a `list` that gave up after 3 s finds the result next time).
pub async fn tree_status(folder_id: &str, tree: &ValidatedTree) -> Arc<TreeStatus> {
    if !tree.git_eligible() {
        return Arc::new(TreeStatus::failed(
            TreeState::Unavailable,
            NOT_A_CHECKOUT.into(),
        ));
    }
    let key: Key = (folder_id.to_string(), tree.rel().to_string());
    let mut rx = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match cache.get(&key) {
            Some(Slot::Ready { at, value }) if at.elapsed() < CACHE_TTL => return value.clone(),
            Some(Slot::Running { rx, .. }) => rx.clone(),
            _ => {
                if cache.len() >= CACHE_MAX {
                    cache.retain(|_, s| match s {
                        Slot::Ready { at, .. } => at.elapsed() < CACHE_TTL,
                        Slot::Running { .. } => true,
                    });
                }
                let run = RUN_IDS.fetch_add(1, Ordering::Relaxed);
                let (tx, rx) = tokio::sync::watch::channel(None);
                cache.insert(
                    key.clone(),
                    Slot::Running {
                        run,
                        rx: rx.clone(),
                    },
                );
                let tree = tree.clone();
                tokio::spawn(async move {
                    let value = Arc::new(compute(&tree).await);
                    {
                        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
                        // Only our own run may fill the slot: after an
                        // `invalidate` (slot removed or replaced) the result
                        // reaches the callers already waiting, never the cache.
                        if matches!(cache.get(&key), Some(Slot::Running { run: r, .. }) if *r == run)
                        {
                            cache.insert(
                                key,
                                Slot::Ready {
                                    at: Instant::now(),
                                    value: value.clone(),
                                },
                            );
                        }
                    }
                    let _ = tx.send(Some(value));
                });
                rx
            }
        }
    };
    match rx.wait_for(Option::is_some).await {
        Ok(v) => v.clone().unwrap_or_else(|| {
            Arc::new(TreeStatus::failed(
                TreeState::Unavailable,
                "Git status failed".into(),
            ))
        }),
        Err(_) => Arc::new(TreeStatus::failed(
            TreeState::Unavailable,
            "Git status failed".into(),
        )),
    }
}

/// Status markers for `tree`, keyed by tree-relative path. `listing` waits
/// for this at most 3 s.
pub async fn status_for(_state: &AppState, folder_id: &str, tree: &ValidatedTree) -> GitStatusView {
    let st = tree_status(folder_id, tree).await;
    match st.state {
        TreeState::Ok | TreeState::Unborn => match &st.markers {
            Some(m) => GitStatusView::Markers(m.clone()),
            None => GitStatusView::TooMany,
        },
        _ => GitStatusView::Unavailable {
            reason: st.reason.clone().unwrap_or_default(),
        },
    }
}

/// Drop cached status for `(folder_id, tree)`. A run already in flight
/// still answers its waiters but does not refill the cache.
pub fn invalidate(folder_id: &str, tree: &str) {
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(folder_id.to_string(), tree.to_string()));
}

// ── Changes ─────────────────────────────────────────────────────────────

/// `GET .../changes` body.
#[derive(Debug, Clone, Serialize)]
pub struct ChangesResponse {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub files: Vec<ChangedFile>,
    pub truncated: bool,
}

impl ChangesResponse {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
            files: Vec::new(),
            truncated: false,
        }
    }
}

/// Working-tree changes of `tree`, deleted files included. An unborn,
/// missing, timed-out or unavailable tree → `available: false`.
pub async fn changes(folder_id: &str, tree: &ValidatedTree) -> ChangesResponse {
    let st = tree_status(folder_id, tree).await;
    if let Some(reason) = st.unusable_reason("worktree") {
        return ChangesResponse::unavailable(reason);
    }
    ChangesResponse {
        available: true,
        reason: None,
        files: st.files.as_ref().clone(),
        truncated: st.files_truncated,
    }
}

/// Differences of `tree` from `base`'s HEAD commit, read now (never from a
/// cache), plus `tree`'s untracked files as `added`. The caller has
/// checked that both are worktrees of the same repo.
pub async fn compare(
    folder_id: &str,
    tree: &ValidatedTree,
    base: &ValidatedTree,
) -> ChangesResponse {
    if !tree.git_eligible() || !base.git_eligible() {
        return ChangesResponse::unavailable(NOT_A_CHECKOUT);
    }
    let base_head = match git(base, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).await {
        Ok(o) if o.status.success() => match commit_id(&String::from_utf8_lossy(&o.stdout)) {
            Some(id) => id,
            None => return ChangesResponse::unavailable("Git did not report the base commit"),
        },
        Ok(_) => return ChangesResponse::unavailable("The base worktree has no commits yet"),
        Err(e) => return ChangesResponse::unavailable(run_error_reason(&e)),
    };
    let st = tree_status(folder_id, tree).await;
    if let Some(reason) = st.unusable_reason("worktree") {
        return ChangesResponse::unavailable(reason);
    }
    let out = match git(
        tree,
        &[
            "diff",
            "--name-status",
            "-z",
            "-M",
            "--no-ext-diff",
            "--no-textconv",
            base_head.as_str(),
            "--",
        ],
    )
    .await
    {
        Ok(o) if o.status.success() || o.stdout_cut => o,
        Ok(o) => {
            return ChangesResponse::unavailable(stderr_reason(
                "Git could not compare the worktrees",
                &o.stderr,
            ));
        }
        Err(e) => return ChangesResponse::unavailable(run_error_reason(&e)),
    };
    let (mut files, mut truncated) = parse_name_status(&out.stdout, out.stdout_cut);
    for f in st
        .files
        .iter()
        .filter(|f| f.status == ChangeStatus::Untracked)
    {
        if files.len() >= MAX_CHANGE_FILES {
            truncated = true;
            break;
        }
        files.push(ChangedFile {
            path: f.path.clone(),
            status: ChangeStatus::Added,
            old_path: None,
        });
    }
    ChangesResponse {
        available: true,
        reason: None,
        files,
        truncated: truncated || st.files_truncated,
    }
}

/// Fixtures shared with the route tests (`routes::folder_files::trees`):
/// real repositories in temporary directories.
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use crate::auth::middleware::tests::{seed_authenticated_user, test_state};
    use crate::db::models::NewFolder;
    use crate::service::folder_files::discovery;
    use crate::service::folder_files::jail::ValidatedTree;
    use crate::state::AppState;

    /// Run git in `dir` (hardened helper: a `GIT_DIR` inherited from a
    /// commit hook must not retarget it).
    pub fn git_raw(dir: &Path, args: &[&str]) -> std::process::Output {
        crate::sandbox::git_command(dir)
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .expect("git")
    }

    /// [`git_raw`], panicking on failure; trimmed stdout.
    pub fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = git_raw(dir, args);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub fn write(path: &Path, text: &str) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    /// `git init -b main` at `dir`, `files` written and committed.
    pub fn repo(dir: &Path, files: &[(&str, &str)]) {
        std::fs::create_dir_all(dir).unwrap();
        git_ok(dir, &["init", "-q", "-b", "main"]);
        write(&dir.join(".git/info/exclude"), ".peckboard/\n");
        if files.is_empty() {
            return;
        }
        for (name, text) in files {
            write(&dir.join(name), text);
        }
        git_ok(dir, &["add", "-A"]);
        git_ok(dir, &["commit", "-q", "-m", "init"]);
    }

    /// A registered folder at `<tmp>/f` (so `<tmp>/...` is outside it).
    pub struct Env {
        _data: tempfile::TempDir,
        root: tempfile::TempDir,
        pub state: Arc<AppState>,
        pub token: String,
        pub id: String,
        pub folder: PathBuf,
    }

    impl Env {
        /// The folder is `<tmp>/<sub>`.
        pub async fn at(sub: &str) -> Self {
            let data = tempfile::tempdir().unwrap();
            let root = tempfile::tempdir().unwrap();
            let folder = root.path().join(sub);
            std::fs::create_dir_all(&folder).unwrap();
            let state = test_state(data.path());
            let token = seed_authenticated_user(&state, "admin").await;
            let id = uuid::Uuid::new_v4().to_string();
            state
                .db
                .create_folder(NewFolder {
                    id: id.clone(),
                    name: "f".into(),
                    path: folder.to_string_lossy().into_owned(),
                    created_at: chrono::Utc::now().to_rfc3339(),
                })
                .await
                .unwrap();
            Self {
                _data: data,
                root,
                state,
                token,
                id,
                folder,
            }
        }

        pub async fn new() -> Self {
            Self::at("f").await
        }

        /// The temporary directory holding the folder (outside it).
        pub fn outside(&self) -> &Path {
            self.root.path()
        }

        pub async fn tree(&self, rel: &str) -> ValidatedTree {
            discovery::validate_tree(&self.state, &self.id, rel)
                .await
                .unwrap_or_else(|e| panic!("tree {rel:?}: {e}"))
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant, SystemTime};

    use super::test_support::{Env, git_ok, git_raw, repo, write};
    use super::*;
    use crate::sandbox::{SandboxedTokioCommand, SpawnScope};

    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";

    fn status_bytes(records: &[String]) -> Vec<u8> {
        let mut out = Vec::new();
        for r in records {
            out.extend_from_slice(r.as_bytes());
            out.push(0);
        }
        out
    }

    #[test]
    fn folder_files_git_parse_status_records() {
        let out = status_bytes(&[
            format!("# branch.oid {H1}"),
            "# branch.head main".into(),
            format!("1 .M N... 100644 100644 100644 {H1} {H1} a b\"c.txt"),
            format!("1 A. N... 000000 100644 100644 {H2} {H1} new.txt"),
            format!("1 D. N... 100644 000000 000000 {H1} {H2} sub/gone.txt"),
            format!("2 R. N... 100644 100644 100644 {H1} {H1} R100 dir/new name.txt"),
            "old name.txt".into(),
            format!("u UU N... 100644 100644 100644 100644 {H1} {H1} {H1} c.txt"),
            "? untracked dir/u.txt".into(),
            "? nested/repo/".into(),
        ]);
        let p = parse_status(&out, false);
        assert_eq!(p.head.as_deref(), Some(H1));
        assert_eq!(p.branch.as_deref(), Some("main"));
        assert!(!p.unborn);
        assert_eq!(p.records, 7);
        let m = p.markers.expect("markers");
        let get = |k: &str| m.get(k).copied();
        assert_eq!(get("a b\"c.txt"), Some(GitMark::Modified));
        assert_eq!(get("new.txt"), Some(GitMark::Added));
        assert_eq!(get("sub/gone.txt"), None);
        assert_eq!(get("sub"), Some(GitMark::Changed));
        assert_eq!(get("dir/new name.txt"), Some(GitMark::Renamed));
        assert_eq!(get("dir"), Some(GitMark::Changed));
        assert_eq!(get("old name.txt"), None);
        assert_eq!(get("c.txt"), Some(GitMark::Conflicted));
        assert_eq!(get("untracked dir/u.txt"), Some(GitMark::Untracked));
        assert_eq!(get("untracked dir"), Some(GitMark::Changed));
        assert_eq!(get("nested/repo"), Some(GitMark::Changed));
        assert_eq!(get("nested"), Some(GitMark::Changed));
        let f = |path: &str| p.files.iter().find(|f| f.path == path).cloned();
        assert_eq!(f("sub/gone.txt").unwrap().status, ChangeStatus::Deleted);
        let r = f("dir/new name.txt").unwrap();
        assert_eq!(
            (r.status, r.old_path.as_deref()),
            (ChangeStatus::Renamed, Some("old name.txt"))
        );
        assert_eq!(f("c.txt").unwrap().status, ChangeStatus::Conflicted);
        assert_eq!(f("new.txt").unwrap().status, ChangeStatus::Added);
        assert!(!p.files_truncated);

        let p = parse_status(
            &status_bytes(&[
                "# branch.oid (initial)".into(),
                "# branch.head (detached)".into(),
            ]),
            false,
        );
        assert!(p.unborn);
        assert_eq!((p.head, p.branch), (None, None));

        // Cut mid-record: the partial record is dropped, no markers.
        let mut cut = status_bytes(&[format!("1 .M N... 100644 100644 100644 {H1} {H1} a.txt")]);
        cut.extend_from_slice(b"1 .M N... 100644 100");
        let p = parse_status(&cut, true);
        assert_eq!(p.records, 1);
        assert!(p.markers.is_none());
        assert!(p.files_truncated);
    }

    #[test]
    fn folder_files_git_parse_name_status() {
        let out = status_bytes(&[
            "M".into(),
            "a b\"c.txt".into(),
            "R087".into(),
            "old.txt".into(),
            "new.txt".into(),
            "D".into(),
            "gone.txt".into(),
            "A".into(),
            "added.txt".into(),
        ]);
        let (files, truncated) = parse_name_status(&out, false);
        assert!(!truncated);
        assert_eq!(
            files,
            vec![
                ChangedFile {
                    path: "a b\"c.txt".into(),
                    status: ChangeStatus::Modified,
                    old_path: None
                },
                ChangedFile {
                    path: "new.txt".into(),
                    status: ChangeStatus::Renamed,
                    old_path: Some("old.txt".into())
                },
                ChangedFile {
                    path: "gone.txt".into(),
                    status: ChangeStatus::Deleted,
                    old_path: None
                },
                ChangedFile {
                    path: "added.txt".into(),
                    status: ChangeStatus::Added,
                    old_path: None
                },
            ]
        );
    }

    fn sh(dir: &Path, script: &str) -> tokio::process::Command {
        let mut cmd = SandboxedTokioCommand::new("sh", &SpawnScope::folder(dir)).into_inner();
        cmd.arg("-c").arg(script);
        cmd
    }

    /// Alive = present in /proc and not a zombie.
    fn alive(pid: &str) -> bool {
        match std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
            Ok(s) => !s
                .rsplit_once(") ")
                .is_some_and(|(_, rest)| rest.starts_with('Z')),
            Err(_) => false,
        }
    }

    async fn wait_dead(pids: &[String]) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while pids.iter().any(|p| alive(p)) {
            assert!(Instant::now() < deadline, "still alive: {pids:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test]
    async fn folder_files_git_runner_timeout_kills_child_and_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let (g, l) = (dir.path().join("g"), dir.path().join("l"));
        let script = format!(
            "sleep 30 & echo $! > {}; echo $$ > {}; wait",
            g.display(),
            l.display()
        );
        let limits = RunLimits {
            timeout: Duration::from_secs(1),
            ..RunLimits::default()
        };
        let started = Instant::now();
        let r = run_bounded(sh(dir.path(), &script), &limits).await;
        assert_eq!(r.unwrap_err(), RunError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(3));
        let pids = [
            std::fs::read_to_string(&g).unwrap(),
            std::fs::read_to_string(&l).unwrap(),
        ];
        wait_dead(&pids).await;
    }

    #[tokio::test]
    async fn folder_files_git_runner_cuts_stdout_at_8_mib() {
        let dir = tempfile::tempdir().unwrap();
        let g = dir.path().join("g");
        let script = format!("yes 0123456789abcdef & echo $! > {}; wait", g.display());
        let started = Instant::now();
        let out = run_bounded(sh(dir.path(), &script), &RunLimits::default())
            .await
            .expect("cut-off is not an error");
        assert!(out.stdout_cut);
        assert_eq!(out.stdout.len(), 8 * 1024 * 1024);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "stopped by the cut-off, not the timeout"
        );
        wait_dead(&[std::fs::read_to_string(&g).unwrap()]).await;
    }

    #[tokio::test]
    async fn folder_files_git_missing_binary_is_unavailable_and_list_works() {
        let env = Env::new().await;
        repo(&env.folder, &[("a.txt", "a\n")]);
        write(&env.folder.join("a.txt"), "changed\n");
        let _seam = seam::set(seam::Seam {
            no_git: true,
            ..Default::default()
        });
        let tree = env.tree("").await;
        match status_for(&env.state, &env.id, &tree).await {
            GitStatusView::Unavailable { reason } => {
                assert_eq!(reason, "Git is not installed on the server")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(seam::runs(), vec!["status"]);
        let list = crate::service::folder_files::listing::list(&env.state, &tree, "")
            .await
            .expect("browsing keeps working");
        let a = list.entries.iter().find(|e| e.name == "a.txt").unwrap();
        assert_eq!(a.git, None);
        assert_eq!(list.git_note, None);
    }

    #[tokio::test]
    async fn folder_files_git_status_cache_and_invalidation() {
        let env = Env::new().await;
        repo(&env.folder, &[("a.txt", "a\n")]);
        let _seam = seam::set(seam::Seam {
            delay: Some(Duration::from_millis(300)),
            ..Default::default()
        });
        let tree = env.tree("").await;
        let statuses = || seam::runs().iter().filter(|r| *r == "status").count();

        // Concurrent callers share one run; a second call within 2 s is cached.
        let (a, b) = tokio::join!(
            status_for(&env.state, &env.id, &tree),
            status_for(&env.state, &env.id, &tree)
        );
        assert!(matches!(a, GitStatusView::Markers(_)));
        assert!(matches!(b, GitStatusView::Markers(_)));
        assert_eq!(statuses(), 1);
        status_for(&env.state, &env.id, &tree).await;
        assert_eq!(statuses(), 1);

        // A run started before an invalidation answers its caller but does
        // not repopulate the cache.
        invalidate(&env.id, "");
        write(&env.folder.join("a.txt"), "edited\n");
        let fut = status_for(&env.state, &env.id, &tree);
        tokio::pin!(fut);
        tokio::select! {
            _ = &mut fut => panic!("the run is delayed"),
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        assert_eq!(statuses(), 2);
        invalidate(&env.id, "");
        let GitStatusView::Markers(m) = fut.await else {
            panic!("markers")
        };
        assert_eq!(m.get("a.txt"), Some(&GitMark::Modified));
        status_for(&env.state, &env.id, &tree).await;
        assert_eq!(statuses(), 3, "the invalidated run did not fill the cache");
        status_for(&env.state, &env.id, &tree).await;
        assert_eq!(statuses(), 3, "the fresh run did");
    }

    #[tokio::test]
    async fn folder_files_git_status_leaves_index_mtime_unchanged() {
        let env = Env::new().await;
        repo(&env.folder, &[("a.txt", "same\n")]);
        let index = env.folder.join(".git/index");
        let old = SystemTime::now() - Duration::from_secs(1000);
        let set_mtime = |p: &Path, t: SystemTime| {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        // Same content, different stat: status wants to refresh the index.
        write(&env.folder.join("a.txt"), "same\n");
        set_mtime(
            &env.folder.join("a.txt"),
            SystemTime::now() - Duration::from_secs(500),
        );
        set_mtime(&index, old);
        let tree = env.tree("").await;
        let GitStatusView::Markers(m) = status_for(&env.state, &env.id, &tree).await else {
            panic!("markers")
        };
        assert!(m.is_empty(), "{m:?}");
        let mtime = || std::fs::metadata(&index).unwrap().modified().unwrap();
        assert_eq!(mtime(), old, "status run wrote the index");
        // Control: a plain `git status` does refresh (write) it.
        git_ok(&env.folder, &["status", "--porcelain"]);
        assert_ne!(mtime(), old, "the fixture provokes an index refresh");
    }

    #[tokio::test]
    async fn folder_files_git_diff_external_is_not_run() {
        let env = Env::new().await;
        repo(&env.folder, &[("a.txt", "a\n")]);
        let marker = env.outside().join("ext-ran");
        let script = env.outside().join("ext.sh");
        write(&script, &format!("#!/bin/sh\ntouch {}\n", marker.display()));
        std::fs::set_permissions(
            &script,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
        )
        .unwrap();
        git_ok(
            &env.folder,
            &["config", "diff.external", &script.to_string_lossy()],
        );
        git_ok(
            &env.folder,
            &["worktree", "add", "-q", "wt", "-b", "feature"],
        );
        write(&env.folder.join("wt/a.txt"), "changed\n");
        let (tree, base) = (env.tree("wt").await, env.tree("").await);
        let r = compare(&env.id, &tree, &base).await;
        assert!(r.available, "{r:?}");
        assert_eq!(r.files.len(), 1, "{r:?}");
        status_for(&env.state, &env.id, &tree).await;
        assert!(!marker.exists(), "diff.external ran");
        // Control: a plain `git diff` runs it.
        let _ = git_raw(&env.folder.join("wt"), &["diff"]);
        assert!(marker.exists(), "the fixture's diff.external works");
    }
}

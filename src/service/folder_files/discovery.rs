//! Bounded discovery of the git repositories and worktrees inside a
//! registered folder, walked entirely through [`super::jail`] handles.
//!
//! A repo is a directory holding a `.git` *directory* (not a symlink, not a
//! file). Each repo lists its main checkout and the worktrees registered in
//! `.git/worktrees/*/gitdir`, each classified:
//!
//! - `inside`: resolves beneath the folder root and opens as a directory
//!   through the jail — the only trees a request may name;
//! - `missing`: registered at a path beneath the folder that is gone;
//! - `outside`: anywhere else — only counted, its path never stored.
//!
//! Reading git metadata is a private capability of this module (it opens
//! `.git` entries through the same handle resolver, via
//! `JailedDir::git_child`) and is not reachable from any route.
//!
//! Snapshots are cached per folder for 10 s (at most 64 folders), and one
//! scan runs at a time per folder: concurrent callers share its result.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::FilesError;
use super::jail::{FolderRoot, JailedDir, Resolved, TreeOrigin, ValidatedTree};
use crate::state::AppState;

/// Bounds on one scan. Injectable so tests can use small limits.
#[derive(Debug, Clone)]
pub struct DiscoveryLimits {
    pub max_depth: usize,
    pub max_dirs: usize,
    pub max_entries: usize,
    pub max_repos: usize,
    pub max_worktrees_per_repo: usize,
    pub max_meta_bytes: usize,
}

impl Default for DiscoveryLimits {
    fn default() -> Self {
        Self {
            max_depth: 8,
            max_dirs: 10_000,
            max_entries: 200_000,
            max_repos: 200,
            max_worktrees_per_repo: 500,
            max_meta_bytes: 64 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TreeLocation {
    Inside,
    Missing,
}

/// One checkout of a repo. Outside trees are never stored.
#[derive(Debug, Clone, Serialize)]
pub struct TreeInfo {
    /// Folder-relative path, forward slashes; `""` = folder root.
    pub path: String,
    /// Branch from the HEAD file (`refs/heads/` stripped), a short commit
    /// id when detached, `None` when unreadable. Card 2 reads current
    /// heads from git; this is the snapshot's view.
    pub branch: Option<String>,
    pub main: bool,
    pub location: TreeLocation,
    /// `<id8>` when the tree is `.peckboard/worktrees/<id8>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card_id8: Option<String>,
    /// `.git/worktrees/<name>` of a linked tree (private: `git_dirs`).
    #[serde(skip)]
    pub(super) admin_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoInfo {
    /// Folder-relative repo root; `""` when the folder root is the repo.
    pub path: String,
    pub name: String,
    pub trees: Vec<TreeInfo>,
    /// Registered worktrees outside the folder (counted, never listed).
    pub outside_count: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct FolderSnapshot {
    pub repos: Vec<RepoInfo>,
    pub root_is_repo: bool,
    pub truncated: bool,
    pub skipped_names: usize,
}

impl FolderSnapshot {
    /// The repo and tree for a folder-relative `inside` tree path.
    pub fn inside_tree(&self, rel: &str) -> Option<(&RepoInfo, &TreeInfo)> {
        self.repos.iter().find_map(|r| {
            r.trees
                .iter()
                .find(|t| t.location == TreeLocation::Inside && t.path == rel)
                .map(|t| (r, t))
        })
    }

    /// Any tree (inside or missing) by path.
    pub fn tree(&self, rel: &str) -> Option<(&RepoInfo, &TreeInfo)> {
        self.repos
            .iter()
            .find_map(|r| r.trees.iter().find(|t| t.path == rel).map(|t| (r, t)))
    }
}

/// Handles on a tree's own git directory and its repo's main `.git`
/// directory (the same directory for a main checkout).
#[derive(Clone)]
pub struct GitDirs {
    pub tree_git_dir: JailedDir,
    pub main_git_dir: JailedDir,
}

// ── Scan ────────────────────────────────────────────────────────────────

struct Budget<'a> {
    limits: &'a DiscoveryLimits,
    dirs: usize,
    entries: usize,
    truncated: bool,
    skipped_names: usize,
}

/// Scan a folder. Pure (no cache); `snapshot` wraps it.
pub fn scan(folder: &FolderRoot, limits: &DiscoveryLimits) -> FolderSnapshot {
    let mut budget = Budget {
        limits,
        dirs: 0,
        entries: 0,
        truncated: false,
        skipped_names: 0,
    };
    let mut repos = Vec::new();
    let mut root_is_repo = false;
    // Breadth-first, so small limits keep the shallow repos.
    let mut queue: std::collections::VecDeque<(JailedDir, String, usize)> =
        std::collections::VecDeque::new();
    queue.push_back((folder.dir().clone(), String::new(), 0));
    while let Some((dir, rel, depth)) = queue.pop_front() {
        if budget.dirs >= limits.max_dirs {
            budget.truncated = true;
            break;
        }
        budget.dirs += 1;
        if is_repo_dir(&dir) {
            if repos.len() >= limits.max_repos {
                budget.truncated = true;
            } else {
                if rel.is_empty() {
                    root_is_repo = true;
                }
                repos.push(read_repo(folder, &dir, &rel, &mut budget));
            }
        }
        if depth >= limits.max_depth {
            continue;
        }
        let room = limits.max_entries.saturating_sub(budget.entries);
        let Ok((entries, more)) = dir.read_entries(room) else {
            continue;
        };
        budget.entries += entries.len();
        if more {
            budget.truncated = true;
        }
        for e in entries {
            if e.meta.kind != super::EntryKind::Dir {
                continue;
            }
            let Ok(name) = std::str::from_utf8(&e.name) else {
                budget.skipped_names += 1;
                continue;
            };
            if crate::service::fs_jail::is_ignored_dir(name) {
                continue;
            }
            let Ok(Resolved::Dir(child)) = dir.child(name.as_bytes()) else {
                continue;
            };
            let child_rel = join_rel(&rel, name);
            queue.push_back((child, child_rel, depth + 1));
        }
    }
    repos.sort_by(|a, b| a.path.cmp(&b.path));
    FolderSnapshot {
        repos,
        root_is_repo,
        truncated: budget.truncated,
        skipped_names: budget.skipped_names,
    }
}

fn join_rel(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_string()
    } else {
        format!("{base}/{name}")
    }
}

fn is_repo_dir(dir: &JailedDir) -> bool {
    matches!(dir.git_child(b".git"), Ok(Resolved::Dir(_)))
}

/// Read a small metadata file below `dir` (no symlinks, regular files only).
fn read_meta(dir: &JailedDir, parts: &[&str], max: usize) -> Option<String> {
    let mut cur = dir.clone();
    let (last, init) = parts.split_last()?;
    for p in init {
        match cur.git_child(p.as_bytes()) {
            Ok(Resolved::Dir(d)) => cur = d,
            _ => return None,
        }
    }
    let Ok(Resolved::File(f)) = cur.git_child(last.as_bytes()) else {
        return None;
    };
    let bytes = f.read_prefix(max).ok()?;
    String::from_utf8(bytes).ok()
}

/// Branch behind a HEAD file's content.
fn head_branch(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let raw = raw.trim();
    if let Some(r) = raw.strip_prefix("ref: ") {
        let r = r.trim();
        return Some(r.strip_prefix("refs/heads/").unwrap_or(r).to_string());
    }
    if raw.len() >= 8 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(raw[..8].to_string());
    }
    None
}

fn card_id8(rel: &str) -> Option<String> {
    let mut it = rel.rsplit('/');
    let id = it.next()?;
    let wt = it.next()?;
    let pb = it.next()?;
    (pb == ".peckboard" && wt == "worktrees" && crate::service::repo_scan::is_worktree_id8(id))
        .then(|| id.to_string())
}

fn read_repo(folder: &FolderRoot, repo: &JailedDir, rel: &str, budget: &mut Budget) -> RepoInfo {
    let max = budget.limits.max_meta_bytes;
    let name = if rel.is_empty() {
        folder
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        rel.rsplit('/').next().unwrap_or(rel).to_string()
    };
    let mut trees = vec![TreeInfo {
        path: rel.to_string(),
        branch: head_branch(read_meta(repo, &[".git", "HEAD"], max)),
        main: true,
        location: TreeLocation::Inside,
        card_id8: card_id8(rel),
        admin_name: None,
    }];
    let mut outside_count = 0;
    let worktrees_dir = match repo.git_child(b".git") {
        Ok(Resolved::Dir(git)) => match git.git_child(b"worktrees") {
            Ok(Resolved::Dir(w)) => Some(w),
            _ => None,
        },
        _ => None,
    };
    if let Some(wdir) = worktrees_dir {
        let cap = budget.limits.max_worktrees_per_repo;
        let room = budget.limits.max_entries.saturating_sub(budget.entries);
        if let Ok((entries, more)) = wdir.read_entries(room.min(cap)) {
            budget.entries += entries.len();
            if more {
                budget.truncated = true;
            }
            let mut linked = Vec::new();
            for e in entries {
                if e.meta.kind != super::EntryKind::Dir {
                    continue;
                }
                let Ok(admin) = std::str::from_utf8(&e.name) else {
                    budget.skipped_names += 1;
                    continue;
                };
                let Some(gitdir) = read_meta(&wdir, &[admin, "gitdir"], max) else {
                    continue;
                };
                match classify(folder, gitdir.trim()) {
                    Classified::Inside(path) | Classified::Missing(path)
                        if trees.iter().any(|t: &TreeInfo| t.path == path) =>
                    {
                        // Duplicate registration of a known tree.
                    }
                    Classified::Inside(path) => linked.push(TreeInfo {
                        branch: head_branch(read_meta(&wdir, &[admin, "HEAD"], max)),
                        card_id8: card_id8(&path),
                        path,
                        main: false,
                        location: TreeLocation::Inside,
                        admin_name: Some(admin.to_string()),
                    }),
                    Classified::Missing(path) => linked.push(TreeInfo {
                        branch: head_branch(read_meta(&wdir, &[admin, "HEAD"], max)),
                        card_id8: card_id8(&path),
                        path,
                        main: false,
                        location: TreeLocation::Missing,
                        admin_name: Some(admin.to_string()),
                    }),
                    Classified::Outside => outside_count += 1,
                    Classified::Skipped => budget.skipped_names += 1,
                }
            }
            linked.sort_by(|a, b| a.path.cmp(&b.path));
            linked.dedup_by(|a, b| a.path == b.path);
            trees.extend(linked);
        }
    }
    RepoInfo {
        path: rel.to_string(),
        name,
        trees,
        outside_count,
    }
}

enum Classified {
    Inside(String),
    Missing(String),
    Outside,
    /// Not representable as a UTF-8 folder-relative path.
    Skipped,
}

/// Normalize `.` / `..` lexically; `None` when `..` climbs above `/`.
fn lexical_normalize(p: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            Component::RootDir | Component::Prefix(_) => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(n) => out.push(n),
        }
    }
    Some(out)
}

/// Classify a `gitdir` registration (the absolute path of `<tree>/.git`).
fn classify(folder: &FolderRoot, gitdir: &str) -> Classified {
    let p = std::path::Path::new(gitdir);
    if !p.is_absolute() {
        return Classified::Outside;
    }
    let Some(gitfile) = lexical_normalize(p) else {
        return Classified::Outside;
    };
    if gitfile.file_name().is_none_or(|n| n != ".git") {
        return Classified::Outside;
    }
    let Some(tree) = gitfile.parent() else {
        return Classified::Outside;
    };
    let Ok(rel) = tree.strip_prefix(folder.path()) else {
        return Classified::Outside;
    };
    let Some(rel) = rel.to_str() else {
        return Classified::Skipped;
    };
    let rel = rel.trim_end_matches('/').to_string();
    if super::jail::parse_rel(&rel).is_err() {
        return Classified::Outside;
    }
    match folder.dir().resolve(&rel) {
        Ok(Resolved::Dir(_)) => Classified::Inside(rel),
        Ok(_) => Classified::Outside,
        Err(_) => {
            // Gone entirely (a deleted worktree) → missing. Anything that
            // exists but is not a plain directory chain → outside.
            if path_absent(folder, &rel) {
                Classified::Missing(rel)
            } else {
                Classified::Outside
            }
        }
    }
}

/// True when walking `rel` from the folder root hits a missing (or
/// unreadable) component before anything that is not a directory.
fn path_absent(folder: &FolderRoot, rel: &str) -> bool {
    let mut cur = folder.dir().clone();
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        match cur.child(part.as_bytes()) {
            Ok(Resolved::Dir(d)) => cur = d,
            Ok(_) => return false,
            Err(FilesError::NotFound) => return true,
            Err(_) => return false,
        }
    }
    false
}

// ── Cache ───────────────────────────────────────────────────────────────

const CACHE_TTL: Duration = Duration::from_secs(10);
const CACHE_MAX_FOLDERS: usize = 64;

type ScanResult = Result<Arc<FolderSnapshot>, FilesError>;

struct Slot {
    created: Instant,
    cell: tokio::sync::OnceCell<ScanResult>,
}

static CACHE: LazyLock<Mutex<HashMap<String, Arc<Slot>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
static SCANS: LazyLock<Mutex<HashMap<String, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Number of scans run for `folder_id` (tests).
#[cfg(test)]
pub(crate) fn scan_count(folder_id: &str) -> usize {
    SCANS
        .lock()
        .unwrap()
        .get(folder_id)
        .copied()
        .unwrap_or_default()
}

/// The folder's discovery snapshot, cached for 10 s; concurrent callers
/// share one scan.
pub async fn snapshot(
    state: &AppState,
    folder_id: &str,
) -> Result<Arc<FolderSnapshot>, FilesError> {
    if !cfg!(target_os = "linux") {
        return Err(FilesError::Unsupported);
    }
    let slot = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match cache.get(folder_id) {
            Some(s) if s.created.elapsed() < CACHE_TTL => s.clone(),
            _ => {
                if cache.len() >= CACHE_MAX_FOLDERS
                    && !cache.contains_key(folder_id)
                    && let Some(oldest) = cache
                        .iter()
                        .min_by_key(|(_, s)| s.created)
                        .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest);
                }
                let s = Arc::new(Slot {
                    created: Instant::now(),
                    cell: tokio::sync::OnceCell::new(),
                });
                cache.insert(folder_id.to_string(), s.clone());
                s
            }
        }
    };
    let result = slot
        .cell
        .get_or_init(|| async {
            let path = match state.db.get_folder(folder_id).await {
                Ok(Some(f)) => f.path,
                Ok(None) => return Err(FilesError::NotFound),
                Err(e) => return Err(FilesError::Internal(e.to_string())),
            };
            #[cfg(test)]
            {
                *SCANS
                    .lock()
                    .unwrap()
                    .entry(folder_id.to_string())
                    .or_default() += 1;
            }
            tokio::task::spawn_blocking(move || {
                let folder = FolderRoot::open(std::path::Path::new(&path))?;
                Ok(Arc::new(scan(&folder, &DiscoveryLimits::default())))
            })
            .await
            .map_err(|e| FilesError::Internal(e.to_string()))?
        })
        .await
        .clone();
    if result.is_err() {
        // Do not cache failures: the next caller retries.
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.get(folder_id).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
            cache.remove(folder_id);
        }
    }
    result
}

/// Drop the folder's cached snapshot; the next `snapshot` rescans.
pub fn invalidate(folder_id: &str) {
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(folder_id);
}

/// Validate a request's `tree` against the snapshot and acquire its root
/// through the jail. `""` (the folder root) is always valid; any other
/// value must be an `inside` tree. Anything else is `InvalidTree`.
pub async fn validate_tree(
    state: &AppState,
    folder_id: &str,
    tree: &str,
) -> Result<ValidatedTree, FilesError> {
    if !cfg!(target_os = "linux") {
        return Err(FilesError::Unsupported);
    }
    let path = match state.db.get_folder(folder_id).await {
        Ok(Some(f)) => f.path,
        Ok(None) => return Err(FilesError::NotFound),
        Err(e) => return Err(FilesError::Internal(e.to_string())),
    };
    let snap = snapshot(state, folder_id).await?;
    let tree = tree.trim_matches('/').to_string();
    let origin = if tree.is_empty() {
        if snap.root_is_repo {
            TreeOrigin::Main {
                repo: String::new(),
            }
        } else {
            TreeOrigin::Plain
        }
    } else {
        let Some((repo, info)) = snap.inside_tree(&tree) else {
            return Err(FilesError::InvalidTree);
        };
        match (&info.admin_name, info.main) {
            (_, true) => TreeOrigin::Main {
                repo: repo.path.clone(),
            },
            (Some(name), false) => TreeOrigin::Linked {
                repo: repo.path.clone(),
                name: name.clone(),
            },
            (None, false) => return Err(FilesError::InvalidTree),
        }
    };
    let folder_id = folder_id.to_string();
    tokio::task::spawn_blocking(move || {
        let folder = FolderRoot::open(std::path::Path::new(&path))?;
        let root = match folder.dir().resolve(&tree) {
            Ok(Resolved::Dir(d)) => d,
            Ok(_) | Err(FilesError::NotFound | FilesError::BadRequest(_)) => {
                return Err(FilesError::InvalidTree);
            }
            Err(e) => return Err(e),
        };
        Ok(ValidatedTree::from_discovery(
            &folder_id, &folder, &tree, root, origin,
        ))
    })
    .await
    .map_err(|e| FilesError::Internal(e.to_string()))?
}

/// Handles on the tree's own git directory and its repo's main `.git`.
///
/// A main checkout: both are `<repo>/.git`. A linked worktree: its `.git`
/// file must say `gitdir: <folder>/<repo>/.git/worktrees/<name>` — exactly
/// the registration discovery found for it in the same snapshot — and both
/// directories are then resolved through the jail from the folder root.
/// Anything else (a `.git` file pointing outside the folder or at another
/// repo, a symlink, a plain folder) → `None`.
pub fn git_dirs(tree: &ValidatedTree) -> Option<GitDirs> {
    let folder = tree.folder_dir();
    let repo_git = |repo: &str| -> Option<JailedDir> {
        let Ok(Resolved::Dir(r)) = folder.resolve(repo) else {
            return None;
        };
        match r.git_child(b".git") {
            Ok(Resolved::Dir(g)) => Some(g),
            _ => None,
        }
    };
    match tree.origin() {
        TreeOrigin::Plain => None,
        TreeOrigin::Main { repo } => {
            let g = repo_git(repo)?;
            Some(GitDirs {
                tree_git_dir: g.clone(),
                main_git_dir: g,
            })
        }
        TreeOrigin::Linked { repo, name } => {
            let Ok(Resolved::File(f)) = tree.root().git_child(b".git") else {
                return None;
            };
            let raw = String::from_utf8(f.read_prefix(64 * 1024).ok()?).ok()?;
            let pointed = raw.trim().strip_prefix("gitdir:")?.trim().to_string();
            let pointed = std::path::Path::new(&pointed);
            let pointed = if pointed.is_absolute() {
                lexical_normalize(pointed)?
            } else {
                lexical_normalize(&tree.abs_path().join(pointed))?
            };
            let mut expected = tree.folder_path().to_path_buf();
            for p in repo.split('/').filter(|p| !p.is_empty()) {
                expected.push(p);
            }
            expected.push(".git");
            expected.push("worktrees");
            expected.push(name);
            if pointed != expected {
                return None;
            }
            let main = repo_git(repo)?;
            let Ok(Resolved::Dir(wt)) = main.git_child(b"worktrees") else {
                return None;
            };
            let Ok(Resolved::Dir(own)) = wt.git_child(name.as_bytes()) else {
                return None;
            };
            Some(GitDirs {
                tree_git_dir: own,
                main_git_dir: main,
            })
        }
    }
}

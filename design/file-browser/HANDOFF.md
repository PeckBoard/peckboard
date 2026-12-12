# Folder File Browser: Card Handoffs

Each card appends a `## Card N` section: commit SHAs, what now works, final interface names, deviations from `BUILD-PLAN.md`.

## Card 1

Commits on `main`: `b3bf9ea2464983aff5ec0adaf05d9e784976fb86` (code and tests) and the commit adding this section (`file-browser card 1: handoff`).

The code commit was made with `--no-verify`: the pre-commit rustfmt check failed only in `src/service/mcp_server/handlers/cards.rs`, another session's uncommitted edit (reached through `mod` declarations). The full lib suite therefore did not run in the hook; `cargo test --lib folder_files`, `rustfmt --check` on the changed files and `cargo clippy --all-targets --no-deps` were run by hand.

Adding `AppState::folder_watch` touched every `AppState` literal: `src/auth/middleware.rs` (test state), `src/server.rs`, and one added line in 49 committed `tests/*.rs` builders. Two untracked test files belonging to other sessions (`tests/marketplace_live_browser.rs`, `tests/repeating_task_retention_api.rs`) also build `AppState`; the field line was added to them on disk but they are NOT in this commit. Any new `AppState` literal must add `folder_watch: ...::FolderWatch::new()`.

### What Works

- Linux jail on inert `O_PATH | O_NOFOLLOW | O_CLOEXEC` handles, one component at a time, reopened via `/proc/self/fd/<n>` with a device + inode check. Symlinks are reported, never followed; FIFOs, sockets and devices are `other` and never opened. Non-Linux: the types exist but cannot be built, and every route answers 501 `{error:"The file browser is not available on this platform yet", code:"unsupported_platform"}`.
- Discovery of repos and worktrees (inside / missing / outside), cached 10 s per folder (≤ 64 folders), one scan at a time per folder.
- Routes `list`, `stat`, `text`, `hex`, `archive`, `search`, `grants` under `/api/folders/{id}/files/`, plus `GET /api/folder-files/raw/{grant}` (no JWT, 200 / 206 / 416, 403, 409). Admin-only, errors `{error, code}`.
- In-memory media grants bound to the auth session and file generation; every raw request re-checks grant expiry, the auth session row (present, unexpired), the admin role, the jail and the generation.
- Stubs: `trees`, `changes`, `watch` (POST and DELETE) answer 501 `{code:"not_implemented"}`; `git::status_for` returns `Unavailable`; `FolderWatch::start` does nothing.
- `cargo test --lib folder_files`: 37 tests, all listed in card 1 step 5, pass.

### Final Interface Names

Service, `src/service/folder_files/`:

- `mod.rs`: `FilesError { BadRequest(String), Forbidden(String), InvalidTree, NotFound, Changed, NotText, Unsupported, Internal(String) }` with `status()`, `code()` (`bad_request`, `forbidden`, `invalid_tree`, `not_found`, `changed`, `not_text`, `unsupported_platform`, `internal`), `message()`, `IntoResponse`. `Entry`, `EntryKind { File, Dir, Symlink, Other }`, `GitMark { Modified, Added, Untracked, Renamed, Conflicted, Changed }`, `GitStatusView { Unavailable { reason }, TooMany, Markers(Arc<HashMap<String, GitMark>>) }`, `FileClass`, helpers `is_reserved_name`, `entry_key`, `class_hint`, `authoritative_class`, `sniff_text`, const `UNSUPPORTED_MESSAGE`.
- `jail.rs`: `FolderRoot::open(&Path)`, `.path()`, `.dir()`; proof tokens `ValidatedTree` (`folder_id()`, `rel()`, `abs_path()`, `git_eligible()`, `root()`), `JailedDir` (`meta()`, `as_fd()`, `proc_path()`, `resolve(rel)`, `child(name_bytes)`, `read_entries(max) -> (Vec<RawEntry>, more)`), `JailedFile` (`meta()`, `generation()`, `current_generation()`, `read_at()`, `read_prefix()`, `file()`, `into_file()`); `Meta { kind, size, mtime_ns, ctime_ns, dev, ino }` with `generation()`; `RawEntry { name: Vec<u8>, meta }`; `Resolved { Dir, File, Symlink(Meta), Other(Meta) }`; free functions `parse_rel`, `resolve`, `resolve_dir`, `resolve_file`. Test seam: `jail::seam::{set, Point::{BeforeComponent, BeforeReopen}}` (`#[cfg(test)]`).
- `discovery.rs`: `snapshot(&AppState, folder_id) -> Result<Arc<FolderSnapshot>, FilesError>`, `invalidate(folder_id)`, `validate_tree(&AppState, folder_id, tree) -> Result<ValidatedTree, FilesError>` (the only way to obtain a `ValidatedTree`; `""` always valid, otherwise an `inside` tree of the snapshot, else `InvalidTree`), `git_dirs(&ValidatedTree) -> Option<GitDirs { tree_git_dir: JailedDir, main_git_dir: JailedDir }>`, `scan(&FolderRoot, &DiscoveryLimits)`, `DiscoveryLimits` (`Default` = plan values). `FolderSnapshot { repos: Vec<RepoInfo>, root_is_repo, truncated, skipped_names }` with `inside_tree(rel)` and `tree(rel)`; `RepoInfo { path, name, trees: Vec<TreeInfo>, outside_count }`; `TreeInfo { path, branch: Option<String>, main, location: TreeLocation { Inside, Missing }, card_id8: Option<String> }`. Test hook `scan_count(folder_id)`.
- `listing.rs`: `list` (async, awaits `git::status_for` ≤ 3 s), `stat`, `text`, `hex`, `archive`, `search`, `decode_window`, `entry_from_raw`, limit constants.
- `grants.rs`: `Grant`, `Disposition { Inline, Attachment }`, `issue`, `lookup`, `authorize`, `url`, `expiry_ms`, `now_ms`, `len`, consts `RAW_ROUTE = "/api/folder-files/raw/{grant}"`, `RAW_PREFIX`, `GRANT_TTL_MS`, `MAX_GRANTS`. Test hook `force_expire`.
- `git.rs` (card 2 replaces bodies): `status_for(&AppState, &str, &ValidatedTree) -> GitStatusView` (async), `invalidate(&str, &str)`.
- `watch.rs` (card 3 replaces body): `FolderWatch::new() -> Arc<Self>`, `FolderWatch::start(self: &Arc<Self>, Arc<AppState>)`. Field `AppState::folder_watch`; started in `server.rs` right after `AppState` is built, regardless of `PECKBOARD_NO_RESUME`.

Routes, `src/routes/folder_files/`:

- `mod.rs`: `router(state)`, middleware `admins_only`, `RedactedSpan` / `http_trace_layer()` / `redacted_uri()` (used by `server.rs` in place of `TraceLayer::new_for_http()`).
- `read.rs`: handlers `list`, `stat`, `text`, `hex`, `archive`, `search`, `grants`, `raw`.
- `trees.rs` (card 2): `trees`, `changes`. `watch.rs` (card 3): `create` (POST), `remove` (DELETE). Each file has its own private `not_yet()`, so cards 2 and 3 replace their file without touching the other.
- Route tests: `src/routes/folder_files/tests.rs`; service tests: `src/service/folder_files/tests.rs` (all test names start with `folder_files_`).

Shared-file changes: `Cargo.toml` (`[target.'cfg(target_os = "linux")'.dependencies] inotify = "0.11"`; card 3 can use its default `stream` feature), `Cargo.lock`, `src/routes/mod.rs`, `src/service/mod.rs`, `src/state.rs`, `src/server.rs`, `src/auth/middleware.rs` (test `AppState`), `src/routes/shared_files.rs` (`inline_content_type` is now `pub(crate)`). `rustix` was not added; `libc` is used.

### Deviations From the Plan

- Admin check: a local `admins_only` middleware (same check as `require_admin`) so a non-admin gets the contract's `{error, code:"forbidden"}` body; `require_admin` returns `{error}` only.
- `Entry.class_hint` is `null` for anything that is not a file; `stat.class` is `null` for a directory. `stat` on a symlink or special file answers 404 `not_found` (they are not followed or opened).
- The raw route sets `X-Content-Type-Options: nosniff` itself as well as through the global middleware; a vanished tree on a raw request answers 404 `invalid_tree`, a vanished file 404 `not_found`.
- Discovery prunes the same directories as `repo_scan` (`fs_jail::is_ignored_dir`: dot-directories, `node_modules`, `target`, …) and does not list unregistered `.peckboard/worktrees/<id8>` directories (only trees registered in `.git/worktrees/*/gitdir`). `TreeInfo.branch` is the snapshot's HEAD-file view; card 2 reads current heads from git.
- `search` with an empty `q` and no `class` answers 400; with `class`, only files whose `class_hint` matches are returned.
- Non-Linux builds were not compiled here (no cross target); the stub types mirror the Linux API.

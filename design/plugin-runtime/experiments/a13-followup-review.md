# A13 Follow-Up Review: Runtime and SDK Fixes

Commits reviewed: `7b371467` (runtime and SDK) and `be2797e4` (server side), branch `feat/plugin-runtime`. Line numbers are at `be2797e4`. Read-only review: nothing was built, run or tested. The original findings are in `branch-review-1-runtime-sdk.md`.

Result: of the 15 original findings, 10 are closed, 4 partly closed and 1 is still open. There are 13 new findings: 0 critical, 0 high, 3 medium, 7 low and 3 nits. The two highs are closed. The weak area is the data-directory protection: it rests on path prefixes only, and both a relative `--data-dir` and a check-then-open race get around it.

## Status of the Original Findings

| #        | Finding                                     | Status | Evidence                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| -------- | ------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| High 1   | Trailing-dot host skips the DNS pin         | CLOSED | `canonical_url` / `canonical_domain` (`peckboard-plugin-runtime/src/network.rs:414-476`) rebuild the URL from the canonical host. `check_url` (`:354`) asserts that the URL host equals the checked host. `PinnedResolver` (`src/plugin/api/http.rs:31-58`) answers only the pinned name and fails every other name. The new `pinned_client` (`:63`) is built per request, so no pool is shared across pins. `.no_proxy()` and `Policy::none()` are kept. The legacy `perform_outbound_http` also uses the resolver (`:180`).                                                   |
| High 2   | Hooks delivered without the grant           | CLOSED | `Grant::hook_delivery` (`peckboard-plugin-sdk/manifest/src/grant.rs:104`) is checked in `Plugin::call` (`plugin.rs:639,668`) and again in the call path that schedules also use (`:873`). `hooks_only` capabilities are covered. A grant change unloads the old `Plugin` (its unload fires every in-flight call's token) and loads a new one. Leftover: the server's `targets()` is still not filtered (new Low 5).                                                                                                                                                             |
| Medium 1 | Audit flood makes allowed ops unaudited     | CLOSED | Per-plugin queues for allowed and denied events (`src/plugin/audit.rs:141`), `try_record_required` (`:204`), and the guard's `record_required` (`guard.rs:241`): the operation is refused when its record cannot be queued within 2 s. Denials are collapsed and limited to 20 distinct per second (`guard.rs:270`). Leftovers: detail size is uncapped (new Medium 3), a failed batch write loses records (new Low 3), and collapsing hides distinct denials (new Low 4).                                                                                                      |
| Medium 2 | Host memory outside the budget              | CLOSED | `ResourceTable::set_max_capacity(10_000)` (`store.rs:22`). Tables are capped at 65,536 elements, limited to 16 per instance and charged to the budget. Guest output is capped per call and per second (`store.rs:249`), and the line buffer is bounded at about 12 KiB. Not checked: Wasmtime's handle tables for guest-defined component resources (see Not Checked).                                                                                                                                                                                                          |
| Medium 3 | Compiled cache trusts plugin-writable files | PARTLY | Path grants and exec working directories inside the data dir are refused in the guard (`guard.rs:386,546`) and again on the host (`src/plugin/api/files.rs:202-260`, `server_host.rs` `path_op`). The exec sandbox carves the data dir out of write roots (already the case in `src/sandbox/plugin_exec.rs:525-537`). The cache directory is 0700 and a cache file must be owned by the server user and not group- or other-writable (`engine.rs:212-262`). No authentication of the cache file (no HMAC or stored hash). The prefix rule has holes: new Medium 1 and Medium 2. |
| Medium 4 | `build-plugin.yml` injection, write token   | CLOSED | Inputs reach the scripts through `env:`. The id and version are validated before use. The `build` job runs with `contents: read` and `persist-credentials: false`; only `release` holds `contents: write` and runs no build tool. `npm ci --ignore-scripts` is used, and the tool is installed with `cargo install --rev <sha>` after the tag is checked against the expected commit. Leftovers: new Low 7.                                                                                                                                                                     |
| Low 1    | Limiter never rolls back a failed growth    | CLOSED | `grow` refuses a growth beyond `maximum` without charging it, and `memory_grow_failed` / `table_grow_failed` undo only the growth just permitted (`store.rs:63-131`). The test covers both cases.                                                                                                                                                                                                                                                                                                                                                                               |
| Low 2    | Audit rows record secrets                   | PARTLY | `audit_url` drops user info, query and fragment (`audit.rs:80`), and `input_summary` (`:96`) keeps only the session id and the input length. Tokens carried in the URL path are still recorded (new Low 1).                                                                                                                                                                                                                                                                                                                                                                     |
| Low 3    | `get-plugin-setting` allows undeclared keys | CLOSED | `guard.rs:436-452`. The WIT has no other import that reads settings.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| Low 4    | Unload racing release leaves an instance    | CLOSED | `release` reads the flag under the `idle` lock (`plugin.rs:845`), and `unload` sets it under the same lock (`:973`). The unit test fails without the fix.                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Low 5    | Compiled map never evicted                  | CLOSED | Leases with a use count, at most 64 entries, and the install check passes `keep = false` (`engine.rs:123`, `plugin.rs:369`). The disk cache still grows without bound (new Low 6).                                                                                                                                                                                                                                                                                                                                                                                              |
| Low 6    | Shared temporary cache file                 | CLOSED | `tempfile::Builder::tempfile_in` followed by `persist` (`engine.rs:266`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Low 7    | Runtime CI stops after the merge            | OPEN   | `.github/workflows/plugin-runtime-test.yml:6-13` still runs only on pushes to `feat/plugin-runtime` and on `workflow_dispatch`.                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Low 8    | `check` and the runtime disagree            | PARTLY | Both now use the shared `check_effective_imports` (non-function items are refused) and `check_exports` (types are checked) (`plugin.rs:503`, `tool/src/check.rs`). The tool still validates with `WasmFeatures::default()` (`tool/src/component.rs:79`), not with the engine's features (new Nit 2).                                                                                                                                                                                                                                                                            |
| Low 9    | Flaky and hanging tests                     | CLOSED | `Notified::enable()` is called before `parked` is incremented (`tests/common/mod.rs`). Timing bounds were replaced by ordering checks or 60 s hang guards (`timing.rs`, `limits.rs`, `schedules.rs`).                                                                                                                                                                                                                                                                                                                                                                           |

## New Findings

### Medium 1: A Relative `--data-dir` Turns Off All Data-Directory Protection

- **Where:** `peckboard-plugin-runtime/src/paths.rs:112-117`: `resolve_protected` keeps only absolute paths (`.filter(|d| d.is_absolute())`). `src/config.rs:104` keeps `--data-dir` as given. `PluginManager::new` (`src/plugin/manager.rs:519`) and `data_dir()` (`:551`) never make it absolute. The guard (`manager.rs:608` → `protected_dir`), `refuse_data_dir` / `list_without_data_dir` (`src/plugin/api/files.rs:202,247`) and the consent note (`Declarations::of`) all get an empty protected list. Only the exec sandbox, which canonicalizes itself, still carves the data dir out.
- **Attack:** The operator runs `peckboard --data-dir pb-data` from `/srv/peck`. A plugin holds `paths` read-write on `/srv/peck`: that is not the home directory, and the consent screen does not say the grant is clipped. The plugin calls `write-path` on `/srv/peck/pb-data/plugins/cache/<its next sha>-<engine id>.cwasm` and writes a serialized component. The file is owned by the server user with mode 0644, so `trusted_cache_file` accepts it, and it runs as native code at the next load. The plugin can instead rewrite `/srv/peck/pb-data/peckboard.db` (`plugin_grants`, `allow_unsandboxed`).
- **Fix:** In `Config::from_args`, make `data_dir` absolute (`std::path::absolute`, then `canonicalize` once it exists). In `resolve_protected`, turn a relative path into an absolute one (or fail the build) instead of dropping it silently. Add a test with a relative protected directory.

### Medium 2: A Check-Then-Open Race Reaches the Data Directory Through an In-Root Symlink

- **Where:** The guard resolves the path and checks it against the protected list (`guard.rs:386`). The host checks again (`files.rs:202`) and only then opens the file. For granted paths the open is `openat2(RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS)` with `O_NOFOLLOW` on the last component only (`src/plugin/api/paths.rs:67-117`), so symlinks in intermediate directories that stay inside the grant root are followed. For the files scope, `write_file_impl` opens `final_path` without `O_NOFOLLOW` (`files.rs:174`, after `fs_jail::resolve_write`, `src/service/fs_jail.rs:117`).
- **Attack:** A plugin has `paths` read-write on `~` (allowed for the path API) and `exec` with `sh`, whose write root is a folder under `~`. A background program swaps `~/notes/d` in a loop between a real directory and a symlink to `~/.peckboard/plugins/cache`. A second instance of the plugin (concurrency > 1) loops `write-path ~/notes/d/<sha>-<engine>.cwasm`. When the check sees the real directory and the open sees the symlink, the planted `.cwasm` is written. The files scope has the same race on the last component, and that one escapes the folder entirely (pre-existing in `fs_jail`, and it reopens the data-dir rule).
- **Fix:** Check after the open, on the descriptor. On Linux, `readlink /proc/self/fd/N` (or compare the `st_dev` / `st_ino` of each ancestor against the protected directories) before writing, and refuse on a match. Alternatively, use `RESOLVE_NO_SYMLINKS` whenever the grant root contains a protected directory. For the files scope, reuse the `O_NOFOLLOW` walk in `src/service/folder_files/jail.rs` instead of `fs_jail` plus a plain `open`.

### Medium 3: Audit Detail Has No Size Cap (Log, Database and Memory Flood)

- **Where:** Denial reasons hold plugin-controlled strings of up to `max_input_bytes` (4 MiB): `setting '{key}' is not declared` (`guard.rs:439,459`), `program '{command}' is not granted` (`:518`) and `folder '{id}'` (`:550`). The allowed HTTP detail includes the full URL path (`audit.rs:80`). Neither `Guard::deny` nor `Guard::event` truncates (`summary()` is applied only to exec details). The server writes `detail` unchanged into the log (`LogAudit`) and into `plugin_audit` (`src/plugin/audit.rs` `row`), and keeps up to 1,024 denied plus 4,096 allowed events per plugin in the unbounded channel.
- **Attack:** A plugin calls `set-plugin-setting` with 20 distinct keys of 4 MiB each per second. That is 80 MiB/s per plugin into the log and the database (retention is by time, not size), and up to about 4 GiB per plugin waiting in the queue while the writer falls behind. The collapse limiter's `seen` map also holds 20 × 4 MiB keys per window.
- **Fix:** Truncate every audit `detail` to about 512 bytes in `Guard::event` and `Guard::deny`, using the existing `summary()`. Use the truncated reason as the limiter key, and cap `audit_url` at that size. As a backstop, truncate again in the server's `row()`.

### Low 1: Tokens in URL Paths Are Still Audited

- **Where:** `audit_url` keeps `url.path()` (`peckboard-plugin-runtime/src/audit.rs:80`).
- **Attack:** Common notifier targets carry the secret in the path: `https://api.telegram.org/bot<TOKEN>/sendMessage`, `https://hooks.slack.com/services/T…/B…/<SECRET>` and `https://discord.com/api/webhooks/<id>/<token>`. The token is persisted in `plugin_audit` and in the log.
- **Fix:** Record `scheme://host:port` plus the path length (or a salted hash of the path). Alternatively, redact path segments longer than about 16 characters or that contain digits mixed with letters.

### Low 2: The Compiled Cache Is Not Authenticated

- **Where:** `trusted_cache_file` (`engine.rs:212`) checks only the file type, owner and mode. Every exec program and every path operation runs as the server's user.
- **Attack:** Any write that gets into the data directory (Medium 1, Medium 2, or a future gap) becomes native code execution, because a file the server's own user writes passes the owner and mode check.
- **Fix:** As the original finding asked, keep the SHA-256 of each serialized artifact in the database, or HMAC it with a server key stored with mode 0600, and verify it before `Component::deserialize`.

### Low 3: A Queued Record Is Not a Persisted Record

- **Where:** `write()` in `src/plugin/audit.rs:229` logs a failed batch insert and clears the batch. The place in the plugin's queue was already given back when the event left the channel.
- **Attack:** When the database is locked or the disk is full (a plugin with `paths` can fill the disk), allowed exec, SSH and HTTP records that were "recorded before run" are lost after the operations ran.
- **Fix:** Retry with backoff and keep the rows. After repeated failures, set a flag so that `try_record_required` fails (the guard then refuses operations) until a write succeeds.

### Low 4: Denial Collapsing Hides Which Denials Happened

- **Where:** `guard.rs:270-300`: after 20 distinct `(import, reason)` pairs in a window, every further denial becomes only a count in a "N further denials suppressed" row.
- **Attack:** A plugin issues 20 harmless distinct denials (for example, undeclared setting keys) at the start of each second. It then probes the things it actually wants: other hosts, `exec` programs, SSH hosts, paths. Those attempts appear only as a number.
- **Fix:** Give each import its own budget of distinct denials, so a flood on one import does not hide another. Record the first and last suppressed reason (truncated) in the summary row.

### Low 5: The Server Still Routes Hooks the Grant Does Not Cover

- **Where:** `targets()` (`src/plugin/manager.rs:742-754`) filters only on subscription. A refused delivery becomes a `warn!` per event (`:1112`, `:1157`, `:1182`) and an error in `stats.record`.
- **Attack:** A plugin with a narrowed grant that subscribes to `session.message.before` logs one warning per user message and shows a growing error count. That looks like a failing plugin rather than a narrowed grant. Nothing is leaked (the runtime refuses the call).
- **Fix:** In `targets()`, keep only entries where `grant.hook_delivery(&manifest, hook) == HookDelivery::Deliver`, as the original fix asked.

### Low 6: The Disk Cache Grows Without Bound, and Refused Components Are Cached

- **Where:** `compile()` writes the `.cwasm` (`engine.rs:172`) before `prepare` checks imports and exports (`plugin.rs:375-398`). Nothing removes cache files on update or uninstall.
- **Attack:** Every refused install attempt and every update leaves a file of several MB to tens of MB in `<data>/plugins/cache`.
- **Fix:** Write the cache only after the checks pass and only for real loads. Delete `<sha>-*.cwasm` when no installed component has that SHA any more.

### Low 7: Workflow Leftovers

- **Where:** `.github/workflows/build-plugin.yml`.
- **What:**
  - Dependency code (`build.rs`, proc macros, the SDK's `peck-plugin-build`) runs in the same job that uses `$PECK_PLUGIN` for `check`. On a cache miss, that job also saves `../peck-plugin-tool` in its post step. The code can replace the checker for this run and poison the `peck-plugin-tool-<os>-<sdk-commit>` cache for later runs, including tag releases that restore from the default branch.
  - The release job checks the artifact against its own `.sha256` file, not against `needs.build.outputs.sha256`.
  - The SDK reference check accepts any URL that contains `/<tag>/`.
- **Fix:** Run `check` in a separate job that installs or restores the tool, downloads the artifact and runs no plugin code. In `release`, compare `sha256sum dist/$ID.wasm` with `$SHA256`. Match the SDK dependency against the exact expected URL.

### Nit 1: Origin Settings Compare IP Hosts as Strings

`NetPolicy` compares `o.host == host` (`network.rs`, `host_allowed_canonical`). `Origin::parse` does not canonicalize IPv6 (`[0:0::1]` stays `0:0::1`), while the request host is `::1`, so such a setting never matches. This fails closed. Canonicalize origin IP hosts with `IpAddr::to_string`.

### Nit 2: `peck-plugin check` Validates With Default Features

`tool/src/component.rs:79` uses `WasmFeatures::default()`. The runtime's engine disables GC and threads, so a component can pass `check` and then fail to load. Use the engine's feature set (a shared constant in the manifest crate).

### Nit 3: Host Exec Rechecks Skip the Protected List

`plugin_exec::run` rechecks `cwd` with `paths::check` and `folder_id` with `named_folder_blocking` (`src/plugin/api/plugin_exec.rs:504-541`), but not with `refuse_protected`. Only the guard checks it. The sandbox carve still applies, but the host is not the second check the comments describe.

## Tests

- **Would they fail without the fix?** Yes for each one read:
  - `trailing_dot_host_is_canonical_in_the_target_url`: the dotted URL host and the `..` empty-label case.
  - `a_trailing_dot_url_reaches_only_the_pinned_address`: system DNS fails for `pinned.invalid.`.
  - `other_names_and_redirect_targets_are_never_resolved`.
  - The hook-refusal tests and `hooks_follow_the_grant_not_the_request`.
  - The audit collapse, rate limit and fail-closed tests.
  - `the_queue_is_bounded_per_plugin_and_kind`.
  - `granted_paths_and_working_directories_never_reach_the_data_directory`.
  - `release_racing_unload_discards_the_instance`.
  - The limiter, table, resource-table and output tests.
  - `an_undeclared_setting_cannot_be_read`.
- **Gaps:**
  - No test with a relative protected directory (Medium 1).
  - No test for the symlink swap race (Medium 2).
  - No server-level test that `dispatch` skips a narrowed plugin.
  - No end-to-end test of the guard plus client against a resolver that answers differently on its second lookup.
  - No test with a large denial reason (Medium 3).
  - `an_allowed_operation_whose_record_cannot_be_queued_does_not_run` waits 5 × 2 s by design.

## Not Checked Without Running Code

- **Wasmtime handle tables for guest-defined resources.** Handles from the component model's `resource.new` for resources the guest defines itself live in Wasmtime's per-instance handle tables, not in the capped `ResourceTable`. A loop creating them may grow host memory until the deadline. Possibly a medium finding; not verified.
- **`wasi:random` allocations.** Whether `get-random-bytes(len)` / `get-insecure-random-bytes(len)` in wasmtime-wasi 51 allocate `len` bytes on the host before copying.
- **hyper and reqwest name handling.** Whether hyper-util passes the URL host to `Resolve` byte for byte. The `PinnedResolver` comparison is case-insensitive, so only a change to the trailing dot would matter, and `canonical_url` removes it before the request.
- **Landlock rules for links.** Whether the exec sandbox's Landlock rules (`REFER`, `MAKE_SYM`) let a program create a hard link from the data directory into its temporary directory, which lies inside the data directory and is writable. A write through such a hard link would not be caught by the prefix checks.
- **Case-insensitive file systems.** On macOS and Windows, whether `canonicalize` of the deepest existing ancestor always returns the on-disk case, so that `starts_with` against the protected directory cannot be bypassed with `~/.PECKBOARD/…`.
- **Workflow runs.** Actual GitHub runs of `build-plugin.yml` (`jq -r .id -- "$MANIFEST"` on the runner's jq version, and cache scope across branches and tags).
- **Test results.** Whether the new and changed tests pass. Nothing was run.

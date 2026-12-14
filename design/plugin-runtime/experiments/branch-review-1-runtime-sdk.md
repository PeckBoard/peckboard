# Branch Review 1: Plugin Runtime and SDK

Commit reviewed: `33a97dd5` (branch `feat/plugin-runtime`). All line numbers are at that commit. The review was done by reading the code only. Nothing was built or run.

Scope: `peckboard-plugin-runtime/`, `peckboard-plugin-sdk/` (`wit/`, `manifest/`, `rust/`, `ts/`, `tool/`), `.github/workflows/build-plugin.yml` and `plugin-runtime-test.yml`. Server code was read only where the runtime relies on it, to confirm or rule out a finding.

Counts: 0 critical, 2 high, 4 medium, 9 low.

## Findings

### High 1: A Trailing-Dot Host Skips the DNS Pin (SSRF to Loopback, LAN and Cloud Metadata)

- **Where:** `peckboard-plugin-runtime/src/network.rs:304-317` (`origin_of` normalizes the host) and `:344-367` (`Target.host` is the normalized name, while `Target.url` keeps the raw host). `peckboard-plugin-sdk/manifest/src/pattern.rs:44-45` (`normalize_host` strips trailing dots). Consumer: `src/plugin/api/http.rs:378,381`.
- **What is wrong:** `check_url` resolves and checks `normalize_host(url.host_str())`. For `http://a.attacker.example./`, that is `a.attacker.example` without the dot. `Target.host` gets the dot-less name. `Target.url` still has the host `a.attacker.example.`, because WHATWG URL parsing keeps a trailing dot. The server pins the connection with `reqwest::ClientBuilder::resolve_to_addrs(&target.host, …)` and then requests `target.url`. In reqwest 0.13.4 (`src/dns/resolve.rs`), `DnsResolverWithOverrides::resolve` looks the name up by exact string, `overrides.get(name.as_str())`. The name hyper passes is `a.attacker.example.`, which misses the override, so reqwest falls back to the system resolver. The connection then goes to whatever DNS answers on that second lookup, which was never checked.
- **Trigger:** A plugin whose grant matches a domain the attacker controls: a `*` host grant (requested by several ported plugins, and by any third-party plugin that asks for it), `*.attacker.example`, or an origin setting holding such a host. The plugin runs without `loopback` or `lan`. It calls `http-request` with `http://rebind.attacker.example./`. The attacker's DNS (TTL 0) first answers with a public IP, which the guard accepts, and then with `127.0.0.1` or `169.254.169.254`, which reqwest connects to. Through this the plugin reaches Peckboard's own port 3344, other loopback services and cloud metadata. Every address-class rule in `network.rs` is bypassed.
- **Fix:**
  1. In `check_url`, canonicalize the URL itself. Either refuse hosts that end in `.`, or call `url.set_host(Some(&normalized))`, so that `Target.url.host_str()` equals `Target.host` byte for byte. Assert that equality in `check_url`.
  2. On the host side, use a custom `reqwest::dns::Resolve`. It returns `Target.addrs` for the pinned name and fails for any other name, instead of falling back to system DNS.
  3. Add a test for a trailing-dot rebind next to `name_resolving_to_loopback_is_denied_without_grant`.
- **Verdict:** confirmed by reading code (url, reqwest and the runtime). Not reproduced live.

### High 2: Hook Payloads Are Delivered Without the Granted Capability

- **Where:** `peckboard-plugin-runtime/src/plugin.rs:518` (`Plugin::call` checks only `manifest.hooks`). The server's delivery paths do the same: `src/plugin/manager.rs:725-737` (`targets`, used by `dispatch` at `:1071`, `:1139` and by `dispatch_notify` at `:1154`). The manifest crate checks `hook_capabilities` only against the _requested_ capabilities (`manifest.rs:480,495`). `Grant::check_within` (`grant.rs:89-176`) never looks at hooks.
- **What is wrong:** The operator may narrow a grant (A8/A10 "narrowed consent"; `GrantDecision::Grant` at `manager.rs:1831-1838` only runs `check_within`). Suppose `sessions-read` is unticked for a plugin subscribed to `session.message.before` or `session.agent.ended`. The plugin still receives every session message and agent result. The same holds for `cards` (`card.step.after`), `questions` (`question.pending`, `session.user.answer`) and `projects`. A `hooks_only` capability exists _only_ to carry hook payloads. Unticking it at consent therefore has no effect, even though the UI implies it does. Only `call_plugin_hook` / `collect_hook` (`manager.rs:1188-1196,1226`) and `route_targets` check `granted()`.
- **Trigger:** Install notifier (or any plugin with a session hook), untick `sessions-read`, and send a message in any session. The plugin's `handle` gets the payload.
- **Fix:** Enforce this in the runtime, so that every caller gets it. In `Plugin::call` and `spawn_call`, refuse a hook when `hook_capabilities(hook)` is not a subset of `grant.capabilities`: return `CallError::NotGranted(hook, cap)` and record one audit denial per load, not per call. Apply the same filter in `targets()`. As an alternative, make the grant API refuse a grant that drops a capability needed by a subscribed hook. That is less flexible, and the runtime check is still needed as a backstop. Add a narrowing test: deliver `session.message.before` without `sessions-read` and expect a refusal.

### Medium 1: A Plugin Can Flood the Audit Trail and Make Its Own Allowed Operations Unaudited

- **Where:** `peckboard-plugin-runtime/src/guard.rs:162-178` (`record` / `deny`: no rate limit, one event per denial). The server sink at `src/plugin/audit.rs:96-110` uses one shared bounded queue, and `try_send` drops on `Full`. `LogAudit` (`audit.rs:94-104`) also logs every event.
- **What is wrong:** Any granted import with a cheap denial path can be called in a tight loop. Examples are `set-plugin-setting` with an undeclared key, an `http-request` to a host outside the grant, or a 4 MiB+ input. Each call is one audit event and one `warn!` log line. Once the shared queue is full, later events are dropped, from this plugin and from every other plugin. Dropped events include the `Allowed` rows for exec, SSH, path and HTTP calls that the design says are always recorded. The plugin can therefore flood first and then run its programs unaudited (only the log line remains). It also fills the log and, within retention, the `plugin_audit` table.
- **Fix:**
  1. Add a per-plugin token bucket in `Guard` for `Denied` events, for example 20 per second. When it is exceeded, record one `"N further denials suppressed"` row per window.
  2. Never drop `Allowed` rows of exec, SSH, path, HTTP or sessions-control. Give them their own capacity or a per-plugin queue. If even that is full, fail the host call (`denied: audit unavailable`) instead of running it unaudited.

### Medium 2: Host Memory Outside the Per-Instance Budget

- **Where:** `peckboard-plugin-runtime/src/store.rs:106` (`ResourceTable::new()` with no `set_max_capacity`; the method exists in Wasmtime 51.0.1). `:59-66` (each table may grow to 100,000 elements, with `tables() = 64`). `:151-170` (guest stdout and stderr: every line goes to `tracing::info!`, with no rate limit).
- **What is wrong:** The budget covers linear memories only. The Wasmtime documentation for `ResourceLimiter` says host-side structures are not limited.
  - A guest can call `wasi:clocks/monotonic-clock.subscribe-duration` (or `wasi:io` stream getters) in a loop and keep the handles alive. Each call adds an entry to the store's `ResourceTable`, in host memory. Over a 610 s deadline this can reach gigabytes.
  - Tables allow 64 × 100,000 × 8 bytes, about 51 MB per instance, outside the budget, × 16 instances × N plugins.
  - Writing to stdout in a loop floods the server log.
- **Fix:**
  - Call `table.set_max_capacity(…)`, for example 10,000.
  - Charge table growth to the same budget (`desired * size_of::<usize>()`), or cap the total number of table elements per store.
  - Rate-limit and truncate guest stdout and stderr lines per plugin, and drop the excess with a counter.

### Medium 3: The Compiled Cache Trusts Any File a Plugin Can Write

- **Where:** `peckboard-plugin-runtime/src/engine.rs:96-110` (`unsafe { Component::deserialize }` of `<data>/plugins/cache/<sha>-<engine>.cwasm`). Path grants and exec write roots are not kept out of the data directory: `src/plugin/api/paths.rs:240-266` and `manifest.rs:370-379` (`valid_path_prefix` accepts `~`).
- **What is wrong:** The SAFETY comment assumes that only the server writes the cache. Suppose a plugin holds a `paths` read-write grant that covers the data directory: `~`, or a prefix above `~/.peckboard`, or a program with that write root. That plugin can plant a `.cwasm` for its own (or another plugin's) next SHA. Wasmtime checks only the header and the compatibility hash, so the planted file runs as native code inside the server at the next load. That bypasses the exec sandbox and the audit. The same grant can also rewrite the SQLite database, including `plugin_grants`.
- **Fix:**
  - Refuse path grants and exec write roots that overlap the data directory, both at consent and in the guard.
  - Authenticate cache files before deserializing them: keep a SHA-256 of each serialized artifact in the database or in a server-only index, or use an HMAC keyed with a server secret.
  - Create the cache directory with mode 0700 and check ownership and mode before reading.

### Medium 4: `build-plugin.yml` Injects Manifest Text Into Shell and Holds a Write Token for the Whole Job

- **Where:** `.github/workflows/build-plugin.yml`:
  - `:96-99`: `id=$(jq -r .id …)`, written unvalidated to `$GITHUB_OUTPUT`, so a newline adds further outputs.
  - `:151-152`, `:176`, `:181`, `:189-190`, `:207`: `${{ steps.meta.outputs.id }}` and `${{ inputs.manifest }}` / `${{ inputs.ts-entry }}` are interpolated into `run:` scripts before `peck-plugin pack` validates the id.
  - `:75`: `permissions: contents: write` for the job, so callers must always grant write.
  - `:168`: `npm ci` with lifecycle scripts runs under that token.
  - `:132`: `cargo install --git … --tag` and the documented `uses: …@plugin-sdk-v…` both use movable tags.
- **What is wrong:** A manifest `id` such as `x"; curl …|sh; "` runs in the Build, Check and Release steps with a `contents: write` token. Any dependency's `postinstall` or `build.rs` also gets that token and can push tags or releases. A re-pointed SDK tag silently changes the `peck-plugin` binary that gates `check`.
- **Fix:**
  - In the meta step, validate the id with `^[a-z0-9][a-z0-9-]{0,62}[a-z0-9]$` and the version with semver. Pass both, and all `inputs.*`, through `env:` and quote them as `"$ID"`.
  - Split the work into a `build` job with `contents: read` and a `release` job with `contents: write` that consumes the artifact and runs only on tags.
  - Use `npm ci --ignore-scripts` where the toolchain allows it.
  - Document pinning by commit SHA (`uses: …@<sha> # plugin-sdk-v…`, `cargo install --rev`).

### Low 1: The Memory Limiter Never Rolls Back a Failed Growth

- **Where:** `peckboard-plugin-runtime/src/store.rs:44-56`.
- **What is wrong:** `memory_growing` commits `total = after` before Wasmtime knows the growth succeeded, and `memory_grow_failed` is not overridden. The Wasmtime 51 documentation says `memory_growing` is called "even when desired exceeds maximum", and that growth can then fail.
- **Trigger:** A memory with a declared maximum (for example `(memory 1 2)`), or an OS allocation failure. Each failed `memory.grow` adds its delta to `total` permanently. Later legitimate growth is refused and reported as "memory budget exceeded".
- **Fix:** Record the pending delta in `memory_growing` and subtract it in `memory_grow_failed`. Alternatively, check `desired <= maximum` before committing.

### Low 2: Audit Rows Record Secrets

- **Where:** `peckboard-plugin-runtime/src/guard.rs:290` (allowed HTTP: `"{method} {target.url}"`, which includes the query string and fragment) and `:432` (sessions-control / sessions-orchestrate: the first 200 bytes of the raw input).
- **What is wrong:** API keys and tokens in query strings, such as `?key=`, `?access_token=` or signed URLs, are persisted in `plugin_audit` and in the log. `send-message` / `orchestrate-send` rows store message text.
- **Fix:** For HTTP, record `scheme://host:port/path` only, with no query or fragment. For session imports, record the function, the target session id and the input length, not the input text.

### Low 3: `get-plugin-setting` Allows Undeclared Keys

- **Where:** `peckboard-plugin-runtime/src/guard.rs:220-234` (only a _declared_ secret is checked). The host reads any key in the plugin's namespace: `src/plugin/api/settings.rs:58-70`.
- **What is wrong:** A value stored under a key the current manifest does not declare is readable. Example: a secret entered while an earlier version declared it. An update that drops the declaration keeps running when the stored grant still fits (`grant_covers`, `manager.rs:2160-2162`), for instance when the operator had narrowed `secrets` to exclude that key.
- **Fix:** Deny keys that are not declared, the same way `set-plugin-setting` already does.

### Low 4: Unload Racing a Finishing Call Leaves an Instance in the Pool

- **Where:** `peckboard-plugin-runtime/src/plugin.rs:690-703` (`release` checks `is_unloaded()` and only then locks `idle`) against `unload` at `:811-834` (sets the flag, then takes `idle`).
- **What is wrong:** A call that passes the check before `unload` swaps the flag pushes its instance after `unload` has taken the list. That instance never runs `shutdown` and keeps its memory until the last `Arc<Plugin>` is dropped.
- **Fix:** Check the flag while holding the `idle` lock in `release`, and set the flag while holding the same lock in `unload`.

### Low 5: The In-Memory Compiled Map Is Never Evicted

- **Where:** `peckboard-plugin-runtime/src/engine.rs:25,125-130`. It also holds components compiled only for the install-time check at `src/plugin/manager.rs:1731-1739`.
- **What is wrong:** Every distinct component compiled (each update, and each refused install attempt) keeps its machine code in memory for the life of the process. A QuickJS or StarlingMonkey plugin is several MB to tens of MB.
- **Fix:** Drop the entry at unload when no other plugin uses it, or keep the map as a small LRU. Do not insert results of check-only compiles.

### Low 6: Concurrent Compiles in One Process Share a Temporary Cache File

- **Where:** `peckboard-plugin-runtime/src/engine.rs:140`. The temporary file name is `<key>.tmp-<pid>`, the same for two threads.
- **What is wrong:** Two loads of the same bytes at once (install racing boot, or two hosts) can interleave truncate, write and rename. A third reader can then see a partly written `.cwasm`. A truncated ELF is very likely refused by `deserialize`, so this is not exploitable, but it is fragile.
- **Fix:** Use `tempfile::NamedTempFile::new_in(dir)` followed by `persist`.

### Low 7: Runtime and SDK CI Stops Running After the Merge

- **Where:** `.github/workflows/plugin-runtime-test.yml:6-12`: `push` to `feat/plugin-runtime` only, plus `workflow_dispatch`.
- **What is wrong:** Once the branch is merged, no push or pull request runs the macOS and Windows runtime tests, the SDK tests or the fixture loads.
- **Fix:** Add `main` and `pull_request` with the same `paths:` filter.

### Low 8: `peck-plugin check` and the Runtime Disagree at the Edges

- **Where:** `peckboard-plugin-sdk/tool/src/component.rs:76-87` keeps only `Func` exports of an imported instance. The runtime, at `peckboard-plugin-runtime/src/plugin.rs:362-379`, counts every export, so a type or resource export becomes `UnknownFunction`. The tool type-checks the `setup` / `handle` / `shutdown` exports as functions. The runtime (`find_exports`, `plugin.rs:381-393`) checks only their presence: a mistyped export loads and then fails at the first call with `CallError::Setup`, although `LoadError::Exports` documents "missing or mistyped". The tool validates with wasmparser's default features rather than the engine's configuration.
- **Trigger:** A hand-built component with a type export in a contract instance passes `check` but is refused at load. A component whose `handle` has the wrong signature passes `load` and fails on every call.
- **Fix:** Share one checker: filter to functions in both, or refuse non-functions in both. Type-check the exports at load from `component.component_type().exports(engine)`.

### Low 9: Tests That Can Flake or Hang

- **Where:** `peckboard-plugin-runtime/tests/common/mod.rs:113-117`. `parked` is incremented before `self.release.notified()` is created, so `notify_waiters()` in `capabilities.rs::broker_caps_refuse_the_ninth_request` (`:397`) can miss a waiter. That call then runs to the 15 s deadline and the test panics on `unwrap`. There are also wall-clock bounds of 100 ms and 300 ms in `timing.rs:122,187,210,234`, `limits.rs:125-135` and `schedules.rs:15-34`.
- **What is wrong:** These pass on an idle machine and fail under load or on slow CI runners. The long-term note on load-sensitive tests on infra-01 applies.
- **Fix:** Create and `enable()` the `Notified` before incrementing `parked`. Widen the timing bounds, or assert on ordering instead of absolute times, wherever the claim under test allows it.

## Checked and Found Sound

- **Guard coverage.** Every contract import is linked only through `build_linker` (`store.rs:232-263`), which always calls `Guard::call`. An import with no active call is refused. The capability check comes before `hooks_only` and before the per-import checks. `scope` and `log` are the only imports without a capability. There is no "effective grant" import. The exec reply's `not_granted` field reveals only the plugin's own request minus its grant.
- **Load-time import check.** `classify_import` refuses everything outside `peckboard:plugin/<iface>@1.0.0` and the listed WASI 0.2 interfaces. That covers an empty instance under `wasi:sockets/*`, `wasi:http/*` or `jco:*`, bare top-level function imports, and wrong versions. The linker defines no socket or HTTP interface (`store.rs:268-283`). `hooks_only` functions are refused at load and again at call time.
- **Network classes.** `network.rs:61-178` covers the unspecified, loopback, RFC 1918, link-local, CGNAT, multicast, broadcast, documentation, benchmarking and metadata ranges, and judges IPv4-mapped, IPv4-compatible, NAT64 and 6to4 addresses by the IPv4 address they embed. Decimal, hex and octal IPv4 forms are canonicalized by the WHATWG parser before the check. Userinfo in the URL is refused. Only `http` and `https` are accepted. Port matching is exact. On the server side, `.no_proxy()` and `redirect::Policy::none()` (`http.rs:373-376`) remove the proxy and redirect concerns. Every redirect becomes a new, re-checked request made by the plugin.
- **Host patterns.** Patterns are lowercase-ASCII DNS names or IP literals (an IPv6 literal needs brackets). Suffix patterns never match the apex. `is_within` is correct for port, exact and suffix combinations. IDN hosts arrive as punycode from `url`, so they compare consistently.
- **SSH.** The port is refused when present but invalid. Vault-key use needs `ssh-keys` in the guard, and the host checks `grant.has(SshKeys)` again (`server_host.rs:286`). With duplicate JSON keys, the guard reads the last value while the host's serde derive refuses the input, so the request fails closed.
- **Paths.** `..` and relative paths are refused. The deepest existing ancestor is canonicalized. Dangling symlinks are refused. The host receives the resolved path, and the host side opens files beneath the granted root (`open_beneath`). The sandbox-review fixes (findings 4, 5 and 9) are present.
- **Settings.** Writes are refused for undeclared, secret, origin and origin-list settings, and for settings that are not `plugin_writable`. The guard and the host trim keys the same way.
- **Manifest.**
  - Parsing: `deny_unknown_fields` everywhere, serde-derive duplicate-field errors, `u8` concurrency, ranges checked for memory (16-512 MiB), deadline (1-610 s) and schedules (5 s minimum), so `clamp(1, concurrency)` cannot panic. The manifest is taken only from a top-level custom section, nested sections are ignored, and a second section is refused.
  - Grants: `check_within` covers capabilities, hosts, origins, programs, network programs, paths with modes, SSH, secrets and concurrency.
- **Pool and lifecycle.**
  - Instance accounting: `InstSlot` discards the instance on drop, so a trap, deadline, cancel, task abort or panic unwind never returns an instance to the pool. Traps and timeouts always discard; a guest `Err` keeps the instance. Post-return runs automatically in `call_async` (Wasmtime 51.0.1 documentation).
  - Calls and cancellation: `PluginCall::drop` cancels and aborts. Deadline and caller-drop fire the token. Unload closes the semaphore and cancels children. Schedules hold `Weak`, stop on the token, and never wait for an instance.
  - Locks: no lock is held across an await (`idle`, `ENGINES` and `COMPILED` are short `std` mutexes).
- **Build features.** GC and threads are off in the Wasmtime features, so shared memories and GC heaps are unavailable. Only the runtime crate depends on Wasmtime, so there is no feature unification.
- **TypeScript SDK.**
  - Host enforcement: nothing host-enforced depends on guest globals. Plugin code that replaces the host table or `crypto` affects only itself.
  - Randomness: the a2c-review defect (identical QuickJS `Math.random`) is fixed by `globals.js` `live()`, which reseeds from `wasi:random/random`, and is covered by `fresh_instances_get_distinct_randomness` for all three SDK fixtures.
  - Generated sources: `entry.mjs` and `preludeSource` quote every generated specifier with `JSON.stringify`.
- **Workflow inputs.** `backend` is passed through `env` and allow-listed. Actions are pinned by SHA. `plugin-runtime-test.yml` uses `contents: read` and `npm ci --ignore-scripts`.

## Not Checked Without Running Code

- **High 1.** The URL crate behaviour (a trailing dot is kept in `host_str`) and hyper-util passing the dotted name to the resolver were not confirmed by a live request. A `StaticResolver` test plus a reqwest test against a two-answer resolver would settle it.
- **Wasmtime defaults.** The default `ResourceTable` capacity in Wasmtime 51 (the documentation gives no default), and whether WASI 0.2 `cli::exit` in Wasmtime 51 also links `exit-with-code`.
- **StarlingMonkey randomness.** Whether StarlingMonkey reseeds `Math.random` after Wizer is relied on through the test fixture, not verified independently. A `Math.random` captured at module top level (`const r = Math.random`) keeps the generator baked into the snapshot under QuickJS. This is documented behaviour, not tested.
- **Workflow runs.** Actual GitHub runs of `build-plugin.yml` (per backend) and of `plugin-runtime-test.yml` on macOS and Windows.
- **Test results.** Whether the timing tests pass on this box under the current load. Nothing was run.

## Status After A13 (2026-12-14)

Card A13 fixed every finding below on `feat/plugin-runtime` (commits named in `HANDOFF.md`, section A13). Each fix has a regression test that fails without it.

| Finding                        | Status | Fix                                                                                                                                                                                                                                                                                                                                                                                                          | Regression test                                                                                                                                                                                                                                                                                      |
| ------------------------------ | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| High 1 trailing-dot host       | fixed  | `network.rs` `canonical_url` / `canonical_domain`: one normalisation (lower-case, one trailing dot stripped, ASCII after IDNA, no empty label, no userinfo, `http(s)` only), URL rebuilt from it; `check_url` refuses a URL whose domain differs from the checked host. Server `http.rs`: `PinnedResolver` (answers only the pinned name, fails every other) on both outbound clients, no `resolve_to_addrs` | runtime `network::tests::trailing_dot_host_is_canonical_in_the_target_url`, `numeric_ipv4_forms_and_unspecified_are_refused`, `canonical_domain_rules`; server `plugin::api::http::tests::a_trailing_dot_url_reaches_only_the_pinned_address`, `other_names_and_redirect_targets_are_never_resolved` |
| High 2 hooks without the grant | fixed  | Manifest `Grant::hook_delivery` (one decision function); `Plugin::check_hook` in `call` and in `run` (schedules); `CallError::NotGranted`; audited once per load and hook (`import: hook-delivery`). Server `targets()` / `chain()` are A11's (call `Grant::hook_delivery`)                                                                                                                                  | manifest `grant::tests::hooks_follow_the_grant_not_the_request`; runtime `review_fixes::a_hook_whose_capability_is_not_granted_is_not_delivered`, `unticking_a_hooks_only_capability_stops_its_hook`                                                                                                 |
| Medium 1 audit flood           | fixed  | Guard: denials collapsed per (import, reason) per 1 s window, at most 20 distinct per window, summary records with counts; allowed records through `AuditSink::try_record_required` before the operation, 2 s wait, then the call is refused. Server `AuditWriter`: per-plugin, per-kind queue caps (4 096 allowed, 1 024 denied), operator records never dropped                                            | runtime `review_fixes::repeated_denials_collapse_into_one_record_with_a_count`, `distinct_denials_are_rate_limited_per_window`, `an_allowed_operation_whose_record_cannot_be_queued_does_not_run`; server `plugin::audit::tests::the_queue_is_bounded_per_plugin_and_kind`                           |
| Medium 2 host memory           | fixed  | `ResourceTable::set_max_capacity(10 000)`; tables at most 65 536 elements and charged to the instance budget; guest stdout / stderr at most 64 KiB and 256 lines per call, 100 lines/s, one "output truncated" line per call                                                                                                                                                                                 | runtime `limits::creating_host_handles_in_a_loop_fails_cleanly` (`fixtures/wat/handles.wat`), `store::tests::*` (4)                                                                                                                                                                                  |
| Medium 3 cache planting        | fixed  | `PluginHostBuilder::protected_dir` (server: the data dir): guard refuses paths, exec `cwd` and folders inside it; server refuses them again in `path_op` and the files scope; exec profile already carved it. Cache dir 0700, files 0600 (`tempfile`), a cache file is used only when regular, owned by the server user, not group / other writable. Consent shows `paths_clipped`                           | runtime `paths::tests::the_data_directory_is_never_reachable`, `review_fixes::granted_paths_and_working_directories_never_reach_the_data_directory`, `engine::tests::cache_files_are_private_and_untrusted_ones_are_ignored`                                                                         |
| Medium 4 `build-plugin.yml`    | fixed  | All inputs and manifest values through `env:`; id `^[a-z0-9][a-z0-9-]*$`, semver version; `build` job `contents: read`, separate `release` job `contents: write` with no build tool; `npm ci --ignore-scripts`; new required input `sdk-commit`, tag checked with `git ls-remote`, tool installed with `--rev`; actions pinned by commit                                                                     | not runnable here (GitHub Actions); read and YAML-parsed                                                                                                                                                                                                                                             |
| Low 1 limiter rollback         | fixed  | Growth past the item's maximum never charged; an OS allocation failure of the growth just permitted is undone; a failure without one changes nothing                                                                                                                                                                                                                                                         | `store::tests::a_growth_past_the_maximum_or_a_failed_one_costs_nothing`                                                                                                                                                                                                                              |
| Low 2 audit secrets            | fixed  | `audit::audit_url` (`scheme://host:port/path`) and `audit::input_summary` (session id, input length): the one helper for audit targets (A11 M3 reuses it)                                                                                                                                                                                                                                                    | `audit::tests::audit_forms_hold_no_secrets`, `review_fixes::audit_detail_has_no_query_string_or_message_text`                                                                                                                                                                                        |
| Low 3 undeclared settings      | fixed  | `get-plugin-setting` refuses a key the current manifest does not declare                                                                                                                                                                                                                                                                                                                                     | `review_fixes::an_undeclared_setting_cannot_be_read`                                                                                                                                                                                                                                                 |
| Low 4 unload race              | fixed  | `release` reads the flag under the pool lock; `unload` sets it under the same lock                                                                                                                                                                                                                                                                                                                           | `plugin::tests::release_racing_unload_discards_the_instance`                                                                                                                                                                                                                                         |
| Low 5 compiled map             | fixed  | In-memory map holds only components leased by loaded plugins (`CompiledLease`, dropped at unload), at most 64; `PluginHost::check` (install) keeps nothing in memory                                                                                                                                                                                                                                         | `engine::tests::check_compiles_stay_out_and_leases_drop_entries`, `plugin::tests::unload_gives_back_the_compiled_lease`                                                                                                                                                                              |
| Low 6 shared temp file         | fixed  | `tempfile::Builder::tempfile_in` + `persist`                                                                                                                                                                                                                                                                                                                                                                 | `engine::tests::concurrent_compiles_use_distinct_temp_files`                                                                                                                                                                                                                                         |
| Low 7 CI trigger               | A12    | Not duplicated (card A12)                                                                                                                                                                                                                                                                                                                                                                                    | —                                                                                                                                                                                                                                                                                                    |
| Low 8 `check` / load disagree  | fixed  | `EffectiveImport.other_items` (+ `NOT_AN_INSTANCE`) filled the same way by tool and runtime, `ImportViolation::NotAFunction`; export types rendered by both and checked by `peckboard_plugin_manifest::check_exports`, at load (`LoadError::Exports`) and in `check`                                                                                                                                         | shared `fixtures/wat/edge-cases.json` (+ `minimal.wat`, `mistyped-handle.wat`, `contract-import-type.wat`): tool `check_agrees_with_the_runtime_on_the_edge_cases`, runtime `load::check_and_load_agree_on_the_edge_cases`                                                                           |
| Low 9 flaky tests              | fixed  | Mock registers its `Notified` before counting a call as parked; timing tests assert ordering (ticks during the spin, overtaking, deadline before the long call) or a 10 s bound; schedules and the busy test poll for the state (`wait_until`, 60 s hang guard) or park explicitly                                                                                                                           | the rewritten tests themselves                                                                                                                                                                                                                                                                       |

Not changed: `peck-plugin check` still validates with `wasmparser`'s default features (the engine refuses shared memories at compile, so a threads component passes `check` and fails install).

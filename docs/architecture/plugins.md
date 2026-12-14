# Plugin System

Peckboard runs plugins as WebAssembly **components** on an embedded Wasmtime. A plugin is one `.wasm` file: a component of the WIT world `peckboard:plugin@1.0.0` with its manifest stored in a custom section. The operator installs it, reads what it asks for on a consent screen, and grants some or all of it. A plugin can only do what its manifest requests **and** the operator granted; everything else is refused and recorded in an audit log.

This page is for Peckboard developers. Operators read [Plugins](../plugins.md); plugin authors read the [Plugin Author Guide](../plugin-authors.md).

The ten AI providers (claude, codex, cursor, gemini, grok, kimi, antigravity, ollama, openai-compat, mock) are **not** plugins in this sense: they are trusted native code outside the capability model. See [AI Provider System](providers.md).

## Where the Code Lives

| Path                                                                     | What it is                                                                                                                                                                                                    |
| ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `peckboard-plugin-sdk/wit/plugin.wit`                                    | The contract: world `peckboard:plugin`, one interface per capability group                                                                                                                                    |
| `peckboard-plugin-sdk/manifest/`                                         | Crate `peckboard-plugin-manifest`: manifest types and validation, capability vocabulary, hook → capability table, import table, `Grant`, host patterns, custom-section read / write. No Wasmtime              |
| `peckboard-plugin-runtime/`                                              | Crate `peckboard-plugin-runtime` (no server dependency): engine and compiled-code cache, plugin thread pool, instance pool, deadlines, cancellation, capability guard, network policy, HTTP broker, schedules |
| `peckboard-plugin-sdk/rust/`, `ts/`                                      | Guest SDKs (Rust crate `peckboard-plugin-sdk`, npm package `peckboard-plugin-sdk`)                                                                                                                            |
| `peckboard-plugin-sdk/tool/`                                             | Crate `peckboard-plugin-tool`, binary `peck-plugin` (`pack`, `inspect`, `check`, `wit`)                                                                                                                       |
| `src/plugin/manager.rs`                                                  | `PluginManager`: the server's facade. Install, grant, boot status, hook dispatch, routes, MCP tools, UI catalog, stats                                                                                        |
| `src/plugin/api/`                                                        | Host operations, one file per capability group; `server_host.rs` is the runtime's `HostApi` implementation                                                                                                    |
| `src/plugin/audit.rs`                                                    | `AuditWriter`: batches audit events into `plugin_audit`                                                                                                                                                       |
| `src/plugin/registry.rs`                                                 | Registry v2 index, download and SHA-256 check                                                                                                                                                                 |
| `src/plugin/hooks.rs`, `notify.rs`                                       | Hook names, `Verdict`, HTTP / MCP payload types; payload builders for notification hooks                                                                                                                      |
| `src/plugin/permissions.rs`                                              | Old permission strings → capabilities (`LEGACY_PERMISSIONS`), the capability checks core makes itself                                                                                                         |
| `src/sandbox/plugin_exec.rs`, `seccomp.rs`                               | The plugin exec profile (Landlock rules, seccomp filter, environment, enforcement report)                                                                                                                     |
| `src/security.rs`                                                        | Plugin-page Content-Security-Policy                                                                                                                                                                           |
| `src/routes/plugins.rs`, `plugin_api.rs`, `plugin_ui.rs`, `plugin_ws.rs` | Plugin HTTP surface                                                                                                                                                                                           |
| `peck-plugins-components/`                                               | The embedded `session-control.wasm` and its `.version`                                                                                                                                                        |
| `web/src/components/PluginConsentDialog.tsx`, `PluginAuditModal.tsx`     | Consent and audit screens                                                                                                                                                                                     |

```mermaid
flowchart LR
  subgraph Core[Peckboard server]
    CS[Hook call sites, MCP, HTTP routes] --> PM[PluginManager]
    PM --> RT[Plugin runtime: own thread pool, instance pool, deadlines, memory]
    RT -->|every import| G[Capability guard + audit]
    G --> API[ServerHost: host operations in src/plugin/api]
    API --> SB[Exec profile for programs a plugin runs]
  end
  RT <-->|WIT world peckboard:plugin| P1[Instance 1]
  RT <--> P2[Instance 2]
  RT <--> P3[Instance N]
```

## Runtime

- **Wasmtime** is pinned at `=51.0.1` (`WASMTIME_VERSION` in `peckboard-plugin-runtime/src/lib.rs`; why and until when: `design/plugin-runtime/experiments/wasmtime-pin.md`). Only the component model is used; WASI sockets and `wasi:http` are never linked.
- **Thread pool.** Plugin calls run on a process-global multi-thread Tokio runtime (`runtime::global()`, threads named `peck-plugin`, one worker per CPU), never on the server's runtime. A dedicated thread advances the Wasmtime epoch every 10 ms (`EPOCH_TICK`); a guest yields to the scheduler at each tick, so a spinning guest does not hold a worker thread.
- **Compiled-code cache.** Compiled components are cached as `<data>/plugins/cache/<sha256>-<engine id>.cwasm`, read into memory (never mapped) and written through a temp file + rename. Each file starts with an HMAC-SHA256 over its name and the serialized component, under a key generated once and kept in memory and in `<data>/plugins/cache/.cache-mac-key` (mode 0600); a file whose MAC does not verify (planted, renamed, from another key) is ignored and the component recompiled. Only a component that passed every load or install check is written (a refused install leaves nothing). When the host is built (boot) the cache is pruned: entries unused for 30 days, then the least recently used down to 2 GiB.
- **Data directory.** Boot makes `--data-dir` absolute and canonical before anything uses it, and the plugin host refuses to start with a relative or unresolvable protected directory (`PluginHostBuilder::try_build`), so the data-directory protection of granted paths, working directories and the files scope can never be silently off. Granted-path and files-scope opens (`src/plugin/api/paths.rs` `open_beneath`) open the parent beneath the grant or folder root with `openat2(RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS)`, check the real path of the parent's descriptor and then of the opened file's descriptor against the data directory before any byte is read or written (a write never creates a file there), and open the final component with `O_NOFOLLOW`: a directory swapped for a symlink after the path checks reaches neither outside the root nor the data directory. Kernels before 5.6 open the parent by its canonical path; the descriptor checks still apply.
- **Host imports are async** on the host side. Short host operations (database work) run through `spawn_blocking`; programs, HTTP requests and SSH operations are async and cancellable (see below).
- **No synchronous re-entry.** No host operation dispatches a hook into plugins synchronously. Anything that reaches back into the app goes through the fire-and-forget `LiveHost`, so a plugin with one instance cannot deadlock on itself (`src/plugin/api/server_host.rs`, test `no_host_operation_dispatches_a_hook_synchronously`).

## Instance Pool and Concurrency

Each plugin has a pool of instances; **one call runs on one instance at a time**.

- Pool size = the manifest's `concurrency` (default 1, at most 16). The operator may lower it in the grant (`grant.concurrency`).
- Instances are created on demand. A new instance runs the guest's `setup` once before its first call. Idle instances above one are dropped after 5 minutes (`DEFAULT_IDLE_TTL`).
- A call waits for a free instance until its deadline; then it fails with `plugin busy`.
- An instance that traps, exits or passes its deadline is discarded; the next call gets a fresh one.
- Instances share nothing in memory. Durable state lives in the plugin store (`plugin_data`), so concurrent calls of the same plugin can interleave store writes.
- Calls of one plugin never wait for calls of another plugin, and none blocks the server.

Stats per plugin (`WasmPluginStats` in `GET /api/plugins`): `calls`, `errors`, `pool_size`, `instances_live`, `instances_busy`, `instances_created`, `busy_ms`, `last_call_ms`, `last_call_at`, `component_bytes`.

## Deadlines, Memory and Cancellation

- **Deadline per call**: the manifest's `deadline_secs` (default 15 s, at most 610 s). On expiry the call returns `plugin call deadline exceeded` and the instance is discarded.
- **Cancellation**: every call carries a `CancelToken` that fires on the deadline, when the caller goes away, and when the plugin is unloaded. Cancellable host operations in flight stop at once: a program's whole process group is killed (`SIGKILL`) and its temp directory removed; an HTTP request is aborted; an SSH exec closes its channel and an SFTP operation drops its session. A short database operation that already started may still complete.
- **Memory**: one budget per instance across all its memories (`memory_mib`, default 128 MiB, 16 to 512). Shared memories are refused at load.
- **HTTP caps** per plugin (`broker.rs`): at most 8 requests in flight and 32 MiB of response bodies buffered; the excess is refused, not queued.

## Capability Guard and Audit Log

Every import a guest calls passes `guard::Guard` (`peckboard-plugin-runtime/src/guard.rs`) before `ServerHost` runs it. The guard checks the import's capability against the plugin's **grant** and applies the parameter rules: network hosts and origins (after DNS resolution, against the resolved addresses), SSH host patterns and ports, path prefixes (resolved without following symlinks out of the prefix; the guard rewrites the request to the resolved path), the settings write rules, secret reads, input size. A refused call returns an error to the guest and the host operation is never called.

Every denial, and every allowed network, program, SSH, path and session-control call, becomes an audit event. Denials are collapsed per plugin load (`Guard`): within one second the first denial of each import and reason is recorded and repeats are counted, at most 20 distinct denials are recorded, and when the window ends the repeats are reported with their count (`AuditSink::record_repeated`) and one `N further denials suppressed … from K distinct imports: a, b` record follows (every denial beyond the 20 is counted, and the record names the imports they came from, so a flood of one denial cannot hide probes of other imports). In `plugin_audit` an identical denial (same plugin, import, capability and detail) within 60 s is folded into one row: its `count` grows and `last_at_ms` moves on. An allowed operation is recorded **before** it runs (`AuditSink::try_record_required`); when its record cannot be queued within two seconds the call is refused (`denied: the audit record could not be queued …`). Detail never holds request contents or secrets: every URL in a detail is reduced to `scheme://host:port/path` with every path segment longer than 20 characters replaced by `…` (`scrub_detail`, `audit_url`: no user information, query, fragment or path token such as `/bot<TOKEN>/sendMessage` or `/api/webhooks/<id>/<token>`), also in the server log (`LogAudit`); HTTP rows record `METHOD scheme://host:port/path` in that form, program runs the program name and the argument count (never argv values or in-memory file contents), session-control rows the session id and the input's length. Every detail and denial reason is capped at 512 bytes (`clean_detail`, cut on a character boundary with a `… [truncated, N bytes]` marker) where the guard creates it and again in the server's writer; plugin-supplied text in server log lines (a guest error, a refusal) is capped the same way. A hook not delivered because its capability is not granted is recorded once per load (`import: hook-delivery`). `AuditWriter` (`src/plugin/audit.rs`) queues events per plugin and kind (at most 4 096 allowed and 1 024 denied events of one plugin wait; a denial over that is counted and dropped, an allowed event is handed back so the guard refuses the operation) and a thread `plugin-audit` writes them to table `plugin_audit` in batches of up to 256 rows, at most 250 ms after the first queued event; each plugin keeps at most 10 000 rows, the oldest pruned first. A batch whose database write fails is not silent: every required record in it (an allowed operation, which already ran) is logged at error with its fields and counted per plugin; `GET /api/plugins/{id}/audit` returns that count as `lost_records` (since the server started). **Operator records** (grant decisions `grants#decision`, writes to a plugin's origin or secret settings, `hook: "operator"`) are written synchronously (`record_operator_now`: the request returns after the row is written), never dropped, never counted against a cap or pruned by it. Rows older than **Settings → Retention → plugin audit** days (`plugin_audit_max_age_days`, default 30, 0 keeps them) are pruned by the hourly sweeper. Indexes `(plugin_id, id)`, `(plugin_id, outcome, id)` and `(at_ms)` serve the viewer's paging and the sweep. `GET /api/plugins/{id}/audit` (admin; `before`, `limit` 1-500, `outcome`) pages them newest first, with `count` and `last_at_ms`, plus `lost_records`.

### Network

The only network path is the import `http-request`, brokered by the host:

- Grants: host patterns (`api.example.com`, `*.example.com`, `*` = any host), "the origin in setting X" (`origin_settings`: the URL in a plugin setting; such a setting cannot be secret), "the origins listed in setting X" (`origin_list_settings`: a `string_list` or `key_value_list` setting whose entries, or values, are URLs the operator types, read through `HostApi::setting_list`; same rules), and flags `loopback` and `lan`. Loopback, private, link-local and other special addresses (including their IPv4-mapped, NAT64 and 6to4 forms) are refused unless the matching flag is granted.
- A denial for a host outside the grant adds `; not granted: network host '*' (any host), which the plugin requested` when the manifest asks for `*` and the grant leaves it out (SSH denials likewise name `SSH host '*'`).
- The name is resolved first and the connection is pinned to the checked addresses (`resolve_to_addrs` in `src/plugin/api/http.rs`).
- Redirects are not followed: the guest gets the 3xx response, and following it is a new request that passes the guard again.
- The client comes from the shared `crate::http_client::builder()`, built with reqwest's `system-proxy` feature, so proxy variables in the server's environment apply to plugin requests too.

### Programs

`exec` (named programs) and `exec.any` run programs in the **plugin exec profile** (`src/sandbox/plugin_exec.rs`), stricter than the agent sandbox: an allow-list of readable and writable locations, a private temp dir per call under `<data>/plugin-exec/tmp/`, an environment cleared to a base set, no network without `exec-network`, no `setsid` / `setpgid`, no device `ioctl`. It is built from Landlock (Linux) plus a seccomp filter (x86-64 and AArch64). `sandbox::plugin_exec::enforcement()` reports which parts the running kernel enforces; the consent screen shows the rest as "not enforced on this system". Where no sandbox exists (macOS, Windows, Linux without Landlock) programs are refused unless the operator ticked "allow unsandboxed" for that plugin (`Grant::allow_unsandboxed`). The operator-facing description is in [Plugins](../plugins.md#programs-a-plugin-runs). Core's own `exec_impl` (MCP tools, background tasks) does not use this profile.

The exec host op (`src/plugin/api/plugin_exec.rs`) adds, on top of the profile:

- **`HOME`** is the call's temp dir, or the real home with `exec-home-read` or `exec-real-home` (`ExecProfile.real_home`). `exec-real-home` changes only `HOME`: the Landlock read set is the same with and without it, so a plugin pairs it with `paths` reads of the directories it needs.
- **`cwd`**: the guard accepts a working directory only inside a granted `paths` prefix (read access; capability `paths` required) and rewrites it to the resolved path; the host op checks it again (must be a directory) and `ExecProfile.cwd` joins `check_writable_roots`, so `/`, the home directory and its ancestors are refused even under a path grant.
- **`folder_id`** (capability `exec-folders`, not with `cwd`): a Peckboard folder id. The guard checks the capability (denied and audited without it) and resolves the id through `HostApi::folder_path` (unknown id: an error, not run) to name the folder in the audit line; it passes the id on unchanged. The host op checks the capability again, resolves the folder itself (`named_folder_blocking`: canonical, must be a directory), adds it to `ExecProfile.read_paths` (read-only; unless it is the caller's own folder, which stays read-write) and sets it as `ExecProfile.cwd`, so the `check_writable_roots` refusal of `/`, the home directory and its ancestors applies to it too.
- **Network per program**: `ExecProfile.network` = `Grant::program_network(manifest exec.network_programs, command)`: `exec-network` granted and either the manifest lists no network programs (every program, the pre-C1 behaviour) or the grant's `exec_network_programs` (a subset the operator may narrow, `Grant::check_within`) names this program. Every other program gets the full network-denying profile (Landlock net rules and the seccomp socket filter), and the reply's `not_enforced` follows the same flag.
- **`files`**: at most 16 in-memory files of 64 KiB (`{name: text | {"base64"}}`, names `[A-Za-z0-9._-]`, not starting with `.`) written to `<temp>/files/<name>` (directory 0700, files 0600, `O_CREAT|O_EXCL|O_NOFOLLOW`); `{{file:NAME}}` in `args` becomes the path. Secrets thereby stay out of argv and the environment.
- **Audit detail** of an allowed run: `program '<name>', N arguments[, network allowed | network closed][, working directory <dir>][, in folder <dir> (id <id>)][, files: a, b]` (`exec_detail` in `guard.rs`; the network note only when `exec-network` is granted), never argument values or file contents.
- **Reply** `not_granted`: the requested `exec-network`, `exec-home-read`, `exec-real-home`, `exec-folders` and `exec-user-env` the grant lacks, in plain words.

### Settings and Secrets

A plugin with `settings` may read its non-secret settings and write only those its manifest marks `plugin_writable`. A setting named by a network grant (an origin setting or an origin list setting, `Manifest::is_origin_setting`) and every secret setting are written only by the operator through `PUT /api/plugins/{id}/settings`; a plugin write is refused and audited. Secret settings are readable only with `secrets` and only those named under the manifest's `secrets` and granted. Because the guard reads origin settings on every request, a new value takes effect for the next request.

### Caller Scope

The scoped operations (sessions, files, questions, dispatch) act on shared data, so the capability alone is not enough. `PluginManager` attaches the caller's scope to each call (`CallScope` JSON in `CallInfo::context`; never supplied by the plugin): an **invocation** scope for MCP tools (folder, project and session derived from the MCP token and session row) or a **user** scope for authed routes and user-triggered hooks. A user scope counts only for a plugin granted `user-authority`. The rules in `src/plugin/api/mod.rs`: reading or changing a session requires that the plugin marked it with its own session metadata, and every scoped call of an invocation stays inside the caller's folder, project or a global session. A user scope carries the signed-in user's id and is held to that user instead: session reads, lists and dispatch reach only the sessions the user may open (`auth::access::may_access_session`: own sessions, board-attached ones, every session for an admin), and a session it creates belongs to that user. `create_session` lands in the caller's own folder and project. Notifications and schedules carry the plugin's identity only.

### SSH and the Key Vault

`ssh` grants host patterns (`*` = any host); a non-numeric or out-of-range port is refused. Using a key from the server-side SSH key vault is the separate capability `ssh-keys`. `ssh-key-list` returns metadata only; a `{key_id}` reference is resolved to key material inside `src/plugin/ssh.rs` just before connecting and never crosses into the guest. Vault rows are written only by the admin routes `POST /api/ssh-keys` and `POST /api/ssh-keys/generate`. The vault key (`<data_dir>/ssh_vault_key`, AES-256-GCM) protects a copied database, not a compromised host. A plugin's programs cannot read the data dir: the exec profile never grants it, except the call's own temp dir.

## The Contract

World `peckboard:plugin@1.0.0` (`peckboard-plugin-sdk/wit/plugin.wit`):

| Export                                            | Meaning                                                                              |
| ------------------------------------------------- | ------------------------------------------------------------------------------------ |
| `setup() -> result<_, string>`                    | Runs once per new instance. A failure fails the call (`plugin setup failed: …`)      |
| `handle(hook, payload) -> result<string, string>` | One hook delivery; `payload` and the result are JSON text (a verdict for most hooks) |
| `shutdown()`                                      | Runs per instance at unload, at most 1 s                                             |

Imports are 19 interfaces, one per capability group: `store`, `settings`, `http`, `exec`, `files`, `paths`, `ssh`, `ssh-keys`, `sessions-read`, `sessions-write`, `sessions-control`, `sessions-orchestrate`, `questions`, `cards`, `projects`, `models`, `browser-runs`, `scope`, `log`. Every function is `func(input: string) -> result<string, string>` carrying JSON. `scope` (`caller-scope`, `granted-network`) and `log` are always allowed; `granted-network` (the plugin's own effective network grant, with the granted origin settings' current values) is answered by the runtime guard itself (`peckboard-plugin-runtime/src/guard/own_grant.rs`), not by `HostApi`, and is not audited. `secrets` and `user-authority` have no import of their own (the guard checks secret reads; the server checks `user-authority` on authed routes and user scopes). The full capability → import table is in the [Plugin Author Guide](../plugin-authors.md).

Load refuses a component (`PluginHost::load`, also run by `peck-plugin check` and at install) when: the manifest section is missing or invalid; an import goes beyond the requested capabilities or the linkable WASI set (`LINKABLE_WASI`); an import belongs to a capability the manifest marks `hooks_only`; a hook is subscribed without the capability its payload needs; `setup` / `handle` / `shutdown` are missing; it uses shared memory. This is a static check: no plugin code runs before a grant.

`hooks_only` lists requested capabilities a plugin holds only so its hooks receive their payloads (`card.step.after` needs `cards`). Each must be requested and needed by a subscribed hook (`Manifest::validate`). Besides the load check (`check_effective_imports` with `ImportViolation::HooksOnly`), the guard refuses every call of such a capability's functions, audited. TypeScript components import only the host functions their code names (`peck-plugin-build`, through `peck-plugin imports` and `peck-plugin wit --functions`); Rust components import only the functions they call.

## Hooks

The hooks that exist are exactly the table in `peckboard-plugin-sdk/manifest/src/hooks.rs` (16). A manifest naming any other hook fails validation.

| Hook                      | Fired by                                                                     | Kind                                            | Capability the subscription needs |
| ------------------------- | ---------------------------------------------------------------------------- | ----------------------------------------------- | --------------------------------- |
| `mcp.tool.invoke`         | A session calls one of the plugin's MCP tools                                | Terminal (to the tool's owner)                  | —                                 |
| `http.request.before`     | A request on `/plugin-api/*` matches a public route                          | Terminal (first plugin that serves)             | —                                 |
| `http.request.authed`     | A signed-in request on `/api/plugin-ui/*` matches an authed route            | Terminal; plugin needs `user-authority` granted | —                                 |
| `timer.tick`              | Every 30 s                                                                   | Notification                                    | —                                 |
| `schedule.fire`           | A manifest schedule is due                                                   | Per plugin                                      | —                                 |
| `session.message.before`  | A chat message is sent (pre-hatcher path, `src/routes/sessions/dispatch.rs`) | Chain, user scope                               | `sessions-read`                   |
| `session.agent.ended`     | An agent turn ends (`src/provider/agent.rs`)                                 | Notification                                    | `sessions-read`                   |
| `session.prehatch.answer` | A pre-hatcher approval is answered (`src/service/questions.rs`)              | Chain, user scope                               | `sessions-write`                  |
| `session.prehatch.cancel` | A pre-hatched message is cancelled                                           | Chain, user scope                               | `sessions-write`                  |
| `session.user.answer`     | A user answers a question that feeds experts                                 | Chain, user scope (spawned)                     | `questions`                       |
| `question.pending`        | An agent asks a question                                                     | Notification                                    | `questions`                       |
| `card.step.after`         | A card moves to another workflow step                                        | Notification                                    | `cards`                           |
| `project.paused`          | A project is paused                                                          | Notification                                    | `projects`                        |
| `worker.blocked`          | The orchestrator finds a worker blocked                                      | Notification                                    | `projects`                        |
| `terminal.hosts.list`     | The terminal lists SSH hosts                                                 | Collect from every granted plugin               | `ssh`                             |
| `terminal.host.resolve`   | The terminal opens an SSH host of a plugin                                   | Call to the owning plugin                       | `ssh`                             |

- **Delivery follows the grant.** A hook reaches a plugin only when the plugin is approved, subscribes to it and was **granted** every capability in the last column (`Grant::hook_delivery`, used by `targets`, `route_targets`, `collect_hook`, `call_plugin_hook` and the listener mask, and again by the runtime before the call). A capability that is requested but unticked at consent means the hook is never delivered.
- **Chain** (`PluginManager::dispatch`, `dispatch_scoped`, `dispatch_authed`): plugins run one after another in load order; an `allow` with a payload replaces the payload for the next plugin; a `cancel` ends the chain and the operation. On `session.message.before` a rewrite or a cancel takes effect only for a plugin granted `sessions-write` (`verdict_capability`); with `sessions-read` alone the plugin reads the message, its rewrite or cancel is ignored (treated as skip) and audited as denied (`verdict#rewrite` / `verdict#cancel`).
- **Notification** (`dispatch_notify`, `plugin::manager::notify`): every subscribed plugin gets its own task; results are ignored.
- **Terminal**: the route or tool owner answers.
- `has_listeners(hook)` is one atomic load, so a hook point with no subscriber costs nothing.

Verdicts (`src/plugin/hooks.rs`): `{"verdict":"allow","payload"?:…}`, `{"verdict":"cancel","reason":…}`, `{"verdict":"skip"}`. A call that fails (deadline, trap, busy) counts as skip for chains and notifications.

Core still checks four old permission points itself, now as capabilities (`src/plugin/permissions.rs`): `user-authority` (authed routes and the trusted-caller proof), `sessions-control` (every MCP tool of a plugin that requests it is refused to worker sessions and hidden from them), `ssh` and `ssh-keys` (terminal hooks and vault keys, `src/terminal/resolver.rs`).

## Routes, Pages and UI Items

### Public Routes (`/plugin-api/*`)

Declared in `routes.public` as `{"method", "path"}` with **full request paths**; `:param` segments and a trailing `*rest` catch-all; method `*` matches any. Requires hook `http.request.before`. Not behind authentication or the origin check: the plugin authenticates requests itself (for example API keys). `PluginManager::serve_http` sends the plugin that owns the matching route the payload `{method, path, query, headers, body, params}` (header names lower-case, body as UTF-8 text, `params` the captured path segments). A path with a `..` segment, or one that becomes `..` or contains `/`, `\` or NUL after up to four rounds of percent-decoding (`%2e%2e`, `.%2E`, `%252e%252e`, `%2f`, `%5c`), is refused with 400 before any plugin sees it (`http_response::path_refusal`, both route surfaces).

**Route ownership** (`route_blocks` in `manager.rs`): a route is served only for paths a plugin's manifest declares, and two plugins never share one. Plugins are ordered by first-install time (embedded plugins first; recorded in the plugin store `core.plugin-installs` / `installed-at`, kept across upgrades, forgotten at uninstall; a plugin installed before the record existed gets one at boot in id order). A declared route that overlaps (some request matches both) a route of an earlier plugin is **blocked** for the later plugin: never served for it, listed in `declarations.routes_blocked` (`surface`, `route`, `owner`, `owner_route`) and shown at consent as "will not be served". Every installed plugin counts, whatever its status; only an uninstall frees its routes. Dispatch therefore never depends on load order. The same applies to authed routes.

The plugin answers `allow` with a response `{status?, headers?, body?}`: `status` defaults to 200; a string `body` is sent as is, any other JSON value is serialized with `content-type: application/json` unless the plugin set one. `cancel` → 500 with `{"error": reason}`; `skip` or a failed call → 500; no matching route → 404.

**Response rules** (`src/plugin/http_response.rs`, both route surfaces): a status outside 200-599 (1xx included) becomes 502. Headers pass an allow-list: `content-type`, `content-length` (only when it equals the body length), `cache-control`, `etag`, `last-modified`, `content-disposition` (`attachment` or `inline`, filename sanitised), `content-language`, `vary`, `retry-after`, the plugin's own `content-security-policy` (core's is a separate header), `location` only as a relative path that matches a route the same plugin declares, the CORS headers `access-control-allow-origin`, `-allow-methods`, `-allow-headers`, `-expose-headers` and `-max-age` (never `-allow-credentials`; Peckboard authenticates by bearer token, not cookie, so a cross-origin read carries no ambient authority), and `www-authenticate` only with the `Bearer` scheme (Basic, Digest or Negotiate would open the browser's password prompt on Peckboard's origin). `x-content-type-options: nosniff` is always set. Everything else is dropped, notably `set-cookie`, `service-worker-allowed`, `clear-site-data`, `access-control-allow-credentials`, `refresh`, `link`, `x-frame-options` and `strict-transport-security`.

### Authed Routes (`/api/plugin-ui/*`)

Declared in `routes.authed`; requires hook `http.request.authed`, and the route is only served for a plugin **granted `user-authority`**. Core runs `require_auth` first, adds `"user": {"id"}` to the payload and runs the call with a user scope. The folder, project or session comes from the headers `x-peckboard-session-id`, `x-peckboard-project-id`, `x-peckboard-folder-id` (most specific wins) that the host page adds (`web/src/components/PluginFullPage.tsx`). `resolve_authed_scope` looks the id up again and checks it against the logged-in user: a session the user may not open (`auth::access::may_access_session`) refuses the request with 403 instead of widening the scope; projects and folders are shared by every logged-in user, so they need only exist; an unknown id gives an empty scope.

### Plugin-Page Security

`src/security.rs` appends its own Content-Security-Policy to every `/plugin-api/*` and `/api/plugin-ui/*` response, including 401 and 404 ones:

```text
connect-src 'self' <ui.connect origins>; default-src 'self' data: blob:; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; frame-src 'self'; form-action 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; sandbox allow-scripts allow-forms allow-downloads[ allow-popups]
```

It is a second header, so the browser enforces both it and the plugin's own policy. Inline scripts and styles stay allowed (existing pages use them); scripts, styles and every other fetch from another origin are not, and `eval` is not (`'wasm-unsafe-eval'` only). The `sandbox` directive gives the document an opaque origin wherever it is shown, also when a page is opened directly in a tab (a link, a bookmark, a URL a tool returned): it can then read neither the app's storage nor call `/api/*` with the user's credentials. `allow-popups` is added only when the manifest sets `ui.popups`; `frame-ancestors 'self'` keeps the page out of other sites' frames. `ui.connect` origins come from the manifest and are shown at consent; origins not shaped like `http(s)://host[:port]` are dropped. These paths do not get the global CSP, `X-Frame-Options` or `Referrer-Policy`, and `/plugin-api/*` skips the origin (CSRF) check.

Pages render in an iframe sandboxed with `allow-scripts allow-forms allow-downloads`, plus `allow-popups` only when the manifest sets `ui.popups` (`web/src/utils/pluginFrameSandbox.ts`), never `allow-same-origin`. The host passes `?theme=light|dark` when the user chose a theme explicitly (`withPluginTheme`, `web/src/util/appearance.ts`). A page that needs live updates asks the parent app for a one-time ticket (`POST /api/plugin-ws/ticket`, only for an approved plugin) for the restricted WebSocket `/ws/plugin-ui`; a ticket is 32 random bytes, used once, valid 60 s, bound to one plugin and one login session.

### UI Items

`ui.items` entries are `{kind, id, label, icon?, path}`; `kind` is `sidebar` (left rail), `project`, `session`, `folder` (menus and the Folders page) or `panel` (user menu; `title` or `label`). `path` must stay under `/plugin-api/`; anything else is dropped. `icon` is inline SVG of at most 8 KiB, sanitized again in the browser (`web/src/utils/pluginIcon.ts`). The catalog `GET /api/plugins` returns them as `sidebar_items`, `project_items`, `session_items`, `folder_items` and `ui_panels`, each tagged with the plugin and its `popups` flag.

## MCP Tools

Declared in `mcp_tools` (`name`, `description`, `input_schema`). `invoke_mcp_tool` sends `mcp.tool.invoke` with `{tool, arguments, context}` under an invocation scope; an `allow` payload is the tool result, a `cancel` an error. A core tool of the same name wins.

## Install, Grant and Update

```mermaid
stateDiagram-v2
  [*] --> pending: install (manifest checked, compiled, no code run)
  pending --> approved: grant
  pending --> denied: deny
  approved --> approved: update, request adds nothing to the previous request
  approved --> update_pending: update request adds an item, or the grant holds a broad item
  update_pending --> approved: operator accepts the difference
  approved --> pending: bytes changed outside an operator install
  legacy --> pending: Update (install the new version)
```

- **Files.** Components live in `<data>/plugins/components/<id>.wasm`. `install(id, bytes)` reads and validates the manifest (its `id` must match), compiles it and checks imports and exports against the request with no grant, writes the file, and records the SHA-256 as an operator install (plugin store `core.plugin-installs` / `operator`). Callers verify the registry's SHA-256 before.
- **Grants.** `POST /api/plugins/{id}/grants` (admin) with `{"decision": "grant" | "approve" | "deny", "sha256": "<component>", "version"?: "<manifest version>", "grant"?: Grant}`; `approve` or `grant` without a body grants everything requested; a grant beyond the request is 400 (`Grant::check_within`). `sha256` (required, else 400) and `version` (checked when given) are what the consent screen showed (`sha256` and `version` of the plugin in `GET /api/plugins`): when the installed component differs (an upgrade or reinstall landed while the screen was open) the decision is refused with **409** `{error, changed: true, sha256, version}` naming the installed component, nothing changes, and the dialog reloads with the new request (`PluginManager::grant_reviewed`, `ComponentChanged`). The same applies to accepting an update difference. A grant is applied by starting the plugin under it **first**; the row is written only once it runs, and a start failure leaves the previous status, row and running instance (the failure is reported in `error`). A `Grant` holds `capabilities`, `network {hosts, origin_settings, origin_list_settings, loopback, lan}`, `exec_programs`, `exec_network_programs` (omitted when empty), `paths`, `ssh_hosts`, `secrets`, `concurrency`, `allow_unsandboxed`. Rows live in `plugin_grants (plugin_id, sha256, status granted|denied, grant_json, decided_at)`, tied to the exact bytes.
- **Consent defaults** (`consentDefaults` in `web/src/utils/pluginCapabilities.ts`). A first consent opens with everything requested ticked except: a network host pattern covering everything or a whole top-level domain / public suffix (`isBroadHost`: `*`, `*.com`, `*.co.uk`; a heuristic list of second-level public labels under two-letter country codes, `PUBLIC_SECOND_LEVEL`, kept equal in `src/plugin/update_rule.rs`), `lan`, `exec.any`, `exec-home-read`, `exec-network` without named programs (`isBroadCapability(cap, request)`; with `exec.network_programs` it is narrow, ticked, and lists "Programs that may connect"), a path prefix at or above the home directory (`isBroadPath`: `~`, `~/`, `/`, `/home`, `/Users`, `/root`; the UI cannot know the server's home, so these stand for it), the same SSH host patterns, and allow-unsandboxed, each shown with a warning. An update opens item by item from the previous decision (`consentDefaults(request, {request: previous_request, grant: previous_grant})`): an item the previous request held keeps the operator's choice (ticked if granted, unticked if not); an item new in the request takes the first-consent default; broad items that never carry over (everything above except `lan`) start unticked even when granted before, and the difference view lists them under "not carried over". Reopening an approved plugin starts from the grant in force, without `allow_unsandboxed` on a system with a sandbox (`tidyGrant(g, {sandbox})` never posts it there). `grantKey` includes `concurrency` and `allow_unsandboxed`, so lowering only "Calls at once" shows the "allowing less" note. The "Reacts to" list marks a hook whose capability is unticked "will not be delivered", and `session.message.before` without `sessions-write` "delivered to read only" (`declarations.hook_capabilities`, `hook_steer`). An approved plugin whose grant is narrower than its request shows "Running with reduced permissions" and, in its details, "Asked for but Not Granted". The manifest `description` is shown below the capability list in a separate, labelled box, cleaned by `pluginText` (control and bidirectional characters removed, at most 300 characters).
- **Boot status and upgrades** (`boot_status`, `carry_over` in `manager.rs`; the rule in `src/plugin/update_rule.rs`). The manifest each stored grant was decided on is recorded (plugin store `core.plugin-installs` / `reviewed-manifest`): at a grant decision, when a grant carries over, and at boot for a grant made before the record existed. Same bytes as the grant → the decision holds. Other bytes written by the last operator install → compared with that recorded request (`request_additions`): the update **asks for more** when its request adds any item — a capability (or one that stops being `hooks_only`), a network host not covered by a previous pattern, an origin or origin-list setting, `loopback` / `lan`, a program, an `exec.env` name, a network program, a path or a wider mode, an SSH host pattern, a secret, a public or authed route, a hook, a schedule or a shorter interval, a `ui.connect` origin, `ui.popups`, a higher `concurrency`, `deadline_secs` or `memory_mib`; dropping `exec.network_programs` while `exec-network` stays requested (every program may then connect) is an addition too. Asks for more → `update_pending` (the old grant is kept as `previous_grant`, the recorded request is sent as `previous_request` and `previous_declarations` for the difference view). Adds nothing → `approved` under the stored grant narrowed to the new request (`narrow_to`: what is no longer requested is dropped, what the operator left unticked stays unticked; the row moves to the new SHA-256 once the new bytes run), **unless the grant holds a broad item** (`grant_is_broad`: unsandboxed, `exec.any`, `exec-home-read`, `exec-network` for every program, a host or SSH pattern for which `is_broad_host` holds, a path at or above home): a broad item is never carried over to new bytes silently. Without a recorded request (a grant from an older Peckboard, first update only) the previous rule applies: the grant must hold every requested capability. An install that carries a grant over starts the new version while the previous one keeps running and replaces file, row and instance only after a successful start. Bytes changed any other way → `pending`.
- **Statuses**: `pending`, `approved`, `update_pending`, `denied`, `legacy`. A `setup` failure keeps `approved` with `error` set.
- **Uninstall** removes the component, the grant row, the settings and a legacy file of the same id.
- **Schedules** (`peckboard-plugin-runtime/src/schedule.rs`) deliver `schedule.fire` with `{"name"}`. They start only for approved plugins, and only when the server runs with resume enabled (`start_plugin_schedules`; off under `PECKBOARD_NO_RESUME`, like the `timer.tick` loop). A firing is skipped while the same schedule still runs and when no instance is free (schedules never wait); schedules use at most pool size minus one instances (one when the pool has one, and only while it is idle). They stop at unload.
- **Legacy.** At boot, old-runtime files `<data>/plugins/*.wasm` and `*.superseded` move to `<data>/plugins/legacy/`; `GET /api/plugins` lists each id with status `legacy`. The Plugins screen's Update button installs the new version from the registry and opens consent.

`GET /api/plugins` adds per component: `sha256` (of the installed component), `request` (everything the manifest asks, as a `Grant`), `grant` (in force), `previous_grant`, `previous_request` and `previous_declarations` (`update_pending` only: what the previous version asked for and declared, when recorded), `declarations` (`mcp_tools`, `public_routes`, `authed_routes`, `routes_blocked`, `ui_items`, `ui_connect`, `ui_popups`, `schedules`, `concurrency`, `memory_mib`, `deadline_secs`, `hooks`, `exec_env`, `hooks_only`, `paths_clipped`, `hook_capabilities`, `hook_steer`), `enforcement` (only when `exec` / `exec.any` is requested: `sandbox`, `platform`, `abi`, `not_enforced[]`, `limits[]`) and `embedded`.

## Registry Format

Registries are static JSON files. This version reads only **`registry-v2.json`** (`REGISTRY_SCHEMA_VERSION` 2):

```json
{
  "schema_version": 2,
  "plugins": [
    {
      "id": "notifier",
      "name": "Notifier",
      "description": "Forwards lifecycle events to ntfy, Telegram, Discord and webhooks",
      "author": "PeckBoard",
      "homepage": "https://github.com/PeckBoard/notifier",
      "version": "1.0.0",
      "url": "https://github.com/PeckBoard/notifier/releases/download/v1.0.0/notifier.wasm",
      "sha256": "<64 hex>",
      "min_peckboard": "0.2.0",
      "capabilities": ["settings", "secrets", "http"],
      "hooks": ["card.step.after"],
      "tags": ["notifications"],
      "category": "integrations",
      "stability": "stable"
    }
  ]
}
```

`homepage`, `min_peckboard`, `capabilities`, `hooks`, `tags`, `category` and `stability` are optional. `capabilities` is shown before install; the manifest inside the component is what counts. An `owner/repo` repository resolves to `https://raw.githubusercontent.com/<owner>/<repo>/main/registry-v2.json`. A pre-v2 plugin index, or a 404 on a URL that is not `registry-v2.json`, is reported as "Old format" and offers nothing. Downloads are capped at 64 MiB. `PECKBOARD_PLUGIN_REGISTRY_URL` adds a v2 file that cannot be removed in the UI. The MCP tool `upgrade_plugin` (admin owners only) installs from a v2 registry and then follows the update rules above.

## Embedded `session-control`

`session-control` is a component built from its own repository and committed as `peck-plugins-components/session-control.wasm` (version in `session-control.version`; `scripts/check-plugin-blobs.sh` checks it against the plugin's manifest). The server embeds it with `include_bytes!` and loads it at `load_all` under a built-in grant of everything its manifest requests; grant changes are refused and the consent screen never offers it. Installing or uninstalling it from the registry works like a bundled crate: nothing is downloaded, the bundled component is switched on or off (`src/plugin/crates.rs` → `set_embedded_active`).

## Settings Field Kinds

Manifest settings map to the form schema (`setting_field` in `manager.rs`; form `web/src/components/PluginSettingsForm.tsx`):

| Manifest `kind`  | Form type        | Notes                                                                                           |
| ---------------- | ---------------- | ----------------------------------------------------------------------------------------------- |
| `string`, `text` | `string`         | `secret` renders a password input                                                               |
| `url`            | `url`            | `http(s)://` only                                                                               |
| `number`         | `integer`        |                                                                                                 |
| `boolean`        | `boolean`        |                                                                                                 |
| `select`         | `enum`           | `options`                                                                                       |
| `string_list`    | `string_list`    |                                                                                                 |
| `key_value_list` | `key_value_list` | `url_values` (each value checked as an `http(s)` URL on save) when it is an origin list setting |

`label` becomes the title (the id when empty); `hidden` settings are not rendered. Values are stored in `plugin_settings` and survive upgrades. `config.json` plugin blocks are not read, and `setup` receives no configuration: plugins read their settings through the `settings` capability.

## Persistence

| Table                     | Content                                                                                                                                   |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| Table                     | Content                                                                                                                                   |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------   |
| `plugin_grants`           | One row per plugin: SHA-256, `granted` / `denied`, grant JSON                                                                             |
| `plugin_audit`            | Audit events (`plugin_id`, `call_id`, `hook`, `import`, `capability`, `outcome`, `detail`, `at_ms`, `count`, `last_at_ms`)                |
| `plugin_session_consents` | Cross-folder session-control consents (`always` / `once`); core-owned, no plugin writes it (the embedded `session-control` is redirected) |
| `plugin_settings`         | Operator-set values per plugin                                                                                                            |
| `plugin_data`             | The plugin store (also core's own settings store)                                                                                         |
| `plugin_session_meta`     | Session metadata a plugin set                                                                                                             |
| `plugin_approvals`        | Old approval rows, no longer read; kept, not dropped                                                                                      |

Migrations `1797170260_plugin_grants_and_audit` and `1797192737_plugin_registry_v2` add the grants and audit tables and move the seeded `PeckBoard/plugins` row to `registry-v2.json`; `1797234364_plugin_audit_counts_and_indexes` adds `count`, `last_at_ms` and the paging and retention indexes; `1797238900_plugin_session_consents` adds the consent table and copies the consents the embedded `session-control` kept in its store (`cross_folder_always` / `cross_folder_once`; those rows stay, unread; another plugin's records of those names were never core-made and are not copied). A downgrade below this version is unsupported; see [Plugins](../plugins.md#upgrading-from-the-old-plugin-system).

## Tests

- Runtime crate: `cargo test --manifest-path peckboard-plugin-runtime/Cargo.toml` (capabilities, load refusals, limits, timing, schedules, SDK fixtures).
- Server: `src/plugin/manager/tests.rs`, `src/plugin/api/tests.rs`, and integration tests `tests/plugin_grants.rs`, `tests/plugin_http_routes.rs`, `tests/plugins_endpoint.rs`, `tests/plugin_exec_profile.rs`, `tests/plugin_concurrency_and_schedules.rs`, `tests/terminal_resolver_plugin.rs`, `tests/session_control_plugin.rs`, `tests/mcp_worker_role_gate.rs`. Tests that need a plugin use the echo fixture (`peckboard-plugin-runtime/fixtures/echo.wasm`) through `tests/common/echo_fixture.rs`; narrow the **grant**, not the request (the fixture imports every interface).
- Per plugin: `node scripts/plugin-smoke.mjs <binary> <component> scripts/plugin-smoke/<id>.json` starts a scratch server, installs, grants and runs the scenario (format in the [Plugin Author Guide](../plugin-authors.md#smoke-scenarios)).

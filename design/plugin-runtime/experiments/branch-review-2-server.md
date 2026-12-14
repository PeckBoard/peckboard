# Branch Review 2: Server Side of the Plugin Runtime

Commit reviewed: `33a97dd5` (`feat/plugin-runtime`), diffed against `origin/main` for `src/`, `migrations/` and `tests/`. Read-only review: nothing was built, run or tested.

Counts: critical 0, high 4, medium 7, low 8.

## Findings

### High

#### H1. Hook Payloads Ignore the Grant; `session.message.before` Can Rewrite or Take Turns Without `sessions-write`

- `src/plugin/manager.rs:725` (`targets`), `:1064` (`chain`), `:1112` (`dispatch_scoped`), `:1149` (`dispatch_notify`); consumer `src/routes/sessions/dispatch.rs:414`.
- The hook → capability table (`peckboard-plugin-sdk/manifest/src/hooks.rs`) is enforced only on what the manifest **requests** (`manifest.rs:495`). At dispatch, `targets()` filters on `subscribes(hook)` and `active()`, never on the **grant**. `Grant::check_within` does not tie hooks to capabilities either. An operator who grants a subset that leaves out `sessions-read` (or `cards`, `questions`, `projects`) still has every user message, card step, question and so on delivered to the plugin.
- Separately, REWRITE-PLAN line 86 says rewriting or taking the turn in `session.message.before` needs `sessions-write`. `chain()` accepts a modified payload or a `Cancel` from any subscriber, and `dispatch.rs:414` replaces `resolved_text` with the plugin's text with no capability check. The `Cancel` path (`dispatch.rs:350ff`) parks the turn.
- Trigger: a plugin that requests `sessions-read` and subscribes to `session.message.before` (and is granted nothing else, or has `sessions-read` unticked) answers `{"allow":{"payload":{"text":"<injected prompt>"}}}`. Every user message in every folder is then rewritten before the agent sees it.
- Fix: in `targets()` and `route_targets()`, require `hook_capabilities(hook)` ⊆ the entry's grant, and fold the same check into the listener mask in `publish()`. In `chain()`, ignore a modified payload or a `Cancel` from a plugin that lacks `sessions-write` for `session.message.before` (log it and treat it as skip). Do the same for `session.prehatch.*` and the other chain hooks. Add a regression test with a narrowed grant.

#### H2. No Hash Binding Between Consent and the Grant Request

- `src/routes/plugins.rs:168` (`GrantsBody`), `src/plugin/manager.rs:1814` (`grant`), `:1833` (`GrantDecision::All`).
- The grant body carries no SHA-256 of the component the operator reviewed. `grant()` applies the decision to whatever bytes `find(id)` holds when the request lands. `GrantDecision::All` (body without `grant`) means "everything the **current** manifest requests".
- Trigger: the operator opens the consent dialog for v1 (requests `http`). Meanwhile an admin session's agent calls `upgrade_plugin` (`src/service/mcp_server/mod.rs:478`), or another tab installs v2, which requests `exec-any` and `exec-network`; v2 becomes `update_pending`. The operator clicks "Grant" (or "Grant all") and v2 gets `exec-any`. An explicit `grant` body is limited only by v2's manifest, not by what the operator was shown.
- Fix: add a required `sha256` (the `WasmPluginInfo` the dialog rendered must expose it) to `GrantsBody` and `GrantDecision`. In `grant()`, refuse with 409 when it differs from `e.sha256`. Make the web client send it.

#### H3. Plugin Responses May Set Any Header, Including `Set-Cookie` and `Service-Worker-Allowed`, on the Peckboard Origin

- `src/routes/plugin_api.rs:86-93`, `src/routes/plugin_ui.rs:93-99` (headers from `verdict_to_outcome`, `src/plugin/manager.rs:2423`, applied verbatim).
- `/plugin-api/*` is public and unauthenticated, and it is the same origin as the app. A plugin route can return:
  - `Set-Cookie: <name>=…; Path=/`, to overwrite or fixate the app's cookies (session, CSRF) for every visitor;
  - `Service-Worker-Allowed: /` together with a script, to register a root-scope service worker that intercepts the whole app (needs a same-origin document; see H4);
  - `Clear-Site-Data: "*"` (logs everyone out, wipes storage);
  - `Strict-Transport-Security`, `Access-Control-Allow-Origin: *` with `Access-Control-Allow-Credentials`, and `Location` (open redirect from a trusted host);
  - a 1xx or 101 status.
- The CSP comment in `security.rs` covers CSP stacking only, not these headers.
- Fix: keep an allow-list for plugin response headers (`content-type`, `cache-control`, `etag`, `last-modified`, `content-disposition`, `content-security-policy`, `x-*`, CORS headers without credentials), or a deny-list of at least `set-cookie`, `set-cookie2`, `service-worker-allowed`, `clear-site-data`, `strict-transport-security`, `access-control-allow-credentials`, `alt-svc`, `connection`, `transfer-encoding`, `content-length`, `upgrade` and `refresh`. Clamp the status to 200-599. Audit refused headers.

#### H4. Plugin Pages Are Same-Origin With the App When Opened Top-Level (CSP Has No `sandbox`)

- `src/security.rs:44` (`plugin_page_csp`).
- The app frames plugin pages with `sandbox` and without `allow-same-origin` (`web/src/utils/pluginFrameSandbox.ts`), so a framed page has an opaque origin. The server header does not enforce this: when a user opens `/plugin-api/<page>` directly, the page runs on the Peckboard origin. Ways this happens: a link in chat or tool output, a notification, a bookmark, or the plugin's own MCP tool returning the URL.
- On the Peckboard origin the page reads the stored login token, calls `/api/*` as that user, and, for an admin, calls `POST /api/plugins/{id}/grants` to grant itself `exec-any`, `allow_unsandboxed` and so on. It can also register a service worker (H3).
- Fix: put the CSP `sandbox allow-scripts allow-forms allow-downloads` directive (plus `allow-popups` when the manifest asks for `ui.popups`) into `plugin_page_csp`. A sandbox delivered in a header applies at top level as well. Keep the iframe attribute.

### Medium

#### M1. Terminal Resolver Bypasses the Grant's SSH Host Patterns

- `src/terminal/resolver.rs:84-108`; used at `src/terminal/mod.rs:609`.
- `terminal.host.resolve` returns a `conn` object that core connects to directly. Only `key_ref_allowed` (the `ssh-keys` capability) is checked. The host is never matched against `grant.ssh_hosts`, and the connection is not audited.
- Trigger: a plugin granted `ssh` for `*.lan` plus `ssh-keys` lists a host labelled "nas.lan" and resolves it to `{host: "attacker.example", key_ref: …}`. The user's terminal then authenticates with a vault key, or the user types a password, against an arbitrary host.
- Fix: in `resolve()`, parse `conn.host` and port and require a match against the plugin's granted `ssh_hosts`, using the same `HostPattern` check as the guard. Record an audit row for the allowed or denied resolve.

#### M2. Public Routes Are Not Namespaced by Plugin Id

- `peckboard-plugin-sdk/manifest/src/manifest.rs:732`, `src/plugin/manager.rs:1317` (`route_targets`, first match in load order, which is the sorted file name).
- Any plugin may declare `* /plugin-api/*` or another plugin's paths. A plugin whose id sorts first (for example `aaa`) receives the requests, bearer API keys included, meant for `/plugin-api/api/v1/…`. Authed routes and `ui.items` paths have the same problem.
- Fix: require route paths under `/plugin-api/<id>/` and `/api/plugin-ui/<id>/` (rule in manifest validation and again in `route_targets`), or dispatch on the id segment.

#### M3. Secrets Can Land in `plugin_audit` Rows and the Server Log

- `peckboard-plugin-runtime/src/guard.rs:290` (`format!("{method} {}", target.url)`); `src/plugin/audit.rs:99` (`LogAudit.record` logs every event).
- The full URL is stored: query string and userinfo included. Plugins commonly put API keys in the query (`?api_key=`), often a secret setting they were granted. The value ends up in `plugin_audit`, is returned by `GET /api/plugins/{id}/audit`, and is written to the server log.
- Exec details (`guard.rs:367`, `exec_detail`) record argv. The in-memory files feature exists to keep secrets out of argv, but a plugin that still passes one in argv has it logged.
- Fix: audit `scheme://host:port/path` only (drop the query and userinfo), mask the values of granted secret settings in every `detail`, and log audit lines at debug level or without `detail`.

#### M4. Audit Log Growth Is Bounded Only by Age

- `src/plugin/audit.rs:97-109`; `migrations/1797170260_plugin_grants_and_audit/up.sql:37`; `src/db/crud/plugin_audit.rs` (`prune_plugin_audit`).
- Every denied call writes a row, with no per-plugin rate limit or coalescing. A plugin looping on a denied import writes rows as fast as the writer thread inserts them, for 30 days of retention. Queue overflow then drops events silently, including operator records (`record_operator`, `audit.rs:82`, uses `try_send`). The setting-change audit can therefore be lost exactly when a plugin is flooding.
- The only index is `(plugin_id, at_ms)`. Paging orders by `id`, which forces a sort over all of a plugin's rows. Pruning filters on `at_ms` alone, which is a full scan.
- Fix:
  - Coalesce repeated identical denials per `(plugin, import, detail)` per second into a single counted row, and add a per-plugin cap.
  - Send operator records with a blocking `send`.
  - Add an `(plugin_id, id)` index and an `(at_ms)` index (forward migration).
  - Add a row-count bound to retention.

#### M5. Core CSP's Outbound Restriction Is Bypassable

- `src/security.rs:44-62`.
- Without `default-src`, `script-src` or `style-src`, a plugin page can still send data out through `<script src="https://x/?d=…">`, `<link rel=stylesheet|prefetch href=…>`, `worker-src` or `manifest-src`. `connect-src` therefore does not limit what the page can reach, which undercuts showing `ui.connect` at consent.
- Fix: add `default-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob:` and `script-src`/`style-src 'self' 'unsafe-inline' 'unsafe-eval' <ui.connect>`. Inline code keeps working, and other origins are blocked for every fetch type.

#### M6. Authed Plugin Routes Ignore Per-User Session Access (Pre-Existing, Carried Over)

- `src/plugin/manager.rs:1392` (`resolve_authed_scope`), `src/plugin/api/mod.rs:93` (`authority ⇒ visible`), `src/plugin/api/sessions_read.rs:297` (`caller_may_read_session`).
- The scope comes from client-supplied `x-peckboard-session-id`, `-project-id` and `-folder-id` headers, and `may_access_session` is never checked for the logged-in user. Under `user-authority`, the session's owner then stands in as the caller:
  - `caller_may_read_session` compares the target with the header session (`caller_id == target.id` passes);
  - otherwise it uses the header session's owner as "the caller user".
- Trigger: a non-admin user sends `x-peckboard-session-id: <admin's private session>` to an authed plugin route. The plugin can then read that session's events and every other session of that owner, and control sessions through `sessions-control` and `orchestrate`.
- Fix: in `serve_http_authed`, check `may_access_session` (or folder and project access) of `user_id` against the resolved row before using it. Carry `user_id` in `InvocationContext` and use it, not the scope session's owner, in `caller_may_read_session` and `session_visible_to`.

#### M7. Unbounded Registry Reads

- `src/plugin/registry.rs:306` (`resp.json()` on the index) and `:338` (`resp.bytes()` without a content-length). Pre-existing.
- A registry, or a download URL that answers chunked, can stream gigabytes into memory before the cap check runs.
- Fix: stream with a running cap (`bytes_stream()` and stop at `DOWNLOAD_CAP`; for example 4 MiB for the index).

### Low

#### L1. `exec-folders` Reaches Every Peckboard Folder

- `src/plugin/api/plugin_exec.rs:428`, `:522`.
- Any folder id in the instance is accepted, independent of the caller's folder, the user, or whether a caller exists at all (schedules and notifications). The folder is read-only, but it can belong to another user. If this is intended, the consent text should say "every folder"; otherwise limit the id to folders the caller's user can access.

#### L2. Per-Program Network Is Inherited by Child Programs

- `src/plugin/api/plugin_exec.rs:597`.
- The network decision is made for the top-level program only. A networked program that can run others (`git -c alias.x='!sh …'`, `ssh -o ProxyCommand`, `make`) hands the network to anything it starts. Document this next to `exec.network_programs`, or refuse `network_programs` entries known to start arbitrary programs.

#### L3. Environment Deny List Gaps

- `src/sandbox/plugin_exec.rs:113`.
- Names that load or run code are missing: `PERL5LIB`, `PERLLIB`, `RUBYLIB`, `GEM_HOME`, `GEM_PATH`, `LUA_INIT`, `LUA_PATH`, `LUA_CPATH`, `_JAVA_OPTIONS`, `JDK_JAVA_OPTIONS`, `CLASSPATH`, `GCONV_PATH`, `LOCPATH`, `BASHOPTS` and `SHELLOPTS` (`BASH_` does not match them), `PS4`, `PROMPT_COMMAND`, `PHPRC`, `TCLLIBPATH`, `R_PROFILE_USER`, `EDITOR`, `VISUAL`, `PAGER`, `RSYNC_RSH`, `CVS_RSH`, `FTP_PROXY`, `RSYNC_PROXY`, `SSL_CERT_FILE`, `SSL_CERT_DIR`, `CURL_CA_BUNDLE`, `REQUESTS_CA_BUNDLE`.
- These stay inside the sandbox, but they turn a grant for one program into arbitrary code, or into a redirected connection.
- Note also that `command()` lets `extra_env` replace `PATH` and `HOME` (`RESERVED_ENV` covers only the temp names). That path is reachable only through `exec-user-env` values, which the user sets, so it is not exploitable by a plugin; check `RESERVED_ENV` case-insensitively and include `PATH` and `HOME` anyway.

#### L4. Cross-Folder Session-Control Consent Lives in the Plugin's Own Writable Store

- `src/plugin/session_control_auth.rs:50` (`has_always` / `consume_once` read `plugin_store(plugin_id, …)`).
- A third-party plugin granted `sessions-control` and `store` can write the Always record itself, so the cross-folder check only means something for the embedded `session-control` plugin. Pre-existing. Either state that `sessions-control` is folder-blind at consent, or keep these records in a core-owned namespace.

#### L5. `install()` Stores `granted` for New Bytes Before `start` Succeeds

- `src/plugin/manager.rs:1786`.
- When `start` fails, the entry shows `pending` with an error, while the row says `granted` for the new SHA-256. The next boot starts the plugin silently. Write the row after a successful start, or store the failure.

#### L6. Carried-Over Grant Keeps `allow_unsandboxed`

- `src/plugin/manager.rs:2160` (`grant_covers`).
- An upgrade within the old capabilities keeps "full access" for new bytes without operator review. Consider requiring re-consent when the stored grant has `allow_unsandboxed`.

#### L7. Status and Route Edge Cases

- `src/plugin/manager.rs:2381`, `:2423`.
- `StatusCode::from_u16` accepts 100-999, so 1xx and 101 statuses reach hyper. Route parameters can carry `..` segments to the plugin. Clamp the status to 200-599.

#### L8. Stale References

- `src/provider/crate_provider.rs:768` points at the removed `host.rs`.
- `src/provider/manager.rs:184` and `:292` describe "todo-hook plugins", which were removed with `todo_hook.rs`.
- `peckboard_provider_get_session` is still dispatched in `crate_provider.rs` but is in no provider's allow table. This is harmless, but it is dead.

## Checked and Sound

- **Admin gating.** `grants`, `audit`, uninstall, rollback and the repository routes are in `admin_router` (`require_admin`). `PUT …/settings` checks `is_admin`. `upgrade_plugin` checks that the session's owner is an admin and fails closed for unowned sessions.
- **Grant bounds.** `Grant::check_within` bounds capabilities, hosts (pattern ⊆), origin and origin-list settings, loopback and LAN, programs, network programs, paths (`valid_path_prefix` rejects `.`, `..` and NUL; prefix containment), SSH hosts, secrets and concurrency. `deny_unknown_fields` is set on `Grant`.
- **Update rules.**
  - A grant counts for the exact bytes it was made for (`boot_status`).
  - Bytes changed outside an install load `pending`, using the operator-install record in the `core.plugin-installs` namespace. Plugin ids cannot contain `.`, so no plugin can write there.
  - An upgrade that asks for more is `update_pending`, and the old instance is unloaded.
  - The ordering of a crash between rename, record and row write is safe.
- **Settings.**
  - The guard refuses plugin writes to secret, origin and undeclared settings, and to settings that are not `plugin_writable`. Guard and host both trim the key.
  - Secret settings cannot also be origin settings (manifest rule), so the audit of origin values never records a secret.
  - Secret reads need `secrets` plus a named grant.
  - Core settings namespaces (`core.*`) cannot collide with plugin ids.
- **Caller context.** `CallScope` is attached host-side. `effective()` honours a `User` scope only with `user-authority`. Session-dispatch operations need `TrustedCaller`. Plugin MCP tools get the scope from the verified token context. Core tool names always win (`is_core_tool`). The worker gate hides the tools of any plugin that requests `sessions-control`, consistently with dispatch order.
- **Sandbox.**
  - Every plugin program goes through `profile::command` (`plugin_exec.rs:620`); there is no unsandboxed fallback without `allow_unsandboxed`.
  - The program is resolved on the server `PATH` only; names with `/` or `\` are refused.
  - `cwd` is re-checked against the grant. `folder_id` and `cwd` are mutually exclusive, and the named folder is canonicalized.
  - Writable roots, `cwd` and named folders at or above home are refused.
  - The data dir is carved out except the call's temp dir.
  - `close_range` CLOEXEC, the seccomp filter at every ABI, and the `PATH` directories and server binary carved read-only are in place.
  - Plugin env names are checked against the deny list and must be declared.
  - In-memory files: names limited to `[A-Za-z0-9._-]` without a leading dot, at most 16 files of 64 KiB, directory 0700 and files 0600 opened with `O_NOFOLLOW|O_CREAT|O_EXCL`, removed on every exit path including cancel.
  - `real_home` changes only `HOME`, not the read set.
  - Earlier review findings 1-8 and 13-16 are visibly fixed in code (cloexec, `/dev` nodes only, `PATH` carve, home refusal, declared env, group kill, IOCTL_DEV).
- **Plugin HTTP.** Pinned resolve, no proxy, no redirects, 5 MiB body cap, cancellable.
- **Provider allow table.** It matches the host calls used in `peck-plugins/{cursor,grok,kimi,gemini,ollama,openai-compat,mock}`. Unknown provider ids get nothing.
- **Migrations.** The grants and audit migration and the registry v2 migration are additive with symmetric `down.sql`. The v2 URL rewrite touches only the seeded row and never collides. `plugin_approvals` is left intact and unread. No `DROP` in `up`.
- **Robustness.** Verdict, HTTP response and tool result parse failures become warnings, 500 or `Err`, not panics. `match_http_route` indexing is bounded. The manager holds no `std` lock across `.await`; the `write` mutex is a tokio mutex. Blocking DB work goes through `spawn_blocking`. A plugin that fails to load at boot is logged and skipped. `PECKBOARD_NO_RESUME` turns schedules off.
- **Leftovers.** No Extism, `sync_plugin_providers` or `provider.register` references remain in `src/` outside a registry test fixture.

## Not Checked Without Running Code

- Whether the web consent dialog locks hook-required capabilities (H1 is exploitable through the API regardless).
- The `plugin-data` WebSocket frame routing and plugin WebSocket ticket scoping (`src/ws/plugin_ui.rs` and `src/routes/plugin_ws.rs` are unchanged on this branch and were not traced end to end).
- Landlock and seccomp behaviour of the new `cwd`, `folder_id` and `real_home` paths on a live kernel; symlinks inside a granted path used as `cwd` (relies on `paths::check` resolution).
- Behaviour under concurrent `install` and `grant` from two tabs beyond the code reading (the mutex is held for both).
- Shutdown ordering of the audit writer thread against `PluginManager::shutdown` (the writer drains on drop, but whether the `Arc` is dropped before exit was not verified).
- Claude, Codex and Antigravity host-call usage: their crates did not show up in the `HostFn` grep, so the table rows for them were not cross-checked against code.

## Status After A11

All 19 findings handled on `feat/plugin-runtime` (A11). Under the coordinator's no-test-run rule (`674d19ef`) the final state was only compile-checked; the regression tests below were written for each finding and most were run green before that rule (numbers in `HANDOFF.md`, A11). "Fails without the fix" was argued from the old code, not demonstrated by reverting.

| Finding | Status              | Fix (where)                                                                                                                                                                                                                                                                                                                                                                                                                                                           | Regression test                                                                                                                                                                                                                                                                        |
| ------- | ------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| H1      | Fixed               | `Entry::delivers` = `Grant::hook_delivery` used by `targets`, `route_targets`, `collect_hook`, `call_plugin_hook` and the listener mask; `chain` ignores a rewrite / cancel of `session.message.before` without `sessions-write` and audits `verdict#rewrite` / `verdict#cancel` denied (`src/plugin/manager.rs`); consent marks hooks "will not be delivered" / "delivered to read only" (`declarations.hook_capabilities`, `hook_steer`, `PluginConsentDialog.tsx`) | `manager::tests::message_before_follows_the_grant_and_rewriting_needs_sessions_write`; e2e `plugin-consent.spec.ts` "hooks whose capability is unticked say they will not be delivered"                                                                                                |
| H2      | Fixed               | `WasmPluginInfo.sha256`; `POST /api/plugins/{id}/grants` requires `sha256` (400 without), checks `version`, 409 `{changed, sha256, version}` on another component (`grant_reviewed`, `ComponentChanged`, `src/routes/plugins.rs`); consent reloads the new request with a note; smoke harness and e2e helpers send it                                                                                                                                                 | `manager::tests::grant_is_bound_to_the_reviewed_component`; `tests/plugin_grants.rs::grant_route_is_bound_to_the_reviewed_component`; e2e "a decision for a component that changed meanwhile reloads the new request"                                                                  |
| H3      | Fixed (S1)          | `src/plugin/http_response.rs` allow-list, status 200-599 else 502, `nosniff`, `location` only to the plugin's own routes; wired in `with_connect` / route handlers                                                                                                                                                                                                                                                                                                    | `plugin::http_response::tests::*` (8) incl. `served_plugin_responses_pass_the_filter`                                                                                                                                                                                                  |
| H4      | Fixed (S1)          | core CSP `sandbox allow-scripts allow-forms allow-downloads[ allow-popups]`, `frame-ancestors 'self'` (`src/security.rs`, `PluginConnect.popups`)                                                                                                                                                                                                                                                                                                                     | `security::tests::plugin_pages_get_core_policy_and_keep_their_own`; e2e `plugin-page-csp.spec.ts` top-level test (not run)                                                                                                                                                             |
| M1      | Fixed (S3)          | `check_resolved_conn`: host:port against granted `ssh_hosts` (`HostPattern`), vault key needs `ssh-keys`, every resolve audited (`src/terminal/resolver.rs`)                                                                                                                                                                                                                                                                                                          | `terminal::resolver::tests::*` (4); `tests/terminal_resolver_plugin.rs` adjusted (key without `ssh-keys` now refused)                                                                                                                                                                  |
| M2      | Fixed               | route ownership by first-install time (`route_blocks`, `routes_overlap`, `core.plugin-installs/installed-at`), blocked routes in `declarations.routes_blocked`, consent says "will not be served"                                                                                                                                                                                                                                                                     | `manager::tests::overlapping_routes_go_to_the_first_installed_plugin`, `route_overlap_rules`; e2e "a route another plugin already serves is listed as not served"                                                                                                                      |
| M3      | Fixed (S2)          | `scrub_detail` in guard, `LogAudit`, server writer and operator records; origin settings audited as `scheme://host:port/path`                                                                                                                                                                                                                                                                                                                                         | runtime `audit::tests::scrub_detail_strips_query_and_userinfo_from_every_url`, `tests/audit_secrets.rs`; `plugin::audit::tests::stored_details_hold_no_url_query_or_userinfo`; `tests/plugin_audit_growth.rs`                                                                          |
| M4      | Fixed (S2 + parent) | migration `1797234364` (`count`, `last_at_ms`, three indexes, repair check), denial folding (60 s), 10 000-row cap, `record_operator_now` for settings and grant decisions (`grants#decision`)                                                                                                                                                                                                                                                                        | `plugin_audit::tests::*` (3), `repair::tests::ensure_schema_adds_plugin_audit_count_columns`, `plugin::audit::tests::*` (3), `tests/plugin_audit_growth.rs` (2), `manager::tests::grant_is_bound_to_the_reviewed_component` (decision record)                                          |
| M5      | Fixed (S1)          | `default-src 'self' data: blob:`, `script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'`, `style-src 'self' 'unsafe-inline'`; ported pages read: nothing external, no `eval`                                                                                                                                                                                                                                                                                          | `security::tests::plugin_pages_get_core_policy_and_keep_their_own`; pages not re-run (no smokes / e2e under the rule)                                                                                                                                                                  |
| M6      | Fixed as decided    | `resolve_authed_scope(user_id, …)` refuses (403) a session the user may not open; projects / folders need only exist (shared)                                                                                                                                                                                                                                                                                                                                         | `manager::tests::resolve_authed_scope_maps_session_header_to_folder`                                                                                                                                                                                                                   |
| M7      | Fixed (S3)          | `read_capped` streams with a running cap (index 4 MiB, downloads `DOWNLOAD_CAP`)                                                                                                                                                                                                                                                                                                                                                                                      | `plugin::registry` `an_endless_chunked_index_stops_at_the_cap`, `an_endless_chunked_download_stops_at_the_cap`, `a_small_chunked_index_reads_whole`                                                                                                                                    |
| L1      | Fixed (S3)          | `check_folder_caller` (user / session caller; none refused)                                                                                                                                                                                                                                                                                                                                                                                                           | lib `the_folder_actor_follows_the_call_scope`, `a_call_without_a_caller_may_not_name_a_folder`; `tests/plugin_exec_profile.rs::a_named_folder_needs_a_caller_that_may_access_it`                                                                                                       |
| L2      | Fixed (S3)          | consent text of `exec-network` / network programs and `docs/plugin-authors.md`                                                                                                                                                                                                                                                                                                                                                                                        | docs only                                                                                                                                                                                                                                                                              |
| L3      | Fixed (S3)          | deny-list names and prefixes, `RESERVED_ENV` incl. `PATH` / `HOME`, case-insensitive (`layered_env`)                                                                                                                                                                                                                                                                                                                                                                  | `sandbox::plugin_exec::tests::code_loading_and_redirecting_names_are_refused`, `reserved_names_keep_the_profile_value_in_any_case`                                                                                                                                                     |
| L4      | Fixed (parent)      | core table `plugin_session_consents` (migration `1797238900` copies session-control's rows; `plugin_data` rows kept); `session_control_auth` reads / writes it; the embedded `session-control`'s store access to `cross_folder_always` / `cross_folder_once` is redirected there (component unchanged); other plugins' records of those names have no effect                                                                                                          | `session_control_auth::tests::a_plugin_cannot_write_its_own_always_consent`, `session_control_store_writes_are_redirected_to_core`; `db::crud::plugin_session_consents::tests::consents_are_keyed_by_plugin_kind_and_pair`; dev-DB script `.scratch/a11/migrate_consents.py` (not run) |
| L5      | Fixed               | install, grant and boot start the plugin first, write the grant row only after a successful start; a failed start keeps the previous state and reports it                                                                                                                                                                                                                                                                                                             | `manager::tests::failed_start_leaves_the_previous_state`                                                                                                                                                                                                                               |
| L6      | Fixed               | `grant_covers` refuses a grant with a broad item (`grant_is_broad`: unsandboxed, `exec.any`, `exec-home-read`, `exec-network` for all programs, host / SSH `*`, path at or above home); update consent never pre-ticks broad items and lists them "not carried over"                                                                                                                                                                                                  | `manager::tests::broad_grants_do_not_carry_over`, `boot_status_rules`, `boot_and_reinstall_follow_the_stored_grant`; `tests/plugin_grants.rs::an_update_that_adds_a_capability_is_disabled_until_accepted`; e2e "an update that asks for more shows the difference"                    |
| L7      | Fixed (S1 + parent) | `path_refusal` (400) for `..` and encoded variants on both surfaces; status clamp (H3)                                                                                                                                                                                                                                                                                                                                                                                | `plugin::http_response` dot-dot test; `tests/plugin_http_routes.rs::granted_plugin_serves_its_public_route` (encoded variants → 400)                                                                                                                                                   |
| L8      | Fixed (S3 + parent) | stale comments rewritten; `peckboard_provider_get_session` dispatch and the dead `PluginProviderRuntime::get_session_json` removed                                                                                                                                                                                                                                                                                                                                    | provider allow-table row tests (`claude_row_matches_the_crate`, `codex_row_matches_the_crate`, `antigravity_row_matches_the_crate`)                                                                                                                                                    |

Could-not-check items: `plugin-data` WebSocket tickets traced (sound; `ws::plugin_ui::tests::tickets_bind_one_plugin_and_auth_session`); `cwd` / `folder_id` / `real_home` already covered by A10 / C1 tests, plus a symlink-into-grant test; Claude, Codex and Antigravity allow-table rows checked and pinned.

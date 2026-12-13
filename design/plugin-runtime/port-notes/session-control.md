# Port Notes: `session-control`

Card A3. Repository `.wt-plugin-runtime/peck-plugins/session-control`, branch `component-port`, base `702bcd6` (`PORT-BASES.md`). Version 0.5.6 → 1.0.0. Rust, Rust SDK `plugin-sdk-v1.0.0-rc.1` (git tag; local override from `peck-plugins/.cargo/config.toml` while building here). Embedded first-party plugin: the packed component is committed as `peck-plugins-components/session-control.wasm` on `feat/plugin-runtime`.

## Manifest

`manifest.json` at the repository root, generated once from the old `manifest()` export (`src/manifest.rs` before the port; script `.scratch/a3/convert.py`, not committed) so tool descriptions and input schemas are byte-for-byte the old ones.

| Field          | Value                                                                                                                                    | Why                                                                                                                                                                                                |
| -------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities` | `store`                                                                                                                                  | Orchestrator records, activity, grants, busy map, engine clock, approval-token sequence, the engine lease (`store_put_if_absent`). Old `data_store`                                                |
|                | `sessions-read`                                                                                                                          | `list_all_sessions` (`find_session`, cross-folder target lookup, pickers, managed sessions), `read_session_events` (`read_session`); payload of `session.agent.ended` and `session.message.before` |
|                | `sessions-control`                                                                                                                       | `interrupt_session`, `terminate_agent`, `clear_session`, `set_session_model`, `send_message` (also `send_image`). Old `session_control`                                                            |
|                | `sessions-orchestrate`                                                                                                                   | `orchestrate_send` / `_create_session` / `_set_prompt` / `_session_state` / `_terminate`: the unattended fire path and the orchestrator delete. Old `session_orchestrate`                          |
|                | `sessions-write`                                                                                                                         | `create_session` (the caller-scoped tool). Old `session_write`                                                                                                                                     |
|                | `questions`                                                                                                                              | `ask_user`, `get_answer`: approval prompts. Old `ask_user`                                                                                                                                         |
|                | `models`                                                                                                                                 | `list_models`: the page's model picker. Old `models_read`                                                                                                                                          |
|                | `projects`                                                                                                                               | `list_folders`: the page's folder picker. Old: no permission (the host function was ungated)                                                                                                       |
|                | `user-authority`                                                                                                                         | The nine authed page routes act as the logged-in user. Old `user_authority`                                                                                                                        |
| `hooks`        | `mcp.tool.invoke`, `timer.tick`, `session.agent.ended`, `session.message.before`, `http.request.before`, `http.request.authed`           | Unchanged                                                                                                                                                                                          |
| `mcp_tools`    | 20                                                                                                                                       | Unchanged names, descriptions, input schemas. Old `provide_mcp_tools`                                                                                                                              |
| `routes`       | public `GET /plugin-api/v1/orchestrators`; authed the nine `/api/plugin-ui/session-control/…` routes                                     | Old `http_routes` / `ui_routes`, full paths kept                                                                                                                                                   |
| `ui.items`     | one item `{ "kind": "sidebar", "id": "orchestrators", "label": "Orchestrators", "icon": <svg>, "path": "/plugin-api/v1/orchestrators" }` | Old `sidebar_items[0]` plus `kind`. Old `contribute_sidebar`                                                                                                                                       |
| `concurrency`  | 4                                                                                                                                        | Today's value (see State Audit)                                                                                                                                                                    |
| limits         | defaults: `memory_mib` 128, `deadline_secs` 15                                                                                           | The old manifest set no `call_timeout_secs` (core default 15 s)                                                                                                                                    |

`caller_scope` needs no capability (`scope` is always allowed). `peck-plugin inspect` lists exactly the 23 imports the code calls (only called functions become imports of a Rust component): see "Imports" below.

## Deviations and Decisions for A5c / A7

- **Route paths are the full request paths** (`/plugin-api/v1/orchestrators`, `/api/plugin-ui/session-control/orchestrators/:id`, …), as the old `http_routes` / `ui_routes` declared them and as the plugin matches them in `page.rs`. The manifest field's doc says "path below the plugin's route prefix"; no prefix rule exists yet. If A5c introduces one, it strips it when matching but must keep handing the plugin the full `path` in the payload, or `page.rs` (`PAGE_PATH`, `API_PREFIX`) changes with it.
- **UI item shape**: `ui.items` entries are server-owned `Value`s; this port uses the old `sidebar_items` object plus `"kind": "sidebar"`. A5c / A7 map `kind` (`sidebar`, later `project`, `session`, `folder`, `panel`) to the server's lists.
- **Tool `title` dropped**: the old manifest carried a `title` per tool; the server's `PluginMcpTool` never read it, and the new `McpTool` has no such field (`deny_unknown_fields`). No behaviour change.
- **Cross-folder gate**: unchanged in the plugin. The host enforcement (`src/plugin/session_control_auth.rs`, store collections `cross_folder_always` / `cross_folder_once`) stays core's job (A4 / A5c move it behind `sessions-control`).
- **Worker gate**: today core withholds this plugin's tools from worker sessions because it holds `session_control` (`WORKER_FORBIDDEN_PLUGIN_PERMISSIONS`). The plan maps that check to `sessions-control`; nothing in the manifest opts a tool back in.
- **Approval tokens gain a random suffix** (state audit below): `sc-<caller>-<target>-<persisted>-<n>-<8 hex>` (was without the suffix). Opaque; nothing parses them; open prompts with old tokens still resolve (the pending record stores the token).
- **Engine lease is used on every target.** The native (test) build used to skip it; it now runs the same code everywhere, so the unit tests exercise it.

## State Audit

Module-level mutable state in `src/` (wasm instance memory, one copy per instance of the pool of 4):

| Item                                | Shared across calls?                                              | Risk with 4 instances                                                                                                                                                  | Action                                                                                           |
| ----------------------------------- | ----------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `page::new_id` `static SEQ`         | Per instance, starts at 1                                         | Two instances can mint the same `orch-<clock>-<n>`                                                                                                                     | None needed: `create_orchestrator` re-draws while the id exists, under the engine lease          |
| `authorize::new_token` `static SEQ` | Per instance; paired with the store doc `approval_token_seq/next` | The store read→write is not leased: two instances can read the same value and, with equal per-instance counters, mint the same token for the same caller / target pair | Random suffix from `wasi:random/random` (`host::random_u32`, `getrandom` 0.4). Pre-existing race |
| Thread-locals in `host::fake`       | Test-only (`#[cfg(test)]`)                                        | None                                                                                                                                                                   | —                                                                                                |

Everything else durable is in the store: `orchestrators`, `engine` (`clock`, `pause_all`), `busy`, `locks` (the engine lease, put-if-absent with 60 s TTL, above the 15 s deadline so a live holder is never stolen; a holder killed at the deadline leaks it for at most 60 s), `cross_folder_always`, `cross_folder_once`, `cross_folder_pending`, `orch_approval_pending`, `approval_token_seq`. Every orchestrator read→modify→write runs inside `state::try_with_engine_lock`. Collections unchanged. `concurrency` stays 4.

Not leased (unchanged, low impact): `busy` marks, the engine clock, `pause_all` (single-document writes, last writer wins), pending-approval records (keyed per caller / target).

## Other Checklist Items

- No `Defer`, no `async`, no `*_configure` tool, no `config.json` read, no shell or file reads: nothing to change.
- `setup` / `shutdown`: SDK defaults (no-ops, as before).
- Host errors: the SDK turns a denial (`denied: …`), a failure or an `{"error": …}` reply into `Err`, as the old `call_host` did; tools surface it as a `cancel` verdict, notifications as `allow` with `{ok: false, error}`, pickers degrade to empty lists (unchanged).

## Imports

`peck-plugin inspect dist/session-control.wasm` (501,492 B, release, `opt-level = "s"`, LTO):

- `store`: `store-put`, `store-get`, `store-list`, `store-delete`, `store-put-if-absent`
- `sessions-read`: `read-session-events`, `list-all-sessions`
- `sessions-write`: `create-session`
- `sessions-control`: `interrupt-session`, `terminate-agent`, `clear-session`, `set-session-model`, `send-message`
- `sessions-orchestrate`: all five
- `questions`: `ask-user`, `get-answer`
- `projects`: `list-folders`; `models`: `list-models`; `scope`: `caller-scope`
- WASI from the Rust standard library and `getrandom` (all linkable): `wasi:io/{poll,error,streams}`, `wasi:clocks/monotonic-clock`, `wasi:random/random`, `wasi:cli/{stdout,stderr,stdin,environment,exit,terminal-*}` (`@0.2.9`)

Exports `setup`, `handle`, `shutdown`. No `log` import (the plugin never logged).

## Tests

`cargo test` (native): 44, all green. Before the port: 31.

- Kept: every old test in `authorize`, `control`, `engine`, `orch_admin`, `orch_tools`, `page`, `state` (30). The old fake host is now installed as the SDK's mock handler (`host::mock::set`), so every call goes through the SDK function of its contract name, as it crosses the component boundary.
- `src/manifest.rs` (now test-only, reads `manifest.json`), 5: id / version (= `Cargo.toml`) / `concurrency` 4; hooks equal the dispatched ones; every called host function is a contract import in the interface of a requested capability and nothing unused is requested; 20 tools with schemas, each one dispatched; 1 public + 9 authed routes and the sidebar item.
- `src/lib.rs`, 7 (incl. payload parsing and the unchanged verdict wire shape): unknown tool / hook; `find_session` through the SDK; a denied `interrupt_session` becomes a `cancel` starting with `denied:`; notification hooks with a denied store answer `allow`; public and authed page routes.
- `src/state.rs`, 2: the lease excludes a second holder and is released also after an error; a denied `store_put_if_absent` fails the call instead of running unlocked.
- Server test `tests/session_control_plugin.rs` still loads the Extism blob `peck-plugins-wasm/session-control.wasm`; it is replaced when A5c / A5d switch the embedded plugin to `peck-plugins-components/`.

## Not Done Here

- `smoke.json`: format arrives with A7's harness.
- End-to-end through the real host: the runtime's `load` / `call` examples use a stub host.
- CI: `release.yml` calls `build-plugin.yml@plugin-sdk-v1.0.0-rc.1`; no SDK fix was needed, so CI with the published tool should pass once the coordinator pushes `component-port`.

## Lines Changed

Plugin commit `f0243b1` on `component-port` against base `702bcd6` (`git diff --numstat`): 13 files, +1422 / −879; without `Cargo.lock` 12 files, +1222 / −683. `manifest.json` +627 (new; the old manifest was 437 lines of Rust in `src/manifest.rs`, now 153 lines of tests). `src/host.rs` +164 / −119 (Extism FFI → SDK calls; fake host behind the SDK mock), `src/lib.rs` +135 / −37 (entry + 7 tests), `src/state.rs` +41 / −18 (lease on every target + 2 tests), `src/authorize.rs` +14 / −10 (token suffix), `src/page.rs` +2 (comment). Build files: `Cargo.toml` +13 / −9, `build.sh` +16 / −11, `release.yml` +7 / −30, `.gitignore` +1; `README.md` +49 / −32. Unchanged: `src/control.rs`, `src/engine.rs`, `src/orch_admin.rs`, `src/orch_tools.rs`.

`Cargo.lock` names the SDK as `git+https://github.com/PeckBoard/peckboard?tag=plugin-sdk-v1.0.0-rc.1#2a43efd6…` (generated with `cargo generate-lockfile` from outside `peck-plugins/`, so without the local override). Building inside `peck-plugins/` rewrites it to the path override; restore it before committing (`git checkout -- Cargo.lock`).

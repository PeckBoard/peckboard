# Port Notes: `storyboarding` (B4)

Base: `PeckBoard/storyboarding` `eb1061a` (0.1.1, Extism js-pdk). Port on `component-port` `278bd9d`, version 1.0.0, backend QuickJS (default; the plugin uses plain objects, `Math.random`, `Date`, `TextEncoder`-free base64 code of its own; no missing Web API).

## Manifest

| Field                            | Value                                                                                                                                                | Why                                                                                                                                                                                              |
| -------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `capabilities`                   | `store`                                                                                                                                              | `store_put` / `get` / `list` / `delete`: runs, panes, images, reviews, findings, ledger, environment, reports, activity, session index, the file index (old `data_store`; collections unchanged) |
|                                  | `files-read`                                                                                                                                         | `list_project_files` (the New run form's file pickers, on a page opened from the folder's entry) and `read_file_base64` (pane images in `sbr_set_panes`) (old `project_files_read`)              |
|                                  | `projects`                                                                                                                                           | `list_folders`: the folder dropdown and `folder_id` validation (old: ungated)                                                                                                                    |
|                                  | `models`                                                                                                                                             | `list_models`: the model dropdowns (old `models_read`)                                                                                                                                           |
|                                  | `sessions-orchestrate`                                                                                                                               | `orchestrate_create_session`, `orchestrate_send`, `orchestrate_terminate`: the orchestrator and reviewer sessions, nudges, stops (old `session_orchestrate`)                                     |
|                                  | `sessions-read`                                                                                                                                      | the `session.agent.ended` hook's payload (plan "Hook → capability"); the plugin calls no `sessions-read` function                                                                                |
|                                  | `user-authority`                                                                                                                                     | the authed page routes act for the signed-in user (old `user_authority`)                                                                                                                         |
| `hooks`                          | `mcp.tool.invoke`, `http.request.before`, `http.request.authed`, `session.agent.ended`                                                               | unchanged                                                                                                                                                                                        |
| `mcp_tools`                      | the 18 `sbr_*` tools                                                                                                                                 | generated from the code's `*_TOOL_SCHEMAS` (`PECK_UPDATE_MANIFEST=1 npm test -- manifest`); `test/manifest.test.ts` fails on drift                                                               |
| `routes.public`                  | `GET /plugin-api/v1/storyboarding`                                                                                                                   | the page                                                                                                                                                                                         |
| `routes.authed`                  | 11 routes under `/api/plugin-ui/storyboarding/` (`state`, `run`, `files`, `findings`, `env`, `image`, `start`, `change`, `panes`, `waive`, `cancel`) | unchanged paths, generated from `UI_ROUTES`; the page already used the `/api/plugin-ui/storyboarding/` prefix the fetch bridge forwards                                                          |
| `ui.items`                       | `sidebar` and `folder` items `storyboarding` "Storyboards" (lucide "film" icon), same page path                                                      | the old `sidebar_items` and `folder_items` entries                                                                                                                                               |
| `ui.connect`, `ui.popups`        | none                                                                                                                                                 | one inline script; data only through the parent's postMessage bridge                                                                                                                             |
| `concurrency`, deadline, memory  | 1, default 15 s, default 128 MiB                                                                                                                     | today's values (the old manifest set no timeout; the Extism default was 15 s)                                                                                                                    |
| settings, secrets, network, exec | none                                                                                                                                                 | none used. No `exec`: `pdftoppm` is run by the orchestrator session through its own `run_command`                                                                                                |

**Not requested: `files-write`.** 0.1.1 asked for `project_files_write` ("write a run's work files"), but no code path calls `write_file`; the run's sessions write their own files with core tools. The narrowest grant drops it (release note). Consent (`peck-plugin inspect`): the whole `store` (incl. `store-put-if-absent`), `files-read` (incl. `read-file`), `projects` (incl. `list-projects`), `models`, all five `sessions-orchestrate` functions, all six `sessions-read` functions (TypeScript imports whole interfaces), `user-authority`, plus `scope` and `log`.

## Page and Its Hash-Pinned Script

The page sends its own strict policy (`default-src 'none'; script-src 'sha256-<bundle hash>'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; …`). 0.1.1's `esbuild.js` stage 1 is now `scripts/bundle-page.mjs`: it bundles `page/main.js` into a minified IIFE (136,589 B) and writes `PAGE_JS` and `PAGE_JS_SHA256` to the git-ignored `src/generated/pageBundle.ts`; it runs on `prepare` (the reusable workflow's `npm ci`), `pretest`, `build` and `bundle` (`scripts/page-preview.mjs`). The string passes through `peck-plugin-build` unchanged, so the hash still matches: unit test (`scaffold.test.ts` hashes the served `<script>` and compares) and in the browser (the script ran, no violation). Core appends its plugin-page policy as a second header; the browser enforces both (seen: `…; form-action 'none', connect-src 'self'; img-src 'self' data: blob:; …`), and the plugin's own is the stricter one everywhere.

## Deviations From 0.1.1 (Release Notes)

- `files-write` is no longer requested (unused).
- An operator may grant less: without `files-read` the file picker answers `400 {"error": "denied: …"}` and `sbr_set_panes` returns a tool error naming the denial (the kept file index still answers); without `models` the form offers no model (state still answers); without `projects` the state is a 400; without `sessions-orchestrate` a start leaves the run `failed` with the denial as its reason, and the watchdog fails a run it cannot nudge.
- Build: `npm run build` → `dist/storyboarding.wasm` (was `./build.sh` → `dist/plugin.wasm`); `scripts/scratch-peckboard.mjs` copies the new file name and grants through `POST /api/plugins/storyboarding/grants` instead of `/approval`.
- `scripts/page-seed.mjs` (dev seed) reads only the tool result: core now appends messages queued for a session to a tool result (`[Peckboard] New message(s) …`), which broke its `JSON.parse`. Not a plugin behaviour change.

## State Audit

No module-level mutable state in `src/`: every binding at module level is a `const` of tables, schemas, limits or regular expressions; runs, reviews, the ledger, the session index, activity and images live in the store. The only per-call values are `Math.random` / `Date.now` in id generation (`runs.ts` `newId`, `flow.ts`), called inside handlers, never at top level. `concurrency` stays 1 (today's value): two instances would race on read-modify-write of the same run / review documents (the store has no leases here), and the flow's ordering assumes one call at a time.

## Core Gaps

None blocked a step.

## SDK Fixes

None.

## Tests

- `npm test`: 345 (333 at the base; `ffi.test.ts` 3 removed, `scaffold.test.ts` manifest block 5 → 1 route test; new `test/manifest.test.ts` 6: identity / version / pool, capability guard (every `hostCall` in `src/` has its capability, and nothing more is requested), hooks, routes generated from `UI_ROUTES`, sidebar + folder items, the 18 tools equal to the code's schemas; new `test/component.test.ts` 13: the `handle` export over fake host functions — payload parsing, state through models / store / projects, state without `models`, state DENIED without `projects`, file picker live (files-read + store), file picker DENIED without `files-read`, start through `orchestrate_create_session` + `orchestrate_send`, start DENIED → run failed, `sbr_set_panes` reading images, `sbr_set_panes` DENIED, `session.agent.ended` nudging, nudge DENIED → run failed, cancel through `orchestrate_terminate`). `test/fakeHost.ts` now installs the fake through `setHostFunctionsForTesting`; the other 311 tests are unchanged.
- `peck-plugin check --repo`: ok. Runtime `load`: `loaded`. `call`: `http.request.before` (200, page with the hash CSP), `http.request.authed` `/state`, `mcp.tool.invoke` `sbr_list`, `session.agent.ended` — each delivered once.

## Smoke

`scripts/plugin-smoke/storyboarding.json` against `.tooling/bin/peckboard-1ccd1d7b`: ok, 20 scenario steps (plus the harness's 6 setup steps): page with its own `script-src 'sha256-…'` and core's CSP; tools listed; mock provider on; state (projects, models, store, user-authority); manuscript and a pane image written into `${WORK_DIR}` through core's `write_file`; the file picker lists the scoped folder live (`list_project_files`) and keeps the index; `sbr_list` over MCP; a run started from the page on `mock:mcp` (`orchestrate_create_session` + `orchestrate_send`), whose title carries an mcp block, so the plugin-created orchestrator calls `sbr_set_panes`, which reads the pane image from its folder (`read_file_base64`); a second run whose orchestrator never calls a tool — `session.agent.ended` nudges it once from the hook (`orchestrate_send`), then fails the run; cancel (`orchestrate_terminate`); `sbr_get` shows it cancelled; the orchestration calls audited as allowed; the operator drops `files-read`; the file picker listing is DENIED; the denial is audited (`files#list-project-files`, capability `files-read`); the state still answers. No folder file is written by the plugin (no `files-write`), so no write step.

## Browser

`.scratch/b4/storyboarding/browser-check.mjs` (not committed): smoke binary on a scratch data dir under `.scratch/b4/storyboarding/run/`, random port, `PECKBOARD_NO_RESUME=1`, killed by PID; installed and granted from a local registry; mock provider on; seeded with the plugin's own `scripts/page-seed.mjs` (12 drawn panes on 2 pages, 11 reviewers, a committed environment model, round 1 with 15 findings, a change review running 4/11). Headless Chromium (Playwright from `web/node_modules`) opened the in-app Storyboards page and the run: the run screen rendered (revision pills, phase bar, both reviews, 12 sessions, 12 pane images as `data:` URLs, 20 SVG / canvas elements), so the hash-pinned inline script ran; both CSP headers present; console empty; **0 CSP violations**; a probe `fetch` to `https://example.com` is blocked (`connect-src 'none'`). Screenshot `design/plugin-runtime/screens/storyboarding.png`.

## Component

`dist/storyboarding.wasm`: 7,687,992 B (QuickJS), SHA-256 `34a4890b7e06664125a1b8f7051861bb8ba9ec4d6e21d309cae7a1a1f08989c3`.

## Lines Changed

`git diff --shortstat eb1061a HEAD -- . ':!package-lock.json'`: 22 files, +1610 / −535 (`manifest.json` alone is 960 lines, mostly the generated tool schemas).

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).
- `scripts/mcp-smoke.mjs` (the plugin's own end-to-end driver against a scratch server) was not re-run; `page-seed.mjs` ran end to end against the component.
- The `storyboard-review` skill text (`docs/skill-storyboard-review.md`) and `docs/PLAN.md` still name the old permission list; no behaviour depends on them.

## B8: Narrowed Permissions (Version 1.0.1)

- **Narrowed.** `"hooks_only": ["sessions-read"]`: only the `session.agent.ended` watchdog payload needs it. Capabilities unchanged: `store`, `files-read`, `projects`, `models`, `sessions-orchestrate`, `sessions-read` (now hooks-only), `user-authority`.
- **imports before** (1.0.0): `store#store-put, store#store-get, store#store-list, store#store-delete, store#store-put-if-absent, files#list-project-files, files#read-file, files#read-file-base64, sessions-read#get-session, sessions-read#list-sessions, sessions-read#list-sessions-brief, sessions-read#session-events, sessions-read#read-session-events, sessions-read#list-all-sessions, sessions-orchestrate#orchestrate-send, sessions-orchestrate#orchestrate-terminate, sessions-orchestrate#orchestrate-create-session, sessions-orchestrate#orchestrate-session-state, sessions-orchestrate#orchestrate-set-prompt, projects#list-projects, projects#list-folders, models#list-models, scope#caller-scope, log#log` (24).
- **imports after** (1.0.1): `store#store-put, store#store-get, store#store-list, store#store-delete, files#list-project-files, files#read-file-base64, sessions-orchestrate#orchestrate-send, sessions-orchestrate#orchestrate-terminate, sessions-orchestrate#orchestrate-create-session, projects#list-folders, models#list-models, log#log` (12).
- **Component**: 7,687,992 → 3,650,261 B. `check` ok, `load` → `loaded`.
- **Tests**: 345. `test/manifest.test.ts` now asserts no called function maps to `sessions-read` and `hooks_only` is `["sessions-read"]`.
- **Smoke**: ok, 26 PASS lines; new step `catalog: sessions-read hooks_only, no function of it imported`; the `session.agent.ended` watchdog step still passes. Existing DENIED step (file picker without `files-read`) unchanged. The harness cannot call a hooks-only function: the component does not import any (see `imports:`), and no tool or route of the plugin reaches one, so there is nothing for the guard to refuse at run time; load refuses such an import and the guard refuses the call (runtime `tests/narrowing.rs`, A10). The smoke shows the narrowing through the catalog instead.
- **Build SDK.** Built from the published `plugin-sdk-v1.0.0-rc.3` tarball (the lockfile's, `rm -rf node_modules && npm ci`; the tarball holds the A10 build: `bin/host-functions.mjs`, per-function imports) with the branch `peck-plugin`; re-verified by the B8 parent from a clean install (2026-12-14). (An earlier draft said the rc.3 tarball lacked the A10 build; a fresh download of it contains `bin/host-functions.mjs`, and `peck-plugin-build` from it printed the per-function import list above.)

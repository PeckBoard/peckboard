# Port Notes: `pr-review` (B3)

Base: `PeckBoard/pr-review` `b33bb87` (0.5.1, Extism js-pdk). Port on `component-port` commit `724117e`, version 1.0.0, backend QuickJS (default; no engine limitation hit).

## Manifest

| Field                                        | Value                                                                                  | Why                                                                                                                                                                                                                                                                                                                                   |
| -------------------------------------------- | -------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`                               | `store`                                                                                | collections `reviews`, `session_index` (session → review, also publish sessions), `settings` (global prompt); old `data_store`                                                                                                                                                                                                        |
|                                              | `projects`                                                                             | `list_folders`: the page's folder picker, folder checks on start / rerun / publish, `pr_review_list_folders`. Was ungated in the old host (not in the inventory's permission list; predicted by its host-function list)                                                                                                               |
|                                              | `models`                                                                               | model picker, default model, the tool's thinking-model check; old `models_read`                                                                                                                                                                                                                                                       |
|                                              | `sessions-read`                                                                        | `list_sessions_brief` (a review whose session was deleted fails on the next page poll) and the `session.agent.ended` payload (plan: "Hook → capability"); old `session_read`                                                                                                                                                          |
|                                              | `sessions-write`                                                                       | page-started reviews and publishes: `create_session` (with `folder_path` under user authority) and `dispatch_capture`; old `session_write`, `session_dispatch`                                                                                                                                                                        |
|                                              | `sessions-orchestrate`                                                                 | tool-started reviews (`orchestrate_create_session` + `orchestrate_send`: a tool call's `create_session` is pinned to the caller's folder), the watchdog nudge from `session.agent.ended`, cancel / delete / rerun from the global page (`orchestrate_terminate`), finish notices to the requesting session; old `session_orchestrate` |
|                                              | `user-authority`                                                                       | the ten authed page routes; `create_session`'s `folder_path` is honoured only under user authority; old `user_authority`                                                                                                                                                                                                              |
| `hooks`                                      | `mcp.tool.invoke`, `http.request.before`, `http.request.authed`, `session.agent.ended` | 15 tools, the page, its routes, the watchdog                                                                                                                                                                                                                                                                                          |
| `routes.public`                              | `GET /plugin-api/v1/pr-review`                                                         | the page                                                                                                                                                                                                                                                                                                                              |
| `routes.authed`                              | 10 routes under `/api/plugin-ui/pr-review/`                                            | unchanged; `test/manifest.test.ts` compares them with `UI_ROUTES` (derived from the dispatch table)                                                                                                                                                                                                                                   |
| `ui.items`                                   | one `sidebar` item `pr-review`                                                         | the old `sidebar_items` entry (`contribute_sidebar` implied)                                                                                                                                                                                                                                                                          |
| `mcp_tools`                                  | 15 tools                                                                               | unchanged schemas (generated once from the old `src/manifest.ts`; the test keeps the names equal to `TOOLS` and every schema enum equal to the code's constants)                                                                                                                                                                      |
| `ui.connect`, `ui.popups`, network, settings | none                                                                                   | the page is one HTML string with inline script and style; review settings live in the store, not plugin settings                                                                                                                                                                                                                      |
| `concurrency`                                | 1                                                                                      | today's value                                                                                                                                                                                                                                                                                                                         |

The build imports every function of each requested interface (consent shows e.g. `resume-session`, `deliver-message`, `orchestrate-set-prompt`, `list-projects` although the plugin never calls them).

## Deviations From 0.5.1 (Release Notes)

- Review ids keep their shape (`r<ms base36><random base36>`); the random part comes from `crypto.getRandomValues` instead of `Math.random`.
- Build: `npm run build` → `dist/pr-review.wasm` (was `./build.sh` → `dist/plugin.wasm`); `npm ci` runs `prepare` (`scripts/build-page.mjs`) to generate the page bundle, so the SDK's reusable workflow builds it unchanged.
- The default call deadline is 15 s.

## State Audit

No module-level mutable state: `src/review.ts`, `src/publish.ts`, `src/http.ts`, `src/prompt.ts`, `src/validate.ts`, `src/types.ts` hold only constants and the route / tool tables; every call reloads reviews from the store. `concurrency` stays 1. Read-modify-write of one review document from two concurrent calls (a page poll and a `pr_review_step`) would race in a larger pool; leases first.

## Core Gaps

None blocked the smoke. For C1:

- `web/e2e/tests/pr-review.spec.ts` expects a staged `dist/plugin.wasm` and mentions `build.sh`; the component is `dist/pr-review.wasm` from `npm run build`.

## SDK Fixes

None.

## Tests

- `npm test`: 65 (56 existing incl. the rewritten `test/manifest.test.ts` and `test/ffi.test.ts`; `test/fakeHost.ts` on `setHostFunctionsForTesting`; 9 new in `test/component.test.ts`: the real `handle` — hook routing, the page with nothing external, page state, a page-started review (`create_session` with `folder_path`, `dispatch_capture`), a tool-started review through the orchestrate twins plus its `session.agent.ended` nudge, an unknown session's `session.agent.ended`, review sessions refused review management, a denied `orchestrate_create_session` surfacing as the tool's error with the review failed, a host function outside the manifest).
- `peck-plugin check --repo`: ok. Runtime `load` example: `loaded`.
- Smoke `scripts/plugin-smoke/pr-review.json` against `.tooling/bin/peckboard-1ccd1d7b`: 14 scenario steps green (20 with the harness's own). Page + core CSP; tools listed; mock provider switched on; page state (folders, models, store); page-started review on `mock:mcp`; its runs end without a result, `session.agent.ended` fires the watchdog, which nudges through `orchestrate_send` until the review fails ("without submitting a result"); the nudge audited as an allowed `sessions-orchestrate#orchestrate-send`; a tool-started review (`orchestrate_create_session` + `orchestrate_send`); cancelled through `pr_review_cancel` (`orchestrate_terminate` audited) and shown cancelled; operator drops `sessions-orchestrate`; a tool-started review DENIED; denial audited.
- Browser (headless Chromium, scratch server from the smoke binary, one seeded review, `/plugin-page/pr-review/pr-review`): the list renders with the seeded review (branch, folder, model, Failed, reviewer columns); 0 console messages, 0 CSP violations; a probe `fetch("https://example.com/…")` is blocked by `connect-src 'self'`. Screenshot `design/plugin-runtime/screens/pr-review.png`.

## Component

`dist/pr-review.wasm`: 6,613,965 B on SDK rc.2 (what CI builds now), 2,593,098 B with the SDK fix of `e83b6a50` (the QuickJS prelude no longer bundles the unused `URL` shim; see `port-notes/project-planner.md`, SDK Fixes). QuickJS. Smoke and tests green on both.

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).
- The publish flow (`gh` in a publish session) is not in the smoke: it needs a done review with a result and GitHub; its host calls are the same as a review's (`create_session` / `dispatch_capture` from the page, `orchestrate_send` from a tool) and are covered by the unit tests.

## Lines Changed

`git -C peck-plugins/pr-review diff --shortstat b33bb87 724117e -- . ':!package-lock.json'`: 20 files changed, 1116 insertions(+), 743 deletions(-).

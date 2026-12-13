# Port Notes: `chicken-coop` (B2)

Base: `PeckBoard/chicken-coop` `3627285` (0.4.2, Extism js-pdk). Port on `component-port` `e083e13`, version 1.0.0, backend QuickJS (default; the plugin side derives the roster with plain objects and `Date.now()`; no missing Web API).

## Manifest

| Field                            | Value                                                                              | Why                                                                                                                                                                                                     |
| -------------------------------- | ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`                   | `cards`                                                                            | `list_cards`: one hen per active card (part of old `session_read`, which also covered card reads)                                                                                                       |
|                                  | `projects`                                                                         | `list_projects`: project names for the fenced pens (old `list_projects` was ungated)                                                                                                                    |
|                                  | `sessions-read`                                                                    | `list_sessions_brief` (every live session as a bird), `session_events` (slim tool events → pecks, daily tool counter) (old `session_read`)                                                              |
|                                  | `questions`                                                                        | `session_questions` (alert badge, question modal) and `answer_question` (the modal's Submit) (old `worker_questions`)                                                                                   |
|                                  | `user-authority`                                                                   | serves `state` and `answer` under the logged-in user (old `user_authority`)                                                                                                                             |
| `hooks`                          | `http.request.before`, `http.request.authed`                                       | page and endpoints                                                                                                                                                                                      |
| `routes.public`                  | `GET /plugin-api/v1/chicken-coop`                                                  | the page                                                                                                                                                                                                |
| `routes.authed`                  | `GET /api/plugin-ui/chicken-coop/state`, `POST /api/plugin-ui/chicken-coop/answer` | unchanged paths                                                                                                                                                                                         |
| `ui.items`                       | `sidebar` item `chicken-coop` "Chicken Coop" (lucide "bird" icon)                  | the old `sidebar_items` entry                                                                                                                                                                           |
| `ui.connect`, `ui.popups`        | none                                                                               | three.js and the scene are bundled into one inline IIFE (`scripts/bundle-page.mjs`); no CDN, no fonts, no image or model files (all geometry is procedural); data comes through the parent fetch bridge |
| `concurrency`                    | 1                                                                                  | today's value (default); see the state audit                                                                                                                                                            |
| settings, secrets, network, exec | none                                                                               | none used                                                                                                                                                                                               |

Consent (`peck-plugin inspect`): the whole `cards` interface (`list-cards`, `create-card`, `update-card`), `projects` (`list-projects`, `list-folders`), all six `sessions-read` functions, all four `questions` functions (including `ask-user`, `get-answer`), plus `scope` and `log`. The plugin calls six of them; the TypeScript build imports whole interfaces (porting guide, "Hook capabilities"). Consent should read "can".

The page keeps its own `content-security-policy: frame-ancestors 'self'` header; core appends its policy as a second header, and the browser enforces both (seen in the check as `frame-ancestors 'self', connect-src 'self'; …`).

## Build Change: Page Bundle Script

0.4.2's `esbuild.js` built the page (stage 1) and the Extism bundle (stage 2). Stage 2 is gone (`peck-plugin-build`); stage 1 is `scripts/bundle-page.mjs` (page/main.js + three.js → minified IIFE, 590,358 B, → `src/generated/pageBundle.ts`, git-ignored). It runs on `prepare` (so the reusable workflow's `npm ci` produces it before `peck-plugin-build`), before `npm test` and in `npm run build`. `esbuild` stays a dev dependency for this script and `npm run demo`; `three` stays a dependency.

## Deviations From 0.4.2 (Release Notes)

- None in behaviour. An operator may now grant less: without `questions` the roster still builds (question badges are skipped, `session_questions` failures are already caught) and answering returns `400 {"error": "denied: …"}`; without `cards`, `projects` or `sessions-read` the state endpoint returns 400.
- The old `test/ffi.test.ts` guarded `src/index.d.ts` (the Extism import list); its replacement in `test/http.test.ts` checks that `manifest.json` requests the capability of every host function `src/` calls.

## State Audit

Module-level mutable state in `src/state.ts` (per instance):

| Binding      | Holds                                           | Effect when an instance is replaced                                             |
| ------------ | ----------------------------------------------- | ------------------------------------------------------------------------------- |
| `cursors`    | last seen event `seq` per session               | catch-up: the next poll re-reads retained events                                |
| `activity`   | per-bird tool count, last tool, last tool class | a burst of catch-up pecks                                                       |
| `pendingQ`   | pending question count per session              | recomputed on the next poll                                                     |
| `dailyTools` | tool calls seen today (UTC)                     | recounted from retained history (same approximation the code already documents) |

All four are caches of data the host can re-derive. With `concurrency` 1 one instance serves every poll, as in 0.4.2; a new instance (after a deadline, a crash or a pool rebuild) only replays pecks. With a pool above 1 each instance would keep its own cursors and two instances would both report the same events as new pecks, so `concurrency` stays 1 until these move to the store with leases.

## Core Gaps

None blocked a smoke step. For C1: `web/e2e/tests/chicken-coop.spec.ts` stages `plugin.wasm` and approves through `/api/plugins/chicken-coop/approval`; with the component it must install `chicken-coop.wasm` and grant through `/api/plugins/chicken-coop/grants` (a port card does not edit core).

## SDK Fixes

None.

## Tests

- `npm test`: 52 (43 kept: pens 14, visibility 6, state 23; `ffi.test.ts` 1 replaced; 9 new in `test/http.test.ts`: capability guard, page served with inline script only, skip, roster through four host functions, a denied `list_cards` → 400, answer through `answer_question` with the exact input, validation before any host call, a denied `answer_question` → 400, unknown endpoint 404).
- `peck-plugin check --repo`: ok. Runtime `load` example: `loaded`. `call` example: `http.request.before` (200 HTML with `frame-ancestors 'self'`), `http.request.authed` `/state` (stub host, `{"birds":[],"stats":{"eggs":0,"tool_calls":0}}`).
- Smoke `scripts/plugin-smoke/chicken-coop.json` against `.tooling/bin/peckboard-1ccd1d7b`: 7 steps green (page + CSP, inline script only; roster state; answer of an unknown question is a host error, not a denial; operator drops `questions`; answer DENIED; denial audited; roster still builds).
- Browser (headless Chromium 1248 via Playwright, scratch server, one `mock:echo` chat session): the sidebar page renders the WebGL run with the session's rooster and the HUD "0 hens out · 0 working · 0 testing · 1 rooster"; CSP present; 0 CSP violations; the only console lines are four WebGL "GPU stall due to ReadPixels" performance warnings of headless Chromium's software GL; a probe `fetch` to an outside origin is blocked by `connect-src 'self'`. Screenshot `design/plugin-runtime/screens/chicken-coop.png`.

## Component

`dist/chicken-coop.wasm`: 7,660,634 B (QuickJS; the page string with three.js is about 600 KB of it).

## Lines Changed

`git diff --shortstat 3627285 -- . ':!package-lock.json'`: 17 files, +363 / −252.

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).
- The question modal was not driven in the browser (needs a live worker asking a question, which `PECKBOARD_NO_RESUME=1` prevents); the answer path is covered by unit tests and the smoke.

# Port Notes: `playwright-video` (B2)

Base: `PeckBoard/playwright-video` `1fc6b5d` (0.5.0, Extism js-pdk). Port on `component-port` `e0c0e32`, version 1.0.0, backend QuickJS (default; the plugin side only parses JSON and builds strings).

## Manifest

| Field                            | Value                                                                      | Why                                                                                                                                                                                                                                                                         |
| -------------------------------- | -------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`                   | `browser-runs`                                                             | `browser_runs`, `browser_run`, `browser_run_frame`, `browser_run_dom` (old permission `browser_runs_read`)                                                                                                                                                                  |
|                                  | `user-authority`                                                           | serves the four authed endpoints the player calls (old `user_authority`)                                                                                                                                                                                                    |
| `hooks`                          | `http.request.before`, `http.request.authed`                               | page and endpoints                                                                                                                                                                                                                                                          |
| `routes.public`                  | `GET /plugin-api/v1/playwright-video`                                      | the player page                                                                                                                                                                                                                                                             |
| `routes.authed`                  | `GET /api/plugin-ui/playwright-video/{runs,run,frame,dom}`                 | unchanged paths                                                                                                                                                                                                                                                             |
| `ui.items`                       | `sidebar` item `playwright-tests` "Playwright Tests" (lucide "video" icon) | the old `sidebar_items` entry (old `contribute_sidebar` is implied by declaring it)                                                                                                                                                                                         |
| `ui.connect`, `ui.popups`        | none                                                                       | every script (app, vendored rrweb replayer, vendored mp4-muxer), style and icon (`data:` SVG) is inline in the page; frames arrive as base64 through the fetch bridge and show as `data:` URLs; the MP4 export downloads a `blob:` URL (the iframe keeps `allow-downloads`) |
| `concurrency`                    | 1                                                                          | today's value (default)                                                                                                                                                                                                                                                     |
| settings, secrets, network, exec | none                                                                       | none used                                                                                                                                                                                                                                                                   |

Consent (`peck-plugin inspect`): `peckboard:plugin/browser-runs` (all four), plus `scope` and `log`.

## Build Change: Vendored Sources Through a Generated Module

0.5.0 imported `src/vendor/*.txt` with esbuild's text loader. `peck-plugin-build` bundles with jco's rolldown and the SDK's fixed configuration, which has no text loader. `scripts/gen-vendor.mjs` writes `src/generated/vendor.ts` (git-ignored; `MUXER_JS`, `REPLAY_JS`, `REPLAY_CSS` as `JSON.stringify` constants) and runs on `prepare` (so the reusable workflow's `npm ci` creates it before `peck-plugin-build`), before `npm run build` and before `npm test`. `npm ci` running `prepare` was verified locally (fresh `node_modules`, no `src/generated`). `esbuild` stays a dev dependency only for the plugin's own Chromium harnesses (`test/*.e2e.mjs`, `test/visual-harness.mjs`); `npm run test:dom` still passes. `vitest.config.ts` (text loader) and `src/vendor.d.ts` are gone.

## Deviations From 0.5.0 (Release Notes)

- **DOM replay loses images and web fonts from the recorded app's origin (core CSP).** Not predicted by the inventory. The rrweb replay frame is an `iframe srcdoc`, which inherits the embedding page's policy, so core's plugin-page CSP (`img-src 'self' data: blob:`, `font-src 'self' data:`) now applies inside it on top of the frame's own nonce policy (which allowed `default-src *`). Core records with `inlineImages: false`, so a recorded `<img src="http://localhost:3000/logo.png">` is blocked on replay. Demonstrated in the browser check with a real rrweb recording of a page with an image on another origin: `Loading the image 'http://127.0.0.1:40597/b2/logo.png' violates … "img-src 'self' data: blob:"` (twice). Text, layout, inlined styles and stylesheets (`style-src` is not restricted by core) still replay; screenshot runs and the MP4 export are unaffected. A plugin cannot fix this: the image origins are whatever app the agent tested, and `ui.connect` only widens `connect-src`. **Core gap for C1 / owner decision:** either accept (release note, as the README now says) or let core record with `inlineImages: true` (images become `data:` URLs in `dom.jsonl`; bigger recordings), or give `ui` a way to widen `img-src` / `font-src` (would let any granted plugin page load from those origins).
- Errors of the authed endpoints keep the old shape (`400 {"error": …}`); a narrower grant now shows as `denied: …` in that error.

## State Audit

No module-level mutable state on the plugin side (`src/http.ts`: `PAGE_PATH`; `src/page.ts`: string constants built at module load, which the QuickJS snapshot freezes at build time — no host calls or randomness at top level). `concurrency` stays 1.

## Core Gaps

- The CSP / DOM-replay images item above (behaviour, not a smoke step).
- None blocked a smoke step.

## SDK Fixes

None (the text-loader gap is handled in the plugin; an SDK option for text imports could replace `scripts/gen-vendor.mjs` later, chicken-coop needs the same kind of step).

## Tests

- `npm test`: 19 (15 kept; the manifest test now reads `manifest.json`; the `dom` route test uses `setHostFunctionsForTesting` instead of fake Extism globals; 4 new: run list summary over `browser_runs`, `run` / `frame` ids passed to the host, a denied `browser_runs` → 400 `denied`, unknown endpoint 404). `npm run test:dom` (plugin's own Chromium DOM-replay harness): PASS.
- `peck-plugin check --repo`: ok. Runtime `load` example: `loaded`. `call` example: `http.request.before` (200 HTML), `http.request.authed` `/runs` (stub host answers `{"stub":true}`, so the plugin returns its 400 error; expected).
- Smoke `scripts/plugin-smoke/playwright-video.json` against `.tooling/bin/peckboard-1ccd1d7b`: 8 steps green (page + CSP; empty run list; `run` / `frame` / `dom` of an unknown id are host errors, not denials; operator drops `browser-runs`; run list DENIED; denial audited).
- Browser (headless Chromium 1248 via Playwright, scratch server, a seeded screenshot run with three real PNG frames, network and console events): the sidebar page lists the run, opens the player with frames, waterfall (200 / 201 / 500), console and event timeline; CSP header present; 0 console messages, 0 CSP violations; a probe `fetch` to an outside origin is blocked by `connect-src 'self'`. Screenshot `design/plugin-runtime/screens/playwright-video.png`. The DOM-replay check above is the only run with violations.

## Component

`dist/playwright-video.wasm`: 7,395,371 B (QuickJS; the page string with the vendored replayer and muxer is about 370 KB of it).

## Lines Changed

`git diff --shortstat 1fc6b5d -- . ':!package-lock.json'`: 18 files, +224 / −224.

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).
- `npm run test:e2e` (MP4 export; needs `ffprobe`) was not run.

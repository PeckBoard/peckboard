# Port Notes: `project-planner` (B3)

Base: `PeckBoard/project-planner` `0429295` (0.10.0, Extism js-pdk). Port on `component-port`: `34282b7` (port) and `a95b1cd` (compressed mermaid), version 1.0.0, backend QuickJS (default; no engine limitation hit).

## Manifest

| Field                                        | Value                                                                                                                    | Why                                                                                                                                                                                                                    |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`                               | `store`                                                                                                                  | per-repo interview state (`planner`, key `<folder id>\|<repo>`) and the session → interview index (`sessions`); old `data_store`                                                                                       |
|                                              | `models`                                                                                                                 | the model picker on the start slide (`list_models`); old `models_read`                                                                                                                                                 |
|                                              | `sessions-read`                                                                                                          | `session_events` (slim event tail: is the run still going) and `list_sessions_brief` (does the interview session still exist); old `session_read`                                                                      |
|                                              | `sessions-write`                                                                                                         | `create_session` (the temp interview session), `dispatch_capture` (kickoff, record and ask turns), `set_session_system_prompt` (refresh the contract); old `session_write`, `session_dispatch`, `session_prompt_write` |
|                                              | `sessions-control`                                                                                                       | `dispatch_capture` with `clear_first` wipes the interview session's context before each ask turn; core refuses `clear_first` without it (`src/plugin/api/server_host.rs` `dispatch_capture`); old `session_control`    |
|                                              | `files-read`                                                                                                             | `list_project_files` (repo discovery), `read_file` (`.git/HEAD` probes, definition files); old `project_files_read`                                                                                                    |
|                                              | `files-write`                                                                                                            | `write_file` of `PROJECT_DEFINITION.md` and `project-definition/*.md` from the agent tools; old `project_files_write`                                                                                                  |
|                                              | `user-authority`                                                                                                         | the six authed slideshow routes; old `user_authority`                                                                                                                                                                  |
| `hooks`                                      | `mcp.tool.invoke`, `http.request.before`, `http.request.authed`                                                          | five agent tools, the page, the slideshow routes; none needs a capability beyond the declarations                                                                                                                      |
| `routes.public`                              | `GET /plugin-api/v1/project-planner`, `GET /plugin-api/v1/project-planner/mermaid.js`                                    | the page; the compressed mermaid data script (new, see Deviations)                                                                                                                                                     |
| `routes.authed`                              | `GET repos`, `GET state`, `POST start`, `POST answer`, `POST back`, `POST reset` under `/api/plugin-ui/project-planner/` | unchanged                                                                                                                                                                                                              |
| `ui.items`                                   | one `folder` item `project-planner`, `repo_scoped: true`                                                                 | the old `folder_items` entry (old permission `contribute_sidebar` is implied by declaring it)                                                                                                                          |
| `mcp_tools`                                  | `project_planner_ask`, `_queue`, `_write_definition`, `_read_section`, `_finish`                                         | unchanged schemas (generated once from the old `src/manifest.ts`; `test/manifest.test.ts` keeps `MAX_BATCH` and `SECTION_IDS` in step)                                                                                 |
| `ui.connect`, `ui.popups`, network, settings | none                                                                                                                     |                                                                                                                                                                                                                        |
| `concurrency`                                | 1                                                                                                                        | today's value                                                                                                                                                                                                          |

The only use of `sessions-control` is `clear_first`, which is easy to miss. The TypeScript build imports every function of each requested interface; consent shows e.g. `terminate-agent`, `clear-session` (from `sessions-control`) and `resume-session`, `deliver-message` (from `sessions-write`) although the plugin never calls them.

## Deviations From 0.10.0 (Release Notes)

- **Mermaid is bundled, compressed, and inflated by the page.** 0.10.0 loaded `https://cdn.jsdelivr.net/npm/mermaid@11/dist/mermaid.min.js`, which the plugin-page CSP now forbids. The plugin embeds mermaid's own browser build (npm `mermaid` 11, pinned by `package-lock.json`) raw-DEFLATE-compressed and base64-encoded. `/plugin-api/v1/project-planner/mermaid.js` answers `window.__plannerMermaidDeflated = "<base64>"` (1.3 MB). When a slide has a diagram, the page loads it, inflates it with the browser's `DecompressionStream("deflate-raw")` and runs the result from a `blob:` script URL; core's CSP leaves `script-src` to the plugin. A browser without `DecompressionStream` (older than Chrome 103, Firefox 113, Safari 16.4) shows diagrams in their text form, as 0.10.0 did offline.
- Build: `npm run build` → `dist/project-planner.wasm` (was `./build.sh` → `dist/plugin.wasm`). `npm ci` runs `prepare` (`scripts/build-page.mjs`), which generates `src/generated/pageBundle.ts`, so the SDK's reusable workflow (`npm ci` + `peck-plugin-build`) builds it unchanged.
- The default call deadline is 15 s.

## Component Size (Coordinator Request)

The first build was 21,586,736 B. The cause has two parts:

1. **The plugin embedded a 3.5 MB string.** A QuickJS component is a pre-initialised snapshot of the engine's heap (core module 0 of the component is one 20.4 MB data section of 10,000 segments, the rest is the engine's 1.2 MB of code). An embedded string costs about four times its length there: a unique substring of the embedded asset occurs four times in the component (the module source given to componentize-qjs, the engine's copy of the source, the string value, the parser's freed buffer). No source map or duplicate page bundle was found; the plugin's own code is not minified by the SDK, but at about 200 KB that matters little.
2. **The SDK's QuickJS prelude bundled the `URL` / `URLSearchParams` shims (whatwg-url with its IDNA tables) into every component, used or not** (A2d decision, documented in the SDK README): about 4 MB per component.

Measured (QuickJS, `.scratch/b3/size-variants.mjs`, `.scratch/b3/size-sdk.sh`):

| Variant                                                                  | SDK rc.2                  | SDK after the fix |
| ------------------------------------------------------------------------ | ------------------------- | ----------------- |
| no mermaid                                                               | 6,184,666 B               | —                 |
| mermaid as published (3.5 MB literal)                                    | 21,586,736 B              | —                 |
| re-emitted with ASCII-only characters                                    | 22,419,882 B              | —                 |
| split into 64 KB / 16 KB literals joined at load                         | 34,848,990 / 32,972,384 B | —                 |
| 64 KB literals joined on first use                                       | 17,376,458 B              | —                 |
| raw DEFLATE + base64 (1.3 MB) inflated in the component (`tiny-inflate`) | 11,450,801 B              | 8,803,208 B       |
| **raw DEFLATE + base64 inflated by the page (shipped)**                  | **10,823,707 B**          | **8,312,668 B**   |

Inflating inside the component worked but took about 7 s of the first request per instance (QuickJS interprets the inflater; `examples/call`, debug runtime), so the browser does it instead. `fflate` was tried first and refused at `pack`: its builds reference Node APIs and `Worker`, which jco maps to an unlinkable `jco:node/http` import.

The SDK fix (commit `e83b6a50` on `feat/plugin-runtime`, see SDK Fixes) removes part 2 for every TypeScript plugin. The remaining 6 MB over a small plugin is the compressed mermaid (about four times 1.3 MB); further cuts would need a smaller mermaid (the `@mermaid-js/tiny` build is 3.0 MB, barely smaller) or a host channel for static assets that bypasses the JavaScript heap. CI builds against rc.2 until the coordinator publishes the next SDK tag, so the release artifact is 10.8 MB until then and about 8.3 MB after.

## State Audit

No module-level mutable state: `src/planner.ts`, `src/http.ts`, `src/prompt.ts`, `src/sections.ts`, `src/page.ts` hold only constants; every call reloads the interview from the store. `concurrency` stays 1 (today's value). Two concurrent calls of a future pool could race on the read-modify-write of one interview's store document (for example two page polls settling the same run); `store_put_if_absent` leases would be needed before raising it.

## Core Gaps

None blocked the smoke. For C1:

- `web/e2e/tests/project-planner.spec.ts` stages `peck-plugins/project-planner/dist/plugin.wasm` and tells the reader to run `build.sh`; the component is `dist/project-planner.wasm` from `npm run build` (`web/e2e/playwright.config.ts` resolves `dist/plugin.wasm` for JS plugins).

## SDK Fixes

- **`e83b6a50`: the QuickJS prelude includes the `URL` / `URLSearchParams` shims only when the plugin's bundle names them.** `peck-plugin-build` bundles the plugin entry once with Rolldown (jco's bundler, resolved through jco), parses the output and looks for `URL` / `URLSearchParams` as an identifier, a property (`globalThis.URL`) or a string-literal computed property (`self["URL"]`); text inside strings does not count. The generated prelude imports only the shims found and passes them to `installQuickjsGlobals(getRandomBytes, target, shims)`. Files: `peckboard-plugin-sdk/ts/bin/globals-use.mjs` (new), `bin/build.mjs`, `bin/entry.mjs`, `src/globals.js`, `test/sdk.test.mjs` (20 tests, 4 new: no shim without the prelude passing it, prelude imports exactly the given shims, AST name detection, `globalsUsed` on real bundles with a library use, a `globalThis` use, strings only), `README.md`, `PORTING-GUIDE.md`. Sizes before → after: `diff-viewer` 5,885,425 → 1,840,780 B, `pr-review` 6,613,970 → 2,593,098 B, `project-planner` 10,823,707 → 8,312,668 B; `fixtures/sdk-ts-quickjs.wasm` names `g.URL`, so it keeps the shims (5,663,979 → 5,681,902 B).
- Because the SDK sources feed `peckboard-plugin-runtime/fixtures/SDK-SOURCE-HASH`, the same commit carries `fixtures/sdk-ts.wasm`, `fixtures/sdk-ts-quickjs.wasm` and `SDK-SOURCE-HASH` regenerated with `fixtures/build-sdk-fixtures.sh` (generated artifacts only; no runtime code changed). Runtime tests `--test fixture_hash` (2) and `--test sdk_fixtures` (20, incl. `ts_quickjs_globals_through_global_this`) pass.
- Plugins keep naming `plugin-sdk-v1.0.0-rc.2`; the coordinator publishes the next tag.
- The smoke harness gained an `until` option for `http` / `mcp` steps (`scripts/plugin-smoke.mjs`, commit `4c37b42e`): the interview's agent runs are asynchronous, so a state read is repeated until the expected state arrives.

## Tests

- `npm test`: 82 (69 existing; `test/manifest.test.ts` rewritten for `manifest.json`, `test/ffi.test.ts` now checks that every called host function's capability is requested, `test/fakeHost.ts` on `setHostFunctionsForTesting`; 13 in `test/component.test.ts`: the real `handle` — hook routing, malformed payloads, the page has no external script and inflates mermaid with `DecompressionStream`, the mermaid route inflates to the published `mermaid.min.js` byte for byte, 404, repo list, model picker, start (create + dispatch without `clear_first`), the agent tools refused to other sessions, unknown tool, a denied `list_models` surfacing as 400, a host function outside the manifest).
- `peck-plugin check --repo`: ok. Runtime `load` example: `loaded`.
- Smoke `scripts/plugin-smoke/project-planner.json` against `.tooling/bin/peckboard-1ccd1d7b`: 16 scenario steps green, on SDK rc.2 and on the fixed SDK. Page + core CSP; the mermaid data script; tools listed; mock provider switched on; `.git/HEAD` written with core `write_file`; repo list; model picker; interview started on `mock:mcp` whose kickoff carries the user's topic with an ` ```mcp ` block, so the plugin-created session calls `project_planner_ask` and the slide appears; the agent tool refused to the OAuth client's session; the answer carries an `mcp` block, so the record run calls `project_planner_write_definition` (the definition file is written) and the next state poll dispatches the ask turn with `clear_first` (the interview then fails with "without showing a slide", a branch reached only after the `clear_first` dispatch; a refused `clear_first` would end in "could not be dispatched"); reset; operator drops `models`; model picker DENIED (400); denial audited.
- Browser (headless Chromium via Playwright from `web/node_modules`, scratch server from the smoke binary, real git repository, mock interview with a diagram slide, opened through `/folders/<id>/plugin/project-planner?repo=.`; `.scratch/b3/browser-check.mjs`): the slide renders, the inline script runs, the page loads `mermaid.js`, inflates it, and mermaid renders the diagram as SVG; both responses carry the core CSP; 0 console messages, 0 CSP violations; a probe `fetch("https://example.com/…")` from the page is blocked by `connect-src 'self'`. Screenshot `design/plugin-runtime/screens/project-planner.png`.

## Component

`dist/project-planner.wasm`: 10,823,707 B on SDK rc.2 (what CI builds now), 8,312,668 B with the fixed SDK (QuickJS).

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).
- The commit message of `a95b1cd` says "12.3 MB on SDK rc.2"; the measured size is 10.8 MB.

## Lines Changed

`git -C peck-plugins/project-planner diff --shortstat 0429295 a95b1cd -- . ':!package-lock.json'`: 23 files changed, 972 insertions(+), 642 deletions(-).

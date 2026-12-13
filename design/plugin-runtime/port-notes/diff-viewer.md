# Port Notes: `diff-viewer` (B2)

Base: `PeckBoard/diff-viewer` `c9e7a3e` (0.3.2, Extism js-pdk). Port on `component-port` `a31bf7f`, version 1.0.0, backend QuickJS (default; no engine limitation hit).

## Manifest

| Field                      | Value                                                                                         | Why                                                                                                                                                                                           |
| -------------------------- | --------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities`             | `exec`                                                                                        | `git` in the caller's folder: `rev-parse`, `diff --name-status`, `ls-files --others`, `cat-file -e`, `show` (old permission `process_exec`)                                                   |
|                            | `files-read`                                                                                  | `list_project_files` (repo discovery), `read_file` (`.git/HEAD`, text side), `read_file_base64` (images) (old `project_files_read`)                                                           |
|                            | `files-write`                                                                                 | `write_file`: the editor's Save (old `project_files_write`)                                                                                                                                   |
|                            | `user-authority`                                                                              | serves the four authed endpoints the page calls (old `user_authority`)                                                                                                                        |
| `exec.programs`            | `git`                                                                                         | the only program the code runs; no `exec-network` (the plugin never fetches: it diffs against the local `origin/main` ref), no `exec-home-read`, no `exec-user-env`                           |
| `hooks`                    | `http.request.before`, `http.request.authed`                                                  | page and endpoints; neither needs a capability beyond the declarations                                                                                                                        |
| `routes.public`            | `GET /plugin-api/v1/diff-viewer`                                                              | the page                                                                                                                                                                                      |
| `routes.authed`            | `GET …/repos`, `GET …/files`, `GET …/file`, `POST …/save` under `/api/plugin-ui/diff-viewer/` | see "Deviations"                                                                                                                                                                              |
| `ui.items`                 | `project` and `session` items `diff-viewer` → `/plugin-api/v1/diff-viewer`                    | the old `project_items` / `session_items` (old permission `contribute_sidebar` is now implied by declaring them)                                                                              |
| `ui.connect`, `ui.popups`  | none                                                                                          | the page is one self-contained HTML string with inline script and style (no CDN, no fonts, no images beyond `data:` URLs of the user's own files); data comes through the parent fetch bridge |
| `concurrency`              | 1                                                                                             | today's value (default)                                                                                                                                                                       |
| settings, secrets, network | none                                                                                          | none used                                                                                                                                                                                     |

Consent will show (from `peck-plugin inspect`): `peckboard:plugin/exec` `exec`, `peckboard:plugin/files` all four functions, plus the always-allowed `scope` and `log`. The TypeScript build imports the whole `exec` interface but only `exec` (not `exec-any`), because only the `exec` capability is requested.

## Deviations From 0.3.2 (Release Notes)

- **Authed endpoints moved from `/api/plugin-ui/diff/*` to `/api/plugin-ui/diff-viewer/*`.** Not predicted by the inventory. The web app's fetch bridge (`web/src/utils/pluginUiPath.ts`, since 0.1.54) only forwards paths under `/api/plugin-ui/<plugin id>/`, so 0.3.2's page answered every call with `{"error":"path not allowed"}` inside the app and never listed a repository. The browser check of this card found it; the new prefix fixes it. Only the plugin's own page calls these endpoints.
- `git` now runs in the plugin exec profile: cleared environment, no network, no home directory reads (so `~/.gitconfig` is not read; nothing the plugin runs needs it), writes only to the caller's folder and a private temp directory.
- Default call deadline is 15 s (was 2 s); the comments about the 2 s limit in `src/git.ts` are historical.

## State Audit

No module-level mutable state in the plugin side: `src/git.ts` and `src/http.ts` hold only constants (`BASE`, probe limits, extension tables, `PAGE_PATH`); every request recomputes from host calls. `concurrency` stays 1 (today's value); raising it would be safe, but the rule is to keep it.

## Core Gaps

None blocked the smoke. For C1: `tests/diff_viewer_plugin.rs` (server crate) still calls the old `/api/plugin-ui/diff/*` paths; it must use `/api/plugin-ui/diff-viewer/*` when it loads this component (a port card does not edit core).

## SDK Fixes

None.

## Tests

- `npm test`: 28 (16 existing parsing tests; 12 new in `test/http.test.ts`: the real `handle` over fake host functions — page, 404, skip, repo discovery without `git`, changed files through `git`, both sides of a file, save through `write_file`, a `..` prefix refused before any host call, a denied `write_file` and a denied `exec` surfacing as 400, missing `origin/main`, unknown endpoint).
- `peck-plugin check --repo`: ok. Runtime `load` example: `loaded`. `call` example: `http.request.before` (200 HTML), `http.request.authed` `/repos` (stub host, `{"repos":[]}`).
- Smoke `scripts/plugin-smoke/diff-viewer.json` against `.tooling/bin/peckboard-1ccd1d7b`: 9 steps green (page + CSP; repos; `git` runs; allowed `exec` audited; save; read back; operator narrows the grant; save DENIED; denial audited).
- Browser (headless Chromium 1248 via Playwright, scratch server, real git repository with `origin/main`, project page item): the page lists `hello.ts` (modified), `new.md` (added), `gone.txt` (deleted) and renders the side-by-side diff; CSP header present on `/plugin-api/v1/diff-viewer`; 0 console messages, 0 CSP violations; a probe `fetch("https://example.com/…")` from the page is blocked by `connect-src 'self'`. Screenshot `design/plugin-runtime/screens/diff-viewer.png`.

## Component

`dist/diff-viewer.wasm`: 5,885,425 B (QuickJS).

## Lines Changed

`git diff --shortstat c9e7a3e -- . ':!package-lock.json'`: 17 files, +340 / −213.

## Not Done

- `build-plugin.yml` has not run on GitHub (the coordinator pushes `component-port`).

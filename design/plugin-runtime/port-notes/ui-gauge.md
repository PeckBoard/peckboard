# Port Notes: `ui-gauge`

Card B5. Repository `.wt-plugin-runtime/peck-plugins/ui-gauge`, branch `component-port`, base `012327d` (0.3.0), port commit `5304858`. Version 0.3.0 → 1.0.0. Rust, Rust SDK `plugin-sdk-v1.0.0-rc.2` (git tag; `Cargo.lock` pins `e758d0f4`; local override from `peck-plugins/.cargo/config.toml` only while building here). No SDK fix, no core edit.

## Manifest

`manifest.json` at the repository root, written from the old `manifest()` export (`src/manifest.rs` before the port): tool names, descriptions and input schemas unchanged; tool `title` fields dropped (no manifest field, never read by the server).

| Field          | Value                                                                                                                          | Why                                                                                                                                                                                                               |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities` | `store`                                                                                                                        | The eight collections and the lease (`store_put_if_absent`). Old `data_store`                                                                                                                                     |
|                | `sessions-write`                                                                                                               | `create_session` + `dispatch_capture` (the temp generation session), `set_session_system_prompt` (the UI-taste block). Old `session_write`, `session_dispatch`, `session_prompt_write`                            |
|                | `sessions-read`                                                                                                                | **No import.** Required by `pack` for the payloads of `session.agent.ended` and `session.message.before` (plan "Hook → capability"). Not in the old permissions: **unpredicted by the inventory**                 |
|                | `projects`                                                                                                                     | `list_folders` (folder picker, folder toggles, folder path for `create_session`). Old: no permission (the host function was ungated). **Unpredicted by the inventory** (same as session-control)                  |
|                | `models`                                                                                                                       | `list_models`: the model picker. Old `models_read`                                                                                                                                                                |
|                | `user-authority`                                                                                                               | The nine authed page routes act as the signed-in user (`create_session` takes the folder path on the authed path), and `session.message.before` carries the user scope `caller_scope` reads. Old `user_authority` |
| `hooks`        | `mcp.tool.invoke`, `timer.tick`, `session.agent.ended`, `session.message.before`, `http.request.before`, `http.request.authed` | Unchanged                                                                                                                                                                                                         |
| `mcp_tools`    | `ui_gauge_submit_page`, `ui_gauge_prefs`, `ui_gauge_reference_image`, `ui_gauge_history`                                       | Unchanged. Old `provide_mcp_tools`                                                                                                                                                                                |
| `routes`       | public `GET /plugin-api/v1/ui-gauge`; authed the nine `/api/plugin-ui/ui-gauge/…` routes                                       | Old `http_routes` / `ui_routes`, full paths kept (the plugin matches the full payload `path`)                                                                                                                     |
| `ui.items`     | `{ "kind": "sidebar", "id": "ui-gauge", "label": "UI Gauge", "icon": <svg>, "path": "/plugin-api/v1/ui-gauge" }`               | Old `sidebar_items[0]` plus `kind`. Old `contribute_sidebar`                                                                                                                                                      |
| `ui.connect`   | none                                                                                                                           | The page only talks to its own server (fetch bridge, `/ws/plugin-ui`); `connect-src 'self'` covers both (verified in the browser)                                                                                 |
| `concurrency`  | 4                                                                                                                              | Today's value (see State Audit)                                                                                                                                                                                   |
| limits         | defaults: `memory_mib` 128, `deadline_secs` 15                                                                                 | The old manifest set no call timeout (core default 15 s)                                                                                                                                                          |

`peck-plugin inspect dist/ui-gauge.wasm` (348,655 B, release, `opt-level = "s"`, LTO): `store` (all five), `sessions-write` (`create-session`, `set-session-system-prompt`, `dispatch-capture`), `projects` (`list-folders`), `models` (`list-models`), `scope` (`caller-scope`); WASI from std / `getrandom`: `wasi:io/{poll,error,streams}`, `wasi:clocks/monotonic-clock` (`subscribe-duration`, used by the lease wait below), `wasi:random/random`, `wasi:cli/*` (`@0.2.9`). Exports `setup`, `handle`, `shutdown`.

## State Audit

Module-level mutable state in `src/` (wasm instance memory, one copy per instance of the pool of 4):

| Item                          | Shared across calls?       | Risk with 4 instances                                                                                                                           | Action                                                                                                                                                                 |
| ----------------------------- | -------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `gauge::new_id` `static SEQ`  | Per instance, starts at 1  | Two instances within one clock tick minted the same `page-<clock>-<n>`: the second submit overwrote the first page (its HTML too). Pre-existing | Random suffix from `wasi:random/random` (`host::random_u32`, `getrandom` 0.4): `page-<clock>-<n>-<8 hex>`; still sorts by clock first, so the prune order is unchanged |
| Thread-locals in `host::fake` | Test-only (`#[cfg(test)]`) | None                                                                                                                                            | —                                                                                                                                                                      |

Everything durable is in the store, collections unchanged: `pages`, `page_html`, `feedback`, `shots`, `folder_prefs`, `session_prompt`, `engine` (`clock`, `generation`, `swept_v3`), `locks` (key `store`). Stored shapes unchanged (`Page`, `Feedback`, `{html}`, `{image_base64, mime_type, captured_at}`, `{enabled}`, `{hash, at}`, generation state); only newly minted page ids gain the suffix (ids are opaque keys; old ids keep working).

**Lease** (`gauge::try_with_store_lock`, `locks` / `store`, put-if-absent, TTL 60 s > the 15 s deadline, so a live holder is never stolen; a holder killed at its deadline leaks it for at most 60 s). It now runs on **every target** (the native build used to skip it), so unit tests exercise it; a denied or failed lease call fails the call instead of running unlocked. Holders:

- `ui_gauge_submit_page` (unchanged), `POST generate`, `POST feedback` (unchanged);
- **new:** `POST pages/:id/delete` (a multi-document delete racing a feedback write left orphan feedback documents);
- **new:** `session.agent.ended`. Before, it read the generation state and wrote "ended" without the lease, so an agent end racing the generation's own `ui_gauge_submit_page` could overwrite "done" with "ended" (pre-existing race). Now: unlocked read first (ends of every other session never touch the lease), then `gauge::with_store_lock_waiting` re-reads and writes under the lease. A notification has no caller to tell "busy", so it retries up to 50 times, 100 ms apart (`std::thread::sleep` → `wasi:clocks/monotonic-clock` + `wasi:io/poll`; ≈5 s, inside the 15 s deadline), then reports `{ok: false, error: <busy>}` in an allow verdict.

Not leased (single-document writes, last writer wins, unchanged): `POST shots`, `POST folders`, the engine clock (`timer.tick`), `session_prompt` hash records (per session; recomputed from the same state), the one-time legacy sweep (idempotent). `concurrency` stays 4.

## Deviations (Release Notes)

- Page ids minted from 1.0.0 carry an 8-hex random suffix.
- `POST /api/plugin-ui/ui-gauge/pages/:id/delete` can answer 400 "another ui-gauge update is in flight" while another update holds the lease (same banner as feedback / generate).
- Generated pages render under core's plugin-page CSP: an external image, font or stylesheet in a generated page no longer loads (`img-src 'self' data: blob:`, `font-src 'self' data:`). The generation prompt already demands self-contained pages; inline CSS and `data:` images still work. Screenshot capture (SVG `foreignObject` → `data:` image → canvas) works (verified).
- No `Defer`, `async`, `*_configure` tool, `config.json` read, or shell / file read existed: nothing to change there. `setup` / `shutdown` are the SDK defaults (no-ops, as before).

## Tests

`cargo test` (native): **35**, all green (14 before).

- Kept: every old test (`gauge` 9, `prompt_sync` 2, `tools` 1, `page` 1).
- `src/manifest.rs` (now test-only, reads `manifest.json`), 5: id / version / description (= `Cargo.toml`) / `concurrency` 4; hooks equal the dispatched ones; every called host function is a contract import in the interface of a requested capability, and nothing unused is requested beyond `user-authority` / `sessions-read`; four tools with schemas, each dispatched; 1 public + 9 authed routes and the sidebar item, no `ui.connect` / `popups`.
- `src/gauge.rs`, 4 new: the lease excludes a second holder and is released also after an error (and asks for `locks`/`store`, TTL 60); a denied lease fails instead of running unlocked; the waiting lease gives up busy after `LOCK_WAIT_ATTEMPTS`; ids minted in one tick differ and sort by clock.
- `src/lib.rs`, 13 new (fake host installed as the SDK mock handler): payload parsing; unchanged verdict wire shape; unknown tool / hook; submit stores page + HTML in the old shapes and releases the lease; **a contended lease makes the tool, feedback and delete answer busy without writing**; **a denied store call becomes a `cancel` starting with `denied:` and a 400 on the state route**; denied `list_models` degrades the pickers to empty; generate → submit from the generation session → "done", and a later agent end changes nothing; an agent end of the generation session marks it "ended" (other sessions take no lease); an agent end waiting on a held lease reports busy; `timer.tick` sets the clock and sweeps once; `session.message.before` attaches, keeps (no second write) and removes the taste block; page routes.

## Build and Check

`.wt-plugin-runtime/.scratch/b5/verify.sh` (not committed): `cargo fmt --check`; `cargo clippy --all-targets -- -D warnings` and `cargo clippy --release --target wasm32-wasip2 -- -D warnings` (clean); `cargo test` (35); `cargo build --release --target wasm32-wasip2`; `peck-plugin pack` → `dist/ui-gauge.wasm` (348,655 B, SHA-256 `d670420f8796f8679530ed6264e7bc1485ed9e9297a0632cb095a1a04a601890`); `peck-plugin check --repo` → `ok: ui-gauge 1.0.0`; runtime `load` example → `loaded`; tag lockfile restored. `.scratch/b5/call.sh`: the `call` example delivers all six hooks, the four tools and three routes (stub host; `submit_page` answers busy there because the stub's `store_put_if_absent` returns `{"stub":true}`, as A3 noted).

## Smoke

`scripts/plugin-smoke/ui-gauge.json`, 28 steps, **green** against `.tooling/bin/peckboard-1ccd1d7b`: page with core CSP; tools listed; history (store); pickers (`projects`, `models`); generate on `mock:mcp` (`sessions-write`: `create_session`, `dispatch_capture`; leased) whose brief carries an mcp block, so the plugin-created session calls `ui_gauge_submit_page` and the generation turns "done"; page HTML route; feedback (leased); screenshot store + route; reference image and prefs tools; history with feedback; folder toggle; a chat message fires `session.message.before` and the UI-taste block lands on the chat (`set_session_system_prompt`; `GET /api/sessions/<id>` `system_prompt`); leased delete; a second generation without a block ends without submitting → `session.agent.ended` marks it "ended"; **lease contended**: a `parallel` burst of four overlapping `ui_gauge_submit_page` calls, repeated until one burst has ≥ 1 winner and ≥ 1 "in flight" loser, then the stored pages equal the successful calls; operator drops `sessions-write` → generate **DENIED** (`create_session`), audited; the lease is free again afterwards.

Harness change (committed with the scenario): `scripts/plugin-smoke.mjs` gains a `parallel` step (`calls`, `repeat`, `ok`, `error`, `min_ok`, `min_error`; actual `{bursts, ok, error, last}`) and a `$length` matcher (number or `"${VAR}"`). The other scenarios do not use either.

No smoke step was blocked by a core gap.

## Browser Check

`.scratch/b5/browser-check.mjs` (not committed): smoke binary on `.scratch/b5/run/…/data` (random port, `PECKBOARD_NO_RESUME=1`, killed by PID), install + grant from a local registry, one page seeded through the real generate flow (`mock:mcp`), two feedback entries, folder toggle on; headless Chromium (Playwright from `web/node_modules`) opens `/plugin-page/ui-gauge/ui-gauge`, opens the review (pins on the sanitized shadow-root render), clicks ★ on the metric cards (client-side capture → `POST shots` through the fetch bridge; state then shows `starred: true, has_shot: true`). Core CSP header present on `/plugin-api/v1/ui-gauge`; the page's `/ws/plugin-ui` WebSocket connected; **0 console messages, 0 CSP violations**; a probe `fetch("https://example.com/…")` from the page is blocked by `connect-src 'self'`. Screenshot: `design/plugin-runtime/screens/ui-gauge.png`.

## Not Done Here

- CI of `component-port`: `release.yml` calls `build-plugin.yml@plugin-sdk-v1.0.0-rc.2`; no SDK fix, so the published tool should accept it once the coordinator pushes.
- Core e2e `web/e2e/tests/ui-gauge.spec.ts` (inventory §3) still stages the old plugin; C1.
- Records are still stamped from the last `timer.tick` (`1970-01-01T00:00:00Z` before the first tick, as before); `wasi:clocks/wall-clock` could replace that later, not in scope.

## Lines Changed

`git diff --shortstat 012327d 5304858`: 12 files, +1249 / −531; without `Cargo.lock` 11 files, +1063 / −323. `manifest.json` new; `src/manifest.rs` now tests over it; `src/host.rs` Extism FFI → SDK calls + fake host; `src/lib.rs` entry, `on_agent_ended` under the lease, 13 tests; `src/gauge.rs` lease on every target, waiting lease, id suffix, 4 tests; `src/page.rs` delete under the lease. Build files: `Cargo.toml`, `build.sh`, `release.yml` (new; `.gitignore` no longer ignores `.github/`, now ignores `/dist`), `README.md`. Unchanged: `src/tools.rs`, `src/prompt_sync.rs`.

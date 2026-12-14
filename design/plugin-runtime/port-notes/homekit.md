# Port Notes: `homekit` (B7)

Repository `peck-plugins/homekit`, branch `component-port`, commit `0b4ec86` (base `39d94e3`, "stability: experimental"). Version 0.2.0 → **1.0.0**. TypeScript, QuickJS backend (no switch). SDK tag `plugin-sdk-v1.0.0-rc.2` (`package.json`, `package-lock.json`, `release.yml` twice). No SDK fix, no core edit.

## Manifest

| Field            | Value                                                                              | Reason                                                                                                                                                                                                       |
| ---------------- | ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `http`           | `origin_settings: ["bridge_url"]`, `hosts: ["127.0.0.1:7782"]`, `loopback: true`   | The homekit-bridge JSON API. The host pattern is the setting's default: core's guard reads only the stored setting, not the manifest default (same as github-bridge), so a fresh install needs it. No `lan`. |
| `settings`       | `bridge_url`, `bridge_token`                                                       | Ids unchanged; kinds `url`, `string` (secret).                                                                                                                                                               |
| `secrets`        | `bridge_token`                                                                     | Sent as `Authorization: Bearer`. An ungranted secret reads as unset and the token file is used instead.                                                                                                      |
| `paths`          | `~/.config/homekit-bridge` (read)                                                  | The token file homekit-bridge's install writes. Replaces `sh -c 'head -c 4096 …/token'` through `exec_any`.                                                                                                  |
| `user-authority` | —                                                                                  | The authenticated page API (`http.request.authed`).                                                                                                                                                          |
| Hooks            | `mcp.tool.invoke`, `http.request.before`, `http.request.authed`                    | 13 tools, the public page `GET /plugin-api/v1/homekit`, 17 authed routes (`/api/plugin-ui/homekit/…`, generated from the route table; `test/manifest.test.ts` fails on drift).                               |
| Limits           | `concurrency` 4, `deadline_secs` 120, memory 128 MiB (default)                     | As 0.2.0 (`concurrency` 4, `call_timeout_secs` 120).                                                                                                                                                         |
| UI               | sidebar item `homekit` → `/plugin-api/v1/homekit`; no `ui.connect`, no `ui.popups` | The page only talks to `/api/plugin-ui/homekit/*` through the parent's fetch bridge.                                                                                                                         |

Not requested any more: `store` (only the install job used it), `exec.any`, `exec-network`. No broad grant remains.

## Deviations (Release Notes)

1. **The plugin no longer installs homekit-bridge.** 0.2.0 started a detached `nohup sh -c …` job that downloaded Node.js and the bridge, wrote `~/.local/lib/homekit-bridge`, `~/.local/bin/homekit-bridge`, `~/.config/homekit-bridge/token` and a systemd user unit, and ran `systemctl --user` / `loginctl`. Under the component runtime that cannot work, and would defeat the confinement if forced:
   - every program's process group is `SIGKILL`ed when the exec call returns (`src/plugin/api/plugin_exec.rs`, `group.kill()` after `child.wait()`; `setsid` / `setpgid` are refused by the seccomp filter), so a detached installer dies at once;
   - a granted write prefix that does not exist yet gives no Landlock rule (`src/sandbox/plugin_exec.rs` `plan_rules_on_path`: roots whose `canonicalize` fails are dropped), and `write-path` fails on a missing prefix (`src/plugin/api/paths.rs` `locate`), so `~/.local/lib/homekit-bridge` could not be created on a fresh machine;
   - the directories on the server's `PATH` are carved read-only (`~/.local/bin` is on it on many machines);
   - a systemd user unit written by the plugin would run outside the sandbox on the next restart.
     The page now shows "homekit-bridge isn't running" with **Install with App Manager** (App Manager's catalog app `homekit-bridge`, the recipe 0.2.0 mirrored) and **Retry**; an outdated bridge shows **Update with App Manager**. Tools append the same hint when the bridge is unreachable.
2. The token file is read as `~/.config/homekit-bridge/token`; a custom `XDG_CONFIG_HOME` now needs the `bridge_token` setting.
3. A bridge on another machine of the LAN needs `lan`, which is not requested (0.2.0 could reach any URL). A loopback bridge on another port works through the origin setting.
4. A request the grant refuses comes back as `{error: "Peckboard refused the request to …", code: "network_denied"}` (HTTP 403 on the page API) and the setup banner says "Peckboard does not allow this bridge address", instead of "isn't reachable".
5. **Stability badge**: the component manifest schema has no `stability` field (`#[serde(deny_unknown_fields)]` in `peckboard-plugin-sdk/manifest`), and core reports every installed component as `Stable` (`src/plugin/manager.rs`, `stability: PluginStability::Stable`). `stability: experimental` therefore lives in the registry-v2 entry (C3 must keep it: `src/plugin/registry.rs` reads `stability`) and the README. Core gap, below.

## State Audit

| Module state                           | Kind                                           | With 4 instances                                                                                               |
| -------------------------------------- | ---------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| `config.ts` `tokenFile`                | per-instance cache of the token file, TTL 30 s | Read-only cache; each instance re-reads within 30 s; Retry clears it on the instance that serves it. Harmless. |
| `tools.ts` `TOOLS`, `http.ts` `ROUTES` | constant tables built at module load           | Immutable.                                                                                                     |

The only lease of 0.2.0 (`setup_locks/bridge`, `store_put_if_absent` around the install launch) went with the install; no shared mutable state remains, so `concurrency` 4 needs no lease. Collections `setup_jobs` / `setup_locks` are no longer read or written (old rows stay untouched).

## Tests

`npm test`: 41 (hap 12, hue 10, tools 6, setup 6, manifest 3, component 6 new). `test/component.test.ts` runs the real `handle` against `setHostFunctionsForTesting` fakes: token setting, an ungranted secret falling back to `read_path`, a refused `http_request` (denied call), setup states (rejected token, missing bridge → App Manager, refused address), the page, an unknown tool. Removed: `test/install.test.ts` (ran the install script), `test/hostfns.test.ts` (Extism `index.d.ts` cross-check).

## Build and Checks

- `npm run build` → `dist/homekit.wasm` **6,362,307 B** on rc.2; **2,346,186 B** with the branch SDK (`e83b6a50` bundles the `URL` shim only when named; measured with the local override, lockfile restored). `peck-plugin check --repo` ok; runtime `load` → `loaded`; `call` delivers `http.request.authed` (`GET setup`), `mcp.tool.invoke` (`homekit_list`), `http.request.before` (page).
- Smoke `scripts/plugin-smoke/homekit.json` + fixture `scripts/plugin-smoke/fixtures/homekit-bridge.mjs` against `.tooling/bin/peckboard-1ccd1d7b`: **ok, 15 steps** (settings + secrets + http through the `bridge_url` origin, the fixture saw the secret token; `homekit_set`; `homekit_discover`; public page with core CSP; authed `GET devices` / `GET setup`; token setting cleared → `POST setup/retry` reads the token file through `paths`, fixture saw the file token, audit shows the allowed path read; grant narrowed to `127.0.0.1:7782` only → **DENIED** `homekit_list` (`network_denied`) and its audit entry). The fixture points the harness's `HOME` (inherited by the server) at a scratch home holding a fake token file, so no real token is read.
- Browser (headless Chromium, `.scratch/b7/browser-check.mjs homekit`, scratch server from the smoke binary, fake bridge): page renders the device card ("Desk lamp", power, brightness), its script runs, **0 console messages, 0 CSP violations**, outside `fetch` blocked by `connect-src 'self'`. Screenshot `design/plugin-runtime/screens/homekit.png`.

## Only Tested Against Fixtures (for the Test Machine)

- A real homekit-bridge (install through App Manager, its token file, `/health` version checks).
- HomeKit pairing (`homekit_pair`, setup code, pair-setup takes up to ~90 s within the 120 s deadline), unpair, identify, characteristic writes on real accessories, mDNS discovery.
- Philips Hue: bridge discovery, link button flow, rooms, scenes.
- The page's App Manager link (opens App Manager with app `homekit-bridge`).

## Core Gaps (for C1)

1. No `stability` in the component manifest; installed components always report `Stable`. Needs a manifest field (SDK) read by core, or the registry entry's value carried to installed rows.

## Lines Changed

`git diff --shortstat 39d94e3 HEAD -- . ':!package-lock.json'`: 24 files changed, 735 insertions(+), 980 deletions(-).

## B8: State Audit Check (No Plugin Change)

The manifest review's nit (`experiments/manifest-review.md`, "the port notes miss one read cache, `src/config.ts:53` `tokenFile`") was checked: the row above (State Audit, `config.ts` `tokenFile`) has been there since B7 (`8619031a`). `git -C peck-plugins/homekit grep -n -E '^(let|var) ' -- src` lists only `src/config.ts:53`, so the audit is complete. No plugin change, no version bump.

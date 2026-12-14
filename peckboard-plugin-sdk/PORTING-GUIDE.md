# Porting a 0.x Plugin to the Component SDK

Written from the pilot port of `notifier` (card A2b, `design/plugin-runtime/port-notes/notifier.md`). Every Phase B card follows the checklist at the end; anything a port does differently goes into `design/plugin-runtime/port-notes/<id>.md`.

## What Was Mechanical

| 0.x plugin                                                                                    | Component plugin                                                                                                                                                                                                                                                  |
| --------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `export function manifest()` building JSON in `src/manifest.ts`                               | Static `manifest.json` at the repository root (schema: `manifest/manifest.schema.json`); `peck-plugin pack` embeds it. Delete `src/manifest.ts`                                                                                                                   |
| `init()` writing `{ok: true}`                                                                 | Optional `export function setup(): void`; drop it when it did nothing. `setup` no longer receives `config.json` values                                                                                                                                            |
| `handle()` reading `{hook, payload}` from `Host.inputString()`, writing `Host.outputString()` | `export function handle(hook: string, payload: string): unknown`: parse `payload`, return the verdict object (or a string). Throwing fails the call with the message                                                                                              |
| `shutdown()`                                                                                  | Optional `export function shutdown(): void`                                                                                                                                                                                                                       |
| `src/host.ts` (`Host.getFunctions()`, `Memory`, `{error}` unwrapping)                         | Delete it. `import { hostCall, getSetting, httpRequest, log, Verdict } from "peckboard-plugin-sdk"`; `hostCall` keeps the old names (`peckboard_store_put` or `store_put`) and JSON shapes, and throws `HostError` on a denial, a failure or an `{"error"}` reply |
| `JSON.stringify({ verdict: "skip" })`                                                         | `Verdict.skip()` / `Verdict.allow(payload)` / `Verdict.cancel(reason, data)`                                                                                                                                                                                      |
| `console.error(…)`                                                                            | Works (SDK shim → Peckboard log); `log("error", …)` states the level                                                                                                                                                                                              |
| `esbuild.js`, `build.sh`, the 0.x JS compiler, `src/index.d.ts`, the 0.x JS PDK, `esbuild`    | Delete. `package.json`: `"type": "module"`, `"build": "peck-plugin-build"`, dependency on the SDK tarball of the tag; `tsconfig.json` drops the 0.x PDK `types` entry                                                                                             |
| `permissions: ["http_request", …]`                                                            | `capabilities` from the plan's "Capability → imports" table (`http_request` → `http`, `get_plugin_setting` → `settings`, store functions → `store`, …)                                                                                                            |
| Settings `key`, `title`                                                                       | `id`, `label`; ids unchanged. `type`, `description`, `default`, `secret`, `placeholder` carry over                                                                                                                                                                |
| Pure modules and their vitest tests                                                           | Unchanged                                                                                                                                                                                                                                                         |

For notifier this was most of the diff: 5 files deleted, entry and dispatch rewritten in a few lines each, formatting and filtering code untouched.

## What Was Not Mechanical

- **Hook capabilities.** Each hook needs the capability its payload exposes (plan "Hook → capability", enforced by `pack`). A notification-only plugin therefore requests `cards`, `sessions-read`, `questions` or `projects`. When the plugin never calls that capability's host functions, also list it under `hooks_only` (`"hooks_only": ["cards"]`): the component may import none of its functions and the guard refuses every call (`README.md`, "Capabilities Used Only for Hook Payloads").
- **Host functions the TypeScript build imports.** `peck-plugin-build` imports only the host functions the bundled code names as a string literal (`hostCall("store_put", …)`, SDK helpers such as `getSetting` included), not every function of each requested capability. A name built at run time (`hostCall("store_" + op, …)`) needs `"peckPlugin": { "imports": ["store_put", …] }` in `package.json`, or the call throws `HostError` (`host function '…' is not imported by this component`). A literal naming a function the manifest does not request, or marks `hooks_only`, fails the build (`src code references host function 'create_card' (capability 'cards'), which the manifest does not request`); `peck-plugin-build --list-imports` shows the set without building.
- **Network.** Replace "any URL" with the narrowest request: fixed `hosts` for fixed services, `origin_settings` for a user-configured URL, `origin_list_settings` for a list of them the operator types (a `string_list` setting of URLs, or a `key_value_list` whose values are URLs: printers, servers; use it instead of `*`), `lan` / `loopback` only where the old plugin's documented use needs them (self-hosted service on the LAN or the same machine). Host patterns are checked before addresses, so `lan` / `loopback` only open the granted hosts and origins. Constraints from the manifest rules: **an origin setting cannot be secret** (notifier's Discord URL is secret, so Discord became the fixed hosts `discord.com`, `discordapp.com`) and cannot be `plugin_writable`; the same holds for list settings. Consent leaves `*` unticked by default (A10), so a plugin asking for it usually runs without it.
- **Programs.** Consent leaves `exec.any`, `exec-home-read` and `exec-network` unticked by default (A10): ask for them only when nothing narrower works.
  - A program that needs `HOME` to be the real home directory (an app wrapper writing `$HOME/...`) gets `exec-real-home`; it reads only what `paths` grants (`~/.local/share/<app>`), unlike `exec-home-read`.
  - When only some programs need the network, name them: `"exec": {"programs": ["curl", "orca-slicer"], "network_programs": ["curl"]}` (C1). Only `curl` can connect; the others run with the network closed, and consent shows "Programs that may connect: curl" ticked instead of the broad `exec-network` warning.
  - Run a program somewhere other than the caller's folder with `"cwd": "<dir>"` inside a granted `paths` prefix (read-only or read-write as granted; `/` and the home directory are refused).
  - A global page or tool that runs programs in a folder the user picks (any Peckboard folder) requests `exec-folders` and passes `"folder_id": "<id>"` (not with `cwd`): the folder becomes the working directory and is readable, not writable. This replaces a `paths` read of `~` or `exec-home-read` for that purpose (release-testing 1.0.2).
  - Pass a credential as an in-memory file instead of in argv or the environment: `"files": {"cfg": "header = \"X-Api-Key: …\""}` and `"args": ["-K", "{{file:cfg}}"]` (curl). The file is 0600 in the call's temp directory and removed with it; the audit log records only the program, the argument count and the file names.
  - A reply's `not_granted` names `exec-*` refinements the operator left out, so a program failing for lack of one can say so.
- **Secrets.** List every `secret: true` setting the code reads under `secrets` and request `secrets`. Secret settings and origin settings are written only through the admin settings API: a `*_configure` tool that wrote them now returns "configure this in Settings".
- **Grants may be narrower than the request.** The operator can drop `secrets`, `lan`, a host. Reads of optional settings should catch `HostError`, log, and continue (notifier: an ungranted secret reads as unset, the other channels still deliver) instead of failing the whole call.
- **Setting kinds.** The vocabulary is `string`, `text`, `number`, `boolean`, `url`, `select` (needs `options`), `string_list`, `key_value_list` (A10; `{key, value}` pairs, keys limited to header-name characters). Map `integer` → `number`, `enum` → `select`. `model` has no kind yet: add it to `manifest/src/manifest.rs` (`SETTING_KINDS`, test, `PECK_UPDATE_SCHEMA=1` + prettier for the schema) as an SDK fix, the way A2b added `string_list` and `placeholder`.
- **Synchronous only.** Exports and host calls are synchronous. Remove `async` / `await`; an export returning a `Promise` fails (`returned a Promise; plugin exports must be synchronous`). Replace `Defer` with direct calls.
- **Big embedded strings cost about four times their length** in the snapshot (module source, the string, parser buffers). Ship a large page asset compressed and inflate it on first request (`project-planner` serves mermaid that way: 21.6 MB → about 8 MB).
- **Top-level code runs at build time** (snapshot). No host calls, no `crypto.*`, no random values at module top level; do them in `setup` or `handle`.
- **QuickJS gaps** (default backend): no `structuredClone`, `crypto.subtle`, `fetch` / `Headers` / `Blob`, `setTimeout`, `Intl`. `console`, `crypto.getRandomValues`, `crypto.randomUUID`, per-instance `Math.random`, and `TextEncoder` / `TextDecoder` exist; `URL` / `URLSearchParams` exist when the plugin names them (the build includes the 4 MB shim only then). A plugin needing a missing API imports a polyfill or switches to StarlingMonkey (`"peckPlugin": { "backend": "starlingmonkey" }` in `package.json`, and `backend: starlingmonkey` in `release.yml`); **record a backend switch in `port-notes/<id>.md`**.
- **State.** Module-level `let` / mutable objects live per instance, and each instance of the pool has its own. List them in the port notes; keep `concurrency` at today's value until shared state is in the store with leases.
- **Tests that touched the host.** Old tests usually skipped host paths. `setHostFunctionsForTesting({ get_plugin_setting, http_request, log, … })` lets vitest run the real dispatch with fake host functions (record calls, throw `denied: …` strings to simulate a narrower grant). notifier gained 13 such tests.
- **SDK gaps block CI until the next tag.** A fix in `peckboard-plugin-sdk/` is committed on `feat/plugin-runtime`; the plugin keeps naming the published tag, so its CI build (tool from that tag) stays red until the coordinator publishes the next tag and bumps the plugin. Note it in the handoff.

## Commands

Environment for every cargo command (see the plan's disk rules):

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
cargo build --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml          # peck-plugin from the branch (includes unpublished SDK fixes)
```

TypeScript plugin `<id>`:

```sh
env -C .wt-plugin-runtime/peck-plugins/<id> npm install          # first time: rewrites package-lock.json for the SDK tarball
env -C .wt-plugin-runtime/peck-plugins/<id> npm ci               # afterwards
env -C .wt-plugin-runtime/peck-plugins/<id> npm install --no-save /home/infra/peckboard/.wt-plugin-runtime/peckboard-plugin-sdk/ts   # only if the npm package changed on the branch
env -C .wt-plugin-runtime/peck-plugins/<id> npm test
env -C .wt-plugin-runtime/peck-plugins/<id> PECK_PLUGIN=$CARGO_TARGET_DIR/debug/peck-plugin npm run build   # -> dist/<id>.wasm
$CARGO_TARGET_DIR/debug/peck-plugin check --repo .wt-plugin-runtime/peck-plugins/<id> .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm
$CARGO_TARGET_DIR/debug/peck-plugin inspect .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm      # capabilities and imports as consent will see them
cargo run --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load -- .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm   # prints "loaded"
$CARGO_TARGET_DIR/debug/examples/call .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm <hook> '<payload-json>'   # one hook, one or more payloads, stub host
```

Rust plugin `<id>`: build from inside the plugin directory so the local override in `peck-plugins/.cargo/config.toml` applies: `env -C .wt-plugin-runtime/peck-plugins/<id> cargo build --release --target wasm32-wasip2`, then `peck-plugin pack <target>/wasm32-wasip2/release/<crate>.wasm manifest.json -o dist/<id>.wasm` (see `README.md`). `#[plugin_fn]` exports become `impl Plugin for X` + `export_plugin!(X)`; `#[host_fn]` declarations become `peckboard_plugin_sdk::host::<name>`; tests use `host::mock::set`; randomness via `getrandom`.

Before committing a plugin: `git -C <plugin> checkout -- <lockfile>` if a lockfile changed only because of the local override; run prettier on changed Markdown / JSON / TypeScript.

**The SDK tarball's integrity in `package-lock.json` must match the tag.** The tarball changes with every SDK tag, and `npm install --package-lock-only` does not refresh the hash, so a stale `integrity` makes CI's `npm ci` fail with `EINTEGRITY`. Whenever the tag changes, set `packages["node_modules/peckboard-plugin-sdk"]` to `resolved` = the tag's tarball URL and `integrity` = `sha512-` + the base64 of the tarball's SHA-512 (`curl -sL <url> | openssl dgst -sha512 -binary | base64 -w0`). After any `npm install --no-save` of the local SDK, restore the lockfile and check that entry; `rm -rf node_modules && npm ci` in the plugin directory must succeed before you commit.

## `release.yml`

```yaml
name: Release
on:
  push:
    branches: [component-port]
    tags: ["v*"]
  workflow_dispatch:
permissions:
  contents: write # only the release job uses it, on a tag
jobs:
  build:
    uses: PeckBoard/peckboard/.github/workflows/build-plugin.yml@<commit> # plugin-sdk-v1.0.0-rc.N
    with:
      sdk-tag: plugin-sdk-v1.0.0-rc.N
      sdk-commit: <commit> # the full SHA the tag points at
      language: typescript # or rust
      # backend: starlingmonkey   # only after a recorded backend switch
```

The same tag appears in `release.yml` (twice), `package.json` (tarball URL) or `Cargo.toml` (`tag = …`), and the lockfile; the commit the tag points at appears twice in `release.yml`. The workflow checks the dependency and fails when the tag no longer points at that commit. A release tag must be `v<manifest version>`.

## Checklist for Every Port

1. Read the plugin's row in `design/plugin-runtime/inventory.md` §3.2-3.5 (hooks, host functions, settings, hosts) and its source. Create `design/plugin-runtime/port-notes/<id>.md`.
2. **SDK swap**: dependency on the published SDK tag (`package.json` tarball URL or `Cargo.toml` git tag); delete the 0.x toolchain files; regenerate and commit the lockfile (`package-lock.json` / `Cargo.lock`); `.gitignore` gains `.peck-build/` (TypeScript).
3. **Manifest**: `manifest.json` with the same `id`, the major version bumped (also in `package.json` / `Cargo.toml`), the five exports mapped, and the **narrowest capabilities** the inventory justifies: one per host-function group, one per hook payload, `secrets` listing every secret read, `network` hosts / origin settings / `lan` / `loopback`, `exec` programs, `paths` prefixes, `ssh` hosts, MCP tools, routes, UI declarations, schedules. Settings ids unchanged; kinds mapped. `pack` refuses anything inconsistent.
4. **State audit**: list module-level mutable state in the port notes; keep `concurrency` at today's value; raise it only after the state moved to the store with leases.
5. **Behaviour**: replace `Defer` with direct calls; remove `async`; `*_configure` tools writing origin or secret settings return "configure this in Settings"; `setup` no longer reads `config.json`; replace shell reads of token files and storage directories with the path functions where possible (a program under the home directory is granted through `paths`, not `exec-home-read`); optional reads tolerate a narrower grant. Store collections unchanged.
6. **Backend**: QuickJS unless a missing Web API forces StarlingMonkey; record the switch and why.
7. **Tests**: existing unit tests green; add tests for the host-facing paths with `setHostFunctionsForTesting` / `host::mock::set`, including one denied call.
8. **Build and check**: `npm run build` / `cargo build` + `pack`; `peck-plugin check --repo <plugin dir> dist/<id>.wasm` ok, and its `imports:` line lists only functions the code calls (a capability requested for a hook payload with none of its functions listed belongs in `hooks_only`); runtime `load` example prints `loaded`; `call` example delivers each hook (and MCP tool) once.
9. **`release.yml`** calls the reusable `build-plugin.yml` pinned by the commit of the SDK tag, with `sdk-tag` and `sdk-commit` (template above).
10. **`smoke.json`** with at least one tool or route per capability (format from A7's smoke harness); smoke steps blocked by a core gap go into the port notes with the failing call.
11. **Pass and scope**: everything above green against the A7 binary, except smoke steps blocked by a core gap (each written to the port notes with the failing call; C1 fixes and re-runs exactly those). A port card never edits core (the server crate); a core gap is recorded in the port notes.
12. **Port notes**: manifest table with a reason per capability, deviations from old behaviour (release notes), state audit, SDK fixes, tests, what is not done, lines changed (`git -C <plugin> diff --shortstat <base>`).
13. Commit on `component-port` in the plugin repository by path; never push.

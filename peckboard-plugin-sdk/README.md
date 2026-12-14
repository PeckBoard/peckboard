# Peckboard Plugin SDK

A Peckboard plugin is a WebAssembly component of the world `peckboard:plugin@1.0.0` with its manifest in the custom section `peckboard-manifest`. This directory holds everything needed to build one:

| Path        | What                                                                                                   |
| ----------- | ------------------------------------------------------------------------------------------------------ |
| `wit/`      | The contract (`plugin.wit`): exports `setup`, `handle`, `shutdown`; one interface per capability group |
| `manifest/` | Crate `peckboard-plugin-manifest`: manifest types, validation, capability and import rules             |
| `rust/`     | Crate `peckboard-plugin-sdk`: Rust guest SDK                                                           |
| `ts/`       | npm package `peckboard-plugin-sdk`: TypeScript guest SDK and the `peck-plugin-build` script            |
| `tool/`     | Crate `peckboard-plugin-tool`, binary `peck-plugin`: `pack`, `inspect`, `check`, `wit`, `imports`      |

Every import is `func(input: string) -> result<string, string>` with the JSON shapes of the 0.x `peckboard_*` host functions. A component may import only the functions whose capability its manifest requests, and none of a capability the manifest marks `hooks_only`; `peck-plugin check` refuses anything else, and so does Peckboard at install.

## Capabilities Used Only for Hook Payloads

A hook needs the capability its payload exposes (`card.step.after` needs `cards`). A plugin that only receives such payloads, and never calls the capability's host functions, lists it under `hooks_only` as well:

```json
{
  "capabilities": ["cards", "http"],
  "hooks_only": ["cards"],
  "hooks": ["card.step.after"]
}
```

Each `hooks_only` entry must be in `capabilities` and needed by a subscribed hook. The component may then import none of its functions (`create-card`, `update-card`, …): `pack` and `check` refuse one, `peck-plugin wit` leaves them out of the world, and the guard refuses every call.

## Network Origins From a List Setting

Besides host patterns and `origin_settings` (one URL setting each), a manifest may name settings whose value is a list of origins the operator types, for example printer addresses:

```json
{
  "capabilities": ["settings", "http"],
  "settings": [
    { "id": "printers", "type": "string_list", "label": "Printer addresses" }
  ],
  "network": { "origin_list_settings": ["printers"], "lan": true }
}
```

The setting is a `string_list` (each entry a URL) or a `key_value_list` (each value a URL; the Settings form then validates the values as http(s) URLs). The rules are those of `origin_settings`: the plugin cannot write the setting (refused and audited; the operator writes it in Settings, and that write is audited), every entry is checked after DNS resolution, and loopback or LAN entries still need `loopback` / `lan`. Entries that are not http(s) origins are ignored.

## Programs

`exec` (named programs) and `exec.any` take `{command, args?, env?, timeout_secs?, cwd?, folder_id?, files?}`:

- **`cwd`**: run in a directory inside a granted `paths` prefix (read-only or read-write as granted) instead of the caller's folder. Outside every granted prefix the call is refused; `/`, the home directory and its ancestors are refused even when a grant covers them.
- **`folder_id`**: run in a Peckboard folder (by id) that the call names, for example the folder a user picked on a global page. Needs capability `exec-folders`; the folder is the working directory and readable, not writable (the caller's own folder keeps its rules). Not together with `cwd`; `/`, the home directory and its ancestors are refused.
- **`files`**: small in-memory files by name (`"name": "text"` or `"name": {"base64": "…"}`, at most 16 of 64 KiB, names `[A-Za-z0-9._-]`). Each is written 0600 into the call's private temp directory and removed with it; `{{file:NAME}}` anywhere in an argument becomes its path. Use it for credentials (`curl -K {{file:cfg}}`): argv is readable in `/proc/<pid>/cmdline`, the file is not, and the audit log records only the program name, the argument count and the file names.
- **`HOME`** is the call's temp directory unless the grant has `exec-real-home` (the real home directory; reads stay limited to system locations, the caller's folder and granted `paths`, so grant `~/.local/share/<app>` to let a program read its data) or `exec-home-read` (the real home directory, readable as a whole except `~/.ssh` and other credential stores).
- **Network**: with `exec-network` every program may connect, unless the manifest lists `exec.network_programs` (each also in `exec.programs`): then only those programs, as far as the grant keeps them, may connect, and every other program runs with the network closed. Name the one program that needs it (`"network_programs": ["curl"]`).
- The reply's `not_granted` lists requested `exec-*` refinements the operator did not grant (`"not granted: exec-network (programs cannot open network connections)"`).

Consent leaves broad requests unticked by default: host `*` or a host pattern covering a whole top-level domain or public suffix (`*.com`, `*.co.uk`), `lan`, `exec.any`, `exec-home-read`, `exec-network` without `network_programs`, a `paths` prefix at or above the home directory, the same SSH host patterns and "allow unsandboxed". A call that needs one of them fails with a message naming it. An update that adds any item to the previous version's request (parameters, routes, hooks, schedules, page origins and higher limits included) waits for the operator; see `docs/plugin-authors.md`.
Porting a 0.x plugin: `PORTING-GUIDE.md`.

## The Tool

```sh
cargo install --git https://github.com/PeckBoard/peckboard --tag plugin-sdk-v1.0.0-rc.N peckboard-plugin-tool
peck-plugin pack <component.wasm> manifest.json -o dist/<id>.wasm   # embed the manifest, then check
peck-plugin check dist/<id>.wasm [--repo .]                         # static checks; --repo: no local SDK dependency
peck-plugin inspect dist/<id>.wasm [--json]                         # manifest, imports, exports, size, SHA-256
peck-plugin wit manifest.json -o <dir> [--functions <names>]        # contract narrowed to the manifest (or to the named functions), plus wasi:random/random (used by the TS build)
peck-plugin imports manifest.json                                   # every contract function as JSON, with its status under the manifest (used by the TS build)
```

On success `check` prints `ok: <id> <version> (<file>)` and a second line with the contract functions the component imports, as consent will see them, e.g. `imports: store#store-put, store#store-get, log#log` (`imports: none` when there are none). `inspect` lists the same per interface, and the manifest's `hooks_only` when it has one.

`wit --functions` takes a comma-separated list of legacy names (`store_put`; the `peckboard_` prefix is accepted) or `interface#function` names. The world and `imports.json` then hold only those functions; an unknown name, or a function whose capability the manifest does not request or marks `hooks_only`, is an error naming the function and its capability. Without `--functions` the world holds every function of the requested capabilities except `hooks_only` ones.

`check` does not run the component. To instantiate it and run `setup` against a stub host: `cargo run --manifest-path peckboard-plugin-runtime/Cargo.toml --example load -- dist/<id>.wasm`. To deliver hook payloads to it as well: `--example call -- dist/<id>.wasm <hook> '<payload-json>'…`.

## Rust Plugins

`Cargo.toml`:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
peckboard-plugin-sdk = { git = "https://github.com/PeckBoard/peckboard", tag = "plugin-sdk-v1.0.0-rc.N" }
serde_json = "1"
```

`src/lib.rs`:

```rust
use peckboard_plugin_sdk::{Plugin, Verdict, export_plugin, host};
use serde_json::json;

struct Notes;

impl Plugin for Notes {
    fn handle(hook: String, payload: String) -> Result<String, String> {
        host::store_put(&json!({ "collection": "state", "key": "last-hook", "data": hook }))?;
        Ok(Verdict::skip().to_json())
    }
}

export_plugin!(Notes);
```

Build: `cargo build --release --target wasm32-wasip2`, then `peck-plugin pack target/wasm32-wasip2/release/<crate>.wasm manifest.json -o dist/<id>.wasm`.

`host::<name>` exists for every contract import, named after today's host function without `peckboard_` (`host::store_put`, `host::http_request`, `host::list_cards`, …); each takes a serializable input and returns the parsed JSON reply, or `Err(String)` for a denial, a failure or an `{"error": …}` reply. `host::raw::<name>` works on strings. Only the functions a plugin calls become component imports. In `cargo test` (native target) host calls go to the handler set with `host::mock::set`.

Randomness: use the `getrandom` crate (or anything built on it, such as `uuid` with `v4` or `rand`). On `wasm32-wasip2` it reads the host's `wasi:random/random`, which the runtime always links, so every instance gets its own values (`fixtures/sdk-rust`, op `random`; `std`'s `HashMap` keys differ per instance too).

## TypeScript Plugins

`package.json`:

```json
{
  "type": "module",
  "scripts": { "build": "peck-plugin-build" },
  "dependencies": {
    "peckboard-plugin-sdk": "https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0-rc.N/peckboard-plugin-sdk.tgz"
  }
}
```

`src/index.ts` exports `handle` (and optionally `setup`, `shutdown`):

```ts
import { Verdict, hostCall } from "peckboard-plugin-sdk";

export function handle(hook: string, payload: string): unknown {
  hostCall("peckboard_store_put", {
    collection: "state",
    key: "last-hook",
    data: hook,
  });
  return Verdict.skip();
}
```

Build: `npm ci && PECK_PLUGIN=$(command -v peck-plugin) npm run build` → `dist/<id>.wasm`. `peck-plugin-build` finds the host functions the plugin's code names (below), narrows the contract to them (`peck-plugin wit --functions`), generates the entry that registers exactly those imports for `hostCall`, runs `jco componentize` with the chosen JavaScript engine and `peck-plugin pack`. `handle` may return a string or any JSON value; a thrown error fails the call with its message. Host functions are called synchronously. In unit tests outside a component, install fakes with `setHostFunctionsForTesting`.

**Every plugin commits its `package-lock.json`** and builds with `npm ci`. jco depends on `componentize-qjs` (the QuickJS engine) only through a caret range (`^0.5.0`), so without the lock file a fresh install can pick a newer engine than the SDK was tested with.

### Imported Host Functions

The component imports a host function only when the plugin's bundled code names it: a string literal, or a template literal without `${}`, equal to its legacy name or `peckboard_<name>` (`hostCall("store_put", …)`, `hostCallRaw("peckboard_store_get", …)`). The build bundles the plugin once with Rolldown, SDK included and tree-shaken, so the SDK helpers it uses count with their own names (`getSetting` → `get_plugin_setting`, `httpRequest` → `http_request`, `callerScope` → `caller_scope`, `networkGrant` → `granted_network`, `log` → `log`). The QuickJS prelude always adds `log` (its `console` writes through it). The build prints `peck-plugin-build: imported host functions: …`.

`scope#granted-network` (`networkGrant()` in TypeScript, `host::network_grant()` in Rust) needs no capability: it returns the plugin's own effective network grant `{http, hosts, origins, loopback, lan, exec_network, network_programs, all_programs_network}`, with the current values of the granted origin settings and list settings as `scheme://host:port`. Use it to bind a program with network access (for example `curl`), which the guard does not see, to the granted targets.

- **Names built at run time** (`hostCall("store_" + op, …)`) are invisible to the scan. List them in `package.json`: `"peckPlugin": { "imports": ["store_put", "store#store-list"] }`. Calling a function the component does not import throws a `HostError` saying how to fix it.
- **A named function the manifest does not allow stops the build**, for example `peck-plugin-build: src code references host function 'create_card' (capability 'cards'), which the manifest does not request` (or `… which the manifest marks hooks_only`). Request the capability, or remove the name. Any string equal to a host-function name counts, so rename a string that only looks like one.
- `peck-plugin-build --list-imports` prints the functions and exits without building (non-zero with the message above).

### JavaScript Engine

Two backends build the same world from the same entry:

| Backend             | Component (SDK fixture) | Web API                                                                                                                                                                                                                                                                                                                                                  |
| ------------------- | ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `quickjs` (default) | about 2-3 MB            | ES2023 language; from the SDK as real globals: `console`, `crypto.getRandomValues`, `crypto.randomUUID`, a per-instance `Math.random`, and `URL` / `URLSearchParams` when the plugin names them (about 4 MB more); `TextEncoder` / `TextDecoder` from jco when the code names them; no `structuredClone`, `crypto.subtle`, `fetch`, `setTimeout`, `Intl` |
| `starlingmonkey`    | about 12 MB             | SpiderMonkey with most of the Web API (`structuredClone`, `crypto` with `getRandomValues` / `randomUUID`, `TextEncoder`, `URL`, …; no `Intl`); `Math.random` and `crypto` differ per instance natively; needs more memory per instance                                                                                                                   |

QuickJS notes (A2c review `design/plugin-runtime/experiments/a2c-review.md`, fixed in A2d):

- **Randomness comes from the host.** A QuickJS component is a snapshot of the engine taken at build time, so the engine's own `Math.random` would replay one sequence in every instance. The SDK's generated prelude installs `crypto.getRandomValues` and `crypto.randomUUID` (version 4) reading `wasi:random/random` per call, and replaces `Math.random` in `setup` with a generator seeded from 16 host bytes per instance. Use `crypto.randomUUID()` for identifiers and nonces (`Math.random` is not cryptographic on either backend).
- **No randomness at module top level.** Top-level code runs once at build time. There `crypto.*` throws (its result would be the same in every instance); `Math.random()` works but its value is baked into the snapshot. StarlingMonkey refuses any host randomness at build time. Generate random values in `setup` or `handle`.
- **The globals are real.** `globalThis.console` and `globalThis.crypto` are defined before any plugin module is evaluated, so library code that looks them up dynamically finds them. `URL` and `URLSearchParams` are defined the same way **only when the plugin's bundle names them**: `peck-plugin-build` bundles the plugin once, parses it, and includes a shim when its name appears as an identifier or a property (`new URL(…)`, `globalThis.URL`, `self["URL"]`); text inside strings does not count. `URL` carries the IDNA tables and costs about 4 MB per component and about 1.2 MiB per idle instance (measured in `design/plugin-runtime/experiments/ts-toolchain.md`; B3 port notes of `project-planner` for the change). A lookup the parser cannot see (`globalThis["U" + "RL"]`) finds nothing; name the global once (`void URL;`) to get it. Code that names `console`, `URL` or `URLSearchParams` also gets the same modules through the bundle-time inject.
- **Big strings cost about four times their length.** The snapshot keeps the module source, the string itself and the parser's freed buffers. Ship a large asset (a browser library a page loads) compressed and inflate it on first use; `project-planner` serves mermaid that way.

Switch with `peck-plugin-build --backend starlingmonkey`, or for every build of the plugin with `"peckPlugin": { "backend": "starlingmonkey" }` in its `package.json` (the flag wins). In CI, the workflow input `backend` passes the flag. Switch when a plugin needs a Web API QuickJS lacks; the build then still checks and packs the same way.

The toolchain choice, the engine probes on real plugins and their limits are in `design/plugin-runtime/experiments/ts-toolchain.md`; sizes, start times and memory in `design/plugin-runtime/foundation-report.md`.

## CI

Plugin repositories call the reusable workflow `PeckBoard/peckboard/.github/workflows/build-plugin.yml@<commit of the SDK tag>` (inputs `sdk-tag`, `sdk-commit` = the commit that tag points at, `language`, optional `backend` for TypeScript); it fails when the tag was moved, builds with a read-only token (`npm ci --ignore-scripts` for TypeScript), packs, checks, uploads `<id>.wasm` and its SHA-256, and a separate job releases on `v<version>` tags.

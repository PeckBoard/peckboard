# Peckboard Plugin SDK

A Peckboard plugin is a WebAssembly component of the world `peckboard:plugin@1.0.0` with its manifest in the custom section `peckboard-manifest`. This directory holds everything needed to build one:

| Path        | What                                                                                                   |
| ----------- | ------------------------------------------------------------------------------------------------------ |
| `wit/`      | The contract (`plugin.wit`): exports `setup`, `handle`, `shutdown`; one interface per capability group |
| `manifest/` | Crate `peckboard-plugin-manifest`: manifest types, validation, capability and import rules             |
| `rust/`     | Crate `peckboard-plugin-sdk`: Rust guest SDK                                                           |
| `ts/`       | npm package `peckboard-plugin-sdk`: TypeScript guest SDK and the `peck-plugin-build` script            |
| `tool/`     | Crate `peckboard-plugin-tool`, binary `peck-plugin`: `pack`, `inspect`, `check`, `wit`                 |

Every import is `func(input: string) -> result<string, string>` with the JSON shapes of the Extism-era `peckboard_*` host functions. A component may import only the functions whose capability its manifest requests; `peck-plugin check` refuses anything else, and so does Peckboard at install.

Porting an Extism-era plugin: `PORTING-GUIDE.md`.

## The Tool

```sh
cargo install --git https://github.com/PeckBoard/peckboard --tag plugin-sdk-v1.0.0-rc.N peckboard-plugin-tool
peck-plugin pack <component.wasm> manifest.json -o dist/<id>.wasm   # embed the manifest, then check
peck-plugin check dist/<id>.wasm [--repo .]                         # static checks; --repo: no local SDK dependency
peck-plugin inspect dist/<id>.wasm [--json]                         # manifest, imports, exports, size, SHA-256
peck-plugin wit manifest.json -o <dir>                              # contract narrowed to the manifest, plus wasi:random/random (used by the TS build)
```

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
        host::store_put(&json!({ "key": "last-hook", "value": hook }))?;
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
  hostCall("peckboard_store_put", { key: "last-hook", value: hook });
  return Verdict.skip();
}
```

Build: `npm ci && PECK_PLUGIN=$(command -v peck-plugin) npm run build` → `dist/<id>.wasm`. `peck-plugin-build` narrows the contract to the manifest's capabilities (`peck-plugin wit`), generates the entry that registers exactly those imports for `hostCall`, runs `jco componentize` with the chosen JavaScript engine and `peck-plugin pack`. `handle` may return a string or any JSON value; a thrown error fails the call with its message. Host functions are called synchronously. In unit tests outside a component, install fakes with `setHostFunctionsForTesting`.

**Every plugin commits its `package-lock.json`** and builds with `npm ci`. jco depends on `componentize-qjs` (the QuickJS engine) only through a caret range (`^0.5.0`), so without the lock file a fresh install can pick a newer engine than the SDK was tested with.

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

Plugin repositories call the reusable workflow `PeckBoard/peckboard/.github/workflows/build-plugin.yml@<SDK tag>` (inputs `sdk-tag`, `language`, optional `backend` for TypeScript); it builds, packs, checks, uploads `<id>.wasm` and its SHA-256, and releases on `v<version>` tags.

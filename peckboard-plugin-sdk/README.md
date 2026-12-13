# Peckboard Plugin SDK

A Peckboard plugin is a WebAssembly component of the world `peckboard:plugin@1.0.0` with its manifest in the custom section `peckboard-manifest`. This directory holds everything needed to build one:

| Path        | What                                                                                                  |
| ----------- | ----------------------------------------------------------------------------------------------------- |
| `wit/`      | The contract (`plugin.wit`): exports `init`, `handle`, `shutdown`; one interface per capability group |
| `manifest/` | Crate `peckboard-plugin-manifest`: manifest types, validation, capability and import rules            |
| `rust/`     | Crate `peckboard-plugin-sdk`: Rust guest SDK                                                          |
| `ts/`       | npm package `peckboard-plugin-sdk`: TypeScript guest SDK and the `peck-plugin-build` script           |
| `tool/`     | Crate `peckboard-plugin-tool`, binary `peck-plugin`: `pack`, `inspect`, `check`, `wit`                |

Every import is `func(input: string) -> result<string, string>` with the JSON shapes of the Extism-era `peckboard_*` host functions. A component may import only the functions whose capability its manifest requests; `peck-plugin check` refuses anything else, and so does Peckboard at install.

## The Tool

```sh
cargo install --git https://github.com/PeckBoard/peckboard --tag plugin-sdk-v1.0.0-rc.N peckboard-plugin-tool
peck-plugin pack <component.wasm> manifest.json -o dist/<id>.wasm   # embed the manifest, then check
peck-plugin check dist/<id>.wasm [--repo .]                         # static checks; --repo: no local SDK dependency
peck-plugin inspect dist/<id>.wasm [--json]                         # manifest, imports, exports, size, SHA-256
peck-plugin wit manifest.json -o <dir>                              # contract narrowed to the manifest (used by the TS build)
```

`check` does not run the component. To instantiate it and run `init` against a stub host: `cargo run --manifest-path peckboard-plugin-runtime/Cargo.toml --example load -- dist/<id>.wasm`.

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

`src/index.ts` exports `handle` (and optionally `init`, `shutdown`):

```ts
import { Verdict, hostCall } from "peckboard-plugin-sdk";

export function handle(hook: string, payload: string): unknown {
  hostCall("peckboard_store_put", { key: "last-hook", value: hook });
  return Verdict.skip();
}
```

Build: `npm ci && PECK_PLUGIN=$(command -v peck-plugin) npm run build` → `dist/<id>.wasm`. `peck-plugin-build` narrows the contract to the manifest's capabilities (`peck-plugin wit`), generates the entry that registers exactly those imports for `hostCall`, runs `jco componentize` (StarlingMonkey; WASI HTTP disabled) and `peck-plugin pack`. `handle` may return a string or any JSON value; a thrown error fails the call with its message. Host functions are called synchronously. In unit tests outside a component, install fakes with `setHostFunctionsForTesting`.

The toolchain choice and its limits are in `design/plugin-runtime/experiments/ts-toolchain.md`; sizes, start times and memory in `design/plugin-runtime/foundation-report.md`.

## CI

Plugin repositories call the reusable workflow `PeckBoard/peckboard/.github/workflows/build-plugin.yml@<SDK tag>` (inputs `sdk-tag`, `language`); it builds, packs, checks, uploads `<id>.wasm` and its SHA-256, and releases on `v<version>` tags.

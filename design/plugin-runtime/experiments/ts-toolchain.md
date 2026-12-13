# Experiment: TypeScript Toolchain

Result: **demonstrated** — StarlingMonkey through `jco componentize` (ComponentizeJS) qualifies and is the chosen toolchain. The QuickJS backend does not build the contract world; the Perry backend does not take a custom world.

Date 2026-12-13, card A2. Build box: Linux x86_64, Node.js v22.22.1, npm 9.2.0, Wasmtime 51.0.1 (runtime crate).

## Rule (REWRITE-PLAN.md A2 Step 3)

A candidate qualifies when: it builds a TypeScript guest for the world following its official docs; `peck-plugin check` passes; the `load` example prints `loaded`; host imports are callable synchronously from plugin code; the fixture passes granted and denied `http`, a store round trip, a deadline and the memory limit (tests in the runtime crate); component ≤ 15 MB; a new instance starts in ≤ 50 ms median with the code cache warm. Choose the qualifying candidate with the smaller component; none qualifies → stop.

## Candidates

| Candidate                                                                       | Version                                                                     | Builds the world           | Outcome       |
| ------------------------------------------------------------------------------- | --------------------------------------------------------------------------- | -------------------------- | ------------- |
| ComponentizeJS (StarlingMonkey / SpiderMonkey) via `jco componentize`           | `@bytecodealliance/jco` 1.43.0 → `@bytecodealliance/componentize-js` 0.23.0 | yes                        | **qualifies** |
| jco's QuickJS backend (`jco componentize --backend quickjs`) → componentize-qjs | jco 1.43.0 → `componentize-qjs` 0.5.0; standalone `componentize-qjs` 0.6.2  | no: export `init` collides | failed        |
| jco's Perry backend (`--backend perry`, third candidate)                        | `@perryts/perry` 0.5.1665                                                   | no: no custom WIT          | unsupported   |

All tools were installed locally (`peckboard-plugin-sdk/ts/node_modules`, `.scratch/`), never globally.

## StarlingMonkey (Chosen)

Followed the jco documentation (`jco componentize <entry.ts> --wit <dir> --world-name plugin -o <out>`; TypeScript entries are bundled and type-stripped by jco).

- **WASI imports.** By default the component imports `wasi:http/types` and `wasi:http/outgoing-handler` (StarlingMonkey's `fetch`), which the runtime never links. `--disable http fetch-event` removes them; what remains is `wasi:io` poll / error / streams, clocks, `wasi:cli` stdin / stdout / stderr / terminal-\*, `wasi:filesystem` types / preopens and `wasi:random/random` at `@0.2.12` — all in `LINKABLE_WASI`.
- **Contract imports.** ComponentizeJS imports every interface of the world, whether the code uses it or not (a probe that used only `store` and `http` imported all 19 interfaces with all 60 functions). So the SDK build script first runs `peck-plugin wit`, which writes the contract narrowed to the manifest's capabilities (per function: `files-read` alone gets an `interface files` without `write-file`), and componentizes against that world. Import names stay `peckboard:plugin/<interface>@1.0.0`; the host links a superset.
- **Synchronous host calls.** `import * as store from "peckboard:plugin/store@1.0.0"; store.storePut(json)` returns the string synchronously. An `err` result throws a `ComponentError` whose `payload` is the error string (probe: `{"ctor":"ComponentError","payload":"denied: host 'evil.com:443' is not in the network grant"}`).
- **Errors out of `handle`.** Throwing a string gives `Err(string)`; throwing an `Error` object traps the instance (`wasm unreachable`). The generated entry therefore catches everything and rethrows the message string.
- **Evidence.**
  - `peck-plugin check peckboard-plugin-runtime/fixtures/sdk-ts.wasm` → `ok: sdk-ts-fixture 0.1.0`.
  - `cargo run --manifest-path peckboard-plugin-runtime/Cargo.toml --example load -- peckboard-plugin-runtime/fixtures/sdk-ts.wasm` → `loaded`.
  - `cargo test --manifest-path peckboard-plugin-runtime/Cargo.toml --test sdk_fixtures`: `ts_http_granted_and_denied` (granted host reaches the host API and is audited as allowed; `evil.com` denied with an audit line and no host call; capability `http` not granted → `capability 'http' is not granted`), `ts_store_round_trip` (`store_put` then `store_get` returns the stored JSON, including non-ASCII), `ts_deadline` (an endless `for (;;)` ends with `Deadline` within 800 ms of a 300 ms deadline; the next call runs on a fresh instance), `ts_memory_limit` (with a 128 MiB budget, a 4 MiB allocation works and a 128 MiB one fails without taking the plugin down), `components_import_only_what_the_manifest_allows`, `verdicts_and_init` — all green, alongside the same checks for the Rust SDK fixture.
  - Component size: 12,127,486 bytes (12.1 MB) packed, for a fixture of about 60 lines; the engine dominates. ≤ 15 MB.
  - New instance with the code cache warm (instantiate + `init`, `examples/measure.rs`, release build, 5 runs): **median 4.37 ms, worst 5.31 ms**. ≤ 50 ms.

| Qualification item                       | StarlingMonkey result                               |
| ---------------------------------------- | --------------------------------------------------- |
| Builds per official docs                 | yes (`jco componentize`, TypeScript bundled by jco) |
| `peck-plugin check`                      | `ok`                                                |
| `load` example                           | `loaded`                                            |
| Synchronous host imports                 | yes                                                 |
| Granted / denied `http`                  | green (`ts_http_granted_and_denied`)                |
| Store round trip                         | green (`ts_store_round_trip`)                       |
| Deadline                                 | green (`ts_deadline`)                               |
| Memory limit                             | green (`ts_memory_limit`)                           |
| Component ≤ 15 MB                        | 12.1 MB                                             |
| New instance ≤ 50 ms median (cache warm) | 4.37 ms                                             |

The TypeScript build is not byte-reproducible (each `jco componentize` run gives a different SHA-256 for the same sources); the fixture's `SDK-SOURCE-HASH` therefore pins sources, not a rebuilt hash.

## QuickJS Backend (Failed)

`jco componentize probe.ts --backend quickjs --backend-qjs-disable-async --wit peckboard-plugin-sdk/wit --world-name plugin -o probe.wasm` panics in `wit-component` linking:

```
thread 'tokio-rt-worker' panicked at .../wit-component-0.262.0/src/linking.rs:346:9:
one or more duplicate items detected when collecting into set or map
```

Bisected with reduced worlds: the documented hello-world builds (1.42 MB); a world with only `store` and `http` imports fails the same way; dropping `export shutdown` or `export handle` still fails; **dropping `export init` builds** (1,430,271 bytes, imports only linkable WASI plus the two contract interfaces). A world-level export named `init` collides with a symbol of the embedded QuickJS runtime library. The same panic with the newest standalone CLI, `componentize-qjs` 0.6.2 (`--sync`, wit-component 0.263.0). The contract's export names are fixed by the plan, so the candidate fails here.

Note for the owner (not acted on): QuickJS components are about 1.4 MB instead of 12 MB and should need far less memory per instance. Renaming the contract export `init` (for example to `setup`) before the first SDK tag would make the candidate buildable; it would then have to pass the same checks. Reported here rather than changed, because the contract is part of the approved design.

## Perry Backend (Unsupported)

`jco componentize probe.ts --backend perry --backend-perry-cli-path node_modules/.bin/perry --wit … --world-name plugin` → `The perry backend supplies its own WASI P2 command world and does not support custom WIT bindings yet.`

## Branch Taken

StarlingMonkey qualifies and is the only qualifying candidate, so it is chosen (no stop). `peckboard-plugin-sdk/ts` wraps it: `peck-plugin-build` = `peck-plugin wit` → generated entry → `jco componentize --disable http fetch-event` → `peck-plugin pack`.

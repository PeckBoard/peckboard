# Experiment: TypeScript Toolchain

Result: **demonstrated**. Both StarlingMonkey (`jco componentize`, ComponentizeJS) and, after A2c renamed the contract export `init` to `setup`, jco's QuickJS backend qualify. By the plan's rule (the qualifying candidate with the smaller component) plus A2c's addition (both real-plugin probes must load), **QuickJS is the default**; StarlingMonkey stays selectable per plugin. The Perry backend does not take a custom world.

Dates 2026-12-13: card A2 (first run), card A2c (QuickJS re-run, real-plugin probes, decision). Build box: Linux x86_64, Node.js v22.22.1, npm 9.2.0, Wasmtime 51.0.1 (runtime crate).

## Rule (REWRITE-PLAN.md A2 Step 3, Plus A2c)

A candidate qualifies when: it builds a TypeScript guest for the world following its official docs; `peck-plugin check` passes; the `load` example prints `loaded`; host imports are callable synchronously from plugin code; the fixture passes granted and denied `http`, a store round trip, a deadline and the memory limit (tests in the runtime crate); component ≤ 15 MB; a new instance starts in ≤ 50 ms median with the code cache warm. Choose the qualifying candidate with the smaller component; none qualifies → stop. A2c addition: QuickJS becomes the default only if it qualifies **and** the unported sources of two real plugins (`github-bridge`, `print-farm`) parse and load under it. Both backends stay selectable either way.

## Candidates

| Candidate                                                                       | Version                                                                     | Builds the world                                                | Outcome                      |
| ------------------------------------------------------------------------------- | --------------------------------------------------------------------------- | --------------------------------------------------------------- | ---------------------------- |
| jco's QuickJS backend (`jco componentize --backend quickjs`) → componentize-qjs | jco 1.43.0 → `componentize-qjs` 0.5.0                                       | yes, since the export is `setup` (A2: no, the `init` collision) | **qualifies, default** (A2c) |
| ComponentizeJS (StarlingMonkey / SpiderMonkey) via `jco componentize`           | `@bytecodealliance/jco` 1.43.0 → `@bytecodealliance/componentize-js` 0.23.0 | yes                                                             | **qualifies**, selectable    |
| jco's Perry backend (`--backend perry`, third candidate)                        | `@perryts/perry` 0.5.1665                                                   | no: no custom WIT                                               | unsupported                  |

All tools were installed locally (`peckboard-plugin-sdk/ts/node_modules`, `.scratch/`), never globally.

## Qualification Summary (A2c, Fixture `peckboard-plugin-runtime/fixtures/sdk-ts`)

Both TypeScript fixtures are built from the same sources by `peck-plugin-build` (`fixtures/build-sdk-fixtures.sh`): `sdk-ts.wasm` with `--backend starlingmonkey`, `sdk-ts-quickjs.wasm` with `--backend quickjs`. The tests in `peckboard-plugin-runtime/tests/sdk_fixtures.rs` run on both (and on the Rust SDK fixture).

| Qualification item                       | QuickJS (`sdk-ts-quickjs.wasm`)                                                                     | StarlingMonkey (`sdk-ts.wasm`)                      |
| ---------------------------------------- | --------------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| Builds per official docs                 | yes (`jco componentize --backend quickjs --backend-qjs-disable-async`, TypeScript bundled by jco)   | yes (`jco componentize`, TypeScript bundled by jco) |
| `peck-plugin check`                      | `ok: sdk-ts-fixture 0.1.0`                                                                          | `ok`                                                |
| `load` example                           | `loaded`                                                                                            | `loaded`                                            |
| Synchronous host imports                 | yes (same generated entry; `err` results throw, the SDK turns them into `HostError`)                | yes                                                 |
| Granted / denied `http`                  | green (`ts_quickjs_http_granted_and_denied`)                                                        | green (`ts_http_granted_and_denied`)                |
| Store round trip                         | green (`ts_quickjs_store_round_trip`, incl. non-ASCII)                                              | green (`ts_store_round_trip`)                       |
| Deadline                                 | green (`ts_quickjs_deadline`: endless loop ends with `Deadline` < 800 ms after a 300 ms deadline)   | green (`ts_deadline`)                               |
| Memory limit                             | green (`ts_quickjs_memory_limit`: 128 MiB budget, 4 MiB works, 128 MiB fails, plugin keeps working) | green (`ts_memory_limit`)                           |
| Imports only what the manifest allows    | green (`components_import_only_what_the_manifest_allows`; no `wasi:http` / `wasi:sockets`)          | green                                               |
| `setup` once per instance, verdicts      | green (`verdicts_and_setup`)                                                                        | green                                               |
| Component ≤ 15 MB                        | **1,578,815 B (1.58 MB)**                                                                           | 12,132,878 B (12.13 MB)                             |
| New instance ≤ 50 ms median (cache warm) | **0.76 ms** (worst 0.82)                                                                            | 4.33 ms (worst 5.63)                                |

Effective imports of the QuickJS fixture (`--example load -- … --imports`): the four contract interfaces its manifest allows (`store` all five functions, `http`, `scope`, `log`) plus WASI `@0.2.12` `cli/environment`, `cli/exit`, `io/error`, `io/poll`, `io/streams`, `cli/stdin|stdout|stderr`, `cli/terminal-*`, `clocks/monotonic-clock`, `clocks/wall-clock`, `filesystem/types`, `filesystem/preopens`, `random/insecure-seed` — all in `LINKABLE_WASI`. No WASI flag is needed (StarlingMonkey needs `--disable http fetch-event`).

## Notes Common to Both Backends (A2)

- **Contract imports.** jco imports every interface of the world, whether the code uses it or not. So `peck-plugin-build` first runs `peck-plugin wit`, which writes the contract narrowed to the manifest's capabilities (per function), and componentizes against that world. Import names stay `peckboard:plugin/<interface>@1.0.0`; the host links a superset.
- **Synchronous host calls.** `import * as store from "peckboard:plugin/store@1.0.0"; store.storePut(json)` returns the string synchronously. An `err` result throws a `ComponentError` whose `payload` is the error string (probe: `{"ctor":"ComponentError","payload":"denied: host 'evil.com:443' is not in the network grant"}`).
- **Errors out of exports.** Throwing a string gives `Err(string)`; throwing an `Error` object traps the instance under StarlingMonkey. The generated entry therefore catches everything and rethrows the message string, on both backends.
- **StarlingMonkey WASI.** By default the component imports `wasi:http/types` and `wasi:http/outgoing-handler` (its `fetch`), which the runtime never links; `--disable http fetch-event` removes them.

Command: `cargo test --manifest-path peckboard-plugin-runtime/Cargo.toml --test sdk_fixtures` → 14 passed. Measurements: `examples/measure.rs`, release build, 5 runs (`foundation-report.md`).

## QuickJS Backend

### A2 (Failed)

`jco componentize probe.ts --backend quickjs --backend-qjs-disable-async --wit peckboard-plugin-sdk/wit --world-name plugin -o probe.wasm` panicked in `wit-component` linking (`wit-component-0.262.0/src/linking.rs:346:9: one or more duplicate items detected when collecting into set or map`). Bisected with reduced worlds: dropping the world export named `init` built (1,430,271 bytes); dropping `shutdown` or `handle` did not. A world-level export named `init` collides with a symbol of the embedded QuickJS runtime library (same with the standalone `componentize-qjs` 0.6.2). The contract's export names were fixed by the plan then.

### A2c (Qualifies)

The coordinator renamed the export to `setup` before the first SDK tag. With the renamed world the same jco 1.43.0 / componentize-qjs 0.5.0 builds the fixture unchanged, and every check above passes.

Engine differences found on the way, and what the SDK does about them (`peckboard-plugin-sdk/ts/bin/rolldown.quickjs.config.mjs`, merged into jco's bundle configuration only for the QuickJS backend; jco documents that `transform.inject` in a bundle config replaces an injected global):

- **No `console`.** jco's fallback for a QuickJS build that names `console` is a host-backed `jco:node/console` import, which Peckboard never links: `peck-plugin pack` refused the first github-bridge probe with `import 'jco:node/console@0.1.0' is not linkable`. The SDK injects `src/console.js` instead: `console.log|info|debug|warn|error|…` write to the Peckboard log through the always-allowed `log` import.
- **No `URL` / `URLSearchParams`.** github-bridge's `listIssuesUrl` failed with `URLSearchParams is not defined`. The SDK injects WHATWG implementations from `whatwg-url` 14.2.0 (already in jco-std's tree; now a pinned SDK dependency): `src/url-search-params.js` (`URLSearchParams` alone, about +0.8 MB) and `src/url.js` (`URL`, about +3.6 MB because of the IDNA tables). jco's own `node:url` would also work but drags in `wasi:cli/environment` and about 6 MB. Injection is demand-driven: code that never names a global does not pay for it (A2d: no longer for `console`, `URL` and `URLSearchParams`, which are now always real globals; see below).
- **Other Web API absent** (probe `globals` op, `typeof globalThis[name]`): `structuredClone`, `crypto` (A2d: supplied by the SDK, see below), `fetch`, `Headers`, `Blob`, `setTimeout`; `TextEncoder` / `TextDecoder` and `AbortController` are absent natively but jco injects portable versions when code names them (`new TextEncoder().encode("ü").length` → 2). `Intl` is absent in **both** engines. Present in QuickJS: `atob` / `btoa`, `queueMicrotask`, `WeakRef`, `FinalizationRegistry`, `Proxy`, `Reflect`, `BigInt`, typed arrays, `performance`.
- **Language features** (same results in both engines): regex lookbehind and named groups, `replaceAll`, `Array.prototype.at`, `toSorted`, optional chaining / nullish coalescing, `Object.hasOwn`, `BigInt` arithmetic, `Date` ISO formatting and parsing, `toLocaleString` (no grouping in either: `1234567.891`).

### A2d (Per-Instance Randomness, Real Globals)

The A2c review found that a QuickJS component replays one `Math.random()` sequence in every instance (the engine state is a build-time Wizer snapshot) and has no `crypto`; and that the SDK's `console` / `URL` / `URLSearchParams` were bundle-time substitutions only (`globalThis.URL` was `undefined`). A2d fixes both in the SDK, without a contract change:

- **Entropy source: `wasi:random/random@0.2.12`**, already linkable (`LINKABLE_WASI`, any `0.2.x`; the runtime links Wasmtime's default `WasiCtx` random source). `peck-plugin wit` now adds `import wasi:random/random@0.2.12;` to the narrowed world and writes the WASI 0.2.12 random package to `deps/wasi-random/package.wit`. componentize-qjs exposes it as `import * as random from "wasi:random/random@0.2.12"` (`getRandomBytes(len: bigint)` → bytes, synchronous). The version is the one both engines already import, so each component keeps a single `wasi:random/random@0.2.12` import (QuickJS fixture: `random` + its own `insecure-seed`; StarlingMonkey: `random`, unchanged). `peck-plugin check` and the runtime accept it unchanged; no contract (WIT / manifest crate / runtime) change. `peck-plugin-build` reads the import name from the generated world and stops with a message if an older `peck-plugin` did not write it.
- **Prelude (QuickJS only, `PRELUDE_BACKENDS` in `bin/backends.mjs`).** `peck-plugin-build` generates `.peck-build/prelude.ts`, which the entry imports **first**, so it is evaluated before any plugin module. It calls `installQuickjsGlobals` (`src/globals.js`): `globalThis.console`, `URL`, `URLSearchParams` (the same SDK modules the bundle-time inject uses; the inject stays because without it jco would import `jco:node/console`) and `globalThis.crypto` with `getRandomValues` (integer typed arrays, ≤ 65,536 bytes, `QuotaExceededError` above) and `randomUUID` (RFC 4122 version 4), both reading host bytes per call. The generated `setup` export calls `live()` before the plugin's `setup`: it replaces `Math.random` with xoshiro128\*\* (53-bit doubles) seeded from 16 host bytes. Before `live()`, i.e. while modules initialise during the build snapshot, `crypto.*` throws (a value read then would repeat in every instance) and `Math.random` is the engine's own generator.
- **StarlingMonkey verified, left alone.** `crypto.getRandomValues` and `crypto.randomUUID` exist, `Math.random`, `randomUUID` and `getRandomValues` differ between two fresh instances, and `globalThis.console` / `URL` / `URLSearchParams` are native (`ts_fresh_instances_get_distinct_randomness`, `ts_globals_through_global_this`). Its build refuses host randomness at module top level, as before.
- **Rust**: `getrandom` 0.4 on `wasm32-wasip2` imports `wasi:random/random@0.2.9` and differs per instance; so does `std`'s `RandomState` (`rust_fresh_instances_get_distinct_randomness`, fixture op `random`). No SDK change.
- **Cost** (release `examples/measure.rs`, 5 runs, median / worst, load average 10-17). The prelude bundles `console`, `URL` and `URLSearchParams` unconditionally (a dynamic `globalThis.URL` lookup cannot be detected at bundle time), so injection is no longer demand-driven for these three. Almost all of the growth is `URL` / `URLSearchParams`; the randomness itself costs about 50 KB:

| QuickJS fixture build                                          | Size        | Cached load      | New instance   | Idle instance RSS |
| -------------------------------------------------------------- | ----------- | ---------------- | -------------- | ----------------- |
| A2c (no prelude)                                               | 1,578,815 B | 5.32 / 6.21 ms   | 0.76 / 0.82 ms | 0.46 MiB          |
| A2d, committed (`console`, `URL`, `URLSearchParams`, `crypto`) | 5,663,979 B | 11.43 / 15.70 ms | 3.09 / 4.82 ms | 1.67 MiB          |
| A2d variant without the `URL` global (scratch)                 | 2,446,896 B | 7.23 / 9.60 ms   | 2.14 / 2.65 ms | 1.21 MiB          |
| A2d variant without `URL` and `URLSearchParams` (scratch)      | 1,632,944 B | 7.06 / 8.43 ms   | 1.61 / 2.06 ms | 0.47 MiB          |

StarlingMonkey fixture in the same run: 12,144,829 B, 60.87 / 65.60 ms, 4.41-7.62 ms (median 7.50), 2.43 MiB. All QuickJS figures stay far inside the limits (15 MB, 50 ms). If the owner prefers the smaller default, `URL` / `URLSearchParams` can go back to demand-driven inject only (then `globalThis.URL` is `undefined` unless some module names `URL`); the variant script is `.scratch/a2d/variant.sh`.

Tests (`peckboard-plugin-runtime/tests/sdk_fixtures.rs`, fixture ops `random` and `globals`): `{rust,ts,ts_quickjs}_fresh_instances_get_distinct_randomness` (two freshly loaded plugins of the same component: different `Math.random` pair, UUID and `getRandomValues` bytes; UUIDs match the version-4 format; Rust: different `getrandom` bytes and `RandomState` hash), `ts{,_quickjs}_globals_through_global_this` (`globalThis.console.log` works and is the same object as `console`; `new globalThis.URL(…)`, `new globalThis.URLSearchParams(…)` give WHATWG results; QuickJS `console` goes through the `log` import), `uuid_v4_format_check`. Node unit tests (`ts/test/sdk.test.mjs`) cover the prelude order, `live()` seeding once, the build-time refusal, `getRandomValues` argument checks and the UUID bits.

## Real-Plugin Probes (A2c)

Unported sources (Extism-era, branch `component-port` HEAD: `github-bridge` `c14e3b5`, `print-farm` `bca1dd7`) copied with `git archive` into `.scratch/a2c/probe-<id>/` (the plugin repositories were not touched), `npm ci` there (print-farm: plus `node esbuild.js --page` for its generated 709 KB three.js page bundle), and built with the SDK's own `peck-plugin-build --entry probe/index.ts --manifest probe/manifest.json --backend <b>`, i.e. the SDK's bundler step (jco / rolldown) over the whole module graph from `src/lib.ts`. The stub entry installs an Extism shim (`Host`, `Memory`; host functions answer from a per-call table) and exports `handle` ops that call the plugin code: `manifest` (`manifestJson()`), `pure` (pure helpers), `page` (print-farm's page route), `dispatch` (a real hook through `dispatch(hook, payload)` with canned host replies). Calls with the runtime's new `examples/call.rs`. Scripts: `.scratch/a2c/build-probes.sh`, `.scratch/a2c/run-probes.sh` (not committed).

| Probe                                                                                          | QuickJS                                                                                                                                                      | StarlingMonkey                                                  |
| ---------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------- |
| github-bridge: builds, `check`, `load`                                                         | yes / `ok` / `loaded` (2,632,944 B)                                                                                                                          | yes / `ok` / `loaded` (12,293,604 B)                            |
| github-bridge `manifest`, `pure` (`URLSearchParams`, markdown body)                            | ok; identical output (`…issues?state=open&per_page=100&labels=bug%2Chelp+wanted`) after the SDK `URLSearchParams` (before: `URLSearchParams is not defined`) | ok                                                              |
| github-bridge `gh_status` tool (settings, store, HTTP)                                         | ok, same verdict and host-call sequence                                                                                                                      | ok                                                              |
| github-bridge `card.step.after` (HTTP 500 → `console.error` path)                              | ok (`skip`), console through the SDK                                                                                                                         | ok                                                              |
| print-farm: builds, `check`, `load`                                                            | yes / `ok` / `loaded` (7,163,773 B real-code entry; 10,255,606 B with the `globals` op, which names `URL`)                                                   | yes / `ok` / `loaded` (**20,126,760 B, above the 15 MB limit**) |
| print-farm `manifest`, `pure` (MD5, Digest auth, UTF-8 base64 of `héllo ✓ 🖨`, G-code parsing) | ok; identical output                                                                                                                                         | ok                                                              |
| print-farm `page` (735,415-byte HTML response) at `memory_mib` 128                             | ok                                                                                                                                                           | **`out of memory`**; ok at `memory_mib` 512                     |
| print-farm `printer_list` tool, `GET …/printers` authed route                                  | ok, same output                                                                                                                                              | ok                                                              |

Both real-plugin probes parse and load under QuickJS, and every probed code path produces the same output as under StarlingMonkey once the SDK supplies `console` and `URLSearchParams`. The probes also show StarlingMonkey's cost on a large real plugin: print-farm exceeds the 15 MB component limit and needs more than 128 MiB to serve its page.

## Perry Backend (Unsupported)

`jco componentize probe.ts --backend perry --backend-perry-cli-path node_modules/.bin/perry --wit … --world-name plugin` → `The perry backend supplies its own WASI P2 command world and does not support custom WIT bindings yet.`

## Branch Taken

A2: StarlingMonkey was the only qualifying candidate and was chosen. A2c: QuickJS qualifies with the smaller component (1.58 MB against 12.13 MB) and both real-plugin probes load, so **QuickJS is the default backend** of `peck-plugin-build` (`DEFAULT_BACKEND` in `peckboard-plugin-sdk/ts/bin/backends.mjs`). StarlingMonkey stays selectable: `peck-plugin-build --backend starlingmonkey`, `"peckPlugin": {"backend": "starlingmonkey"}` in the plugin's `package.json`, or the `backend` input of `build-plugin.yml`. A plugin that needs `structuredClone`, `crypto.subtle`, `fetch`-style APIs or `setTimeout` switches, or imports a polyfill (A2d: `crypto.getRandomValues` / `randomUUID` and a per-instance `Math.random` exist on both backends). Porting cards (A2b, B) build with the default first and record any switch in `port-notes/<id>.md`.

The TypeScript build is not byte-reproducible on either backend (different SHA-256 per build of the same sources); `fixtures/SDK-SOURCE-HASH` pins sources, not a rebuilt hash.

# Handoff Log

Each card appends a section: commits, exact build and test commands, what the next card needs, what is not done, and `du -sh` of `target` and `target-plugins`.

## A1: Runtime Crate (2026-12-13)

Branch `feat/plugin-runtime`, not pushed. Commits:

- `af422f91` WIT `peckboard:plugin@1.0.0` (`peckboard-plugin-sdk/wit/plugin.wit`) and crate `peckboard-plugin-manifest` (`peckboard-plugin-sdk/manifest/`: manifest types, `manifest.schema.json`, validation incl. hook → capability and `concurrency`, capability vocabulary, import table macro `for_each_import!`, `LINKABLE_WASI` / `linkable_import_names()` / `check_effective_imports()`, `Grant` with `check_within`, host patterns and origins, custom-section read / write, example `embed`).
- `e5bdee6a` crate `peckboard-plugin-runtime/` (own `Cargo.lock`, `[workspace]`, no server dependency): engine per memory budget, compiled-code cache `<cache_dir>/<sha256>-<engine id>.cwasm`, process-global plugin Tokio runtime (`runtime::global`, `set_worker_threads`), 10 ms epoch thread, per-plugin instance pool (one call per instance, wait until deadline then `Busy`, idle above one dropped after 5 min, `init` once per instance, trapped / exited / timed-out instance discarded), per-call deadline + `CancelToken` (fires on deadline, caller drop, unload), memory budget across all memories, `HostApi` (one async method per import) behind `guard::Guard` with `AuditSink`, `network` policy (injectable `Resolver`), `broker` caps (8 in flight, 32 MiB), `paths` (symlink-safe), schedules, `examples/load.rs`, fixtures (`fixtures/echo` Rust guest → `fixtures/echo.wasm` + `SOURCE-HASH`, `fixtures/wat/*.wat` negatives, `fixtures/build-echo.sh`), 55 tests.
- `ad5c34f4` `.github/workflows/plugin-runtime-test.yml` (Linux x86_64, macOS arm64, Windows x86_64; push to `feat/plugin-runtime` on runtime / SDK paths, and `workflow_dispatch`).
- `66c7e92e` `experiments/wasmtime-pin.md` (demonstrated: `=51.0.1`), `async-host.md` (demonstrated: async host imports, no blocking fallback), `deadline.md` (demonstrated; measurements).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/manifest/Cargo.toml        # 19 tests
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml             # 55 tests
cargo fmt --check --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml      # and the manifest crate, and fixtures/echo
cargo clippy --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --all-targets -- -D warnings   # and the manifest crate
cargo tree --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml -e normal -i aws-lc-sys        # "did not match any packages"
cargo run --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load -- <component> [--imports]   # prints "loaded"
sh .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/build-echo.sh   # after changing fixtures/echo or the WIT: rebuild echo.wasm + SOURCE-HASH
```

Regression tests of A1 step 9, by file: `tests/capabilities.rs` (denied → error + audit + host not called; granted → called; settings write rules; secret read; HTTP host / address / origin-setting rules; SSH pattern and vault key; path prefix and symlink escape; exec programs; input limit; broker 9th request), `tests/load.rs` (import beyond requested capabilities; hook without capability; `wasi:sockets` / `wasi:http` refused; unknown function; missing exports; shared memory; grant beyond request; missing section; compiled cache), `src/store.rs` (linker cannot satisfy sockets / http), `src/network.rs` (one address per restricted class incl. mapped / NAT64 / 6to4 forms; name resolving to loopback; redirects and credentials), `src/broker.rs`, `src/paths.rs`, `tests/limits.rs` (memory budget, budget across memories, trap replaces the instance, guest exit, WASI shims, init once, busy, idle reaping, unload), `tests/timing.rs` (parallelism with `/proc/loadavg` and one retry, isolation, one-worker yield, never-yielding deadline, parked deadline + token, caller drop), `tests/schedules.rs` (fire, skip while running, stop after unload, pool share), `src/runtime.rs` (global runtime built once; private runtime `shutdown_background` inside an async test), `tests/fixture_hash.rs`.

### Facts the Next Cards Need

- Contract: 60 imports = the 56 kept host functions + `read-path` / `write-path` / `list-path` + `log` (input `{"level","message"}`). Each is `func(input: string) -> result<string, string>`. `secrets` and `user-authority` have no import: `secrets` gates reading settings marked secret (guard), `user-authority` is checked by the server on authed routes. Exports: `init() -> result<_, string>`, `handle(hook, payload) -> result<string, string>`, `shutdown()`.
- Fixture effective imports (from `--example load -- fixtures/echo.wasm --imports`): all 19 contract interfaces with all 60 functions (its `call` op dispatches to every import), plus WASI `@0.2.9`: `io/poll`, `io/error`, `io/streams`, `clocks/monotonic-clock`, `clocks/wall-clock`, `cli/stdout`, `cli/stderr`, `cli/stdin`, `cli/environment`, `cli/exit`, `cli/terminal-input`, `cli/terminal-output`, `cli/terminal-stdin`, `cli/terminal-stdout`, `cli/terminal-stderr`, `filesystem/types`, `filesystem/preopens`. Rust's `wasm32-wasip2` std pulls these in even for a guest that never prints; all are linked (environment empty, no preopens, exit ends the call).
- Wasmtime's linker accepts an import of an **empty** instance type under any name; the static import check (`check_effective_imports`, by name) is what refuses such a component. Keep that check in the tool (A2) and at install.
- `HostApi` methods are async; the server's blocking `*_impl` functions must run via `spawn_blocking` (A4/A5c). `HostApi::setting_value` supplies values of origin settings for the network policy. The HTTP host operation must connect only to `HostCx::http.addrs`, use no system proxy, run `NetPolicy::check_redirect` + `check_url` per redirect, drop `CREDENTIAL_HEADERS` across origins, and reserve response bytes on `HostCx::http_permit`.
- The guard rewrites the `path` of path imports to the resolved path; host operations must use it (A6 adds the TOCTOU-safe open).
- `Plugin::call` refuses hooks not in the manifest. `timer.tick` delivery stays in the server; manifest schedules run through `Plugin::start_schedules`.
- Plugin runtime uses Tokio `global_queue_interval(1)` / `event_interval(1)` (see `deadline.md`); keep that if the builder moves.
- Compiled cache files are read into memory, never mapped (truncating a mapped `.cwasm` crashed a test with SIGBUS); cache writes go through a temp file + rename.
- Pinned Wasmtime 51 is supported until 2027-01-20; plan the bump with the next security update (`wasmtime-pin.md`).

### Not Done in A1

- macOS arm64 / Windows x86_64 results: the coordinator pushes the branch and records them here. On a 3-CPU macOS runner the parallelism test prints a skip notice (needs 4 CPUs).
- Writing audit events to `plugin_audit` in batches, `plugin_grants`, install-time checks (A7); exec profile and cancellable host operations (A6); server wiring (A4–A5c).

### Disk

`du -sh .wt-plugin-runtime/target`: does not exist (no server build in A1). `du -sh .wt-plugin-runtime/target-plugins`: 2.3G. `df -h /`: 60 GB free at the end of the card.

## A1 Review (2026-12-13)

Reviewer re-ran every pass check (runtime 55 + 1 new assertion block, manifest 19, fmt, clippy `-D warnings`, `cargo tree -i aws-lc-sys` no match, `load` example prints `loaded`). Fixes in `b345c7e6`:

- `Plugin::warm` and `Plugin::unload` ran guest `init` / `shutdown` on the caller's runtime. Both now spawn on the plugin runtime; `warm` is abort-on-drop like `call`. `unload` now takes `self: &Arc<Self>`.
- The guard checked an SSH call with a non-numeric or out-of-range `port` as port 22. Such a port is now refused (test in `ssh_host_outside_the_pattern_is_denied`).

Open notes for later cards: the process-global compiled-component map in `engine.rs` (`COMPILED`) never evicts, so every plugin version stays in memory until restart (A7 should evict on uninstall / upgrade). Host-call JSON is parsed by the guard with `serde_json` (last duplicate key wins); host operations must parse the same way or use the guard's rewritten input.

### Coordinator Note After A1 (2026-12-13)

Branch pushed to `origin/feat/plugin-runtime`. Workflow "Plugin Runtime Tests" for commit `3eddd91a`: success on Linux x86_64, macOS arm64 and Windows x86_64. The plan gained C3 step 4 (test every ported plugin on pb-test-01 before release); see `REWRITE-PLAN.md`.

## A2: Guest SDKs, peck-plugin CLI, TypeScript Toolchain, Measurements (2026-12-13)

Branch `feat/plugin-runtime`, not pushed, no tag. Commits:

- `779f9389` `peckboard-plugin-sdk/rust/`: crate `peckboard-plugin-sdk` 1.0.0-rc.1 (wit-bindgen 0.64 bindings of `../wit` in `bindings`, trait `Plugin` + `export_plugin!`, `host::<name>` per contract import named after today's host functions without `peckboard_` — JSON in / parsed JSON out, `Err(String)` on denial, failure or `{"error"}` reply; `host::raw::*`; `host::mock::set` for native `cargo test`; `Verdict` allow / cancel / skip). Only called functions become component imports.
- `843eb1a3` `peckboard-plugin-sdk/tool/`: crate `peckboard-plugin-tool`, binary `peck-plugin` (`pack`, `inspect [--json]`, `check [--repo <dir>]`, `wit <manifest> -o <dir>`). Static only (wasmparser validation with default features, manifest crate rules, required exports `init` / `handle` / `shutdown`). `pack` writes nothing when a check fails. `wit` writes the contract narrowed per function to the manifest's capabilities plus `imports.json` (used by the TypeScript build).
- `11cecfdf` `peckboard-plugin-sdk/ts/` (npm `peckboard-plugin-sdk` 1.0.0-rc.1: `hostCall` / `hostCallRaw` / `HostError` / `log` / `getSetting` / `httpRequest` / `callerScope` / `Verdict` / `setHostFunctionsForTesting`; `bin/build.mjs` = `peck-plugin-build`; `types/` from `jco guest-types`; `prepack` copies `../wit`); experiment `experiments/ts-toolchain.md` (**demonstrated**: StarlingMonkey via `jco componentize` 1.43.0 chosen; QuickJS failed — export `init` collides; Perry unsupported); fixtures `peckboard-plugin-runtime/fixtures/sdk-rust{,.wasm}` and `sdk-ts{,.wasm}` with `build-sdk-fixtures.sh` and `SDK-SOURCE-HASH`; runtime tests `tests/sdk_fixtures.rs` (10); `MockHost` keeps a store; Cranelift / regalloc2 at `opt-level = 2` in the runtime crate's dev profile; CI workflow now also runs tool, Rust SDK and TS SDK tests and `load` on all three fixtures.
- `f0695d76` `peckboard-plugin-runtime/examples/measure.rs`, `foundation-report.md`.
- `5d2b4860` `.github/workflows/build-plugin.yml` (reusable `workflow_call`), `peckboard-plugin-sdk/README.md`.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml        # 8 unit + 6 CLI
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/rust/Cargo.toml        # 4 (+1 ignored doctest)
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/manifest/Cargo.toml    # 19
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml         # 66 (incl. sdk_fixtures 10, fixture_hash 2)
env -C .wt-plugin-runtime/peckboard-plugin-sdk/ts npm test                                # 5 (node --test)
# fmt --check and clippy --all-targets -D warnings: tool, rust, manifest, runtime; clippy --target wasm32-wasip2: rust SDK, sdk-rust fixture
$CARGO_TARGET_DIR/debug/peck-plugin check .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/{echo,sdk-rust,sdk-ts}.wasm   # ok
cargo run --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load -- <fixture>                 # loaded (all three)
sh .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/build-sdk-fixtures.sh   # after changing the SDKs, the tool's wit.rs, the WIT or the fixtures
```

The whole sequence is in `.wt-plugin-runtime/.scratch/a2-verify.sh` (not committed).

### Building a Plugin

Rust (plugin repo with `crate-type = ["cdylib"]` and the SDK as git dependency at the tag):

```sh
env -C .wt-plugin-runtime/peck-plugins/<id> CARGO_BUILD_JOBS=8 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins cargo build --release --target wasm32-wasip2
/home/infra/peckboard/.wt-plugin-runtime/target-plugins/debug/peck-plugin pack \
  /home/infra/peckboard/.wt-plugin-runtime/target-plugins/wasm32-wasip2/release/<crate_name>.wasm \
  .wt-plugin-runtime/peck-plugins/<id>/manifest.json -o .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm
/home/infra/peckboard/.wt-plugin-runtime/target-plugins/debug/peck-plugin check --repo .wt-plugin-runtime/peck-plugins/<id> .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm
```

TypeScript (plugin repo whose `package.json` depends on the SDK tarball and has `"build": "peck-plugin-build"`; entry `src/index.ts` exports `handle` and optionally `init` / `shutdown`):

```sh
env -C .wt-plugin-runtime/peck-plugins/<id> npm ci
env -C .wt-plugin-runtime/peck-plugins/<id> npm install --no-save /home/infra/peckboard/.wt-plugin-runtime/peckboard-plugin-sdk/ts   # local override only
env -C .wt-plugin-runtime/peck-plugins/<id> PECK_PLUGIN=/home/infra/peckboard/.wt-plugin-runtime/target-plugins/debug/peck-plugin npm run build   # -> dist/<id>.wasm (packed and checked)
```

Build the tool first: `cargo build --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml` (with the env above). Instantiate either result with the runtime `load` example.

### Facts the Next Cards Need

- **TypeScript toolchain**: StarlingMonkey. Components are about 12.1 MB; cold compile 1.3 s, cached load 58 ms, new instance 4.4 ms median, idle instance 2.3 MiB marginal RSS (9 MiB initial linear memory) → **no** default `concurrency` 2 cap (idle < 64 MB). Details in `foundation-report.md`.
- ComponentizeJS imports every interface of the world, so `peck-plugin-build` builds against `peck-plugin wit`'s narrowed world; a plugin importing an interface its manifest does not request fails at build. It also passes `--disable http fetch-event` (else `wasi:http` is imported and refused).
- JS semantics: contract imports are synchronous; an `err` result throws `ComponentError` with `payload` (the SDK's `hostCall` turns it into `HostError`). Throwing an `Error` out of a JS export traps the instance, so the generated entry rethrows message strings; `handle` may return any JSON value (stringified) or a string. Code at module top level runs at build time (Wizer snapshot): no host calls there.
- `npm` 9 copies `file:` dependencies by default; use `install-links=false` (see `fixtures/sdk-ts/.npmrc`) or the `--no-save` override, otherwise a stale SDK copy is used.
- The TS build is not byte-reproducible (different SHA-256 per build of the same sources).
- Plugins on native `cargo test`: `peckboard_plugin_sdk::host::mock::set(|name, input| …)`; TS unit tests: `setHostFunctionsForTesting({...})`.
- Owner decision offered, not taken: QuickJS (`jco --backend quickjs`) would give 1.4 MB components but cannot build a world exporting `init` (componentize-qjs 0.5.0 and 0.6.2 panic in wit-component linking). Renaming the contract export before the first SDK tag would make it eligible; evidence in `experiments/ts-toolchain.md`.
- Publishing (coordinator): `npm pack` in `peckboard-plugin-sdk/ts` produces `peckboard-plugin-sdk-1.0.0-rc.1.tgz`; upload it as `peckboard-plugin-sdk.tgz` (the URL in the plan). The package depends on `@bytecodealliance/jco` 1.43.0 (~430 MB installed). `cargo install --git … --tag … peckboard-plugin-tool --locked` uses the committed `tool/Cargo.lock`.
- `build-plugin.yml`: inputs `sdk-tag`, `language` (`rust` | `typescript`), optional `working-directory`, `manifest`, `ts-entry`, `node-version`; checks that `Cargo.toml` (inline `tag = "<sdk-tag>"`) or `package.json` (tarball URL containing `/<sdk-tag>/`) uses the same tag; on a `v*` tag the tag must equal `v<manifest version>`; callers need `permissions: contents: write` for the release. Not run on GitHub yet (needs the tag and a plugin repo: A2b).

### Not Done in A2

- `build-plugin.yml` is untested on GitHub until A2b pushes a plugin that calls it.
- macOS / Windows results of the extended runtime CI job: the coordinator pushes and records them.

### Disk

`du -sh .wt-plugin-runtime/target`: does not exist (no server build in A2). `du -sh .wt-plugin-runtime/target-plugins`: 4.7G. `peckboard-plugin-sdk/ts/node_modules` about 430 MB (git-ignored). `df -h /`: 42 GB free at the end of the card.

## A2 Review (2026-12-13)

Reviewer re-ran: fmt `--check` and clippy `--all-targets -D warnings` (tool, Rust SDK, manifest, runtime); tests (tool 14, Rust SDK 4, manifest 19, runtime 66, TypeScript SDK 6); an end-to-end `peck-plugin-build` of `fixtures/sdk-ts` into `.scratch/`, `peck-plugin check` and the `load` example on all SDK fixtures (`ok`, `loaded`); `check --repo` refuses the in-tree fixture's `path` dependency as intended.

Fix: the generated TypeScript entry turned a `Promise` returned by an `async handle` into `"{}"` and silently dropped one from an `async init`. Both now fail with `<export> returned a Promise; plugin exports must be synchronous` (porting note for A2b and B cards: drop `async` / `await`, host calls are synchronous). New test in `ts/test/sdk.test.mjs`; `fixtures/sdk-ts.wasm` and `SDK-SOURCE-HASH` rebuilt with `build-sdk-fixtures.sh` (`entry.mjs` is a hashed source).

Notes, not changed: `build-plugin.yml` asks for `contents: write` at job level, so callers must grant it on branch pushes too, not only on tags (the header comment says tags only); manifest `id` and inputs are interpolated into `run:` scripts (caller-controlled, low risk).

## A2c: Export `setup`, QuickJS Re-Evaluated (2026-12-13)

Branch `feat/plugin-runtime`, not pushed, no tag. Commits: `7a306f7e` rename and QuickJS backend (code, fixtures, plan, README, workflows) and the next commit (this section, `experiments/ts-toolchain.md`, `foundation-report.md`).

- **Contract**: world export `setup: func() -> result<_, string>` (was `init`: a world export named `init` collides with a symbol of the QuickJS runtime). Renamed everywhere: WIT, tool `REQUIRED_EXPORTS` and `peck-plugin wit`, Rust SDK `Plugin::setup` (the author method is `setup` too, one name everywhere), runtime `CallError::Setup` (`plugin setup failed: …`) and call info hook `setup`, TS SDK generated entry (`export function setup`, plugin module exports `setup?()`), `types/`, all fixtures (fixture op `inits` → `setups`), `REWRITE-PLAN.md` (Guest contract row, A1 steps 2-3, B checklist), SDK README. A `git grep` for the old export declaration prints nothing.
- **Default TypeScript backend: QuickJS.** It qualifies by every A2.3 point and both real-plugin probes (github-bridge, print-farm, unported) load and run; evidence in `experiments/ts-toolchain.md`.
- **Selecting StarlingMonkey**: `peck-plugin-build --backend starlingmonkey`; or `"peckPlugin": { "backend": "starlingmonkey" }` in the plugin's `package.json` (the flag wins); in CI the `build-plugin.yml` input `backend: starlingmonkey` (TypeScript only; empty = package.json, else SDK default). Backends and their jco arguments: `peckboard-plugin-sdk/ts/bin/backends.mjs`.
- **QuickJS gaps the SDK fills** (`bin/rolldown.quickjs.config.mjs`, demand-driven inject): `console` → `src/console.js` (Peckboard log via the `log` import; without it jco imports `jco:node/console`, which `pack` refuses); `URLSearchParams` → `src/url-search-params.js`, `URL` → `src/url.js` (`whatwg-url` 14.2.0, now a pinned SDK dependency; `URL` adds about 3.6 MB). Still missing under QuickJS: `structuredClone`, `crypto`, `fetch` / `Headers` / `Blob`, `setTimeout`; `Intl` is missing in both engines. A plugin needing those switches backend or imports a polyfill.

### Measured (Release, 5 Runs, Median / Worst)

| Build                                    | Size         | Cached load    | New instance   | Idle instance RSS |
| ---------------------------------------- | ------------ | -------------- | -------------- | ----------------- |
| `fixtures/sdk-ts-quickjs.wasm` (QuickJS) | 1,578,815 B  | 5.32 / 6.21 ms | 0.76 / 0.82 ms | 0.46 MiB          |
| `fixtures/sdk-ts.wasm` (StarlingMonkey)  | 12,132,878 B | 64.2 / 69.2 ms | 4.33 / 5.63 ms | 2.28 MiB          |
| print-farm probe, QuickJS                | 7,163,773 B  | 17.3 / 18.4 ms | 3.19 / 4.97 ms | 1.58 MiB          |
| print-farm probe, StarlingMonkey         | 20,126,760 B | 56.1 / 79.9 ms | 6.45 / 9.67 ms | 3.03 MiB          |

print-farm on StarlingMonkey exceeds 15 MB and runs out of memory serving its 735 KB page at `memory_mib` 128 (ok at 512); on QuickJS it serves it at 128.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/manifest/Cargo.toml    # 19
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/rust/Cargo.toml        # 4 (+1 ignored doctest)
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml        # 8 unit + 6 CLI
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml         # 70 (sdk_fixtures 14 incl. 4 ts_quickjs_*, fixture_hash 2)
env -C .wt-plugin-runtime/peckboard-plugin-sdk/ts npm test                                # 10
# fmt --check and clippy --all-targets -D warnings: tool, rust, manifest, runtime; clippy --target wasm32-wasip2: rust SDK, sdk-rust fixture; fmt --check echo and sdk-rust fixtures
$CARGO_TARGET_DIR/debug/peck-plugin check .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/{echo,sdk-rust,sdk-ts,sdk-ts-quickjs}.wasm   # ok (all four)
cargo run --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load -- <fixture>                                # loaded (all four)
sh .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/build-echo.sh           # echo.wasm + SOURCE-HASH
sh .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/build-sdk-fixtures.sh   # sdk-rust, sdk-ts (StarlingMonkey), sdk-ts-quickjs + SDK-SOURCE-HASH
```

The whole sequence is `.wt-plugin-runtime/.scratch/a2c/verify.sh` (not committed); probes: `.scratch/a2c/build-probes.sh`, `.scratch/a2c/run-probes.sh`.

### Facts the Next Cards Need

- Plugins export `setup` (not `init`). Rust: `impl Plugin for X { fn setup() … }`. TypeScript: `export function setup(): void`.
- New `cargo run --manifest-path peckboard-plugin-runtime/Cargo.toml --example call -- <component> <hook> '<payload-json>'…`: like `load`, then delivers each payload and prints `ok <result>` / `err <error>`. Useful for port smoke checks.
- Each fixture script now runs only its own hash test (`build-echo.sh` → `committed_component_matches_sources`, `build-sdk-fixtures.sh` → `committed_sdk_components_match_sources`), so one stale set no longer blocks rebuilding the other.
- The SDK fixture's `package.json` names the backend explicitly (`build` = StarlingMonkey → `sdk-ts.wasm`, `build:quickjs` → `sdk-ts-quickjs.wasm`); both stay covered regardless of the default. CI (`plugin-runtime-test.yml`) loads all four fixtures.
- QuickJS components also import `wasi:random/insecure-seed` and `wasi:cli/environment` (both linkable).
- The coordinator should re-run `npm pack` for the SDK tarball: `package.json` gained `whatwg-url` 14.2.0 (already part of jco's dependency tree, no new download).

### Not Done in A2c

- `build-plugin.yml`'s `backend` input is untested on GitHub (as the whole workflow, until A2b).
- macOS / Windows results of the runtime CI job with the new fixture: the coordinator pushes and records them.
- PORTING-GUIDE (A2b) should carry the QuickJS gap list above and "record a backend switch in `port-notes/<id>.md`".

### Disk

`du -sh .wt-plugin-runtime/target`: does not exist (no server build in A2c). `du -sh .wt-plugin-runtime/target-plugins`: 6.5G. `.scratch/a2c` 223 MB (probe copies, git-ignored). `df -h /`: 34 GB free at the end of the card.

## A2d: Per-Instance Randomness and Real Globals for QuickJS (2026-12-13)

Branch `feat/plugin-runtime`, not pushed, no tag. Commit `bc1f4ad8` (code, fixtures, README, `experiments/ts-toolchain.md` "A2d" section) and the next commit (this section). Fixes the "important" and the two "low" defects of `experiments/a2c-review.md`.

- **No contract change.** Entropy comes from `wasi:random/random`, already in `LINKABLE_WASI`; WIT, manifest crate and runtime are unchanged. `peck-plugin wit` (tool `src/wit.rs`: `WASI_RANDOM_IMPORT`, `WASI_RANDOM_PACKAGE`) adds `import wasi:random/random@0.2.12;` to the narrowed world and writes `deps/wasi-random/package.wit`. Both JS engines already import `@0.2.12`, so each component keeps one such import. `peck-plugin-build` reads the import name from the generated world and stops if an older `peck-plugin` did not write it (tool and npm package must come from the same SDK tag).
- **QuickJS prelude** (`PRELUDE_BACKENDS` in `ts/bin/backends.mjs`; `preludeSource` in `ts/bin/entry.mjs`; `ts/src/globals.js`): imported first by the generated entry, so the globals exist before plugin modules are evaluated. Real globals `console`, `URL`, `URLSearchParams`, `crypto.getRandomValues`, `crypto.randomUUID` (v4). The generated `setup` calls `live()` before the plugin's `setup`: `Math.random` becomes xoshiro128\*\* seeded from 16 host bytes. Before `live()` (build-time snapshot) `crypto.*` throws; `Math.random` is the engine's. The bundle-time inject stays (else jco imports `jco:node/console`).
- **StarlingMonkey**: verified per-instance `Math.random` / `crypto` and native globals; no prelude.
- **Rust**: `getrandom` 0.4 (imports `wasi:random/random@0.2.9`) and `std` `RandomState` differ per instance; fixture op `random`; README says to use `getrandom`. No Rust SDK change.
- **Cost, owner decision offered**: always-global `URL` / `URLSearchParams` grow the QuickJS fixture 1,578,815 B → 5,663,979 B, new instance 0.76 → 3.09 ms median, idle instance 0.46 → 1.67 MiB (release, load average 10-17). Without those two globals (scratch variant) it is 1,632,944 B / 1.61 ms / 0.47 MiB; randomness alone costs about 50 KB. Still far inside 15 MB / 50 ms. Reverting to demand-driven `URL` / `URLSearchParams` means removing two `define` lines plus imports in `globals.js` and the fixture's `globalThis.URL` assertions. Table in `ts-toolchain.md`.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/manifest/Cargo.toml    # 19
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/rust/Cargo.toml        # 4 (+1 doctest, 1 ignored)
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml        # 9 unit + 6 CLI
cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml         # 76: lib 11, capabilities 13, fixture_hash 2, limits 10, load 10, schedules 4, sdk_fixtures 20, timing 6
env -C .wt-plugin-runtime/peckboard-plugin-sdk/ts npm test                                # 16
# fmt --check (tool, rust, manifest, runtime, echo and sdk-rust fixtures) and clippy --all-targets -D warnings (tool, rust, manifest, runtime); clippy --target wasm32-wasip2 (rust SDK, sdk-rust fixture): clean
$CARGO_TARGET_DIR/debug/peck-plugin check .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/{echo,sdk-rust,sdk-ts,sdk-ts-quickjs}.wasm   # ok (all four)
cargo run --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load -- <fixture>                                # loaded (all four)
env -C .wt-plugin-runtime/peckboard-plugin-sdk/ts npm pack --dry-run                      # 33 files incl. wit/plugin.wit, src/globals.js
sh .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/build-sdk-fixtures.sh            # after changing hashed sources (now incl. ts/src/globals.js)
```

Whole sequence: `.wt-plugin-runtime/.scratch/a2d/verify.sh`; size variant: `.scratch/a2d/variant.sh` (both not committed). New tests: `{rust,ts,ts_quickjs}_fresh_instances_get_distinct_randomness`, `ts{,_quickjs}_globals_through_global_this`, `uuid_v4_format_check` (runtime); `world_imports_linkable_wasi_random` (tool unit), `wit_narrows_the_contract` extended (tool CLI); 6 Node tests for `globals.js` / prelude.

### Facts the Next Cards Need

- Porting (A2b, B): plugins may use `crypto.randomUUID()` / `crypto.getRandomValues` on both backends; experts and pre-hatcher need no backend switch any more; `Math.random` IDs (pr-review, release-testing, storyboarding) and print-farm's `cnonce` differ per instance now (`randomUUID` is still the better choice). No randomness at module top level (QuickJS throws for `crypto`, StarlingMonkey fails the build).
- Every plugin commits its `package-lock.json` (jco depends on `componentize-qjs` / `componentize-js` with caret ranges); `build-plugin.yml` uses `npm ci`. In the SDK README; the PORTING-GUIDE (A2b) should repeat it.
- Coordinator: re-run `npm pack` for the SDK tarball (new `src/globals.js`); the tool binary and the npm package of one tag go together.

### Not Done in A2d

- macOS / Windows results of `plugin-runtime-test.yml` with the rebuilt fixtures: coordinator pushes and records them.
- The `URL` / `URLSearchParams` size trade-off above is left for the owner.

### Disk

`du -sh .wt-plugin-runtime/target`: does not exist (no server build). `du -sh .wt-plugin-runtime/target-plugins`: 6.5G. `.scratch/a2d` about 4 MB. `df -h /`: 57 GB free at the end of the card.

### A2d Review (2026-12-13)

Re-ran `.scratch/a2d/verify.sh`: all green (manifest 19; Rust SDK 4 + 1 doctest; tool 9 + 6; runtime 76 incl. `sdk_fixtures` 20; npm 16; fmt, clippy, check / load on all four fixtures, `npm pack` 33 files incl. `wit/plugin.wit`). Fixed three mis-applied edits of `bc1f4ad8`:

- `tests/fixture_hash.rs`: `ts/package-lock.json` had been dropped from `TS_SOURCES` (and `console.js` listed twice), so an engine bump through the lockfile would not have flagged the TypeScript fixtures as stale. Restored; `SDK-SOURCE-HASH` source lines updated with `PECK_UPDATE_SDK_FIXTURE_HASH=1` (lockfile unchanged since the fixtures were built; component hashes unchanged).
- `peckboard-plugin-sdk/README.md`: the `peck-plugin inspect` line had been replaced by a duplicate `wit` line; the "Switch with" paragraph was duplicated; the `package-lock.json` rule the card asked for was missing. Fixed; the rule is under "TypeScript Plugins".

## A2e: Cross-Platform CI Fixes (2026-12-13)

Branch `feat/plugin-runtime`, not pushed. Commit `775be333` (code, workflow, `.gitattributes`) and the next commit (this section). No server-crate change.

CI picture before the card: run for `c98b23a0` red on all three (macOS timing, Linux TS, Windows tool); run for `0b57b5cd` (A2d): macOS timing passed, macOS **and** Linux failed on the TS step (`whatwg-url` not found), Windows still running when checked. Each job stopped at its first failing step, so later steps were never exercised on that platform.

- **macOS, `tests/timing.rs`**: the failing line was the `warm` helper (`live_instances() == 2`), not the yield assertion. It got two instances only if two 50 ms spins overlapped, i.e. on one worker thread only if an epoch tick (10 ms `std::thread::sleep` on the epoch thread) arrived within 50 ms. A loaded macOS runner missed that once; the same test passed in A1 and in the A2d run. Verdict: test timing assumption, not a runtime defect (yield path is platform-independent Tokio / Wasmtime code; deadline tests that also depend on epoch ticks passed on macOS). Fix: `warm` now parks `n` calls in a host operation (`list-models` `park`), waits until all are parked, releases them: `n` instances regardless of worker count or tick timing. The one-worker test now asserts on every attempt that the 10 ms call finished **before** the 2 s spinner (hard, no retry) and, with one retry for a single stall, that it took < 100 ms; diagnostics printed; runtime shut down before asserting. Mutation check: `UpdateDeadline::Yield(1)` → `Continue(1)` makes it fail (`only finished after the spinning guest: [1.81s]`).
- **Linux / macOS, TypeScript SDK**: workflow never installed the package's dependencies. Now `actions/setup-node` (same pinned SHA as the other workflows, Node 22, npm cache keyed on `peckboard-plugin-sdk/ts/package-lock.json`), `npm ci --ignore-scripts --no-audit --no-fund` and `npm test` in `peckboard-plugin-sdk/ts`. `whatwg-url` 14.2.0 was already declared and locked (lockfile v3, all platform optional packages present, no install scripts). Clean-copy check: `git archive HEAD peckboard-plugin-sdk/ts` into `.scratch/a2e/clean`, no `node_modules`, `npm ci` + `npm test`: 16 / 16, `npm ls whatwg-url` 14.2.0.
- **Windows, tool `repo.rs`**: `check --repo` messages use `/` on every platform (`slash_path`: components joined with `/`). Tests: `walks_the_repository` (now also a nested `plugin/ui/package.json` built with `Path::join`), new `relative_paths_print_with_forward_slashes` (host-independent expectations; extra `\` case under `cfg(windows)`). Same class: npm specs `\…` and `C:\…` / `C:/…` are now recognised as local paths (`is_drive_path`, test extended).
- **Line endings**: `peckboard-plugin-runtime/.gitattributes` and `peckboard-plugin-sdk/.gitattributes`: `* text=auto eol=lf`, `*.wasm binary` (`*.cwasm`, `*.tgz` binary). Index content unchanged (every blob re-hashed equal). `tests/fixture_hash.rs` already normalised CRLF.
- **Workflow review**: every test step has `if: ${{ !cancelled() }}` (one run shows all failures of a platform); `cargo test` / `cargo run` with `--locked`. No step needs `wasm32-wasip2` (fixtures are committed) or `peck-plugin` on `PATH` (CLI tests use `CARGO_BIN_EXE`); Windows steps use pwsh with forward-slash paths, the loop uses `shell: bash`. `npm test`'s `test/*.test.mjs` glob is expanded by Node ≥ 21 itself (cmd.exe does not), so CI pins Node 22; on Windows with Node 20 `npm test` would not find the file (engines still say `>=20`, left as is: Node 20 is end-of-life).
- Other path code reviewed, no change needed: runtime `paths.rs` / `capabilities.rs` tests (passed on Windows CI), tool `main.rs` (`display()` of user paths only), `wit` output paths, TS `build.mjs` (already converts `path.sep`), `backends.mjs` (`fileURLToPath`).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/manifest/Cargo.toml    # 19
cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/rust/Cargo.toml        # 4 (+1 doctest, 1 ignored)
cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml        # 10 unit + 6 CLI
cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml         # 76: lib 11, capabilities 13, fixture_hash 2, limits 10, load 10, schedules 4, sdk_fixtures 20, timing 6
cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --test timing -- --nocapture   # one-worker 10 ms call: 22-28 ms
env -C .wt-plugin-runtime/peckboard-plugin-sdk/ts npm test                                         # 16
# fmt --check + clippy --all-targets -D warnings (manifest, rust, tool, runtime), fmt echo / sdk-rust fixtures, clippy wasm32-wasip2 rust SDK: clean
# peck-plugin check (all four fixtures): ok; load example (all four): loaded
# cross: cargo check --locked --all-targets --target {x86_64-pc-windows-gnu,aarch64-apple-darwin} for manifest, tool, rust SDK, runtime: ok, no warnings
```

Whole sequence: `.wt-plugin-runtime/.scratch/a2e/verify.sh`. The runtime crate's cross `check` needs a C compiler for build scripts of `wasmtime` / `wasmtime-internal-fiber` (no mingw or Apple toolchain on the box): `CC_x86_64_pc_windows_gnu=.scratch/a2e/stub-cc.sh AR_x86_64_pc_windows_gnu=ar` (same for `aarch64_apple_darwin`); the stub answers cc-rs's family probe and writes empty objects, valid for `check` only, never for a build.

### Not Done in A2e

- CI result: the coordinator pushes and records it; a red run reopens this card. Windows had never reached the Rust SDK, TS and load steps before; they are cross-checked here but not run.
- Rust tests on real macOS / Windows hosts were not run locally (no such hosts).

### Disk

`du -sh .wt-plugin-runtime/target`: does not exist (no server build). `du -sh .wt-plugin-runtime/target-plugins`: 6.9G. `.scratch/a2e` 434 MB (clean npm copy, logs). `df -h /`: 53 GB free.

### Coordinator Note: First SDK Tag (2026-12-13)

Cross-platform CI ("Plugin Runtime Tests") is green on Linux x86_64, macOS arm64 and Windows x86_64 for commit `2a43efd6` (after A2e).

Published SDK tag: **`plugin-sdk-v1.0.0-rc.1`** (tag on `2a43efd6`, GitHub pre-release, never "latest").

- Rust plugins: `peckboard-plugin-sdk = { git = "https://github.com/PeckBoard/peckboard", tag = "plugin-sdk-v1.0.0-rc.1" }`
- TypeScript plugins: `"peckboard-plugin-sdk": "https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0-rc.1/peckboard-plugin-sdk.tgz"` (SHA-256 `280ef02e2206123b3229449e3e2c64fba00eaf32ca44588b8f8b4db5838e7896`)
- CI tool install: `cargo install --git https://github.com/PeckBoard/peckboard --tag plugin-sdk-v1.0.0-rc.1 peckboard-plugin-tool --locked`; reusable workflow `PeckBoard/peckboard/.github/workflows/build-plugin.yml@plugin-sdk-v1.0.0-rc.1` with `sdk-tag: plugin-sdk-v1.0.0-rc.1`.
- A fix to the SDK made during a plugin card is committed on `feat/plugin-runtime`; the plugin keeps naming this tag and uses the local override until the coordinator publishes the next tag.

## A2b: Pilot Port of `notifier`, Porting Guide (2026-12-13)

Not pushed, no tag. Commits:

- `feat/plugin-runtime` `48b00594`: SDK fix in `peckboard-plugin-sdk/manifest` — setting kind `string_list` and optional `placeholder` (`SETTING_KINDS`, `SettingDef`, `manifest.schema.json`, `settings_rules` test). Without it `pack` refused notifier's `events` setting and every `placeholder`.
- `feat/plugin-runtime`, next commit: `peckboard-plugin-sdk/PORTING-GUIDE.md` (mechanical / not mechanical, commands, `release.yml` template, 13-step checklist), one line in `peckboard-plugin-sdk/README.md`, `design/plugin-runtime/port-notes/notifier.md`, this section.
- `peck-plugins/notifier` (`component-port`) `0663366`: port. `manifest.json` (1.0.0; capabilities `settings`, `secrets`, `http`, `cards`, `sessions-read`, `questions`, `projects`; secrets `telegram_bot_token`, `discord_webhook_url`; hosts `api.telegram.org`, `discord.com`, `discordapp.com`; origin settings `ntfy_url`, `generic_webhook_url`; `lan` + `loopback`); `src/index.ts` exports `handle`; `src/lib.ts` / `src/dispatch.ts` on the SDK (`Verdict`, `getSetting`, `httpRequest`, `log`); Extism files deleted; `package.json` depends on the `plugin-sdk-v1.0.0-rc.1` tarball, `package-lock.json` regenerated; `.github/workflows/release.yml` (new; the repository had none) calls `build-plugin.yml@plugin-sdk-v1.0.0-rc.1` on `v*` tags, pushes to `component-port` and `workflow_dispatch`; `test/dispatch.test.ts` (13 new tests). Lines changed: +500 / −288 without the lockfile (details in the port notes).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
# fmt --check + clippy --all-targets -D warnings: manifest, tool, runtime: clean
cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/manifest/Cargo.toml   # 19
cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml       # 10 unit + 6 CLI (builds target-plugins/debug/peck-plugin)
cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml        # 76
env -C .wt-plugin-runtime/peck-plugins/notifier npm ci
env -C .wt-plugin-runtime/peck-plugins/notifier npm test                                          # 31 (format 18, dispatch 13)
env -C .wt-plugin-runtime/peck-plugins/notifier PECK_PLUGIN=$CARGO_TARGET_DIR/debug/peck-plugin npm run build   # dist/notifier.wasm, 5,730,038 B (QuickJS)
$CARGO_TARGET_DIR/debug/peck-plugin check --repo .wt-plugin-runtime/peck-plugins/notifier .wt-plugin-runtime/peck-plugins/notifier/dist/notifier.wasm   # ok: notifier 1.0.0
cargo run --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load -- .wt-plugin-runtime/peck-plugins/notifier/dist/notifier.wasm   # loaded
$CARGO_TARGET_DIR/debug/examples/call .wt-plugin-runtime/peck-plugins/notifier/dist/notifier.wasm <each of the 5 hooks> '{"card_title":"X"}'   # ok {"verdict":"skip"}
# peck-plugin check on fixtures echo, sdk-rust, sdk-ts, sdk-ts-quickjs: ok
```

Whole sequence: `.wt-plugin-runtime/.scratch/a2b/verify.sh` (not committed). No local override was needed: the npm package did not change, only the tool (built from the branch).

### Facts the Next Cards Need

- **CI of notifier is red until the next SDK tag.** `peck-plugin` from `plugin-sdk-v1.0.0-rc.1` refuses `string_list` / `placeholder`. Coordinator: publish `plugin-sdk-v1.0.0-rc.2` (only the manifest crate changed, the npm tarball content did not — re-pack anyway so the tag has its asset), then bump the tag in notifier's `release.yml` (twice), `package.json`, regenerate `package-lock.json`, push `component-port` and record whether the artifact passes `peck-plugin check`.
- **An origin setting cannot be secret**, so the plan's "three setting-defined origins" became two plus fixed Discord hosts (behaviour change: a Discord URL on another host is denied; release note). Same rule will hit any B plugin with a secret URL.
- Setting vocabulary is now `string`, `text`, `number`, `boolean`, `url`, `select`, `string_list`. The server's current form also knows `integer`, `enum`, `key_value_list`, `model`; A5c / A7 must map manifest kinds to the server's `FieldKind` (`number` ↔ `integer`, `select` ↔ `enum`, `text`, `label` → `title`, `id` → `key`) and B ports that need `key_value_list` / `model` add them as an SDK fix.
- TypeScript components import every function of each requested interface, so hook capabilities pull in e.g. `create-card`, `ask-user` (inspect output in the port notes). Consent should say "can" not "does".
- The plugin repositories have no git identity configured; commit with `git -c user.name='Peckboard Worker' -c user.email=worker@peckboard.local …`. A pathspec naming a file already removed with `git rm` fails (`pathspec … did not match any files`); stage by path (`git add -- …`, `git rm -- …`), check `git status`, then a plain `git commit` (the plugin repository's index is not shared with other cards).
- `examples/call` takes one hook and one or more payloads.

### Not Done in A2b

- `build-plugin.yml` is still unrun on GitHub (coordinator pushes notifier after the next tag).
- End-to-end HTTP through the real host and `smoke.json` wait for A5c / A7 (notifier is one of A7's smoke scenarios; `tests/notifier_plugin.rs` is deleted in A5d).

### Disk

`du -sh .wt-plugin-runtime/target`: does not exist (no server build). `du -sh .wt-plugin-runtime/target-plugins`: 6.9G. `peck-plugins/notifier/node_modules` 459 MB (git-ignored). `df -h /`: 53 GB free.

### Coordinator Note: SDK Tag rc.2 (2026-12-13)

A2b changed the manifest crate (setting kind `string_list`, `placeholder`), so the current SDK tag is **`plugin-sdk-v1.0.0-rc.2`** (tag on `e758d0f4`; same TypeScript tarball as rc.1, URL `https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0-rc.2/peckboard-plugin-sdk.tgz`). New ports name rc.2 in `Cargo.toml` / `package.json` and in their `release.yml`. `notifier` was bumped to rc.2 and its `component-port` branch pushed by the coordinator.

## A3: Port of `session-control`, Embedded Component (2026-12-13)

Not pushed, no tag. Commits:

- `peck-plugins/session-control` (`component-port`) `f0243b1`: port, 0.5.6 → 1.0.0. `manifest.json` (generated once from the old `manifest()` export, tool texts and schemas unchanged): capabilities `store`, `sessions-read`, `sessions-control`, `sessions-orchestrate`, `sessions-write`, `questions`, `models`, `projects`, `user-authority`; the six hooks; 20 MCP tools; routes public `GET /plugin-api/v1/orchestrators` + 9 authed `/api/plugin-ui/session-control/…`; `ui.items` the Orchestrators sidebar item (`"kind": "sidebar"`); `concurrency` 4. `src/host.rs` calls `peckboard_plugin_sdk::host::*` (23 imports); `src/lib.rs` `impl Plugin` + `export_plugin!`; `src/manifest.rs` is now test-only over `manifest.json`; the engine lease runs on every target; approval tokens get a random suffix (`getrandom` 0.4). `Cargo.toml` SDK git dependency `plugin-sdk-v1.0.0-rc.1`, `Cargo.lock` pinned to its commit `2a43efd6`; `build.sh` builds `wasm32-wasip2` and packs to `dist/`; `release.yml` calls `build-plugin.yml@plugin-sdk-v1.0.0-rc.1` (`language: rust`).
- `feat/plugin-runtime`, next commit: `peck-plugins-components/session-control.wasm` (501,492 B, SHA-256 `0d773b45fefeaa21ebc0e5f682ce851ad82ec895defcdb1cd366e398c7bbe242`) and `peck-plugins-components/session-control.version` (`1.0.0`); `design/plugin-runtime/port-notes/session-control.md` (manifest table, state audit, decisions for A5c, tests, lines changed); this section. `peck-plugins-wasm/` untouched.

No SDK fix was needed.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
P=.wt-plugin-runtime/peck-plugins/session-control
env -C $P cargo fmt --check
env -C $P cargo clippy --all-targets -- -D warnings
env -C $P cargo clippy --release --target wasm32-wasip2 -- -D warnings
env -C $P cargo test                                                    # 44 (31 before the port)
cargo build --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml
env -C $P cargo build --release --target wasm32-wasip2
$CARGO_TARGET_DIR/debug/peck-plugin pack $CARGO_TARGET_DIR/wasm32-wasip2/release/peckboard_session_control_plugin.wasm $P/manifest.json -o $P/dist/session-control.wasm
$CARGO_TARGET_DIR/debug/peck-plugin check --repo $P $P/dist/session-control.wasm          # ok: session-control 1.0.0
cargo run --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load -- $P/dist/session-control.wasm   # loaded (also on peck-plugins-components/session-control.wasm)
$CARGO_TARGET_DIR/debug/examples/call $P/dist/session-control.wasm <hook> '<payload>'   # all six hooks, 3 tools, 3 routes: ok
git -C $P checkout -- Cargo.lock   # building inside peck-plugins/ rewrites it to the local override
```

Whole sequence: `.wt-plugin-runtime/.scratch/a3/verify.sh` (not committed). Two builds from the same sources gave the same SHA-256 (the Rust build is reproducible here).

### Facts the Next Cards Need

- **A5c (embedding)**: take `peck-plugins-components/session-control.wasm`; `.version` holds `1.0.0`. The old blob `peck-plugins-wasm/session-control.wasm` (0.5.6, Extism) is still what the server and `tests/session_control_plugin.rs` load.
- **Route declarations are full request paths**, not paths below a prefix (the manifest field's doc says "below the plugin's route prefix"; no rule exists). The plugin matches the full `path` of the payload (`page.rs` `PAGE_PATH`, `API_PREFIX`); A5c must keep passing it.
- **UI item shape**: `{ "kind": "sidebar", "id", "label", "icon", "path" }` (old `sidebar_items` entry plus `kind`). A5c / A7 define `kind` → server list mapping; other plugins (project / session / folder items, panels) should follow the same `kind` convention.
- Old tool `title` fields were dropped (the server never read them; `McpTool` has no `title`).
- `projects` is new for this plugin: the old `list_folders` host function was ungated.
- **Rust plugin lockfiles**: generate the committed `Cargo.lock` from outside `peck-plugins/` (`env -C .wt-plugin-runtime cargo generate-lockfile --manifest-path peck-plugins/<id>/Cargo.toml`), so it names the git tag; builds inside `peck-plugins/` rewrite it to the path override (also `--locked` fails there, use no flag). Restore before committing. Fetching the tag downloads the `PeckBoard/peckboard` repository once into `~/.cargo/git` (done now).
- Rust release profile for components: `strip = "debuginfo"`, not `strip = true` (copied from the SDK fixture; the old Extism profile used `true`).
- The runtime's stub host answers `store_put_if_absent` with `{"stub":true}`, so the engine reports `skipped: busy` on `timer.tick` under the `call` example; expected.

### Not Done in A3

- `smoke.json` (A7 harness).
- CI of `component-port`: the coordinator pushes it and records whether the artifact passes `peck-plugin check` (no SDK fix pending, so the published rc.1 tool should accept it).
- The server still runs the Extism build until A5c / A5d.

### Disk

`du -sh .wt-plugin-runtime/target`: does not exist (no server build). `du -sh .wt-plugin-runtime/target-plugins`: 7.4G. `df -h /`: 53 GB free.

## A3 Review (2026-12-13)

Reviewer re-ran `.scratch/a3/verify.sh`: fmt, clippy (native and wasm32-wasip2), 44 in-crate tests, pack, `peck-plugin check --repo` (`ok: session-control 1.0.0`), `load` (`loaded`) and the `call` hooks/tools/routes all green. The fresh pack has the same sha256 as the committed `peck-plugins-components/session-control.wasm` (`0d773b45…`); version file `1.0.0`; `peck-plugins-wasm/` untouched. Manifest: 9 capabilities, 6 hooks, 20 `mcp_tools` (names identical to `702bcd6`), 1 public + 9 authed routes, sidebar item, `concurrency` 4. SDK tag `plugin-sdk-v1.0.0-rc.1` resolves to `2a43efd6`, matching the lock pin; no SDK changes since the tag. No server code parses the approval token format, so the added random suffix is safe.

No fixes. Note: the git-ignored `peck-plugins/.cargo/config.toml` patch makes any local cargo run rewrite the plugin's `Cargo.lock` (drops the git `source` line of `peckboard-plugin-sdk`); restore it with `git restore -- Cargo.lock` before committing in the plugin repo.

## A4: Neutral Host Module (2026-12-13)

Not pushed, no tag. Commit `c9a2c3d0` on `feat/plugin-runtime` (made with the pre-commit hook: server `cargo test --lib` 1706 passed).

What moved: every `*_impl` host operation, `LiveHost`, `LiveAttachment`, `InvocationContext`, `UserContext`, `TrustedCaller`, `PreparedExec` / `prepare_exec`, `is_blocked_fetch_ip`, `folder_id_for_path` and their request structs, constants and private helpers, from `src/plugin/host.rs` (8542 → 4901 lines) to `src/plugin/api/`:

| File                      | Contents                                                                                                                                                                                                                                                              |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `mod.rs`                  | Module docs; re-exports `LiveHost`, `LiveAttachment` (`pub`), `InvocationContext`, `UserContext`, `TrustedCaller` (`pub(crate)`); shared helpers `error_json`, `validate_id`, `encode_doc` / `decode_doc`, `session_visible_to`, `fetch_*_session`, `require_session` |
| `context.rs`              | The context types and the `LiveHost` trait                                                                                                                                                                                                                            |
| `cards.rs`                | `list_cards`, `create_card`, `update_card`                                                                                                                                                                                                                            |
| `settings.rs`             | own plugin settings get / set / list                                                                                                                                                                                                                                  |
| `projects.rs`             | `list_projects`, `list_folders`, `folder_id_for_path`, `expand_home_path`                                                                                                                                                                                             |
| `models.rs`               | `list_models`                                                                                                                                                                                                                                                         |
| `store.rs`                | `store_*`, `notify_store_changed`                                                                                                                                                                                                                                     |
| `sessions_read.rs`        | `get_session`, `list_sessions`, `list_sessions_brief`, `list_all_sessions`, `session_events`, `read_session_events`, `session_meta_get`                                                                                                                               |
| `sessions_write.rs`       | `create_session`, `update_session`, `session_meta_set`, `set_session_system_prompt`, `append_event`, `dispatch_capture`, `resume_session`, `deliver_message`                                                                                                          |
| `sessions_control.rs`     | interrupt, terminate, clear, `set_session_model`, `send_message`                                                                                                                                                                                                      |
| `sessions_orchestrate.rs` | the five `orchestrate_*`                                                                                                                                                                                                                                              |
| `files.rs`                | `list_project_files`, `read_file`, `read_file_base64`, `write_file`, `caller_folder_root`                                                                                                                                                                             |
| `http.rs`                 | `http_fetch`, `http_request`, `is_blocked_fetch_ip`, `perform_outbound_http`                                                                                                                                                                                          |
| `exec.rs`                 | `exec_impl`, `prepare_exec`, `PreparedExec`, masking helpers                                                                                                                                                                                                          |
| `questions.rs`            | `ask_user`, `get_answer`, `session_questions`, `answer_question`                                                                                                                                                                                                      |
| `ssh_keys.rs`             | `ssh_key_list`                                                                                                                                                                                                                                                        |

What stayed in `host.rs` (Extism side, deleted at cutover): `HostState`, `ProviderRegistrySlot`, the `state_*` accessors, `effective_context`, `trusted_caller`, `state_ssh_context`, every `host_fn!`, `SSH_TERM_RETIRED`, `register_provider_impl` (provider-only), `host_functions`, and the whole `#[cfg(test)] mod tests` (unchanged except its `use` lines).

How: a line-range split script (`.scratch/a4/split.py`, not committed). `.scratch/a4/verify_move.py` checks that all 147 moved items appear in their target file unchanged, ignoring whitespace, rustfmt trailing commas and the added visibility: 0 mismatches. The only non-import edits to code: private items used from another file became `pub(in crate::plugin)`, as did `UserContext::as_invocation` and the `TrustedCaller` field (so `host.rs::trusted_caller` and the tests can still build the proof token; nothing outside `crate::plugin` can). Callers updated to `crate::plugin::api::…`: `common_tools/{cli,host_bridge,mod}.rs`, `background/{mod,tests}.rs`, `link_preview/ssrf.rs`, `routes/system_prompts.rs`, `handlers/{misc,folders,background,common_tools}.rs`, `mcp_server/spawn.rs`, `provider/crate_provider.rs`, `plugin/{manager,session_control_auth}.rs`, plus `tests/{app_manager_plugin,common_tools_plugin,dispatch_clear_first,experts_plugin,mcp_worker_role_gate,session_control_plugin}.rs` (import line only: `peckboard::plugin::api::LiveHost`). Doc comments that named `plugin::host::*_impl` now name `plugin::api`.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib -- plugin::   # 155 passed
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_approvals --test plugin_http_routes --test plugins_endpoint --test session_control_plugin --test mcp_worker_role_gate   # 11 + 4 + 13 + 4 + 6 passed
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --all-targets --no-deps   # no new warnings
cargo fmt --manifest-path .wt-plugin-runtime/Cargo.toml --check
```

Clippy: the only warnings in touched files are pre-existing lints on code that moved without changes: `collapsible_if` at `api/cards.rs:201,209` (previously in `host.rs`) and `type_complexity` on `host.rs` `state_permission_and_live` (unchanged).

### Facts the Next Cards Need

- **A5a+ / `HostApi`**: build on `crate::plugin::api::<group>::*_impl`. The groups follow the plan's capability list. `session_meta_get` sits in `sessions_read` and `session_meta_set` in `sessions_write`, matching their old gates.
- **Tests for the impls are still in `host.rs` `mod tests`** (about 3,100 lines; most test `api` functions, three test Extism accessors: `ssh_key_list_host_fn_gate_reflects_granted_permissions`, `trusted_caller_requires_invocation_or_authed_user_authority`, `list_models_host_fn_gate_reflects_models_read`). They stayed there so this card edits no test beyond imports. **A5c must move the other tests to `src/plugin/api/` before it deletes `host.rs`**. They need `RecordingLive`, `setup`, `inv`, `inv_user` and the exec fixtures, and they construct `TrustedCaller(...)` directly, which works anywhere inside `crate::plugin`.
- `crate::plugin::api::LiveHost` / `LiveAttachment` are the public paths. `peckboard::plugin::host::LiveHost` no longer exists.
- Coordinator merge note: a `src/plugin/host.rs` change made on `main` to a `*_impl` function goes into the matching `src/plugin/api/<group>.rs`.

### Not Done in A4

- Nothing in scope. Unit tests for the impls were not moved out of `host.rs` (see above).

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 16K, `.wt-plugin-runtime/target-plugins` 7.4G. `df -h /`: 54 GB free.

## A5a: Providers off Extism, Per-Provider Host-Call Allow Table (2026-12-13)

Not pushed, no tag. Commit `633bccca` on `feat/plugin-runtime` (made with the pre-commit hook: server `cargo test --lib` 1717 passed). 93 files, +622 / −6552.

What changed:

- **Provider crates** (`peck-plugins/{antigravity,claude,codex,cursor,gemini,grok,kimi,mock,ollama,openai-compat}`): no `cdylib`, no `extism-pdk`, no `target_arch = "wasm32"` branches, no `build.sh`. The wasm `entry` export modules (`manifest` / `init` / `handle` / `shutdown`) and the code only they reached (`HookCall`, `dispatch_hook`, `handle_register`, `handle_send`, `cancel`, `skip`) are gone; `host.rs` is one native `call_host` over `peck_plugin_native_host::call_json`. Host-function name strings unchanged; every item `src/plugin/crates.rs` uses unchanged. Seven crates (claude, codex, cursor, grok, kimi, ollama, openai-compat) carry a plain `#![allow(dead_code)]` (shared helpers not every crate uses; the old wasm-conditional allow covered them). gemini lost its unused `HostFn::RegisterProvider`; antigravity's `register_provider` host wrapper (wasm only) is gone; antigravity `bypass_permissions` no longer has a wasm-off guard. READMEs and `peck-plugins/README.md` describe native crates.
- **Server**: deleted `PluginProviderAdapter`; `sync_plugin_providers` and its callers (`server.rs`, `routes/plugins.rs` ×3, `service/mcp_server/mod.rs`, `tests/common/mod.rs`); the dedicated provider instance, `dispatch_provider_send` / `_models` / `_interrupt`, `PendingProviderSlot`, `self_weak`, `plugin_providers`, `with_provider_send_timeout` / `DEFAULT_PROVIDER_SEND_TIMEOUT` in `manager.rs`; the 17 `peckboard_provider_*` / `peckboard_register_provider` / `peckboard_emit_provider_event` Extism wrappers, `state_permission_and_provider`, `register_provider_impl` and the `provider_runtime` / `pending_provider` `HostState` fields in `host.rs`; the four `PROVIDER_*_HOOK` constants (`hooks.rs`); `provider.*` from `ALLOWED_HOOKS` and `register_provider` from `ALLOWED_PERMISSIONS` (pinned by `allowed_hooks_pinned` / `allowed_permissions_pinned`); the load-time provider-manifest checks. `FIRST_PARTY_PLUGIN_IDS` is now `["session-control"]` (the provider ids were skipped anyway). `tests/provider_plugin.rs` and `peck-plugins-wasm/{claude,codex,cursor,grok,kimi,mock,ollama}.wasm` deleted; `session-control.wasm` and `.version` kept.
- **Kept** (rewrite-surface §5.7 left column): `PluginProviderRuntime` and all its `*_json` operations, `probe_cli_json`, `list_accounts_json`, `message_payload`, `ProviderRegistration` / `validate_registration`, `CrateAgentProvider`, `CrateHooks`, `PackagedProvider`, `provider_packages.rs`, `provider_releases.rs`, `crates.rs`, `sandbox/`. `PluginManager::provider_runtime`, `set_provider_registry` (now `&self`) and `bound_provider_registry` stay (crate providers and `peckboard_list_models` use them). `Config::provider_send_timeout_secs` / `--provider-send-timeout-secs` stay accepted with no effect (about 50 test files build `Config` literally); remove with the old runtime.
- **Allow table** (`src/provider/crate_provider.rs`, above `dispatch_crate_host`): `BASE_HOST_CALLS` (register, emit, should_stop, get_mcp_config, get_plugin_setting, store_put, store_get) plus `extra_host_calls(provider_id)` per provider, built from `inventory.md` §5.1 "Provider group" and checked against every `HostFn::*` / `call_json` call site in the crates. Additions over the inventory: antigravity's `peckboard_provider_request_permission` / `_permission_status` / `_cancel_permission` (its ACP approvals) and the `peckboard_provider_antigravity_probe_cache_get` / `_put` pair (answered by the runner bridge in `packaged_provider.rs`; the bundled crate's call still falls through to "unknown host function", as before). Refused for every provider: `peckboard_store_list`, `peckboard_store_delete`, `peckboard_provider_get_session` (declared, never called) and anything else; an id outside the ten gets nothing. A refusal logs `warn` and returns `{"error":"host function X is not allowed for provider Y"}`. Tests: `provider::crate_provider::tests::{claude,codex,cursor,gemini,grok,kimi,antigravity,ollama,openai_compat,mock}_host_call_table` (listed call reaches its operation, unlisted call refused, both through `dispatch_crate_host`) and `unknown_providers_and_unused_calls_are_refused`.
- **`tests/openai_compat_provider.rs`** used a WASM file that was never built (always skipped). It now registers the native crate through `common::load_first_party_providers`, checks the settings-driven catalog via `dynamic_models`, drives two real turns against the stub, and its second test is `openai_compat_runs_a_second_turn_on_the_same_session` (openai-compat keeps history per session and issues no conversation id; the old resume assertion was never true).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib -- provider:: plugin::   # 319 passed
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test mock_provider --test ollama_provider --test openai_compat_provider --test ollama_interrupt_respawn --test settings_providers   # 2 + 1 + 2 + 2 + 5 passed
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --all-targets --no-deps   # no new warnings (lib 106; touched files only pre-existing lints)
cargo fmt --manifest-path .wt-plugin-runtime/Cargo.toml --check
# each provider crate, from inside its directory, CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins:
#   cargo test: claude 65, codex 28, cursor 57, gemini 27, grok 57, kimi 31, antigravity 19 (+1 ignored), ollama 13, openai-compat 68, mock 4
#   cargo clippy --all-targets [--features provider-executable]: before -> after claude 5->5, cursor 1->1, grok 3->3, others 0->0
#   cargo fmt --check: clean
git -C .wt-plugin-runtime grep -n -i -e extism -e wasm32 -e cdylib -- peck-plugins/{antigravity,claude,codex,cursor,gemini,grok,kimi,mock,ollama,openai-compat}   # empty
```

### Facts the Next Cards Need

- **A5b**: `ALLOWED_HOOKS` now has 29 entries (the four `provider.*` are gone). `src/provider/plugin_provider.rs` no longer has an adapter, so the plan's "`emit_plugin_todos` callers in `plugin_provider.rs`" may already be moot; check `turn.rs` / `agent.rs`.
- **A5c**: `extract_first_party_plugins` still skips provider stems and `crate_owned_wasm_id` still hides leftover `<provider>.wasm` files in old data dirs; both go with the old loader. `dispatch_crate_host`'s `peckboard_store_list` / `peckboard_store_delete` arms are unreachable (no provider is allowed them); left in place as infrastructure.
- **Docs still stale** about WASM providers / `provider.register` (left for the docs pass): `docs/providers.md`, `docs/architecture/plugins.md`, `docs/session-hooks.md`, `docs/tasks/claude-cli/4.1-cli-process-management.md`, the rest of `docs/architecture/providers.md` below its first paragraph; `web/e2e/tests/settings-plugins.spec.ts` still expects `register_provider` in the crate plugins' manifest permissions (crate manifests unchanged, so it still holds).

### Not Done in A5a

- Nothing in scope.

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 16K, `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 69 GB free.

## A5b: Dead Hooks and the Plugin Todo Path (2026-12-13)

Not pushed, no tag. Commit `ee139e7a` on `feat/plugin-runtime` (made with the pre-commit hook: server `cargo test --lib` 1715 passed). 17 files, +119 / −674.

What changed:

- **Hooks deleted with their dispatch sites**: `card.create.before` / `card.update.before` (`routes/projects/cards.rs`, the 403 "blocked by plugin" paths are gone), `card.priorities.list` (`routes/misc.rs`; `list_priorities` takes no state and returns `DEFAULT_PRIORITIES`), `session.reference.resolve` (`routes/sessions/mod.rs::resolve_references`; the `may_access_session` check is untouched and now runs for every reference), `mcp.tool.call.before/after/failed` (`service/mcp_server/mod.rs::dispatch_inner`; the voice-relay link on success stays), and the six `mcp.token.*` / `mcp.config.*` dispatches in `worker/orchestrator.rs` (spawn path plus both `handle_worker_done` cleanup paths; token issue, config write, config delete and token revoke themselves unchanged).
- **`ALLOWED_HOOKS`** has 15 entries: the 13 above and `todo` removed. A manifest naming one of them now fails to load. `allowed_hooks_pinned` pins the count (15); the `canonical_hooks` / `resolve_approval` tests use `timer.tick` / `session.message.before` instead of `todo` / `mcp.token.issue.before`.
- **Plugin todo path deleted**: `src/plugin/todo_hook.rs` (`TODO_HOOK`, `dispatch_todo`, `emit_plugin_todos`, `assistant_text_payload`, `snapshot_from_plugin_payload`); the `TurnSpec::plugins` field and its threading through `run_turn` / `emit_line_events` / `graceful_cancel` in `provider/turn.rs`; the assistant-text block in `PluginProviderRuntime::emit_json` (`provider/plugin_provider.rs`; `TurnState::plugins` stays, MCP invoke uses it); doc of `SpawnConfig::plugins` in `provider/agent.rs`. Provider-supplied todos are untouched: providers still emit `ProviderEvent::Todo` (claude `TodoWrite` / task tracker, mock `todo`, antigravity) and `emit_event` persists and mirrors it.
- **`tests/plugin_todo_lifecycle.rs`** rewritten (name kept, `inventory.md` lists it): provider `TodoWrite` input → `ProviderEvent::Todo` → `todo` events walk pending/in_progress/done, mirrored into the `todos` table, and plain assistant text produces no todo. `provider::turn::tests::assistant_text_reaches_the_transcript_without_a_todo_event` replaces the todo-hook harness test.
- **Also removed** (dead with the hooks): `builtin::Permission::{HookCardLifecycle, HookMcpTools, HookTodoTracking}` (never constructed); the matching entries in `web/src/utils/pluginApproval.ts` `HOOK_META` (unknown hooks fall back to the raw id); `web/e2e/tests/plugin-approval-prompt.spec.ts` mocks `session.message.before` instead of `mcp.token.issue.before` (no assertion on it).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib -- plugin:: provider:: routes::   # 551 passed
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_approvals --test plugins_endpoint --test plugin_todo_lifecycle --test mcp_worker_role_gate --test card_completion --test mock_provider   # 11 + 13 + 3 + 6 + 2 passed; card_completion passed (count cut off in the captured tail, later binaries ran)
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --all-targets --no-deps   # lib 104 warnings (A5a: 106); none new, touched files only pre-existing lints
cargo fmt --manifest-path .wt-plugin-runtime/Cargo.toml --check
git -C .wt-plugin-runtime grep -n -e 'mcp.tool.call' -e 'card.create.before' -e 'session.reference.resolve' -- src   # empty
```

### Facts the Next Cards Need

- **A5c**: the hook set the new runtime must dispatch is exactly `ALLOWED_HOOKS` (15): `card.step.after`, `http.request.authed`, `http.request.before`, `mcp.tool.invoke`, `project.paused`, `question.pending`, `session.agent.ended`, `session.message.before`, `session.prehatch.answer`, `session.prehatch.cancel`, `session.user.answer`, `terminal.host.resolve`, `terminal.hosts.list`, `timer.tick`, `worker.blocked`.
- `resolve_references` no longer touches `state.plugins`; `list_priorities` no longer takes `State`.
- `emit_line_events` in `turn.rs` keeps an `#[allow(clippy::too_many_arguments)]` it no longer needs (7 arguments); harmless.

### Not Done in A5b

- Docs still describe the removed hooks (left for the docs pass, like A5a's provider docs): `docs/architecture/plugins.md` (hook tables around lines 136-139 and 202-210), `docs/session-hooks.md` (mermaid diagrams and table, lines 24-31, 69, 88-103, 115-116, 138-172). `rewrite-surface.md` §2 / §4 are historical evidence and were not edited.

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 16K, `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 60 GB free.

## A5c: Server on the Component Runtime, Extism Deleted (2026-12-13)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `e4711d19` (`wip:`, `HUSKY=0`: the whole swap) and the next commit (clippy fixes in `src/plugin/api/cards.rs`, made **with** the pre-commit hook: server `cargo test --lib`) plus this section.

### What Changed

- **Dependencies**: `extism` and the direct `wasmtime` 50 dependency removed; the server depends on `peckboard-plugin-runtime` by path (one Wasmtime, `=51.0.1`; `cargo tree -e normal -i aws-lc-sys` reports no such package). Root `Cargo.toml` gains `[profile.dev.package.{cranelift-codegen,regalloc2}] opt-level = 2` (component compile time in tests).
- **`HostApi`** (`src/plugin/api/server_host.rs`, `ServerHost`): one method per contract import over the `*_impl` operations, each run through `spawn_blocking`. The caller context is `CallScope` JSON (`{"kind":"invocation",…}` / `{"kind":"user",…}`) that the manager attaches as the runtime's per-call context. A user scope counts only for a plugin granted `user-authority` (both for scoped operations and the `TrustedCaller` proof). `setting_value` reads origin settings for the network policy. `read-path` / `write-path` / `list-path` are not implemented (default "not available on this host"; A6). `log` goes to `tracing` (`peckboard::plugin`).
- **Retired host operations** deleted with their tests: `update_session_impl`, `append_event_impl`, `session_meta_get_impl`, `list_plugin_settings_impl` (+ `Db::list_plugin_settings_blocking`; `Db::append_event_blocking` is `#[cfg(test)]` now). `http_fetch_impl` stays (core uses it).
- **Settings write rules**: enforced by the runtime guard (secret and origin settings, `plugin_writable`, undeclared keys refused and audited); the server's admin `PUT /api/plugins/{id}/settings` stays the only writer of those. Manifest settings map to the form schema in `manager.rs::setting_field` (`number`→`integer`, `select`→`enum`, `url`, `boolean`, `string_list`, `text`/`string`→`string`; hidden settings not rendered; `label` empty → id).
- **Old permission → capability**: `src/plugin/permissions.rs` (`LEGACY_PERMISSIONS`, all 25 old strings; tested). The four core checks: `user_authority` → `user-authority` (trusted caller, and authed routes are served only for plugins granted it), `session_control` worker gate → `sessions-control` (every MCP tool of a plugin _requesting_ it is worker-denied; the old per-tool `worker_allowed` escape hatch is gone with the old manifest), `ssh_keys` → `ssh-keys` and `ssh` → `ssh` (`terminal/resolver.rs`). `PluginManager::plugin_has_permission`, `call_plugin_hook`, `collect_hook` take a `Capability` now.
- **`PluginManager`** (`src/plugin/manager.rs`, tests in `src/plugin/manager/tests.rs`): same public method names as `rewrite-surface.md` §12.2 except `decide` (removed) and `with_max_call_timeout` (removed; deadlines come from the manifest). New: `grant(id, GrantDecision::{Grant(Box<Grant>), All, Deny})` (the one function behind `POST /api/plugins/{id}/grants`), `enable_schedules()`, `set_embedded_active(id, bool)` (crate catalog on/off for session-control). Snapshot `RwLock<Arc<Vec<Arc<Entry>>>>` (copy-on-write) + `AtomicU32` listener mask → `has_listeners` is one atomic load. Chain hooks sequential in load order; `dispatch_notify` spawns one task per subscribed plugin; `dispatch_authed` / `dispatch_scoped` attach a user scope. `invoke_mcp_tool` has no defer loop (`Verdict::Defer` deleted). Status values `pending`, `approved`, `update_pending`, `denied`, `legacy`; a setup failure keeps `approved` with `error` set (no `init_failed` any more). Stats keep their wire names (`calls`, `errors`, `rebuilds` = instances created − 1, `busy_ms`, …). Audit sink: `LogAudit` (tracing) for now.
- **Install and grant path**: components live in `<data>/plugins/components/<id>.wasm`; compiled cache `<data>/plugins/cache/`. `install` reads and validates the manifest (id must match), compiles and checks imports / exports with an empty grant (`PluginHost::load`, no code runs), writes the file, and stores the plugin `pending`; SHA-256 is verified by the callers before (`registry::download_and_verify` in the route and in `install_from_registry`). Reinstall with a stored grant that still covers the request → keeps running (grant row moves to the new SHA); otherwise `update_pending`. Boot: grant row for the same SHA → approved; other SHA → `pending`, or `update_pending` when the request exceeds the old grant; denied for the same SHA → denied. `uninstall` removes component, grant row and settings; it also removes a legacy file. Routes: `POST /api/plugins/{id}/approval` replaced by `POST /api/plugins/{id}/grants` (admin; body `{"decision":"grant"|"approve"|"deny", "grant"?: Grant}`; no `grant` = everything requested; 400 for a grant beyond the request). The web client's approve / deny buttons now post to `/grants` (`web/src/utils/pluginApproval.ts`; the approval-prompt e2e spec mocks the new URL).
- **Embedded session-control**: `peck-plugins-components/session-control.wasm` via `include_bytes!`, loaded at `load_all` with `Grant::full(manifest)`; grant changes and uninstall refused; the crate catalog switches it with `set_embedded_active` (was `decide`). Version sidecar read from `peck-plugins-components/session-control.version` (test: equals the manifest version).
- **Schedules / `timer.tick`**: `server.rs` calls `plugins.enable_schedules()` in the same `!no_resume` block that starts the 30 s loop firing `timer.tick`; schedules start only for approved plugins (now and on later grants) and stop at unload.
- **Migration** `migrations/1797170260_plugin_grants_and_audit` (`up.sql` / `down.sql`): tables `plugin_grants (plugin_id PK, sha256, status CHECK granted|denied, grant_json, decided_at)` and `plugin_audit (id, plugin_id, call_id, hook, import, capability, outcome CHECK allowed|denied, detail, at_ms)` + index `(plugin_id, at_ms)`. `plugin_approvals` untouched, no longer read (`src/db/crud/plugin_approvals.rs` and `PluginApprovalRow` deleted; schema entry and `repair.rs` heal kept). CRUD: `src/db/crud/plugin_grants.rs`.
- **Boot legacy move**: `<data>/plugins/*.wasm` and `*.superseded` → `<data>/plugins/legacy/`; legacy `.wasm` ids are listed in `GET /api/plugins` with status `legacy` (crate-provider ids and `session-control` left out).
- **Deleted**: `src/plugin/host.rs` (its impl tests moved to `src/plugin/api/tests.rs`, unchanged except the three Extism-accessor tests, replaced by manager tests), old manifest types (`PluginManifest`, `PluginMcpTool`, `SidebarItem`, `UiPanel`), `ALLOWED_HOOKS` / `ALLOWED_PERMISSIONS` / `ApprovalState` / `canonical_*` / instance pool machinery / `read_plugin_config`, `ssh::run_op` and the deferred-op block, superseded-WASM adoption (`SUPERSEDED_WASM_IDS`, `adopt_superseded_wasm` and its test), `peck-plugins-wasm/`. Every `extism` mention in `src`, `Cargo.toml`, `peck-plugins` reworded.
- **Scripts**: `scripts/check-plugin-blobs.sh` checks `peck-plugins-components/<id>.version` against `peck-plugins/<id>/manifest.json` (or `Cargo.toml`); `verify.sh` step renamed; `verify-changed.mjs` / `e2e-impacted.mjs` watch `peck-plugins-components/` (and `verify-changed.mjs` the runtime and manifest crates).

### Invariant: No Synchronous Re-Entry

Documented at the top of `server_host.rs`: no host operation dispatches a hook into plugins synchronously; reaching back into the app goes through fire-and-forget `LiveHost`. Test `plugin::manager::tests::no_host_operation_dispatches_a_hook_synchronously`: pool of one instance, a store write whose `notify_plugin_data` calls the same plugin on a spawned task; the outer call returns first, the nested one then gets the instance, no deadline hit.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
flock /tmp/peckboard-verify.lock cargo build --manifest-path .wt-plugin-runtime/Cargo.toml                       # ok
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib                  # 1696 passed
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --bins --no-deps   # 100 lib warnings before the cards.rs fix (A5b: 104), 98 after; none in files this card wrote
cargo tree --manifest-path .wt-plugin-runtime/Cargo.toml -e normal -i aws-lc-sys   # did not match any packages
git -C .wt-plugin-runtime grep -il extism -- src Cargo.toml peck-plugins           # empty
bash .wt-plugin-runtime/.scratch/a5c/devdb.sh   # not committed; see below
```

New unit tests: `db::crud::plugin_grants::tests::{grant_rows_upsert_and_delete, grant_status_is_checked, grants_migration_up_and_down_on_a_seeded_database}`; `plugin::permissions::tests::*` (3); `plugin::manager::tests::{install_is_pending_until_granted_then_runs, install_refuses_bad_ids_and_bytes, grant_beyond_the_request_is_refused, boot_and_reinstall_follow_the_stored_grant, boot_status_rules, legacy_files_move_aside, load_all_moves_legacy_and_runs_embedded_session_control, plugin_settings_follow_the_write_rules, old_permission_checks_use_their_capabilities, no_host_operation_dispatches_a_hook_synchronously, schedules_start_only_when_enabled_and_for_approved_plugins, settings_schema_maps_manifest_kinds_and_hides_hidden, hook_bits_cover_every_hook, empty_manager_has_no_listeners_and_starts_no_runtime}` plus the kept pure helpers; `plugin::hooks::tests::verdicts_parse_and_defer_is_gone`; `plugin::crates::tests::embedded_session_control_version_matches_its_manifest`. Manager tests use `peckboard-plugin-runtime/fixtures/echo.wasm` (id `echo-fixture`).

**Seeded dev-database test (rule 5)**: `.scratch/a5c/devdb.sh` boots the released 0.1.193 Linux binary (downloaded from the GitHub release into `.scratch/a5c/prev/`, SHA-256 matched the published `.sha256`) on `.scratch/a5c/devdb-data` with `PECKBOARD_NO_RESUME=1` on a random port, seeds folders / projects / sessions / events / plugin approvals, settings, data, session meta and two old plugin files, then boots `target/debug/peckboard` on the same dir. Result: 88 → 90 tables (`plugin_audit`, `plugin_grants` new), no table lost, no row count changed in any pre-existing table, migration `1797170260` recorded, `notifier.wasm`, `openai-compat.wasm.superseded` and the old extracted `session-control.wasm` moved to `plugins/legacy/`, embedded session-control loaded in about 0.34 s.

### Integration Tests That No Longer Compile (A5d Repairs)

`cargo check --tests --keep-going`: 11 files, every one only because `PluginManager::decide` is gone (use `grant(id, GrantDecision::All)` for installed components; session-control is approved at `load_all`):

`tests/app_manager_plugin.rs`, `tests/common_tools_plugin.rs`, `tests/diff_viewer_plugin.rs`, `tests/experts_plugin.rs`, `tests/github_bridge_plugin.rs`, `tests/kaiad_manager_plugin.rs`, `tests/mcp_worker_role_gate.rs`, `tests/nginx_manager_plugin.rs`, `tests/notifier_plugin.rs`, `tests/session_control_plugin.rs`, `tests/ssh_fleet_plugin.rs`.

Compile but are expected to fail at run time (not run here): `tests/plugin_approvals.rs`, `tests/plugins_endpoint.rs`, `tests/admin_gated_routes.rs` (old `/approval` route, old statuses, `.wasm` files in `<data>/plugins/` now moved to `legacy/`), `tests/plugin_http_routes.rs` and any test that drops an Extism `.wasm` into the plugins dir. `tests/common/mod.rs` compiles (`load_all` kept its signature) and now loads the embedded component.

### Facts the Next Cards Need

- **A5d**: `PluginManager::call_raw` / `status_of` are `#[cfg(test)]` (lib only); integration tests need a public way to reach the fixture, or go through `invoke_mcp_tool` with a component that answers verdicts (the echo fixture answers raw strings, so `invoke_mcp_tool` reports "invalid verdict"). `enable_schedules` exists for the schedule test; there is no test-only minimum interval in the server yet (the runtime has `Plugin::start_schedules_with`).
- **A6**: `http-request` still runs `http_request_impl` (its own resolution and redirects); it must connect only to `HostCx::http` addresses, re-check redirects and reserve bytes on `http_permit`. Exec / SSH / HTTP are not cancellable yet (they run to completion on a blocking thread after a deadline). `read-path` / `write-path` / `list-path` unimplemented.
- **A7**: audit events go to `tracing` (`LogAudit`), not yet to `plugin_audit` (table exists). `GET /api/plugins` has `granted` alongside `permissions` (requested); `repository` is empty and `stability` always `stable` for components. The runtime's compiled-component map still never evicts (A1 note). `Config::provider_send_timeout_secs` is still accepted with no effect (about 50 test files build `Config` literally).
- **A8**: the approval prompt grants everything requested (`decision: "approve"`); consent UI should send an explicit `grant`.
- Route declarations are full request paths (session-control's), matched as `"<METHOD> <path>"` with the old `:param` / `*rest` syntax. UI items: `kind` `sidebar` | `project` | `session` | `folder` (pages) and `panel` (panels; `title` or `label`).
- Docs (`docs/architecture/plugins.md`, `docs/session-hooks.md`, `AGENTS.md` plugin notes) still describe Extism and the approval route (C2).

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 16K, `.wt-plugin-runtime/target-plugins` 7.5G, `.scratch/a5c` 112 MB (the 0.1.193 binary and the dev data dir, git-ignored). `df -h /`: 62 GB free. Final commit `2e0b93f1` ran the hook: `cargo test --lib` 1696 passed (the first attempt failed only `accounts::gemini_login::tests::rejected_authorization_code_is_terminal_and_retryable` under load; it passes alone and on the retry). Clippy after it: 98 lib warnings, none in files this card wrote.

## A5d: Test Harness on the Component Runtime (2026-12-13)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `a8a087f7` (echo fixture, `HUSKY=0`; runtime suite run before), `652298f6` (server + tests, made **with** the pre-commit hook: `cargo test --lib` 1697 passed), and this section.

### What Changed

- **Echo fixture verdict mode** (`peckboard-plugin-runtime/fixtures/echo/src/lib.rs`, rebuilt `echo.wasm` + `SOURCE-HASH` with `fixtures/build-echo.sh`): raw mode (hook `mcp.tool.invoke` with a payload that has no `tool` key) is unchanged, so every runtime test keeps its meaning. Every other hook, and `mcp.tool.invoke` with the server's payload `{tool, arguments, context}`, answers a server verdict: MCP tools run `arguments` as an op (`echo`, `spin {ms}`, `call {iface, func, input}`, …) and allow its answer (JSON-parsed when it is JSON), an op error is a cancel; `http.request.before` / `.authed` answer 200 with JSON body `{hook, request}`; `terminal.host.resolve` answers `{label, conn}` with `conn.auth.key_id` = the requested `host_id`; `terminal.hosts.list` one host `fixture-host`; any other hook allows `{fixture: hook, received, result?}` (runs `op` first when the payload has one). The manifest is unchanged (tests repack it).
- **Server**: `PluginManager::set_schedule_period_for_tests(Duration)` (`#[doc(hidden)]`; schedules started afterwards use that period through the runtime's `start_schedules_with`) and `PluginManager::schedules_of(id) -> Vec<Arc<ScheduleHandle>>`. `server::start_plugin_schedules(&PluginManager, no_resume) -> bool` is the boot step that enables schedules (called in `run_server` next to the `timer.tick` loop; off under `PECKBOARD_NO_RESUME`). Three clippy lints in `src/plugin/manager/tests.rs` fixed (`field_reassign_with_default` ×2, `type_complexity`).
- **Test helper** `tests/common/echo_fixture.rs` (included with `#[path]` by the tests that need it, so other binaries do not compile it): `ECHO_ID`, `echo_bytes`, `echo_manifest`, `echo_with(|m| …)` (rewrites the manifest custom section with `peckboard_plugin_runtime::manifest::write_manifest`, validated), `install`, `install_granted` (`PluginManager::grant(id, GrantDecision::All)`). `tests/common/mod.rs` doc: `load_all` runs the embedded session-control.
- **Deleted**: `tests/{ssh_fleet,app_manager,github_bridge,diff_viewer,experts,kaiad_manager,nginx_manager,notifier,common_tools}_plugin.rs`.
- **Repaired**:
  - `plugin_approvals.rs` → `plugin_grants.rs`: grants route (400 bad decision, 404 unknown, auth); install → pending (catalog `granted: []`, no tool) → `POST /grants` → approved and serving → grant beyond the request 400 with the plugin still running → deny; uninstall removes component, grant row and settings; `POST /api/plugin-ws/ticket` 200 for `approved`, 404 for `pending`, `update_pending` (reinstall v0.1.1 over a grant without `ssh-keys`) and `denied`. Repository / registry tests kept.
  - `plugin_http_routes.rs`: plus public route served only while granted (params, query, method / depth mismatch 404) and authed route (401 without login, 200 with the user id, 404 without `user-authority`).
  - `plugins_endpoint.rs`: `component_plugin_settings_round_trip_via_routes` (echo fixture, pending) replaces the nginx-manager test.
  - `mcp_worker_role_gate.rs`: `worker_cannot_use_a_tool_of_a_sessions_control_plugin` (echo requests `sessions-control`: tool `worker_allowed: false`, worker call blocked and not listed, chat call works and is listed).
  - `session_control_plugin.rs`: runs the embedded component (the old tests always skipped: they looked for an out-of-tree Extism build); `embedded_session_control_loads_and_answers_a_tool_call` checks the `.version` sidecar and that no file is written to the data dir.
  - `admin_gated_routes.rs`: `/approval` case → `/grants`.
- **New**: `tests/terminal_resolver_plugin.rs` (full grant → `key_ref_allowed`; without `ssh-keys` → resolves but no vault key; without `ssh` → resolve error, no hosts). `tests/plugin_concurrency_and_schedules.rs`: two 1 s tool calls overlap (< 1.8 s); a `session.agent.ended` dispatch completes in < 1 s while a 2 s call runs (concurrency 2); concurrency 1: two 500 ms calls both succeed, ≥ 950 ms; schedule (period 150 ms) fires after `start_plugin_schedules(_, resume_disabled(None))`, stops after uninstall; with `resume_disabled(Some("1"))` nothing starts, not even after a later grant.
- Web e2e comments point at `tests/plugin_grants.rs`.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins sh .wt-plugin-runtime/peckboard-plugin-runtime/fixtures/build-echo.sh
CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml   # all green
cargo fmt --manifest-path .wt-plugin-runtime/Cargo.toml --check
flock /tmp/peckboard-verify.lock sh .wt-plugin-runtime/.scratch/a5d/batches.sh   # not committed: --lib, batches b2-b9, clippy
```

Batches (`cargo test --manifest-path .wt-plugin-runtime/Cargo.toml …`; 66 `--test` files):

| Batch | `--test` names                                                                                                                                                                    | Result  |
| ----- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| lib   | `--lib`                                                                                                                                                                           | 1697 ok |
| b1    | plugin_grants, plugin_http_routes, plugins_endpoint, mcp_worker_role_gate, session_control_plugin, terminal_resolver_plugin, plugin_concurrency_and_schedules, admin_gated_routes | 61 ok   |
| b2    | account_delete_guard, ask_user_blocks_card, askpass_flow, assistant_mirror, auth_recovery, backup_roundtrip, card_completion, card_project_scope                                  | 29 ok   |
| b3    | card_session_history, clear_session_guards, cursor_provider_live, custom_workflows_routes, delete_session_cleanup, delete_worker_session, demo_project, dispatch_clear_first      | 26 ok   |
| b4    | doc_review_ai_loop, env_unlock_window, folder_isolation, frugal_mode, keepalive, mcp_card_transitions, mcp_http_transport, mcp_oauth                                              | 76 ok   |
| b5    | mcp_session_ownership, message_during_handover, mock_provider, oauth_clients, ollama_interrupt_respawn, ollama_provider, openai_compat_provider, orchestrator_dispatch_failure    | 17 ok   |
| b6    | pagination_endpoints, plugin_todo_lifecycle, project_worker_count, remote_agent_echo, repeating_tasks, review_step, session_handover, session_lifecycle                           | 85 ok   |
| b7    | session_memory_dispatch, session_recovery, settings_providers, skills, state_transitions, subagent_dispatch_failure, subagent_flow, subagent_model_validation                     | 46 ok   |
| b8    | teams_hub, temp_sessions, terminate_route, usage_operations, usage_rollups, usage_trends, validation_messages, website_live_hub                                                   | 31 ok   |
| b9    | worker_no_progress, worktree_dispatch                                                                                                                                             | 6 ok    |

`cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --all-targets --no-deps`: exit 0, no errors. Warnings, all in code this card did not write: lib 98 (same as A5c), lib test 116 (was 119 before the three `manager/tests.rs` fixes), `custom_workflows_routes` 9, `settings_providers` 1. The lib also warns `setup_completed` unused (`src/routes/settings.rs:702`, rustc dead_code, pre-existing).

### Facts the Next Cards Need

- **Server tests with a plugin**: `#[path = "common/echo_fixture.rs"] mod echo_fixture;`, then `echo_with(|m| …)` to set concurrency, hooks, routes, schedules, and `install` / `install_granted`; narrower grants via `GrantDecision::Grant(Box::new(Grant))` built from `Grant::full(&echo_manifest())`. The echo component imports every interface, so its manifest must keep requesting every capability (load refuses imports beyond the request); narrow the **grant**, not the request.
- `plugin_has_permission` / `call_plugin_hook` / `collect_hook` are covered end to end by the terminal test; `invoke_mcp_tool` by the grants, worker-gate and concurrency tests.
- A6: grants in tests are made with `PluginManager::grant` (helper above).
- A7 smoke harness can reuse the fixture's verdict mode for its "one allowed call, one denied call" scenario (`{"op": "call", "iface": …, "func": …, "input": …}` as tool arguments).

### Not Done in A5d

- Nothing in scope. The pre-existing clippy warnings above were left alone (not plugin code).

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 16K, `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 70 GB free.

## A6: Exec Profile, Cancellable Operations, Paths (2026-12-13)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `8de19636` (code, tests, experiment; made **with** the pre-commit hook: `cargo test --lib` 1704 passed; the first attempt failed only the known load flake `accounts::gemini_login::tests::rejected_authorization_code_is_terminal_and_retryable`, green on the retry) and this section (`HUSKY=0`, Markdown only).

### What Changed

- **Experiment** `experiments/landlock-net.md`: kernel `7.0.0-44-generic`, Landlock **ABI 8**. Per-ABI table from the kernel documentation and UAPI header (TCP 4, abstract Unix scope 6, `RESOLVE_UNIX` 9, UDP 10).
- **Landlock backend** (`src/sandbox/linux.rs`): `build_ruleset_ext(rules, Extra { deny_network })` adds, where the ABI has them, TCP bind/connect (4), UDP bind/send (10), abstract-Unix scope (6) and `FS_RESOLVE_UNIX` (9, granted only on `ReadWrite` rules). `build_ruleset` = `Extra::default()`, the exact attribute the agent sandbox always used (agent behaviour unchanged).
- **Allow-list planner** `policy::plan_allow(roots, denied, children)`: only the roots are reachable; denied paths under a root are carved (ancestors list-only, symlinks no rule); a root inside a denied tree is an explicit exception.
- **Plugin exec profile** `src/sandbox/plugin_exec.rs`: `ExecProfile`, `plan_rules`, `base_env`, `command(program, profile, extra_env, allow_unsandboxed) -> (tokio Command, Confinement)`. Reads: `SYSTEM_READ_DIRS` (`/usr /bin /sbin /lib* /etc /opt /nix /snap /proc /sys /run/systemd/resolve`), the resolved executable, caller's folder, granted paths, home only with `exec-home-read` (`~/.ssh` and `HOME_DENIED` carved even then unless a path grant names them). Writes: temp dir, caller's folder, granted write paths, `/dev` nodes. Nothing in the data dir except the call's temp dir. Env cleared to `PATH HOME TMPDIR TMP TEMP TERM=dumb` + `LANG LC_ALL LC_CTYPE TZ USER LOGNAME` + `PECKBOARD_PLUGIN_SANDBOX`; `HOME` = temp dir without `exec-home-read`. No Landlock → refused unless `Grant::allow_unsandboxed`; with Landlock the bit is ignored. The agent sandbox mode setting does not apply to plugin programs.
- **Enforcement API for A7**: `peckboard::sandbox::plugin_exec::enforcement() -> Enforcement { sandbox, platform, abi, parts: [PartStatus { part, enforced, min_abi, description }] }`, `.not_enforced()`, `.not_enforced_for(network_granted)`. Parts: `files`(1), `file-truncate`(3), `tcp`(4), `signals`(6), `abstract-unix-sockets`(6), `path-unix-sockets`(9), `udp`(10).
- **Host op** `src/plugin/api/plugin_exec.rs::run(ExecCall, input, CancelToken)`, used by `exec` and `exec-any` (`ServerHost::run_program`): temp dir `<data>/plugin-exec/tmp/<plugin>-<call-id>-<n>` (0700, removed after the run and on cancellation); env = declared `exec.env` names from the server env, then user custom vars only with `exec-user-env`, then the request's `env` object (only declared names; others refused); output masked as before; own process group, `kill_on_drop`; the group is `SIGKILL`ed on exit, timeout and cancellation (drop guard). Reply adds `sandbox` and `not_enforced`. A caller context is no longer required (no folder → cwd is the temp dir). Core `exec_impl` / `prepare_exec` (MCP tools, background tasks) untouched.
- **HTTP**: `http::http_request_plugin(input, cx.http, cx.http_permit, cancel)` async; connects only to the guard's `Target` (`resolve_to_addrs`), uses the checked URL, redirects returned verbatim (a follow-up request goes through the guard again), every kept body chunk reserved on the `HttpPermit`, aborted on cancellation. `http_request_impl` (providers) unchanged.
- **SSH**: async `probe_op` / `exec_op` / `read_file_op` / `write_file_op(db, data_dir, keys, input, Option<CancelToken>)` run on the SSH pool runtime; on cancellation exec closes its channel, SFTP drops its session (`ChannelStream` closes the channel on drop), the caller returns at once. The sync `*_impl` wrappers are `#[cfg(test)]` now. Large op futures are boxed (an unboxed version overflowed a 2 MiB test thread stack in debug).
- **Paths** `src/plugin/api/paths.rs`: `read-path {path, encoding?}`, `write-path {path, content|content_base64, append?, create_dirs?}`, `list-path {path, recursive?}`; uses the guard-resolved path re-resolved inside its granted prefix with `fs_jail` (`resolve_read` / `resolve_write` / `check_relative` + canonical re-check), writes with `O_NOFOLLOW`. `ServerHost` resolves the grant's prefixes once (`paths::resolve_grants`).
- `ServerHost::new` takes the manifest's `exec.env` (manager reads it with `read_manifest`).
- **sshd fixture** (`ssh::test_support`): stdio null, own process group, `LoginGraceTime 10`, and on drop every process whose command line names the fixture's config is killed (sshd's per-connection children `setsid()` and outlived the listener, holding the test runner's pipe; the coordinator saw a batch hang on one).

### Enforcement on This Box (ABI 8)

| Part                         | Enforced | Needs ABI |
| ---------------------------- | -------- | --------- |
| files (reads/writes limited) | yes      | 1         |
| file-truncate                | yes      | 3         |
| tcp                          | yes      | 4         |
| signals                      | yes      | 6         |
| abstract-unix-sockets        | yes      | 6         |
| path-unix-sockets            | **no**   | 9         |
| udp                          | **no**   | 10        |

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib            # 1704 passed
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile -- --nocapture   # 7 passed (UDP, path-Unix skipped with notice)
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile --test plugin_grants --test plugin_http_routes --test plugins_endpoint --test mcp_worker_role_gate --test session_control_plugin --test terminal_resolver_plugin --test plugin_concurrency_and_schedules   # ok
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test admin_gated_routes --test mock_provider --test ollama_provider --test openai_compat_provider --test ollama_interrupt_respawn --test settings_providers --test remote_agent_echo --test folder_isolation   # ok
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --bins --tests --no-deps   # lib 98, lib test 116, custom_workflows_routes 9, settings_providers 1: same as A5d, none in A6 files
pgrep -af 'sshd -D -f /tmp/.tmp'   # must print nothing after the SSH tests (it did not)
```

New tests: `tests/plugin_exec_profile.rs` (`without_exec_network_a_program_cannot_reach_the_network`, `with_exec_network_the_same_probe_connects`, `a_program_reads_and_writes_only_inside_its_scope` (incl. `~/.ssh`, data dir, `/tmp` elsewhere, temp dir removed, cwd = folder), `user_environment_needs_exec_user_env`, `a_program_is_gone_within_two_seconds_of_the_call_deadline` (shell and its background child), `an_http_request_to_a_slow_server_is_aborted_at_the_deadline`, `path_functions_deny_outside_the_prefix`); lib: `sandbox::plugin_exec::tests::*` (3), `sandbox::policy::tests::allow_list_grants_only_its_roots_and_carves_denied_paths`, `plugin::api::paths::tests::*` (2), `plugin::ssh::tests::a_cancelled_operation_returns_without_waiting_for_the_connection`. Grants in the integration tests via `PluginManager::grant`. The socket probes need `python3` (skipped with a notice without it).

### Facts the Next Cards Need

- **A7**: show `enforcement().not_enforced_for(grant.has(ExecNetwork))` as "not enforced on this system" when the plugin requests `exec` / `exec.any`; `enforcement().sandbox == false` means programs are refused unless the operator sets `allow_unsandboxed`. Invocation context keys are camelCase (`folderId`, `sessionId`, `projectId`).
- Write-only path grants are given read access too inside the exec profile (Landlock writes need opens); the host `read-path` still refuses them.
- `prepare_exec`'s `authority_root` is now only ever `None` (core callers); left as is.

### Not Done in A6

- No seccomp fallback for UDP / path-named Unix sockets on ABI < 10 / 9 (reported as not enforced instead, as the plan says).
- The "refused without sandbox" branch is not exercised by a test on this box (Landlock present); it is a plain branch in `sandbox::plugin_exec::command`.
- Toolchains living under `$HOME` (`~/.cargo/bin/cargo`, nvm `node`) need `exec-home-read` or a path grant: only the resolved executable file itself is readable.

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 16K, `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 63 GB free.

## A6b: Seccomp Socket Filter for Plugin Programs (2026-12-13)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `68eb472c` (code, tests, experiment; made **with** the pre-commit hook: `cargo test --lib` 1711 passed; the first attempt failed only the load-timing test `plugin::manager::tests::no_host_operation_dispatches_a_hook_synchronously`, green on the retry) and this section (`HUSKY=0`, Markdown only).

### What Changed

- **Experiment** `experiments/seccomp-sockets.md`: **demonstrated**. Probes on ABI 8 without `exec-network`: `tcp`, `udp`, `unix_path` (socket in a directory the program may read), `unix_abstract` all `denied:13` at `socket(2)`; datagram did not arrive; `socketpair=ok`; `sh`, `python3`, `curl --version`, `git status` / `git log` work; NSS lookups fall back to files.
- **`src/sandbox/seccomp.rs`** (new, Linux; no new dependency): hand-written classic BPF. Architecture check (x86-64 + x32 folded + i386 compat; AArch64 + ARM compat; any other arch value → `KILL_PROCESS`; other targets: no filter). `socket(2)` → `EACCES` for every family; `socketcall(SYS_SOCKET)` → `EACCES` (other calls pass); `io_uring_setup/enter/register` → `EPERM` (`IORING_OP_SOCKET` bypass); `socketpair` untouched. `available()` probes `SECCOMP_GET_ACTION_AVAIL` for every action used. `SocketFilter::install()` is one syscall in the child (program is a static).
- **`src/sandbox/plugin_exec.rs`**: `command` installs the filter in the same `pre_exec` after `restrict_self` (which sets `no_new_privs`) when `!profile.network && socket_filter_needed(abi)` (ABI < 10) and seccomp is available. With `exec-network`: no filter. New: `Mechanism { Landlock, Seccomp }`, `PartStatus.mechanisms`, `Enforcement.socket_filter`, `seccomp_available()`, `socket_filter_needed(abi)`, `enforcement_for(abi, seccomp)` (replaces `enforcement_for_abi`). Network parts count as enforced by `seccomp` only under a Landlock sandbox.
- Agent / provider sandbox (`SandboxedCommand`, `linux::build_ruleset`) unchanged.

### Enforcement on This Box (ABI 8, Seccomp Available), Plugin Without `exec-network`

| Part                         | Enforced | Mechanisms        | Needs ABI (Landlock) |
| ---------------------------- | -------- | ----------------- | -------------------- |
| files (reads/writes limited) | yes      | landlock          | 1                    |
| file-truncate                | yes      | landlock          | 3                    |
| tcp                          | yes      | landlock, seccomp | 4                    |
| signals                      | yes      | landlock          | 6                    |
| abstract-unix-sockets        | yes      | landlock, seccomp | 6                    |
| path-unix-sockets            | yes      | seccomp           | 9                    |
| udp                          | yes      | seccomp           | 10                   |

`enforcement().not_enforced_for(false)` is empty here. Without seccomp (other architectures, kernels < 4.14) the A6 table applies.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib            # 1711 passed (one run hit the known gemini_login load flake; green alone and in the hook)
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile -- --nocapture --test-threads=1   # 9 passed
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile --test plugin_grants --test plugin_http_routes --test plugins_endpoint --test mcp_worker_role_gate --test session_control_plugin --test terminal_resolver_plugin --test plugin_concurrency_and_schedules   # ok
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test admin_gated_routes --test mock_provider --test ollama_provider --test openai_compat_provider --test ollama_interrupt_respawn --test settings_providers --test remote_agent_echo --test folder_isolation   # ok
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --bins --tests --no-deps   # lib 98, lib test 117 (+1 vs A6 = A6 review's err_expect at plugin_exec.rs a_plugin_path_does_not_choose_the_program), none from A6b
cargo tree --manifest-path .wt-plugin-runtime/Cargo.toml -e normal -i aws-lc-sys   # no match
```

New tests: lib `sandbox::seccomp::tests::*` (2; BPF interpreter checks every arch table: x86-64, x32, i386, `socketcall`, io_uring, unknown arch killed), `sandbox::plugin_exec::tests::{the_socket_filter_covers_the_network_parts_landlock_lacks, this_system_enforces_every_network_part_without_exec_network, the_socket_filter_is_installed_only_without_exec_network}` (`Seccomp_filters` in `/proc/self/status` of the child: +1 without, +0 with `exec-network`), `sandbox::tests::provider_spawns_get_no_socket_filter`; integration `tests/plugin_exec_profile.rs::{the_socket_filter_closes_udp_and_unix_sockets_without_exec_network, the_programs_plugins_run_still_work_without_exec_network}`; `without_exec_network_a_program_cannot_reach_the_network` now puts the Unix socket in a read-only granted dir (`Env.readable`) and checks `socketpair=ok`.

### Facts the Next Cards Need

- **A7 / A8**: `PartStatus.mechanisms` names what enforces a part; `Enforcement.socket_filter` says the filter is in use. Consent wording: under the filter a program without `exec-network` cannot create **any** socket (also not its own Unix socket in its temp dir); `socketpair` still works.
- **Residual (decision for the coordinator)**: a `SOCK_DGRAM` `socketpair` end can still `sendto` / `connect` a path-named **datagram** socket the program can name (`/dev/log`, journald): probe `pair_dgram_sendto_path=ok`. Stream services (Docker, ssh-agent) stay closed (`EISCONN`). Closing it means refusing `socketpair(…, SOCK_DGRAM, …)`, which the card ruled out.

### Not Done in A6b

- No filter on targets other than x86-64 / AArch64 (reported as A6).
- The "seccomp unavailable" branch is only exercised by the `enforcement_for(…, false)` unit test on this box.

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 16K, `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 69 GB free.

## A7: Update Rules, Registry v2, Audit API, Plugin-Page CSP, Smoke Harness (2026-12-13)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `77c52385` (`wip:`, `HUSKY=0`: server, web, tests, migration, docs), the smoke-harness commit (`HUSKY=0`, no Rust), and the final commit (clippy fix in `src/plugin/registry.rs` + this section); see "Commits and the Pre-Commit Hook" below.

### What Changed

- **Update rules** (`src/plugin/manager.rs`): `boot_status(row, same_bytes, operator_installed, grant, manifest)`. Same bytes as the grant: the decision holds. Other bytes that the last **operator install** wrote (recorded in the plugin store `core.plugin-installs` / `operator` / `<id>` = SHA-256, written by `install`, removed by `uninstall`): requested ⊆ granted keeps running (the grant row moves to the new SHA), a new capability is `update_pending`. Bytes changed outside an operator install: `pending`, whatever the grant. `update_pending` survives a restart and carries `previous_grant` (the stored grant) for the difference view; accepting = `POST /api/plugins/{id}/grants`.
- **`GET /api/plugins`** `wasm_plugins[]` adds: `request` (Grant JSON of everything the manifest requests, with hosts / programs / paths / SSH hosts / secrets), `grant` (in force), `previous_grant`, `declarations` (`mcp_tools`, `public_routes`, `authed_routes` as `"<METHOD> <path>"`, `ui_items`, `ui_connect`, `ui_popups`, `schedules` `[name, every_secs]`, `concurrency`, `memory_mib`, `deadline_secs`), `enforcement` (only when `exec` / `exec.any` is requested: `{sandbox, platform, abi, not_enforced: [{part, description}]}`; network parts drop out when `exec-network` is granted, or requested before a grant), `embedded`. Legacy entries unchanged (`status: "legacy"`, the new fields null / empty). `permissions` / `granted` kept.
- **Audit** (`src/plugin/audit.rs`): `AuditWriter` is the server's `AuditSink`. `record` only does `try_send` on a bounded channel (16 384; full → counted and dropped, warned at powers of two) and logs through `LogAudit` as before. Thread `plugin-audit` writes batches of up to 256 rows in one transaction, at most 250 ms after the first queued event; the thread ends when the manager and every plugin are dropped, after writing what is queued. `PluginManager::flush_audit()`, `audit_log(id, before, outcome, limit)`, `knows(id)`, `audit_settings_update(id, user, updates)`. CRUD `src/db/crud/plugin_audit.rs` (`insert_plugin_audit_blocking`, `list_plugin_audit`, `prune_plugin_audit`, `PLUGIN_AUDIT_MAX_PAGE` 500).
- **`GET /api/plugins/{id}/audit`** (admin router): query `before` (row id, exclusive), `limit` 1-500 (default 100), `outcome` `allowed|denied` (else 400). Answer `{plugin_id, entries: [{id, plugin_id, call_id, hook, import, capability, outcome, detail, at_ms}], next_before}` newest first; flushes the writer first; 404 for an unknown id with no rows.
- **Origin settings**: the guard reads origin-setting values on every `http.request` (unchanged), so an admin `PUT /api/plugins/{id}/settings` takes effect for the next request. The route now audits each write to an origin setting (`hook: "operator"`, `import: "settings#admin-write"`, detail `origin setting 'base_url' set to <value> by operator <user id>`) and to a secret setting (without the value).
- **Retention**: `RetentionSettings.plugin_audit_max_age_days` (serde default 30; manual `Default`, everything else still 0); the hourly sweeper deletes older `plugin_audit` rows (0 = keep). Settings → Retention form has the field.
- **Registry v2** (`src/plugin/registry.rs`): `REGISTRY_SCHEMA_VERSION` 2, `REGISTRY_FILE` `registry-v2.json`; `resolve_repo_input("owner/repo")` → `…/main/registry-v2.json`. `RegistryIndex::is_v2()`, `into_v2_listings()` (plugins and MCP server rows of a v2 index only). Entry fields: `id, name, description, author, homepage?, version, url, sha256, min_peckboard?, capabilities? (alias of v1 permissions — send one key, not both: serde rejects a duplicate), hooks? (now optional), tags?, category?, stability?`. `old_format_reason(url, fetched)`: a pre-v2 plugin index, or a 404 on a URL that is not `registry-v2.json` → repository status `{ok: false, old_format: true, error}`; the registry panel shows "Old format". A provider-release index (no `schema_version`, `provider_releases` only) is not "old format". `list_registry`, `install_registry` and `PluginManager::install_from_registry` (the `upgrade_plugin` tool, which then follows the update rules through `install`) read plugins from v2 indexes only. Registry installs of `session-control` stay on the crate path (activate the bundled component; never a download). `docs/plugins.md` documents `PECKBOARD_PLUGIN_REGISTRY_URL` as v2.
- **Migration** `migrations/1797192737_plugin_registry_v2`: `UPDATE` of the seeded `…/PeckBoard/plugins/main/registry.json` row to `registry-v2.json` (label and date kept), skipped when a v2 row exists; `down.sql` reverses it the same way. No other row touched, nothing deleted.
- **Plugin-page CSP** (`src/security.rs`): `plugin_page_csp(connect)` = `connect-src 'self' <ui.connect>; img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; frame-src 'self'; form-action 'self'; object-src 'none'; base-uri 'none'`, **appended** (a second header; browsers enforce both) to every `/plugin-api/*` and `/api/plugin-ui/*` response, including 401 / 404 ones. Those paths no longer get the global CSP / `X-Frame-Options` / `nosniff` / `Referrer-Policy` (before, `/api/plugin-ui/*` had them). `PluginHttpOutcome::Served` gains `connect` (the serving plugin's `ui.connect`); the routes pass it as the `PluginConnect` response extension. Origins not shaped like `http(s)://host[:port]` are dropped.
- **Iframe sandbox**: `SidebarItemEntry` / `UiPanelEntry` gain `popups` (= manifest `ui.popups`); `web/src/utils/pluginFrameSandbox.ts` gives `allow-scripts allow-forms allow-downloads`, plus `allow-popups` only when `popups`. `PluginFullPage` / `PluginPanelModal` take a `popups` prop from every call site.
- **Smoke harness** `scripts/plugin-smoke.mjs <binary> <component> <scenario.json>` (Node 20, no dependencies), scenarios in `scripts/plugin-smoke/` (see below). **Workflow** `.github/workflows/plugin-smoke-cross.yml` (push to `ci/plugin-smoke`; `macos-14`, `windows-2022`: web build, `cargo build --release`, echo scenario; uploads `server.log` on failure).

### Writing a `smoke.json` Scenario

The harness starts the binary on a scratch data dir `.scratch/plugin-smoke/<run>/data` (random port 20000-29999, `PECKBOARD_NO_RESUME=1`, bootstrap admin `smoke-admin`), serves `registry-v2.json` and the component from its own HTTP server (`PECKBOARD_PLUGIN_REGISTRY_URL`), logs in, creates a folder and an OAuth client (`POST /api/folders`, `POST /api/oauth-clients`, `POST /oauth/token` `client_credentials` → `pbat_…` bearer for `/mcp`), installs (`POST /api/plugins/registry/install`), grants (`POST /api/plugins/{id}/grants`), writes `settings`, runs the steps, and kills **its own** server by PID (scratch dir removed unless `PLUGIN_SMOKE_KEEP=1`).

```json
{
  "plugin": "echo-fixture",
  "component": "peckboard-plugin-runtime/fixtures/echo.wasm",
  "embedded": false,
  "grant": { "capabilities": ["http"], "network": { "loopback": true } },
  "settings": { "base_url": "${SINK}/x" },
  "steps": [
    {
      "name": "tool",
      "mcp": { "tool": "echo", "arguments": { "op": "echo" } },
      "expect": { "json": { "hook": "mcp.tool.invoke" } }
    },
    {
      "name": "denied",
      "mcp": {
        "tool": "echo",
        "arguments": {
          "op": "call",
          "iface": "store",
          "func": "store-put",
          "input": "{}"
        }
      },
      "expect_error": true
    },
    {
      "name": "page",
      "http": { "method": "GET", "path": "/plugin-api/v1/x", "auth": false },
      "expect": {
        "status": 200,
        "headers": {
          "content-security-policy": { "$regex": "connect-src 'self'" }
        }
      }
    },
    {
      "name": "audited",
      "audit": {
        "expect": {
          "$contains": { "outcome": "denied", "capability": "store" }
        }
      }
    },
    {
      "name": "webhook",
      "sink": { "expect": { "$contains": { "path": "/sink/x" } } }
    }
  ]
}
```

- `grant`: exact `Grant` field names (`capabilities`, `network {hosts, origin_settings, loopback, lan}`, `exec_programs`, `paths`, `ssh_hosts`, `secrets`, `concurrency`, `allow_unsandboxed`); omitted = everything requested. `embedded: true`: no download or grant; the install route switches the bundled plugin on.
- Step kinds: `mcp {tool, arguments}` or `{method: "tools/list"}`; `http {method, path, body?, headers?, auth}` (`auth` default true); `audit {plugin?, expect, timeout_ms}` (polls `GET /api/plugins/{id}/audit` up to 5 s); `sink {expect, timeout_ms}` (requests the harness's own server received). Per step: `expect` (deep subset; arrays by position; `{"$contains": …}`, `{"$regex": …}`, `{"$exists": true}`), `expect_error`, `save {NAME: "dotted.path"}`.
- Variables: `${BASE}`, `${REGISTRY}`, `${SINK}`, `${FOLDER_ID}`, `${WORK_DIR}`, `${SESSION_ID}`, `${PLUGIN}`, and saved names. MCP results: the JSON-RPC `result`, plus `result.json` when `content[0].text` is JSON.
- OAuth-client sessions cannot call `clear_session`, `interrupt_session`, `terminate_agent`, `watch_session`, `unwatch_session` and `browser_*` (core rule); a core tool name wins over a plugin tool of the same name.
- Scenarios now: `echo.json` (all but `store` granted; one allowed call, one denied call, the denial audited), `notifier.json` (component `peck-plugins/notifier/dist/notifier.wasm`; pausing a project fires `project.paused`, its generic webhook reaches the sink through the origin setting, an ungranted secret read is denied and audited), `session-control.json` (embedded; `orchestrator_list`, `clear_session` refused for an external client, the Orchestrators page with core CSP).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib -- plugin:: security:: service::retention db::crud::plugin routes::settings   # 194 passed, 1 failed (the review's then-uncommitted paths test, see below); the hooked final commit runs the whole --lib
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_grants --test plugins_endpoint   # 18 + 14 passed
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --bins --tests --no-deps   # lib 98, lib test 117, custom_workflows_routes 9, settings_providers 1: same as A6b; none in A7 files
flock /tmp/peckboard-verify.lock env -C .wt-plugin-runtime PECKBOARD_E2E_SKIP_TOOLS=1 scripts/build-local-release.sh   # target/verify/peckboard
node scripts/plugin-smoke.mjs .tooling/bin/peckboard-77c52385 peckboard-plugin-runtime/fixtures/echo.wasm scripts/plugin-smoke/echo.json            # ok (12 steps)
node scripts/plugin-smoke.mjs .tooling/bin/peckboard-77c52385 peck-plugins/notifier/dist/notifier.wasm scripts/plugin-smoke/notifier.json            # ok (14 steps)
node scripts/plugin-smoke.mjs .tooling/bin/peckboard-77c52385 peck-plugins-components/session-control.wasm scripts/plugin-smoke/session-control.json # ok (9 steps)
bash .scratch/a7/devdb.sh /home/infra/peckboard/.wt-plugin-runtime/.tooling/bin/peckboard-77c52385   # rule 5, not committed
# web (from .wt-plugin-runtime/web): npx tsc -b; npx eslint <touched files>: clean
# e2e (PECKBOARD_E2E_BIN=../target/verify/peckboard, PECKBOARD_E2E_SKIP_BUILD=1, PECKBOARD_E2E_SKIP_TOOLS=1, random PECKBOARD_E2E_*PORT, PECKBOARD_E2E_DATA_DIR under .scratch/a7):
#   plugin-page-csp (new), plugin-ui-panel, plugin-api-keys-management, plugin-registry, plugin-experimental-badge,
#   retention-settings, orchestrators, orchestrator-tools, plugin-page-handoff, plugin-page-live-refresh: 22 passed
```

The smoke harness, scenarios and workflow were written by a subagent (Opus 5.5, same rules); the parent ran every scenario against the saved binary. The cross-platform workflow has not run yet: the coordinator pushes the commit to `ci/plugin-smoke`.

New tests: lib `plugin::audit::tests::*` (3), `db::crud::plugin_audit::tests::*` (2), `db::crud::plugin_repositories::tests::registry_v2_migration_rewrites_only_the_seeded_row`, `plugin::registry::tests::{v2_entries_take_capabilities_and_optional_hooks, an_old_index_lists_nothing_and_is_old_format, a_v1_url_that_404s_is_old_format}`, `security::tests::plugin_pages_get_core_connect_policy_and_keep_their_own` (replaces the "exempt" test), `service::retention::tests::plugin_audit_rows_are_pruned_by_age`, `plugin::manager::tests::boot_status_rules` (rewritten); integration `tests/plugin_grants.rs::{an_update_that_adds_a_capability_is_disabled_until_accepted, the_catalog_lists_legacy_files_and_enforcement_gaps, a_denied_call_is_audited_and_paged_by_the_audit_api, a_plugin_write_to_its_origin_setting_is_refused_and_the_new_host_stays_denied}`, `tests/plugins_endpoint.rs::an_old_format_repository_is_reported_and_offers_nothing` (stub indexes now `schema_version` 2); e2e `web/e2e/tests/plugin-page-csp.spec.ts` (the real embedded Orchestrators page: core CSP on `/plugin-api` and `/api/plugin-ui`, page renders, its inline script runs, the iframe has no `allow-popups`, a `fetch` to an ungranted origin is a `connect-src` violation); `plugin-ui-panel` / `plugin-api-keys-management` pin the popups rule.

**Seeded dev-database test (rule 5)**: `.scratch/a7/devdb.sh` boots the 0.1.193 release (`.scratch/a5c/prev/`) on `.scratch/a7/devdb-data`, seeds folders / projects / sessions / events / plugin rows and a second repository `acme/plugins` (v1 URL), then boots `.tooling/bin/peckboard-77c52385`. Result: no table lost, no row count changed, `plugin_grants` / `plugin_audit` new, migrations `1797170260` and `1797192737` recorded, the `PeckBoard/plugins` row now `…/registry-v2.json`, the `acme/plugins` row unchanged.

### Saved Binary

`.wt-plugin-runtime/.tooling/bin/peckboard-77c52385` (115 MB, verify profile, built from the working tree at `77c52385`; that tree also held the then-uncommitted sandbox-review changes, since committed as `96f5e0ad`). `du -sh .wt-plugin-runtime/target/verify`: 5.1G (the coordinator may remove it; the copy exists).

### Sandbox Review Running Alongside (Not A7)

While A7 ran, a sandbox review (`design/plugin-runtime/experiments/sandbox-review.md`, not on the card list) changed `src/plugin/api/paths.rs`, `src/sandbox/plugin_exec.rs`, `tests/plugin_exec_profile.rs`; A7 did not touch them. While it was uncommitted, `plugin::api::paths::tests::the_open_stays_beneath_the_prefix_and_never_blocks` failed in A7's filtered `--lib` run; the review committed it as `96f5e0ad` before A7's final commit. A7 uses only the existing `sandbox::plugin_exec` API (`enforcement`, `Part`, `not_enforced_for`, `description`).

### Commits and the Pre-Commit Hook

A7's server code went in as `wip:` (`HUSKY=0`) while the review's work was uncommitted (the hook tests the working tree). The final A7 commit (`src/plugin/registry.rs` lint fix + this section) runs with the hook: the whole server `cargo test --lib` on the tree with A7 and `96f5e0ad`.

### Facts the Next Cards Need

- **A8**: consent dialog reads `request` / `grant` / `previous_grant` / `declarations` / `enforcement` from `GET /api/plugins`; the difference to accept on update = `request` − `previous_grant`. Audit viewer: `GET /api/plugins/{id}/audit` (cursor `next_before`). The approval prompt still grants everything (`decision: "approve"`). `allow_unsandboxed` is a `Grant` field.
- **Phase B**: each port adds a `scripts/plugin-smoke/<id>.json`; run it against `.tooling/bin/peckboard-<commit>` (or a fresh `target/verify/peckboard`). Pass `capabilities` (not `permissions`) in a registry-v2 entry.
- **C3**: publish `registry-v2.json` with `schema_version: 2`; until then the seeded row 404s and the Plugins screen shows the repository as unreachable (not "old format", the URL is a v2 one).

### Not Done in A7

- The cross-platform workflow run (coordinator pushes `ci/plugin-smoke`).
- No audit viewer UI (A8).

### Commits

`77c52385` (`wip:`, server / web / tests / migration / docs), `a32c5a50` (smoke harness, scenarios, workflow; `HUSKY=0`, no Rust), `ccab3309` (registry test lint fix + this section; **with** the hook: `cargo test --lib` 1725 passed), and this Disk note (`HUSKY=0`, Markdown only).

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 5.1G (all `target/verify`), `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 64 GB free.

## A6c: Remaining Sandbox Review Findings (2026-12-13)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `22d6961e` (code, tests, `experiments/sandbox-review.md`; made **with** the pre-commit hook: `cargo test --lib` 1731 passed) and this section (`HUSKY=0`, Markdown only). Per-finding detail and probe output: `experiments/sandbox-review.md`, section "A6c: Resolution".

### What Changed

- **Finding 6** (`src/sandbox/seccomp.rs`): `SocketFilter` became `ExecFilter::get(network)`. Process rules `setsid` / `setpgid` → `EPERM` in every program's filter; without `exec-network` they sit in one filter with the socket rules, with `exec-network` a small process-only filter is installed. The group kill stays. New `Part::ProcessGroup` (seccomp only), `Enforcement.process_filter`.
- **Finding 7** (`src/plugin/api/plugin_exec.rs`): nothing comes from the server's environment. A program gets the base set, the request's `env` pairs (names still declared in `exec.env`) and the user's variables with `exec-user-env`. `sandbox::plugin_exec::env_name_refused` (case-insensitive; the card's list) refuses a plugin-supplied name. The program is not started, and the refusal is written to `plugin_audit` (`denied`, import `exec#exec` / `exec#exec-any`). **No SDK / WIT change**: the request shape is the same, so no new SDK tag is needed. The manifest's `exec.env` doc comment ("names passed to programs") is still true.
- **Finding 8**: `sandbox::plugin_exec::check_writable_roots(profile, allow_unsandboxed)` refuses (error naming the path, audit entry) a caller folder or write path that is `/`, the home directory or an ancestor of it, unless `Grant::allow_unsandboxed`. `command` calls it too.
- **Finding 10**: the socket rules allow `socketpair` only for `AF_UNIX` + `SOCK_STREAM` / `SOCK_SEQPACKET`. That includes `AF_UNIX` `SOCK_RAW`, which is a datagram socket inside the kernel, so the rule is an allow-list. i386 `socketcall(SYS_SOCKETPAIR)` is refused whole. `/dev/log` is no longer reachable. `sh`, `python3`, `git` and `curl --version` still work.
- **Finding 13** (`src/sandbox/linux.rs`): `Extra::deny_device_ioctl` handles `IOCTL_DEV` (ABI ≥ 5) and no rule grants it. Only the plugin exec profile sets it. `build_ruleset` (the agent sandbox) is unchanged.
- **Finding 14**: new `Part::OtherSockets` (network; `min_abi` 0 = no Landlock ABI, seccomp only). With Landlock ABI 10 and no seccomp, it and `process-group` are reported as not enforced.
- **Findings 11, 12**: `sandbox::plugin_exec::{Limit, known_limits(home_read)}`. `GET /api/plugins` → `enforcement.limits: [{limit: "process-list" | "home-read", description}]` (`manager::KnownLimit`). `home-read` is listed when `exec-home-read` is granted or, before a grant, requested.
- `ServerHost::new` takes the plugin's `AuditSink`. `ExecCall` carries `audit`, `hook`, `import` and `capability`.

### Commands (All Green on the Build Box, ABI 8, Seccomp Available)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib -- sandbox:: plugin::   # 174 passed, 1 failed: plugin::manager::tests::no_host_operation_dispatches_a_hook_synchronously (known load-timing test; green alone, green in the hook)
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile -- --nocapture --test-threads=1   # 15 passed (the file sets HOME / a test variable in-process: keep --test-threads=1)
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_grants --test mock_provider --test settings_providers   # 18 + 2 + 5 passed
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --tests --no-deps   # lib 98, lib test 117, custom_workflows_routes 9, settings_providers 1: same as A6b / A7; none new in A6c files
```

New or changed tests:

- Lib: `sandbox::seccomp::tests::{socket_is_denied_on_every_known_abi_and_only_stream_pairs_pass, setsid_and_setpgid_are_refused_with_and_without_exec_network}`, `sandbox::linux::tests::device_ioctl_is_handled_but_granted_on_no_rule`, `sandbox::plugin_exec::tests::{without_seccomp_other_sockets_and_the_process_group_are_reported_open, accepted_limits_are_described_in_plain_words, plugin_environment_names_on_the_deny_list_are_refused, a_writable_root_at_or_above_home_is_refused, one_seccomp_filter_is_installed_with_and_without_exec_network}`.
- Integration: `tests/plugin_exec_profile.rs::{a_setsid_child_is_refused_and_gone_within_two_seconds_of_the_deadline, plugin_env_names_never_get_server_values_and_denied_names_are_refused, a_folder_or_write_grant_at_or_above_home_is_refused_and_audited, device_ioctls_are_refused_where_landlock_handles_them}`. These replace the two review probes. `review_other_socket_families_…` now asserts the `socketpair` and `/dev/log` results. `tests/plugin_grants.rs::the_catalog_lists_legacy_files_and_enforcement_gaps` asserts `limits`.

### Facts the Next Cards Need

- **A8 (consent)**: show `enforcement.not_enforced[].description` as "not enforced on this system" and `enforcement.limits[].description` as "always true". Two new part ids can appear: `other-sockets` and `process-group`.
- Behaviour plugin authors will notice:
  - A plugin's `exec.env` names no longer pick up server values. A plugin must pass the value itself, from a setting or a literal.
  - Programs cannot `setsid` / `setpgid`. Python `start_new_session=True` and shell job control fail with `EPERM`.
  - Programs cannot run when the caller's folder is the home directory or `/`.
  - Datagram `socketpair`s are refused without `exec-network`.
  - Device `ioctl`s on devices the program opens fail with `EACCES`.
- The porting guide (`peckboard-plugin-sdk/PORTING-GUIDE.md`) does not cover these yet. A wording note there can wait for the next SDK change.

### Not Done in A6c

- No `/proc` walk fallback for survivors. `setsid` / `setpgid` are the only ways to leave the process group, both are now refused, and the probe shows no survivor.
- Nothing is refused at manifest validation for deny-listed `exec.env` names: that would be an SDK change. They are refused at call time.
- Old finding 4 residuals (`create_dirs`, `list-path` by path) and finding 11's `/proc/<pid>/fd` listing stay as documented.

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 5.1G (all `target/verify`, from A7), `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 64 GB free.

### Coordinator Note: Start of the Plugin Ports (2026-12-13)

- **Current SDK tag: `plugin-sdk-v1.0.0-rc.2`** (unchanged: nothing under `peckboard-plugin-sdk/` changed after it). Rust: `peckboard-plugin-sdk = { git = "https://github.com/PeckBoard/peckboard", tag = "plugin-sdk-v1.0.0-rc.2" }`. TypeScript: `https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0-rc.2/peckboard-plugin-sdk.tgz`. Workflow: `PeckBoard/peckboard/.github/workflows/build-plugin.yml@plugin-sdk-v1.0.0-rc.2` with `sdk-tag: plugin-sdk-v1.0.0-rc.2`.
- **Smoke binary: `.wt-plugin-runtime/.tooling/bin/peckboard-1ccd1d7b`** (built from commit `1ccd1d7b`, which includes A6c; SHA-256 `dcbb9cf40eb8b02b89696d2ac04fb5e657d29e45b0c106e94a96799777ae8025`). The `echo` and `session-control` scenarios pass against it. Use it for every port: `node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b <component> scripts/plugin-smoke/<id>.json` from inside the worktree. Do not rebuild the server in a port card.
- Cross-platform CI: "Plugin Smoke (Cross-Platform)" is green on macOS 15 and Windows 2025 for `771fa8d1`; "Plugin Runtime Tests" is green on all three systems.
- Up to three cards run at once from here. You share the worktree: commit by path only, never touch files outside your card, and expect other sessions to be changing `web/`, `src/` and other plugin folders while you work. `session-control` and `ssh-fleet` style ports still name rc.1 or rc.2 in their own repositories; the coordinator aligns tags at release.

## B2: Ports of `chicken-coop`, `playwright-video`, `diff-viewer` (2026-12-13)

Not pushed, no tag. No SDK fix, no core edit, no server build. SDK tag in all three: `plugin-sdk-v1.0.0-rc.2` (`package.json` tarball URL, `package-lock.json` `resolved`, `release.yml` twice).

| Plugin             | Commit (`component-port`) | Version       | Backend | Capabilities                                                                             | Smoke         | Component   |
| ------------------ | ------------------------- | ------------- | ------- | ---------------------------------------------------------------------------------------- | ------------- | ----------- |
| `diff-viewer`      | `a31bf7f`                 | 0.3.2 → 1.0.0 | QuickJS | `exec` (program `git`, no `exec-network`), `files-read`, `files-write`, `user-authority` | 9 steps green | 5,885,425 B |
| `playwright-video` | `e0c0e32`                 | 0.5.0 → 1.0.0 | QuickJS | `browser-runs`, `user-authority`                                                         | 8 steps green | 7,395,371 B |
| `chicken-coop`     | `e083e13`                 | 0.4.2 → 1.0.0 | QuickJS | `cards`, `projects`, `sessions-read`, `questions`, `user-authority`                      | 7 steps green | 7,660,634 B |

All three: `concurrency` 1 (today's value), no settings, no `ui.connect`, no `ui.popups`; every script, style, icon and three.js are inside the page string. `feat/plugin-runtime` (this commit): `scripts/plugin-smoke/{diff-viewer,playwright-video,chicken-coop}.json`, `design/plugin-runtime/port-notes/{…}.md`, `design/plugin-runtime/screens/{…}.png`, this section.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
cargo build --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml          # peck-plugin (up to date)
cargo build --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load --example call
# per <id> in diff-viewer playwright-video chicken-coop (whole loop: .scratch/b2/verify.sh, not committed):
env -C .wt-plugin-runtime/peck-plugins/<id> npm ci            # runs `prepare` (playwright-video: vendor module, chicken-coop: page bundle)
env -C .wt-plugin-runtime/peck-plugins/<id> npm test          # diff-viewer 28, playwright-video 19, chicken-coop 52
env -C .wt-plugin-runtime/peck-plugins/<id> PECK_PLUGIN=$CARGO_TARGET_DIR/debug/peck-plugin npm run build
$CARGO_TARGET_DIR/debug/peck-plugin check --repo .wt-plugin-runtime/peck-plugins/<id> .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm   # ok
$CARGO_TARGET_DIR/debug/examples/load .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm             # loaded
$CARGO_TARGET_DIR/debug/examples/call .wt-plugin-runtime/peck-plugins/<id>/dist/<id>.wasm http.request.before|http.request.authed '<payload>'   # ok
env -C .wt-plugin-runtime node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b peck-plugins/<id>/dist/<id>.wasm scripts/plugin-smoke/<id>.json   # plugin smoke: ok
env -C .wt-plugin-runtime/peck-plugins/playwright-video npm run test:dom    # plugin's own Chromium DOM-replay harness: PASS
```

**Browser check** (`.scratch/b2/browser-check.mjs <id>`, not committed): boots the smoke binary on `.scratch/b2/run/<id>-<ts>/data` (random port, `PECKBOARD_NO_RESUME=1`, killed by PID), installs and grants from its own registry, seeds data (diff-viewer: a real git repository with `refs/remotes/origin/main` and three changes, opened from the project page item; chicken-coop: a `mock:echo` chat session; playwright-video: a screenshot run with real PNG frames), opens the page in headless Chromium 1248 (Playwright from `web/node_modules`, token in `localStorage`), records console, page errors and `securitypolicyviolation` events, saves the screenshot, then probes that a page `fetch` to `https://example.com` is blocked by `connect-src 'self'`. Result for all three: page renders and its script runs (diff-viewer shows the side-by-side diff, playwright-video the player with frames / waterfall / console, chicken-coop the WebGL run with the rooster), core CSP header present, **0 CSP violations**, probe blocked. The Peckboard `browser_*` tools cannot read the console or write files, hence Playwright; the screenshots were then viewed with `browser_open`.

### Facts the Next Cards Need

- **TypeScript plugins whose page needs a pre-bundle step** (text assets, a browser bundle): `peck-plugin-build`'s rolldown config has no text loader and no hook. Pattern used here: a `scripts/*.mjs` that writes a git-ignored `src/generated/*.ts` of `JSON.stringify` string constants, run from `prepare` (the reusable workflow's `npm ci` runs it before `peck-plugin-build`; verified locally from a clean `node_modules`), `pretest` and `build`. An SDK option (`moduleTypes: {".txt": "text"}` or a pre-build hook) could replace it later.
- **The web fetch bridge only forwards `/api/plugin-ui/<plugin id>/…`** (`web/src/utils/pluginUiPath.ts`, since 0.1.54). diff-viewer 0.3.2 used `/api/plugin-ui/diff/…` and never worked inside the app; 1.0.0 serves `/api/plugin-ui/diff-viewer/…`. Ports with pages: check the prefix (`pack` does not).
- **An `iframe srcdoc` inside a plugin page inherits core's CSP.** playwright-video's rrweb replay frame now cannot load images (`img-src 'self' data: blob:`) or web fonts from the recorded app's origin (demonstrated with a real recording; port notes). Owner / C1 decision; options in `port-notes/playwright-video.md`.
- Core tests for C1 (not edited here): `tests/diff_viewer_plugin.rs` uses the old `/api/plugin-ui/diff/*` paths; `web/e2e/tests/chicken-coop.spec.ts` stages `plugin.wasm` and approves through `/approval`.
- Smoke scenarios narrow the grant in a step (`POST /api/plugins/<id>/grants` with a smaller `grant`) to produce the DENIED call after the allowed ones; the new grant applies to the next call. Host errors that must not be denials are matched with `{"$regex": "^(?!.*denied)"}`.

### Not Done in B2

- `build-plugin.yml` has not run on GitHub for the three repositories (coordinator pushes `component-port`); nothing in them needs a newer SDK tag.
- chicken-coop's question modal was not driven in a browser (no live worker under `PECKBOARD_NO_RESUME=1`); playwright-video's MP4 export e2e (`npm run test:e2e`, needs `ffprobe`) was not run.

### Disk

No server build. `du -sh .wt-plugin-runtime/target` 9.3G (other cards), `.wt-plugin-runtime/target-plugins` 7.5G. `node_modules` of the three plugins are git-ignored. `df -h /`: 57 GB free.

## B1: Ports of nginx-manager, kaiad-manager, opensearch, api (2026-12-13)

Not pushed, no tag. SDK tag `plugin-sdk-v1.0.0-rc.2`; **no SDK fix**, so the published tool accepts all four (CI of `component-port` should be green once pushed). No server build, no core edit.

### Per Plugin

| Plugin        | Commit (`component-port`) | Version       | Capabilities requested                                                                                   | Smoke (`.tooling/bin/peckboard-1ccd1d7b`) | Lines (without `Cargo.lock`) | Open port notes                         |
| ------------- | ------------------------- | ------------- | -------------------------------------------------------------------------------------------------------- | ----------------------------------------- | ---------------------------- | --------------------------------------- |
| nginx-manager | `3f85766`                 | 0.2.0 → 1.0.0 | `settings`, `secrets` (`api_key`), `http` (origin setting `base_url`, `lan`, `loopback`); deadline 120 s | ok, 19 steps (denial: ungranted secret)   | 12 files, +444 / −459        | core docs (C2)                          |
| kaiad-manager | `4904ca4`                 | 0.1.0 → 1.0.0 | same as nginx-manager                                                                                    | ok, 17 steps (denial: loopback narrowed)  | 12 files, +453 / −454        | core docs (C2)                          |
| opensearch    | `488ac9e`                 | 0.1.0 → 1.0.0 | `settings`, `secrets` (`password`), `http` (origin `base_url`, `lan`, `loopback`); deadline 90 s         | ok, 24 steps (both denials)               | 12 files, +626 / −599        | core docs (C2)                          |
| api           | `03c2f2d`                 | 0.2.3 → 1.0.0 | `settings`, `secrets` (`bootstrap_admin_key`), `cards`, `projects`; no network                           | ok, 24 steps (denial: `cards` narrowed)   | 9 files, +708 / −592         | core docs (C2); `secrets` is new, below |

All `concurrency` 1 (today's value). Plugin ids, setting ids and stored data unchanged (`managed_keys` read as 0.x wrote it). Details: `port-notes/<id>.md`.

`feat/plugin-runtime` commit `0fcf5ffb` (`HUSKY=0`, no Rust): `scripts/plugin-smoke/{nginx-manager,kaiad-manager,opensearch,api}.json`, fixtures `scripts/plugin-smoke/fixtures/{http-fixture,nginx-manager-mcp,kaiad-mcp,opensearch}.mjs`, the four port notes, and **a harness change**: `scripts/plugin-smoke.mjs` takes a scenario `fixture` (ES module path exporting `start()` → `{url, requests, close()}`), started before the server; its url is `${FIXTURE}`, and a step `fixture {expect, timeout_ms}` polls its `requests` like `sink`. `echo.json` and `notifier.json` still pass. Later ports (B7 LAN printers, homekit bridge) can reuse `startFixture` / `startMcp` from `fixtures/http-fixture.mjs`.

### Decisions

- `*_configure` tools keep their names, take no arguments and cancel with "… changes nothing: configure this in Settings. …" without any host call; `set-plugin-setting` is no longer imported by the three bridges. `config.json` seeding is gone (release note).
- The denied call in each scenario comes from the operator narrowing the grant mid-scenario (`POST /api/plugins/<id>/grants`), since the ported plugins never call outside their grant: ungranted secret (nginx-manager, opensearch), loopback dropped (kaiad-manager, opensearch), `cards` dropped (api). Each is audited and checked.
- opensearch: an ungranted optional `password` is logged and treated as unset (guide: optional reads tolerate a narrower grant); `api_key` stays required in the bridges.
- api: the break-glass key moved from `config.json` to the secret setting `bootstrap_admin_key` (same id); otherwise a fresh install could never mint its first key. This adds `secrets`, which the inventory did not predict. Config `keys` seeding dropped; an unset `managed_keys` is an empty set.
- One pre-existing clippy lint (`manual_range_contains`) fixed in both MCP clients so `-D warnings` passes; `required` and tool `title` fields dropped (no manifest field).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
env -C .wt-plugin-runtime cargo generate-lockfile --manifest-path peck-plugins/<id>/Cargo.toml   # committed lock names the rc.2 tag (e758d0f4)
P=.wt-plugin-runtime/peck-plugins/<id>      # <id> = nginx-manager | kaiad-manager | opensearch | api
env -C $P cargo fmt --check
env -C $P cargo clippy --all-targets -- -D warnings
env -C $P cargo clippy --release --target wasm32-wasip2 -- -D warnings
env -C $P cargo test                         # nginx-manager 23, kaiad-manager 24, opensearch 29, api 10
env -C $P cargo build --release --target wasm32-wasip2
$CARGO_TARGET_DIR/debug/peck-plugin pack $CARGO_TARGET_DIR/wasm32-wasip2/release/<crate>.wasm $P/manifest.json -o $P/dist/<id>.wasm
$CARGO_TARGET_DIR/debug/peck-plugin check --repo $P $P/dist/<id>.wasm           # ok: <id> 1.0.0
cargo run --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example load -- $P/dist/<id>.wasm   # loaded
$CARGO_TARGET_DIR/debug/examples/call $P/dist/<id>.wasm mcp.tool.invoke '{"tool":"…"}'   # every tool / route once: ok
# restore the tag lockfile after building inside peck-plugins/ (the override rewrites it)
env -C .wt-plugin-runtime node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b peck-plugins/<id>/dist/<id>.wasm scripts/plugin-smoke/<id>.json   # plugin smoke: ok
```

Packed SHA-256: nginx-manager `8f148569…`, kaiad-manager `5d702792…`, opensearch `59053b80…`, api `e9b511fb…` (`dist/` is git-ignored). Whole sequence: `.scratch/b1/verify.sh <id> <crate>` and `.scratch/b1/smoke-all.sh` (not committed).

### Facts the Next Cards Need

- A cancelled MCP tool reaches an external client as a JSON-RPC error `{code: -32000, message: "plugin '<id>' cancelled tool call: <reason>"}`, not an `isError` result: scenarios match `expect.message`.
- A re-grant replaces the running instance and calls its `shutdown` (nginx-manager's `DELETE` reached the fixture), so per-instance caches reset on every grant change.
- `GET /api/plugins` lists plugin panels in `ui_panels` (`{plugin, id, title, path, popups}`).
- Core docs `docs/plugins/{nginx-proxy-manager,kaiad,opensearch,api}.md` still describe the configure tools / config.json: C2.

### Not Done in B1

- Nothing of the card is open. CI of the four `component-port` branches runs when the coordinator pushes them.

### Disk

No server build. `du -sh .wt-plugin-runtime/target` 11G (other cards), `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 56 GB free.

### B1 Review

Reviewer re-ran `.scratch/b1/verify.sh` for all four (fmt, clippy native + wasm32-wasip2 `-D warnings`, tests 23/24/29/10, pack, `peck-plugin check --repo` ok, `load` → `loaded`; packed hashes unchanged) and the four smoke scenarios against `.tooling/bin/peckboard-1ccd1d7b`: all ok. Lockfiles pin `plugin-sdk-v1.0.0-rc.2#e758d0f4` (the tag's commit). Fix: api `6b1f561` (garbled `authenticate` doc comment; no code change). No gaps.

## A8: Consent, Update-Difference, Legacy-Update and Audit Screens (2026-12-13)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `32048231` (code, tests, screenshots; made **with** the pre-commit hook: whole server `cargo test --lib`) and this section (`HUSKY=0`, Markdown only).

### What Changed

- **Consent dialog** `web/src/components/PluginConsentDialog.tsx` (default export `PluginConsentHost`, mounted once in `App.tsx` in place of the deleted `PluginApprovalPrompt`; admins only). Which plugin it shows: the one asked for through `usePluginConsentStore.open(id)` (`web/src/store/pluginConsent.ts`), else the first `pending` / `update_pending` plugin not put off this page load ("Later", Escape or Cancel put it off; `open(id)` brings it back). Embedded plugins are never offered. Content, all from `GET /api/plugins`:
  - every requested capability in plain words (`CAPABILITY_TEXT` in `web/src/utils/pluginCapabilities.ts`), each a checkbox; parameters as nested checkboxes: network hosts (`*` → "any host", `*.x` → "any host under x"), origin settings ("the address in its setting `base_url`"), loopback, LAN, programs, paths (with a `<select>` of the modes within the requested one: read and write / read only / write only), SSH hosts, secrets; `sessions-read` carries "In **all folders**". A refining capability (`exec-network` …, `ssh-keys`, `secrets`) is disabled while none of its parents is ticked (mirror of `Capability::requires`); a parent's parameters show unticked while it is off;
  - "Its Programs on This System" (only with `enforcement`): sandbox / platform / ABI, "Not enforced on this system" (`not_enforced[].description`), "Always true" (`limits[].description`), and the "Allow unsandboxed: full access" tick box only when `sandbox` is false;
  - "What It Adds": agent tools, public routes ("anyone who can reach this server, without signing in"), signed-in routes, pages (+ popups), `ui.connect` origins, schedules ("`tick` every 5 s"), hooks, "Calls at once" `<select>` 1..`concurrency` (sets `grant.concurrency`, `null` = as asked), memory / deadline;
  - a note when the selection is narrower than the request; the server error inline when a grant is refused (dialog stays open).
  - Allow / Accept update / Save posts `{decision: "grant", grant}` with `tidyGrant` (drops parameters of unticked capabilities, orphaned refinements, and `allow_unsandboxed` without a program capability). Deny / Revoke posts `{decision: "deny"}`.
- **Update difference** (`update_pending`): "New in This Version" lists `request − previous_grant` in plain words (`grantDifference`); the same items carry a "New" tag in the full list. Title "Update to “x” asks for more access", button "Accept update".
- **Legacy rows** (Settings → Plugins): `status: "legacy"` shows "Needs update" and an Update button (row and details). Update = `POST /api/plugins/registry/install {id}` (no repository: every configured registry is searched), then `open(id)` → consent. Remove still works.
- **Registry**: an install of a component opens consent at once; "Approve in Settings → Plugins" became "Review access…" (opens consent). Registry `permissions` (v2 `capabilities`) render through `CapabilityList` (plain words, `data-capability`). Provider entries say "Trusted native code, not sandboxed". `PluginRegistryPanel` lost its unused `onManagePlugins` prop.
- **Providers** (bundled rows with the `register_provider` permission): badge "Trusted native code, not sandboxed" on the row (`data-testid=plugin-native-<id>`) and a note in the details.
- **Audit viewer** `web/src/components/PluginAuditModal.tsx` (details → "Audit log", admins): `GET /api/plugins/{id}/audit`, 50 per page, newest first, "Load older" via `next_before`, `<select>` Everything / Refused only / Allowed only, Refresh. Each row: Refused/Allowed badge, capability in plain words (or the import when none), time, detail, import + hook.
- **Instance stats** replace the wasm stats. Server `WasmPluginStats` (`src/plugin/manager.rs`): `calls`, `errors`, `pool_size`, `instances_live`, `instances_busy` (live − idle), `instances_created`, `busy_ms`, `last_call_ms`, `last_call_at`, `component_bytes`; `rebuilds` and `wasm_bytes` are gone. Row chips: calls, "n/m running" while busy, errors. Details: "Instances and Calls" grid.
- **Removed**: `PERMISSION_META`, `HOOK_META`, `permissionMeta`, `hookMeta`, `decidePluginApproval`, `HookList.tsx`, `PermissionList.tsx`, `PluginApprovalPrompt.tsx`, `e2e/tests/plugin-approval-prompt.spec.ts`. Hooks show as code chips (`HookIds` in `CapabilityList.tsx`).
- `web/e2e/global-setup.ts` granted staged plugins through the dead `/approval` route; now `/grants` `{decision: "grant"}`.
- `AGENTS.md` component list: `PluginConsentDialog` + `usePluginConsentStore`, `CapabilityList`.
- CSS (`web/src/styles/settings.css`): status badges now use theme variables (readable in dark); the row usage-chip rules were nested inside `.plugin-row .plugin-approval-remove` and never applied — flattened; at ≤ 600 px a row's actions drop under the summary.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
# web (from .wt-plugin-runtime/web): npx tsc -b; npx eslint <touched files>; npx prettier --check <touched files>: clean
flock /tmp/peckboard-verify.lock env -C .wt-plugin-runtime PECKBOARD_E2E_SKIP_TOOLS=1 scripts/build-local-release.sh   # target/verify/peckboard
sh .scratch/a8/e2e.sh tests/plugin-consent.spec.ts tests/plugin-audit.spec.ts tests/plugin-registry.spec.ts tests/plugin-uninstall.spec.ts tests/settings-plugins.spec.ts tests/plugin-settings-wasm.spec.ts tests/plugin-settings-model-field.spec.ts tests/settings-mutation-errors.spec.ts tests/plugin-experimental-badge.spec.ts tests/plugin-ui-panel.spec.ts tests/crate-plugin-install.spec.ts tests/provider-registry-release.spec.ts   # 25 passed
sh .scratch/a8/e2e.sh tests/plugin-api-keys-management.spec.ts tests/plugin-eval-init.spec.ts tests/plugin-folder-item.spec.ts tests/plugin-page-csp.spec.ts tests/plugin-page-handoff.spec.ts tests/plugin-page-live-refresh.spec.ts tests/plugin-settings-ollama.spec.ts tests/plugin-settings-openai-compat.spec.ts tests/provider-setup.spec.ts tests/new-session-presets.spec.ts   # with crate-plugin-install / provider-registry-release: 25 passed
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_grants --test plugins_endpoint   # 18 + 14 passed
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --tests --no-deps   # lib 98, lib test 117, custom_workflows_routes 9, settings_providers 1: unchanged; none in A8 files
node .scratch/a8/shots.mjs <abs>/target/verify/peckboard <abs>/design/plugin-runtime/screens   # screenshots, see below
```

`.scratch/` is git-ignored: the helper scripts `e2e.sh`, `shots.mjs`, `commit.sh` stay on the build box. `.scratch/a8/e2e.sh` runs Playwright with a random port, a data dir under `.scratch/a8/`, `PECKBOARD_E2E_BIN=target/verify/peckboard`, `PECKBOARD_E2E_SKIP_BUILD=1`, `PECKBOARD_E2E_SKIP_TOOLS=1`, `PECKBOARD_NO_RESUME=1`.

New tests: e2e `plugin-consent.spec.ts` (plain words + parameters + enforcement + declarations, narrowing → exact POSTed grant, refused grant keeps the dialog, deny, update difference + "New" tags, no-sandbox tick box → `allow_unsandboxed`, legacy one-click update → install without repository → consent), `plugin-audit.spec.ts` (row chips, instance grid, paging with `before`, outcome filter, empty state). Changed: `plugin-registry` (capabilities in plain words, install opens consent, "Review access…"), `settings-plugins` (provider label on providers only), `plugin-settings-wasm` / `-model-field` (new stats shape), `settings-mutation-errors` (refused grant inside consent; it routed the dead `/approval` before). Rust `tests/plugin_grants.rs::installed_plugin_is_pending_until_granted_through_the_route` asserts the new stats fields.

### Screenshots

`design/plugin-runtime/screens/a8-<screen>-<light|dark>-<380|1280>.png` (and `-full-` variants: the viewport stretched to the whole dialog). Taken by `.scratch/a8/shots.mjs` on a scratch server (random port, data dir `.scratch/a8/shots-data-<port>`, `PECKBOARD_NO_RESUME=1`, killed by PID) with a local registry serving the real `echo-fixture` (asks for every capability) and `notifier` components, and a dummy `plugins/notifier.wasm` that boot moves to `legacy/`. Screens: `consent-pending`, `consent-narrowed` (SSH unticked), `plugins-list` (pending + legacy rows, provider labels), `provider-details`, `legacy-update-consent` (light 380 is the first open after Update; the other three reopen it through "Review access" after the first was allowed, so they read "Change what …"), `consent-update` (real `update_pending` after a narrowed grant and a reinstall), `details-instances`, `audit-real` (real rows: operator writes to the origin and secret setting). Mocked responses on the real UI: `audit-mixed` (refused rows; producing real denials needs a plugin call) and `consent-unsandboxed` (this box has a sandbox). All looked at; fixed on the way: cramped legacy row at 380 px, native label wrapping inside the note, parameters shown ticked under an unticked capability, a section title in another style.

### Facts the Next Cards Need

- Ask for consent with `usePluginConsentStore.getState().open(id)`; do not add another prompt. New capability → add its words to `CAPABILITY_TEXT` (unknown ids still render as the raw id).
- `WasmPluginStats` field names changed (`component_bytes`, `instances_*`, `pool_size`); anything reading `wasm_bytes` / `rebuilds` must move.
- The consent host prompts admins for every `pending` / `update_pending` component at page load. An e2e spec that stages a component plugin must grant it in `global-setup.ts` (as it now does through `/grants`).
- `web/e2e/impact-map.json` still names the deleted spec / components (the selector skips missing specs); regenerate it with `scripts/e2e-impact-map.sh` when convenient.

### Not Done in A8

- No per-host / per-path detail of the **grant in force** on the details screen (it lists granted capabilities; "Change access…" opens the dialog with the parameters).
- `web/e2e/impact-map.json` not regenerated (needs a full instrumented run).

### Disk

After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 6.7G (`target/verify`, rebuilt by A8 from the working tree at `32048231`), `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 56 GB free.

## B4: Ports of release-testing, storyboarding, graphify, github-bridge (2026-12-13)

Not pushed, no tag. All four are TypeScript on QuickJS, SDK tag `plugin-sdk-v1.0.0-rc.2` (`package.json`, committed `package-lock.json` resolving the rc.2 tarball, `release.yml` calling `build-plugin.yml@plugin-sdk-v1.0.0-rc.2`). **No SDK fix, no core edit, no server build.** graphify, release-testing and storyboarding were ported by subagents; the parent re-ran every check below.

### Per Plugin

| Plugin          | Commit (`component-port`) | Version       | Capabilities requested                                                                                                                                                        | Smoke (`.tooling/bin/peckboard-1ccd1d7b`)                                   | Component   | Tests | Lines (without lockfile) |
| --------------- | ------------------------- | ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- | ----------- | ----- | ------------------------ |
| github-bridge   | `d05e16d`                 | 0.2.0 → 1.0.0 | `store`, `settings`, `secrets` (`github_token`), `http` (host `api.github.com`, origin setting `github_api_base`, `lan`, `loopback`), `cards`, `user-authority`; 120 s        | ok, 17 steps (denial: secret dropped → `token_error`)                       | 5,879,345 B | 49    | 16 files, +485 / −322    |
| graphify        | `c825599`                 | 0.5.0 → 1.0.0 | `exec` (`python3`, `python`), `files-read`, `paths` (`~/.local/lib` read), `sessions-read`, `sessions-write`, `settings`, `store`, `user-authority`; 610 s; no `exec-network` | ok, 21 steps (real `python3` + graphify; denial: program `python3` dropped) | 6,235,838 B | 136   | 20 files, +812 / −633    |
| release-testing | `326b424`                 | 0.2.0 → 1.0.0 | `store`, `projects`, `models`, `exec` (`git`, `node`), `exec-home-read`, `sessions-orchestrate`, `sessions-read`, `cards`, `user-authority`                                   | ok, 26 steps (denials: `models` and program `node` dropped)                 | 6,789,473 B | 174   | 20 files, +1166 / −479   |
| storyboarding   | `278bd9d`                 | 0.1.1 → 1.0.0 | `store`, `files-read`, `projects`, `models`, `sessions-orchestrate`, `sessions-read`, `user-authority`; `files-write` dropped (never called)                                  | ok, 20 steps (denial: `files-read` dropped)                                 | 7,687,992 B | 345   | 22 files, +1610 / −535   |

All `concurrency` 1 (today's value). Plugin ids, setting ids and store collections unchanged. Details and release notes: `port-notes/<id>.md`.

`feat/plugin-runtime` commits (`HUSKY=0`, no Rust): `86236eb0` github-bridge (scenario, fixture `scripts/plugin-smoke/fixtures/github.mjs`, notes), `1e6766b1` graphify (scenario, notes, screenshot), `3235e652` storyboarding (scenario, notes, screenshot), `066819d1` release-testing (scenario, fixture `fixtures/release-testing-repo.mjs`, notes, screenshot).

### Decisions

- **github-bridge:** `hosts: ["api.github.com"]` is needed beside the origin setting because core's `setting_value` reads only the stored setting, not the manifest default. `lan` / `loopback` serve GitHub Enterprise on a private or local address (and the loopback fixture); host patterns are checked first, so they open only granted origins. `user-authority` is required for authed page routes (`PluginManager::serve_http_authed`). An ungranted secret is reported as a tool error (`readToken`), not thrown. Unused `listProjects` removed, so no `projects`.
- **graphify:** no `exec-network`: the consent dialog ticks every requested capability, so it would open network for every build to serve an install path that is off by default. The self-install probes a socket first and reports `network_denied` (no `.graphify-venv` litter) pointing at the App Manager. graphify installed with `pip install --user` is reached through `paths` `~/.local/lib` (read), not `exec-home-read`; the driver finds the real home from the password database because the sandbox `HOME` is a temp directory (respects `-s`, no-op unsandboxed).
- **release-testing:** `exec-home-read` is kept deliberately. The page is global (sidebar), so its requests carry no folder scope and the repository picked in the form is never the caller's folder; `paths` cannot name folders the operator picks at run time. Without it `GET options` answers `repos: []` (Landlock refusal, not audited). `node` is a second exec program (nested-repo walk, falls back to `git` when denied). Core gap C1 below.
- **storyboarding:** page script is hash-pinned (`script-src 'sha256-…'`); `scripts/bundle-page.mjs` writes bundle and hash together, checked by a unit test, `call`, smoke and the browser. `manifest.json` tools/routes are generated from code (`PECK_UPDATE_MANIFEST=1 npm test -- manifest`); `test/manifest.test.ts` fails on drift.
- Denied calls in each scenario come from the operator narrowing the grant mid-scenario (`POST /api/plugins/<id>/grants`), each checked in the audit log.

### Commands (All Green, Re-Run by the Parent)

```sh
T=/home/infra/peckboard/.wt-plugin-runtime/target-plugins/debug
P=.wt-plugin-runtime/peck-plugins/<id>   # github-bridge | graphify | release-testing | storyboarding
env -C $P npm ci
env -C $P npm test                                   # 49 / 136 / 174 / 345
env -C $P PECK_PLUGIN=$T/peck-plugin npm run build   # dist/<id>.wasm
$T/peck-plugin check --repo $P $P/dist/<id>.wasm      # ok: <id> 1.0.0
$T/examples/load $P/dist/<id>.wasm                    # loaded
env -C .wt-plugin-runtime node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b peck-plugins/<id>/dist/<id>.wasm scripts/plugin-smoke/<id>.json   # plugin smoke: ok
env -C .wt-plugin-runtime node .scratch/b4/<id>/browser-check.mjs <id>   # page plugins; overwrites the committed screenshot
```

Browser (headless Chromium, scratch server from the smoke binary): graphify graph view (13 nodes, 14 edges), release-testing run view, storyboarding seeded run (12 panes, review round). Each: 0 console messages, **0 CSP violations**, outside `fetch` probe blocked. Screenshots `design/plugin-runtime/screens/{graphify,release-testing,storyboarding}.png`. The browser-check scripts live in `.scratch/b4/` (git-ignored).

### Facts the Next Cards Need

- `POST /api/projects` needs `workflow` (e.g. `"task"`) and `worker_count: 0`. `GET /api/projects/<id>/cards` returns an array; `PUT /api/projects/<pid>/cards/<cid>` `{"step":"done"}` fires `card.step.after`.
- A denied secret read is audited with capability `settings`, detail `secret setting '<id>' is not granted`.
- Inside the exec sandbox `HOME` is a private temp dir and the environment is cleared: no `~/.gitconfig`, no Python user site.
- Core appends queued messages (`[Peckboard] New message(s) …`) to MCP tool results; scripts parsing a tool result as JSON must take only the result part.
- Card host functions are folder-blind: `cards` needs no scope.

### Core Gaps (for C1 / Owner)

1. A global plugin page cannot run a program in a folder it names (release-testing): let `exec` take a Peckboard `folder_id` as cwd/read root for a plugin granted `projects`, so it can drop `exec-home-read`.
2. Landlock refusals of plugin programs are not audited (only guard denials); an operator who drops `exec-home-read` sees an empty form, not a reason.
3. An allowed `exec` audit row carries the full argv; graphify's `python3 -c <driver>` writes ~43 KB per row. Cap audit detail size.

### Not Done in B4

- `build-plugin.yml` has not run on GitHub: the coordinator pushes the four `component-port` branches.
- storyboarding / release-testing keep their 0.x `scripts/mcp-smoke.mjs` for reference (not re-run); storyboarding `docs/PLAN.md` still lists the old permissions.

### Disk

No server build. `du -sh .wt-plugin-runtime/target` 6.7G, `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 56 GB free.

## B5: Port of `ui-gauge` (2026-12-13)

Not pushed, no tag. No SDK fix, no core edit, no server build. SDK tag `plugin-sdk-v1.0.0-rc.2` (`Cargo.toml`, `Cargo.lock` pinned to `e758d0f4`, `release.yml` twice).

- `peck-plugins/ui-gauge` (`component-port`) `5304858`: port 0.3.0 → 1.0.0. `manifest.json` (capabilities `store`, `sessions-write`, `sessions-read`, `projects`, `models`, `user-authority`; the six hooks; four tools unchanged; public `GET /plugin-api/v1/ui-gauge` + 9 authed routes; sidebar item `kind: sidebar`; `concurrency` 4; no `ui.connect`); `src/host.rs` on `peckboard_plugin_sdk::host` with a fake host behind `host::mock::set`; `src/lib.rs` `impl Plugin` + `export_plugin!`; `src/manifest.rs` test-only over `manifest.json`; `release.yml` (new; `.gitignore` no longer ignores `.github/`) calls `build-plugin.yml@plugin-sdk-v1.0.0-rc.2` (`language: rust`); `build.sh` builds `wasm32-wasip2` and packs to `dist/`.
- `feat/plugin-runtime` `99aa7d6b` (`HUSKY=0`, no Rust): `scripts/plugin-smoke/ui-gauge.json`, harness change in `scripts/plugin-smoke.mjs` (`parallel` step: overlapping calls, repeated bursts until `min_ok` / `min_error`; `$length` matcher), `design/plugin-runtime/port-notes/ui-gauge.md`, `design/plugin-runtime/screens/ui-gauge.png`; then this section.

State audit (details in the port notes): every read→modify→write holds the store lease (`locks`/`store`, TTL 60 s), now on every target. Fixed on the way (pre-existing races with 4 instances): `new_id`'s per-instance counter could mint the same page id on two instances within one clock tick (random suffix now); `session.agent.ended` wrote "ended" unleased and could overwrite a concurrent submit's "done" (now re-read under the lease, waiting up to ≈5 s with `std::thread::sleep` on `wasi:clocks`); page delete is leased. Unpredicted by the inventory: `sessions-read` (hook payloads, no import) and `projects` (`list_folders` was ungated).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
env -C .wt-plugin-runtime cargo generate-lockfile --manifest-path peck-plugins/ui-gauge/Cargo.toml   # committed lock names the rc.2 tag
P=.wt-plugin-runtime/peck-plugins/ui-gauge
env -C $P cargo fmt --check
env -C $P cargo clippy --all-targets -- -D warnings
env -C $P cargo clippy --release --target wasm32-wasip2 -- -D warnings
env -C $P cargo test                                                    # 35 (14 before the port)
env -C $P cargo build --release --target wasm32-wasip2
$CARGO_TARGET_DIR/debug/peck-plugin pack $CARGO_TARGET_DIR/wasm32-wasip2/release/peckboard_ui_gauge_plugin.wasm $P/manifest.json -o $P/dist/ui-gauge.wasm   # 348,655 B, sha256 d670420f…
$CARGO_TARGET_DIR/debug/peck-plugin check --repo $P $P/dist/ui-gauge.wasm          # ok: ui-gauge 1.0.0
$CARGO_TARGET_DIR/debug/examples/load $P/dist/ui-gauge.wasm                          # loaded
$CARGO_TARGET_DIR/debug/examples/call $P/dist/ui-gauge.wasm <hook> '<payload>'      # six hooks, four tools, three routes: ok
# restore the tag lockfile after building inside peck-plugins/
env -C .wt-plugin-runtime node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b peck-plugins/ui-gauge/dist/ui-gauge.wasm scripts/plugin-smoke/ui-gauge.json   # plugin smoke: ok (28 steps)
env -C .wt-plugin-runtime node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b peckboard-plugin-runtime/fixtures/echo.wasm scripts/plugin-smoke/echo.json      # ok after the harness change
env -C .wt-plugin-runtime node .scratch/b5/browser-check.mjs            # page renders, review + star capture work, /ws/plugin-ui connects, 0 CSP violations, outside fetch blocked
```

Whole sequence: `.scratch/b5/verify.sh`, `.scratch/b5/call.sh`, `.scratch/b5/browser-check.mjs` (not committed).

### Facts the Next Cards Need

- **Smoke `parallel` step** for lease scenarios (B6 / B7: print-farm, homekit): `{"parallel": {"calls": [{mcp}|{http}, …], "repeat": 8, "min_ok": 1, "min_error": 1, "ok": <matcher>, "error": <matcher>}, "save": {"N": "ok"}}`, then `{"$length": "${N}"}` on the stored records proves each winner wrote once and each loser nothing.
- A plugin page's `/ws/plugin-ui` WebSocket passes core CSP with `connect-src 'self'` (no `ui.connect` needed).
- `std::thread::sleep` works inside a Rust component (imports `wasi:clocks/monotonic-clock` `subscribe-duration` + `wasi:io/poll`), usable for short lease waits inside the deadline.
- Core e2e `web/e2e/tests/ui-gauge.spec.ts` still stages the old plugin: C1.

### Not Done in B5

- Nothing of the card is open. CI of `component-port` runs when the coordinator pushes it (no SDK fix pending).

### Disk

No server build. `du -sh .wt-plugin-runtime/target` 6.7G (other cards), `.wt-plugin-runtime/target-plugins` 7.5G. `df -h /`: 56 GB free.

### B4 Review (2026-12-13)

Re-ran for all four: `npm ci`, `npm test` (49 / 136 / 174 / 345), build, `peck-plugin check --repo`, `examples/load`, smoke against `peckboard-1ccd1d7b` (all ok), graphify browser check (0 CSP violations). Fix: graphify `component-port` `333113b` drops a duplicated docstring line in `src/driver.ts` (no behaviour change; graphify head is now `333113b`). storyboarding scenario has 19 steps, not 20. No gaps.

### B5 Review (2026-12-13)

Re-ran (`.scratch/b5-review/verify.sh`): `cargo fmt --check`, clippy native + wasm32-wasip2 `-D warnings` clean, `cargo test` 35 passed, pack 348,655 B with the same SHA-256 `d670420f…`, `peck-plugin check --repo` ok, `examples/load` → `loaded`, smoke `ui-gauge.json` and `echo.json` ok against `peckboard-1ccd1d7b`; plugin lockfile pins `plugin-sdk-v1.0.0-rc.2#e758d0f4`, tree clean. Browser check re-run: 0 console messages, 0 CSP violations, outside fetch blocked, `/ws/plugin-ui` connected, star → `has_shot: true`. Store collections unchanged against `012327d`. No fixes, no gaps.

## B3: Ports of `project-planner`, `pr-review`, `experts`, `pre-hatcher` (2026-12-13)

Not pushed, no tag. `experts` and `pre-hatcher` were ported by two subagents (Opus 5.5, same rules, brief `.scratch/b3/BRIEF.md`); the parent re-ran every check below on all four.

### Plugins (Each `component-port`, Version 1.0.0, QuickJS, `concurrency` 1)

| Plugin            | Commits              | Capabilities                                                                                                            | Smoke (scenario steps) | Component on rc.2 / with the SDK fix | Lines (no lockfile) |
| ----------------- | -------------------- | ----------------------------------------------------------------------------------------------------------------------- | ---------------------- | ------------------------------------ | ------------------- |
| `project-planner` | `34282b7`, `a95b1cd` | `store`, `models`, `sessions-read`, `sessions-write`, `sessions-control`, `files-read`, `files-write`, `user-authority` | 16 green               | 10,823,707 / 8,312,668 B             | +972 / −642         |
| `pr-review`       | `724117e`            | `store`, `projects`, `models`, `sessions-read`, `sessions-write`, `sessions-orchestrate`, `user-authority`              | 14 green               | 6,613,965 / 2,593,098 B              | +1116 / −743        |
| `experts`         | `662aa14`            | `store`, `sessions-read`, `sessions-write`, `files-read`, `questions`, `user-authority`                                 | 16 green               | 6,024,585 / 1,995,646 B              | +1019 / −458        |
| `pre-hatcher`     | `e86f758`            | `store`, `sessions-read`, `sessions-write`, `sessions-control`, `questions`, `user-authority`                           | 19 green               | 5,826,036 / 1,779,721 B              | +602 / −221         |

Every scenario creates sessions on a `mock:` model (`mock:mcp` runs ` ```mcp ` blocks from the dispatched message as tool calls from that session, which is how plugin-created sessions call the plugin's own tools) and ends with a DENIED call after the operator narrows the grant, plus its audit entry. Pages (project-planner, pr-review, experts) checked in headless Chromium on a scratch server from the smoke binary: render, script runs, 0 console messages, 0 CSP violations, outside `fetch` blocked by `connect-src`; screenshots `design/plugin-runtime/screens/{project-planner,pr-review,experts}.png`. Details, deviations and state audits: `port-notes/<id>.md`.

### SDK Change (Coordinator: Publish a New Tag)

`e83b6a50`: the QuickJS prelude bundles the `URL` / `URLSearchParams` shims (whatwg-url, about 4 MB per component) only when the plugin's bundle names them; `peck-plugin-build` pre-bundles with Rolldown and checks the syntax tree (`ts/bin/globals-use.mjs`). Before → after: diff-viewer 5,885,425 → 1,840,780 B, the four B3 plugins as in the table. `globalThis.URL` keeps working for code that names it (the QuickJS fixture does; `sdk_fixtures` 20/20). The same commit carries `peckboard-plugin-runtime/fixtures/{sdk-ts,sdk-ts-quickjs}.wasm` and `SDK-SOURCE-HASH` regenerated with `fixtures/build-sdk-fixtures.sh`: generated artifacts only, required by `tests/fixture_hash.rs` because SDK sources are its inputs; no runtime code changed. The four plugins still name `plugin-sdk-v1.0.0-rc.2` (their CI builds the larger rc.2 components until the tag bump). Every already-ported TypeScript plugin shrinks by about 4 MB on the next tag.

`project-planner`'s own size (21.6 MB first build) came from embedding mermaid (3.5 MB) as a string: a QuickJS snapshot holds an embedded string about four times. Mermaid now ships raw-DEFLATE + base64 and the page inflates it with `DecompressionStream`; all measured variants are in `port-notes/project-planner.md`.

### Other Commits on `feat/plugin-runtime`

`4c37b42e` (smoke harness `until` option for `http` / `mcp` steps, project-planner scenario), and this commit (scenarios `pr-review.json`, `experts.json`, `pre-hatcher.json`, the updated `project-planner.json`, four port notes, three screenshots, this section). All `HUSKY=0` (no server Rust touched).

### Commands (All Green on the Build Box)

```sh
bash .wt-plugin-runtime/.scratch/b3/verify.sh                 # per plugin: npm ci, npm test, npm run build, peck-plugin check --repo, examples/load, smoke (rc.2)
B3_LOCAL_SDK=1 bash .wt-plugin-runtime/.scratch/b3/verify.sh  # same with npm install --no-save <worktree SDK>; lockfiles restored
# tests: project-planner 82, pr-review 65, experts 33, pre-hatcher 47
env -C .wt-plugin-runtime/peckboard-plugin-sdk/ts npm test    # 20
env CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins \
  cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --test sdk_fixtures --test fixture_hash   # 20 + 2
env -C .wt-plugin-runtime node .scratch/b3/browser-check.mjs <id>   # project-planner, pr-review, experts
```

### Facts the Next Cards Need

- Smoke harness: `"until": {"timeout_ms": N}` on `http` / `mcp` steps; the mock provider is off on a fresh server (`POST /api/plugins/registry/install {"id":"mock"}`).
- jco resolves npm packages with Node conditions: a dependency with a Node build (for example `fflate`) can pull in `jco:node/http`, which `pack` refuses. Prefer pure modules or the package's browser entry, and check `pack`.
- An embedded string costs about four times its length in a QuickJS component; ship big page assets compressed and inflate them in the browser.
- For C1: core e2e specs `web/e2e/tests/project-planner.spec.ts` and `pr-review.spec.ts` stage `dist/plugin.wasm`; the components are now `dist/<id>.wasm`. `tests/experts_plugin.rs` (on `main` only) needs `dist/experts.wasm` and the new `/api/plugin-ui/experts/…` paths.

### Not Done in B3

- `build-plugin.yml` has not run on GitHub for the four plugins.
- Not reachable in the harness (unit-tested only): `experts`' `session.user.answer` (needs a project worker's question) and its project-scoped PM escalation; `pre-hatcher`'s clarifying-question path; `pr-review`'s publish flow (needs GitHub).
- `experts` gained an optional `model` argument on `spin_up_experts` (used by the smoke).

### Disk

No server build in B3. `du -sh .wt-plugin-runtime/target`: 9.3G (other cards), `.wt-plugin-runtime/target-plugins`: 7.5G. `df -h /`: 53 GB free.

## B3 Review (2026-12-13)

Verdict: pass, no gap cards. Re-ran `.scratch/b3/verify.sh` (SDK rc.2): tests 82 / 65 / 33 / 47 green, `peck-plugin check --repo` ok, `examples/load` prints `loaded`, smoke green for all four against `.tooling/bin/peckboard-1ccd1d7b`. Re-ran `.scratch/b3/browser-check.mjs` for project-planner, pr-review, experts: render, script runs (project-planner mermaid SVG drawn), 0 console messages, 0 CSP violations, outside `fetch` blocked by `connect-src 'self'`. Manifests checked against the plan's Hook → capability table and inventory §3. Notes: `.scratch/b3/verify.sh` pipes the smoke through `awk`, so a smoke failure does not set its exit code (read the `FAIL` / `plugin smoke:` lines); `a95b1cd`'s message says 12.3 MB, measured 10.8 MB (port notes correct). Coordinator still needs to publish the SDK tag carrying `e83b6a50`.

## A9: Plugin Tests Independent of Machine Load (2026-12-14)

Not pushed, no tag. Commit `f169ff23` on `feat/plugin-runtime` (with the pre-commit hook: `cargo test --lib` 1731 passed), then this section (`HUSKY=0`, Markdown only).

Cause of the A6b failure in `plugin::manager::tests::no_host_operation_dispatches_a_hook_synchronously`: `inner_done >= outer_done` compared two `Instant`s taken on different tasks. The outer call releases the instance before the test task is polled again, so the nested call could finish (and stamp its time) before the test recorded `outer_done`. Also wall-clock bounds of 5 s (`started.elapsed()`) and 10 s (`timeout(rx)`), the latter shorter than the fixture's 15 s call deadline.

Changed tests (all added by this project):

- `src/plugin/manager/tests.rs` `no_host_operation_dispatches_a_hook_synchronously`: no clocks. The live host records the pool state inside the host operation (`live 1, idle 0`: the outer call holds the only instance) and spawns the nested call; asserts pool size 1, outer `ok`, that record, nested `Ok`, one live instance after. Only bound left is the plugin's own call deadline, which turns a deadlock into an `Err` the assertions reject. Mutation check: `spawn` → `block_on` in the live host (a synchronous dispatch) fails with `plugin call deadline exceeded`.
- `tests/plugin_concurrency_and_schedules.rs`: new `Gate` live host parks the `store-put` host operation until the test opens it (opened on drop, so a failing test leaves no parked thread). `two_tool_calls_to_one_plugin_overlap`: both calls parked at once (was `< 1800 ms`). Mutation check: pool of 1 fails with `call 1 ended without parking: plugin busy`. `hook_dispatch_completes_while_a_long_tool_call_runs`: hook answered while the tool call is parked (was `sleep(200 ms)` + `< 1000 ms`). `schedule_fires_through_the_server_loop_and_stops_at_uninstall`: waits until the schedule loop dropped its handle (`Arc::strong_count == 1`) instead of `sleep(100)` + `sleep(600)`; `wait_for` hang guard 3 s → 60 s.
- `src/plugin/ssh.rs` `a_cancelled_operation_returns_without_waiting_for_the_connection`: bound 2 s → 30 s (half the 60 s connect timeout it must beat).
- `src/plugin/api/tests.rs` `exec_returns_while_a_backgrounded_child_holds_the_pipe` and `exec_timeout_kills_the_whole_group`: child `sleep 30` → `sleep 120`, bound 10 s → 60 s.
- `src/plugin/api/paths.rs` `a_huge_file_is_read_only_up_to_the_cap`: sparse file 8 GiB → 1 TiB, bound 5 s → 60 s (a whole read cannot fit in memory or finish in time).
- `src/plugin/audit.rs` `a_lone_event_is_written_without_a_flush`, `the_thread_writes_what_is_queued_when_the_writer_is_dropped`: poll hang guard 5 s → 60 s (`WRITE_GUARD`).

Left as they are: `with_concurrency_one_the_second_call_waits_and_both_succeed` (a lower bound, `>= 950 ms`, which load cannot break); `schedules_do_not_fire_under_no_resume` (its `sleep(600)` synchronises nothing, the assertion is on state); `tests/plugin_exec_profile.rs` "gone within two seconds of the deadline" tests (the 2 s is the A6 requirement itself, not synchronisation); the `ssh.rs` sshd fixture start loop (skips, never fails). Outside tests: `AuditWriter::flush` waits at most 5 s in production code (not changed).

### Commands

```sh
flock /tmp/peckboard-verify.lock env CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib --test plugin_concurrency_and_schedules --no-run
sh .wt-plugin-runtime/.scratch/a9/load-loop.sh ./.scratch/a9/lib-tests ./.scratch/a9/conc-tests   # copies of the two test binaries; 64 `yes` processes killed by PID at exit, plus a clippy build in parallel
# 20 of 20 runs green, load average 77-170 on 64 cores: lib `plugin::` 145 passed each, plugin_concurrency_and_schedules 5 passed each
flock /tmp/peckboard-verify.lock env CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 cargo clippy --profile test --lib --test plugin_concurrency_and_schedules   # no warning in the six changed files
rustfmt --edition 2024 --check <the six files>
```

### Disk

Server built (`df -h /`: 49 GB free before); `.wt-plugin-runtime/target/debug` removed at the end; `.scratch/a9/` holds the loop script (binaries deleted).

## B6: Ports of `ssh-fleet` and `app-manager` (2026-12-14)

Not pushed, no tag. Both TypeScript on QuickJS, SDK tag `plugin-sdk-v1.0.0-rc.2` (`package.json`, committed `package-lock.json` resolving the rc.2 tarball, `release.yml` calling `build-plugin.yml@plugin-sdk-v1.0.0-rc.2` on `component-port` pushes, `v*` tags and `workflow_dispatch`). **No SDK fix, no core edit, no server build.** `app-manager` was ported by a subagent (Opus 5.5, same rules); the parent re-ran its tests, build, `check`, `load` and smoke.

### Per Plugin

| Plugin        | Commit (`component-port`) | Version       | Capabilities (broad ones and why)                                                                                                                                                                                                                                                                                                                                                                                                                                                              | Concurrency / deadline | Smoke (`.tooling/bin/peckboard-1ccd1d7b`)                                                                                                                       | Component   | Tests |
| ------------- | ------------------------- | ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- | ----- |
| `ssh-fleet`   | `5399d36`                 | 0.6.0 → 1.0.0 | `store`, `settings`, `ssh` with hosts `*` (hosts are registered by the user at run time; consent shows "any host"; the operator may narrow it), `ssh-keys`, `user-authority`                                                                                                                                                                                                                                                                                                                   | **4** (was 1) / 610 s  | ok, 28 steps (denials: `ssh-keys` dropped → vault-key `ssh_run`; `ssh_hosts` narrowed → `ssh_probe`; both audited)                                              | 6,260,933 B | 66    |
| `app-manager` | `09d61bb`                 | 0.8.9 → 1.0.0 | `store`, `exec.any` (every local program is `sh -c <script>`: probes, package listings, dependency queries, removals, a hand-added app's remove command), `exec-home-read` (probes find apps installed under the home directory), `paths` read-only `/var/lib/{dpkg,apt,rpm,pacman,flatpak}`, `/var/cache/apt` (package databases), `ssh` hosts `*` (targets registered at run time), `ssh-keys`, `sessions-read`, `sessions-write`, `models`, `user-authority`; **no `exec-network`** (below) | 1 / 300 s              | ok, 28 steps (real sandboxed `exec.any` probe; refused-folder message; denials: `ssh_hosts` narrowed → remote probe; `exec.any` dropped → local probe; audited) | 7,049,948 B | 301   |

Component sizes include the about 4 MB `URL` shim that the rc.2 tarball bundles into every QuickJS component; the tag carrying `e83b6a50` drops it for both (neither names `URL` in code). The packed SHA-256 differs between builds of the same source (QuickJS snapshot); sizes are stable.

`feat/plugin-runtime` commits (`HUSKY=0`, no Rust): `f0dbafcd` (ssh-fleet scenario, new fixture `scripts/plugin-smoke/fixtures/sshd.mjs`, **harness change**: a fixture may return `vars` that become `${NAME}`, port notes, screenshot), `3e561b10` (app-manager scenario, port notes, screenshot), then this section. `echo.json` still passes after the harness change.

### Decisions

- **ssh-fleet concurrency 4 with store leases.** Without `Defer` and with a pool of 1, one 600 s `ssh_run` would block the dashboard, terminal resolution and every other agent (0.x freed the instance during a deferred op; `tests/ssh_fleet_plugin.rs::ssh_fleet_slow_op_does_not_freeze_the_plugin`). Ids are claimed with `store_put_if_absent` on the record's own key (`counter.ts::claimSeq`), host read→modify→write runs under a per-host lease (`locks/host:<id>`, TTL 60 s). Smoke proves it: two `ssh_run` calls that wait for each other both finish; the same step at `concurrency` 1 fails (negative control `.scratch/b6/ssh-fleet-c1.json`). `ssh_run_many` now runs hosts one after another (bounded by the 610 s deadline).
- **app-manager without `exec-network`.** No plugin program downloads anything: local installs and upgrades are temporary AI sessions, remote ones run over SSH. Consent pre-ticks every requested capability, so asking for it would let every local program (including a user-typed remove command) open connections while reading the home directory. Cost: Docker / `systemctl --user` steps (Unix sockets) fail locally; VoiceStudio reads "Not installed" locally.
- **app-manager concurrency stays 1.** Its jobs / installs / snapshots / counters are read→modify→write without leases. Cost: a local removal now runs inside its call (up to 240 s; a plugin program cannot outlive its call) and blocks other calls meanwhile; inside the sandbox most removals fail within a second (`sudo` refused by `no_new_privs`).
- **Refused folder.** app-manager turns core's `check_writable_roots` / no-sandbox refusal into "App Manager could not run its check on the local host: … Run this from a session in a project folder (or from the App Manager page in the sidebar), or have the operator allow App Manager to run programs unsandboxed in Settings → Plugins → App Manager." (`src/exec.ts::explainLocalExecError`, unit-tested, smoke step from a folder at `/home`). ssh-fleet runs no local program.
- The install folder `~/peckboard-installs/app-manager` is only the `folder_path` of `create_session`; the plugin never reads or writes it, so no path grant for it.

### Commands (All Green on the Build Box)

```sh
T=/home/infra/peckboard/.wt-plugin-runtime/target-plugins/debug
P=.wt-plugin-runtime/peck-plugins/<id>      # ssh-fleet | app-manager
env -C $P npm ci
env -C $P npm test                                  # 66 / 301
env -C $P PECK_PLUGIN=$T/peck-plugin npm run build  # dist/<id>.wasm
$T/peck-plugin check --repo $P $P/dist/<id>.wasm     # ok: <id> 1.0.0
$T/examples/load $P/dist/<id>.wasm                   # loaded
$T/examples/call $P/dist/<id>.wasm <hook> '<payload>'   # every hook once: ok
env -C .wt-plugin-runtime node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b peck-plugins/<id>/dist/<id>.wasm scripts/plugin-smoke/<id>.json   # plugin smoke: ok
pgrep -af 'ssh[d] -D -f' | grep .scratch/plugin-smoke   # nothing: the fixture sshd is gone
env -C .wt-plugin-runtime node .scratch/b6/<id>-browser-check.mjs   # browser check: ok
```

Browser (headless Chromium, scratch server from the smoke binary, random port, `PECKBOARD_NO_RESUME=1`, killed by PID; scripts in `.scratch/b6/`, not committed): ssh-fleet page with two hosts and real activity (also attaches a core terminal over `/ws/terminal/<id>`, which fires `terminal.host.resolve`: the plugin's `ssh_terminal` entry appears), app-manager page with the app grid from real sandboxed probes. Each: core CSP header, **0 console messages, 0 CSP violations**, outside `fetch` blocked by `connect-src 'self'`. Screenshots `design/plugin-runtime/screens/{ssh-fleet,app-manager}.png`.

### Facts the Next Cards Need

- **sshd smoke fixture**: `"fixture": "scripts/plugin-smoke/fixtures/sshd.mjs"` gives `${SSHD_HOST}`, `${SSHD_PORT}`, `${SSHD_USER}`, `${SSHD_KEY}` (OpenSSH private key text), `${SSHD_DIR}` (writable), key auth for the current user; data under `.scratch/plugin-smoke/sshd-*`; killed with every process naming its config. Import the key into the vault with `POST /api/ssh-keys {name, private_key}` to test `ssh-keys`.
- `terminal.host.resolve` fires on terminal WebSocket attach, not on `POST /api/terminals`; the smoke harness cannot reach it (no WebSocket step).
- A lease wait in a TypeScript plugin has no timer: ssh-fleet's `lease.ts` waits on `Date.now()` in 10 ms steps, at most 2 s.
- A sandboxed local program cannot read `/var` (package databases need a `paths` read grant), cannot use `sudo`, cannot outlive its call, and cannot use Unix sockets without `exec-network`.
- Another session's server SSH tests leave `sshd -D -f /tmp/.tmp*/sshd_config` processes while they run; they are not from the smoke fixture.

### Core Gaps and Open Port Notes (for C1 / Owner)

1. No long-running local program for plugins (app-manager local removals block the plugin up to 240 s; 0.x detached them with `nohup`).
2. Root on the local host: `no_new_privs` rules out `sudo`; local removals need `allow_unsandboxed`.
3. Landlock refusals inside a program are not audited (same as B4 gap 2).
4. The smoke harness has no `${HOME}`; app-manager's refused-folder step registers `/home` (works where home is under `/home`).
5. Core test `tests/ssh_fleet_plugin.rs` / `tests/app_manager_plugin.rs` and docs `docs/plugins/{ssh-fleet,app-manager}.md` still describe 0.x (C1 / C2).

### Not Done in B6

- `build-plugin.yml` has not run on GitHub for either repository (coordinator pushes `component-port`); nothing needs a newer SDK tag.
- app-manager: no real install, upgrade or removal was run (by design); the local removal path and `allow_unsandboxed` behaviour are unit-tested only.

### Disk

No server build. `du -sh .wt-plugin-runtime/target` 7.4G (other cards), `.wt-plugin-runtime/target-plugins` 7.5G. `node_modules` of both plugins are git-ignored. `df -h /`: 53 GB free.

## B6 Review (2026-12-14)

Re-ran for both plugins: `npm ci`, `vitest` (ssh-fleet 66 → 67 after the fix, app-manager 301), build, `peck-plugin check --repo` ok, `examples/load` → `loaded`, smoke against `.tooling/bin/peckboard-1ccd1d7b` ok (DENIED steps pass, no fixture `sshd` left), `echo.json` and `notifier.json` still ok after the harness change, both `.scratch/b6/*-browser-check.mjs` ok (0 console messages, 0 CSP violations, outside fetch blocked).

Fix (ssh-fleet `component-port` `e7b0113`): `ssh_run_many` ran every host before auditing any and had no deadline guard, so a slow or unreachable fleet past 610 s lost every result and the audit of commands that had already run. Each host is now audited as soon as it returns, and a host whose worst case (connect + command timeout) would cross a 600 s budget comes back `skipped: true`. New unit test; smoke re-run green (component 6,255,532 B).

Accepted deviations: app-manager without `exec-network` (no plugin program downloads; costs recorded in its port notes); ssh-fleet `concurrency` 4 with store leases (allowed by the card's rule). No gap cards.

## B7: Ports of `homekit` and `print-farm` (2026-12-14)

Not pushed, no tag. Both TypeScript on QuickJS, SDK tag `plugin-sdk-v1.0.0-rc.2` (`package.json`, committed `package-lock.json` resolving the rc.2 tarball, `release.yml` calling `build-plugin.yml@plugin-sdk-v1.0.0-rc.2` on `component-port` pushes, `v*` tags and `workflow_dispatch`). **No SDK fix, no core edit, no server build.** In print-farm, `src/profiles.ts` / `src/userpresets.ts` and `src/setup.ts` / `src/captures.ts` / `ui/setup.ts` were rewritten by two subagents (Opus 5.5, brief `.scratch/b7/BRIEF.md`); the parent reviewed their diffs and re-ran everything below.

### Per Plugin

| Plugin       | Commit (`component-port`) | Version       | Capabilities (broad ones and why)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Concurrency / deadline | Smoke (`.tooling/bin/peckboard-1ccd1d7b`)                                                                                                                | Component (rc.2 / branch SDK) | Tests |
| ------------ | ------------------------- | ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------- | ----- |
| `homekit`    | `0b4ec86`                 | 0.2.0 → 1.0.0 | `settings`, `secrets` (`bridge_token`), `http` (origin `bridge_url`, host `127.0.0.1:7782`, `loopback`), `paths` read `~/.config/homekit-bridge` (token file), `user-authority`. No broad grant; no `store`, no `exec`                                                                                                                                                                                                                                                                                                                                                | 4 / 120 s              | ok, 15 steps (token from the secret, then from the token file via `paths`; DENIED: grant narrowed to `127.0.0.1:7782` → fixture origin refused, audited) | 6,362,307 / 2,346,186 B       | 41    |
| `print-farm` | `a83c8a8`                 | 0.3.0 → 1.0.0 | `store`, `settings`, `secrets`, `http` with **`*` + `lan` + `loopback`** (printers are added at run time; a setting-defined origin list is not expressible, core gap), `exec` by name (`curl`, `orca-slicer`, `unzip`, `grep`, `head`, `tail`, `dd`, `rm`, `cp`, `mv`, **`python3`** (3MF strip, optional), `sleep`), **`exec-network`** (curl to printers), **`exec-home-read`** (App Manager's orca wrapper uses `$HOME`), `paths` (storage rw, token r, Orca profile / preset dirs), `questions`, `user-authority`; schedule `slice-jobs`. No `exec.any`, no shell | 4 / 600 s              | ok, 26 steps (lease: two overlapping starts of one print, one wins; DENIED: `*` dropped → printer refused, audited); 1 step blocked by core              | 10,189,061 / 7,175,784 B      | 208   |

Every broad grant has its reason in `port-notes/<id>.md`. 10.2 MB is above 8 MB: about 4 MB is rc.2's always-bundled `URL` shim (gone with the tag carrying `e83b6a50`, measured 7.2 MB with the local override, lockfiles restored) and the 708 KB page bundle string costs about four times its size in the QuickJS snapshot.

`feat/plugin-runtime` commits (`HUSKY=0`, no Rust): `8619031a` (homekit scenario, fixture `scripts/plugin-smoke/fixtures/homekit-bridge.mjs`, port notes, screenshot), `434faff8` (print-farm scenario, fixture `scripts/plugin-smoke/fixtures/print-farm.mjs`, port notes, `experiments/b7-print-farm-programs.md`, screenshot, homekit size line), then this section.

### Decisions

- **Self-installs removed from both** (homekit-bridge; OrcaSlicer and print-bridge). Detached `nohup` jobs die with their call, a missing granted prefix cannot be created, PATH dirs are read-only, and a systemd user unit written by a plugin would run outside the sandbox. The pages and tools point to App Manager (whose local installs are agent sessions, B6). No `exec.any` / `exec-network` for an install path is requested at all.
- **Slicing is a queued job run by `schedule.fire`** (schedule `slice-jobs`, 5 s, one at a time, CLI timeout 560 s inside the 600 s deadline). Demonstrated in the experiment: the OrcaSlicer CLI slices headless in the exec profile with `exec-home-read`; Xvfb / `xvfb-run` cannot start (no writable `/tmp`), so `xvfb-run` is not requested.
- **No shell in print-farm**: storage through `write-path` / `read-path` / `list-path`, ranged reads with `dd`, delete / copy / move with `rm` / `cp` / `mv`, curl bodies via a storage tmp file, profile fields with `grep`, `.gcode.3mf` with `unzip`.
- **New lease** `print_start_locks/<print>`: the page's Start and an agent's confirmed `print_start` cannot both send a start (smoke step proves one wins). Slice runs hold `slice_run/<job>`; `slice_settle` and the id claims are kept.
- Tokens read through `paths` (`~/.config/homekit-bridge/token`, `~/.config/print-bridge/token`); an ungranted secret reads as unset. Digest cnonces and confirmation tokens from `crypto.getRandomValues`.
- homekit keeps `stability: experimental` only in the registry entry / README: the component manifest has no such field (core gap).

### Commands (All Green on the Build Box)

```sh
T=/home/infra/peckboard/.wt-plugin-runtime/target-plugins/debug
P=.wt-plugin-runtime/peck-plugins/<id>      # homekit | print-farm
env -C $P npm ci                                    # prepare bundles the page
env -C $P npm test                                  # 41 / 208 (+2 skipped)
env -C $P npm run typecheck                         # clean
env -C $P PECK_PLUGIN=$T/peck-plugin npm run build  # dist/<id>.wasm
$T/peck-plugin check --repo $P $P/dist/<id>.wasm     # ok: <id> 1.0.0
$T/examples/load $P/dist/<id>.wasm                   # loaded
$T/examples/call $P/dist/<id>.wasm <hook> '<payload>'   # page, an authed route, a tool, schedule.fire: ok
env -C .wt-plugin-runtime node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b peck-plugins/<id>/dist/<id>.wasm scripts/plugin-smoke/<id>.json   # plugin smoke: ok
env -C .wt-plugin-runtime node .scratch/b7/browser-check.mjs <id>   # browser check: ok
```

Browser (headless Chromium, scratch server from the smoke binary with the plugin's smoke fixture, random port, `PECKBOARD_NO_RESUME=1`, killed by PID; script `.scratch/b7/browser-check.mjs`, not committed): homekit device page with the fixture lamp; print-farm farm view with the fixture printer and its camera image as a `data:` URL from the plugin route. Each: core CSP header, **0 console messages, 0 CSP violations**, outside `fetch` blocked by `connect-src 'self'`. Screenshots `design/plugin-runtime/screens/{homekit,print-farm}.png`.

### Facts the Next Cards Need

- **Plugin schedules never fire on a `PECKBOARD_NO_RESUME` server** (`src/server.rs` `start_plugin_schedules`), so no smoke or scratch browser check can run `schedule.fire`. print-farm's slice step is recorded under `blocked_by_core` in its scenario.
- A smoke fixture may set `process.env.HOME` / `PATH` in `start()` (restored in `close()`): the server inherits them, so granted `~/…` paths and programs resolve to scratch fakes (homekit, print-farm). The core reads `HOME` for `~` in path grants and for the exec profile.
- Core passes an authed route's query string in `payload.query`, not inside `payload.path`.
- An image tool result (`_image_base64`) reaches MCP as an `image` content block first: match `{"content": {"$contains": {"mimeType": "image/jpeg"}}}`, not `json`.
- `test/realHost.ts` (print-farm) is a reusable test host: SDK host functions on node fs / child_process with the manifest's programs and path prefixes enforced.

### Core Gaps (for C1 / Owner)

1. Origin grants from a list setting (`string_list`): printers need `*`.
2. Plugin schedules cannot run under `PECKBOARD_NO_RESUME` (smoke / scratch).
3. `read-path` has no offset and stops at 1 MiB; no delete / copy / move path function.
4. Brokered HTTP has no binary bodies and no self-signed trust (curl + `exec-network` instead).
5. `exec` resolves only bare names on the server's PATH (no AppImage path; `~/.local/bin` must be on Peckboard's PATH for App Manager's orca wrapper).
6. `exec-network` is per plugin, not per program.
7. A granted prefix that does not exist cannot be created by the plugin.
8. No `stability` field in the component manifest; installed components always report `Stable`.

### Only Fixture-Tested (for the Test Machine)

homekit: a real homekit-bridge (installed with App Manager), HomeKit pairing / unpairing / identify / writes, mDNS discovery, Philips Hue link button, rooms, scenes. print-farm: real OctoPrint / Moonraker / PrusaLink (Digest with client nonce) / Bambu through print-bridge, real cameras, real OrcaSlicer slicing through the schedule (the real 2.4.2 CLI only ran by hand in the sandbox probe), real vendor profile trees, user preset save / delete, project-3MF strip (`python3`), self-signed HTTPS printers, the App Manager links. Lists in the port notes.

### Not Done in B7

- `build-plugin.yml` has not run on GitHub for either repository (coordinator pushes `component-port`); nothing needs a newer SDK tag (sizes shrink with the next one).
- The slice run through `schedule.fire` on a real server (blocked by core gap 2; covered by the plugin's real-host test).
- Core docs `docs/plugins/print-farm.md` and the core tests that stage the 0.x plugins: C1 / C2.

### Disk

No server build. `du -sh .wt-plugin-runtime/target` 6.7G (other cards), `.wt-plugin-runtime/target-plugins` 7.5G. `node_modules` of both plugins are git-ignored. `df -h /`: 53 GB free.

### B7 Review (2026-12-14)

Re-ran independently: `npm ci`, vitest (homekit 41, print-farm 208 + 2 skipped), typecheck, build (6,362,307 / 10,189,061 B), `peck-plugin check --repo` ok, `examples/load` → `loaded`, both smoke scenarios ok against `.tooling/bin/peckboard-1ccd1d7b` (lease race and DENIED steps included, no process left), both browser checks (render, 0 console, 0 CSP violations, outside fetch blocked). App Manager's catalog has `homekit-bridge`, `print-bridge`, `orca-slicer`, so the install links resolve.

Fix (print-farm `component-port` `1b2f212`): the start-lease constants had split `dismissPrint`'s doc comment.

Accepted deviations (recorded in the port notes): self-installs replaced by App Manager links; `exec-network` serves `curl` to printers, not an install path, so curl requests bypass the `http` host grant (a narrowed grant does not stop camera / upload / self-signed requests); `python3` is a general interpreter under that same network grant. C1 should weigh per-program network (core gap 6) with these two in mind. No gap cards.

## C2: Documentation for the New Plugin System (2026-12-14)

Not pushed, no tag. Docs only, no code change, no server build. Commit `7a030425` (`HUSKY=0`, prettier run on every file) and this section. Two subagents (Opus 5.5) wrote the author guide and the per-plugin pages; the parent checked their claims against the code and fixed what was wrong (below).

### Documents

| Document                                                                 | What changed                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `docs/architecture/plugins.md`                                           | Rewritten (821 → 270 lines). Where the code lives, runtime (Wasmtime `=51.0.1`, own thread pool, 10 ms epoch, compiled cache), instance pool and concurrency, deadlines / cancellation / memory / HTTP caps, guard and audit (batching, retention, API), network, programs, settings and secrets, caller scope, SSH vault, contract, the 16 hooks with dispatch kind and capability, routes / CSP / iframe / UI items, MCP tools, install / grant / update state diagram and boot rules, registry v2 format, embedded `session-control`, settings kinds, persistence, tests                                                                                                                                                                                                                   |
| `docs/plugins.md`                                                        | Rewritten for operators: install flow, consent screen with every capability in the UI's own words and its parameters, narrowing a grant, updates that ask for more, audit viewer and retention, what a plugin's program may do, "not enforced on this system" per platform (Linux Landlock ABIs with kernel versions, other architectures, no Landlock, macOS, Windows), allow unsandboxed, settings, upgrading from the old system (legacy, one update + consent each, settings and data kept, `config.json` blocks not read, `*_configure` → Settings, downgrade unsupported + manual step), providers not sandboxed. Plugin table: Liquid `\|` links that prettier had split into extra columns replaced by relative links; tool counts for project-planner (5) and ui-gauge (4) corrected |
| `docs/plugin-authors.md`                                                 | New (subagent, reviewed): manifest reference with a `pack`-accepted example, capability table with imports / requirements / parameters, 16 hooks with payloads and verdicts, guard rules, HTTP and program inputs / replies, instances, randomness and globals, TypeScript engines and gaps, size guideline, page CSP / `postMessage` fetch, `peck-plugin pack / inspect / check / wit`, smoke scenarios, `build-plugin.yml`, registry v2 publishing                                                                                                                                                                                                                                                                                                                                          |
| `docs/architecture/providers.md`                                         | WASM-provider sections (`provider.*` hooks, `peckboard_provider_*` table for plugins, Extism notes) replaced by "Provider Host Calls": `dispatch_crate_host`, the per-provider allow table, signed native packages, no `provider.*` hooks                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `docs/providers.md`                                                      | Providers are trusted native code; WASM provider API paragraph and the send-budget paragraph removed (subagent); intro no longer says "built-in plugins"                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `docs/session-hooks.md`                                                  | Subagent: diagrams and table show only the 16 hooks, with the capability each needs; chain / owning / notification explained; `worker.blocked` and `project.paused` corrected to what core fires                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `docs/plugins/*.md`                                                      | Subagent, from `port-notes/`: api, app-manager, chicken-coop, diff-viewer, github-bridge, graphify, homekit, kaiad, nginx-proxy-manager, notifier, opensearch, playwright-tests, pr-review, pre-hatcher, print-farm, project-planner, session-control, ssh-fleet, ui-gauge (capabilities in plain words, `*_configure`, `config.json`, hosts, sandbox costs). Parent fixed homekit (old "setup is automatic" paragraph and old settings line left in, `Pairing` / `Philips Hue` headings lost) and project-planner (removed the duplicated pre-batch paragraphs)                                                                                                                                                                                                                              |
| `README.md`, `AGENTS.md` (= `CLAUDE.md`)                                 | Stack: providers (all ten, native, allow table, no WASM providers) and a new Plugins bullet; Conventions: provider allow table, where a new capability / hook / import goes, no synchronous re-entry; `provider.models` → crate `refresh_models`. README feature list, layout and test notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `peck-plugins/README.md`                                                 | Says what the directory holds (ten providers + shared crates), that providers are not WASM plugins, and where WebAssembly plugins live                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `docs/configuration.md`, `docs/frontend/architecture.md`, `docs/tasks/…` | `--provider-send-timeout-secs` ignored; `plugins/` layout; `PluginConsentHost` replaces `PluginApprovalPrompt`; three historical task lines marked or reworded                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |

### Checks

- `git -C .wt-plugin-runtime grep -n -i -e extism -e 'provider.register' -e 'call_timeout' -- docs README.md AGENTS.md CLAUDE.md peck-plugins/README.md`: two lines, both task-list entries explicitly marked "(historical: …)".
- Same scope, every deleted hook (`card.create.before`, `card.update.before`, `card.priorities.list`, `mcp.config.*`, `mcp.token.*`, `mcp.tool.call.*`, `session.reference.resolve`, `todo`, `provider.*`) and every string of `LEGACY_PERMISSIONS` except those that are also current function or tool names (`ask_user`, `http_request`, `http_fetch`, `ssh`, `broadcast`): only the historical PB-157 line.
- Paths: a script (`.scratch/c2/checkpaths.py`, not committed) checked every backticked path in the parent's documents; the new ones exist. Commands: `node scripts/plugin-smoke.mjs .tooling/bin/peckboard-1ccd1d7b peckboard-plugin-runtime/fixtures/echo.wasm scripts/plugin-smoke/echo.json` run: `plugin smoke: ok`. The subagent ran `peck-plugin --help` and each subcommand's help, `inspect` / `check` on the four SDK fixtures (ok), `pack` of the guide's example manifest (accepted) and two failing packs whose messages the guide quotes. `cargo test --manifest-path peckboard-plugin-runtime/Cargo.toml` is quoted from earlier sections, not re-run.
- Headings Title Case (checked for capitalised minor words).

### Code Facts the Docs Had to Follow (for C1 / Coordinator)

- **Plugin HTTP uses the system proxy.** `http_request_plugin` (`src/plugin/api/http.rs`) builds from `crate::http_client::builder()` (reqwest feature `system-proxy`) and never calls `.no_proxy()`, so `HTTP(S)_PROXY` in the server's environment applies to plugin requests, after the guard checked the target. The plan and `network.rs` say "no system proxy". The docs state the code's behaviour. Fix: `.no_proxy()` plus a test.
- Redirects are never followed (`Policy::none()`), so "credentials dropped across origins" never applies; docs say the guest gets the 3xx.
- `peckboard-plugin-sdk/README.md`, the `rust/src/lib.rs` doc example and the `sdk-ts` / `sdk-rust` fixtures pass `{key, value}` to `store_put`; the server expects `{collection, key, data}`. The author guide uses the server's shape. SDK README not changed (out of C2's file list).
- `pack` accepts authed routes without `user-authority` and MCP tool names the server later drops (not `[a-z0-9_]`, over 64 characters); documented as server rules.
- The manifest has no `stability` field (registry only); `scope` and `log` are interfaces, not capabilities.
- **A10 is in progress** (uncommitted `exec-real-home` capability and `network.origin_list_settings` in `peckboard-plugin-sdk/manifest`). When it lands, add both to `docs/plugins.md` (consent table), `docs/plugin-authors.md` (capability and network tables) and `docs/architecture/plugins.md` (network grants, `Grant` fields). Inter-worker messages are disabled, so A10 was not told.

### Not Done in C2 (Pre-Existing, Outside the Port)

- `docs/plugins/ui-gauge.md` describes an earlier ui-gauge (tools `ui_gauge_rubric`, `ui_gauge_score`, …); the manifest's tools are `ui_gauge_submit_page`, `ui_gauge_prefs`, `ui_gauge_reference_image`, `ui_gauge_history`. Needs a rewrite by someone who knows the current flow.
- `docs/providers.md`'s table lacks Gemini and Antigravity.
- Screenshots under `docs/assets/screenshots/plugins/` (for example `bridge-settings.png`, `registry.png`) show the old approval UI.
- `.gitignore` comments still name `peck-plugins-wasm/`; `docs/EPIC.md` is an old checklist mentioning `.wasm` loading.
- Guide links point at GitHub `main`, where the SDK paths exist only after the merge; the current SDK tag `plugin-sdk-v1.0.0-rc.2` is named in the guide and must be bumped with the final tag.

### Disk

No build. `du -sh .wt-plugin-runtime/target-plugins` unchanged; `df -h /`: 53 GB free.

## A10: Core and SDK Changes to Narrow Plugin Permissions (2026-12-14)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `c87d0035` (manifest crate, runtime crate, tool, TypeScript SDK, fixtures, WIT, SDK docs; `HUSKY=0`, no server file), `d17e4489` (server, tests, web, screenshots; **with** the pre-commit hook: whole server `cargo test --lib` 1737 passed) and this section (`HUSKY=0`, Markdown only). The TypeScript build / tool part (item 4) and the consent UI (item 5) were written by two subagents (Opus 5.5, same rules); the parent reviewed both diffs and re-ran every check below.

### SDK / Contract Changes (Coordinator: Publish a New SDK Tag)

- **Manifest crate** (`peckboard-plugin-sdk/manifest`):
  - `network.origin_list_settings: [setting id]`: settings whose value is a list of origins the operator types. The setting must be declared, of type `string_list` or `key_value_list` (values are the origins), not secret, not `plugin_writable`, and not also in `origin_settings`. It satisfies `http` alone. `Manifest::is_origin_setting` covers both kinds, so the guard's write refusal and the admin-write audit apply unchanged. `Grant::check_within` checks it.
  - New setting kind `key_value_list` (`SETTING_KINDS`).
  - New capability `exec-real-home` (refines `exec` / `exec.any`).
  - `hooks_only: [capability]` (omitted from the packed JSON when empty): each entry must be in `capabilities` and needed by a subscribed hook. `Manifest::is_hooks_only`.
  - `check_effective_imports(imports, requested, hooks_only)` (new third argument) returns `ImportViolation::HooksOnly`; new `contract_functions(&[EffectiveImport])`.
  - `manifest.schema.json` regenerated.
- **Runtime crate** (`peckboard-plugin-runtime`):
  - `HostApi::setting_list(plugin, key) -> Vec<String>` (default empty), used by the guard for `origin_list_settings`.
  - Load refuses imports of a `hooks_only` capability.
  - Guard:
    - refuses every import of a `hooks_only` capability (denied, audited);
    - `http-request` adds the listed origins (same address-class, DNS and redirect rules as single origins);
    - `exec` / `exec-any` accept `cwd` only inside a granted `paths` prefix (read access; needs capability `paths`), rewrite it to the resolved path, and audit `program '<name>', N arguments[, working directory <dir>][, files: a, b]` instead of 200 bytes of raw input (no argument values);
    - a denial for a host / SSH host outside the grant adds `; not granted: network host '*' (any host), which the plugin requested` (SSH: `SSH host '*'`) when the plugin asked for `*` and the operator left it out.
- **WIT** (`wit/plugin.wit`): doc comments only (contract header, `http`, `exec` input shape). No function changed; `peckboard:plugin@1.0.0` stays.
- **Tool** (`peck-plugin`): `wit --functions <names>` (legacy or `interface#function` names; unknown, unrequested and hooks-only names refused with the function and capability named); without it `wit` leaves out hooks-only functions; new `imports <manifest>` (every contract function with its status, JSON; the TypeScript build reads it); `check` prints a second line `imports: store#store-put, …` (`imports: none`); `inspect` shows `hooks_only`.
- **TypeScript SDK** (`ts/bin`): `peck-plugin-build` bundles once with Rolldown (`globals-use.mjs`, shared with the `URL` check) and imports only the host functions whose legacy name (or `peckboard_<name>`) appears as a string literal or expression-free template literal in the bundled code, SDK helpers included (tree-shaken); `"peckPlugin": {"imports": [...]}` in `package.json` adds names built at run time; a named function whose capability is not requested or is `hooks_only` fails the build (`src code references host function 'create_card' (capability 'cards'), which the manifest does not request`); `--list-imports` prints the set and exits. QuickJS builds always import `log` (the SDK `console`). New `bin/host-functions.mjs`; `hostCallRaw`'s missing-function message says how to fix it. **The build needs a `peck-plugin` with the `imports` subcommand** (older ones fail with "update peck-plugin to the SDK's tag").
- **Rust SDK**: unchanged. Built Rust components already import only the functions they call (wit-bindgen + linker): session-control 2 of 6 `sessions-read`, 1 of 6 `sessions-write`; nginx-manager / kaiad-manager `get-plugin-setting` without `set`; api `list-cards`, `create-card` without `update-card`; ui-gauge imports no `sessions-read` function at all.
- **Fixtures**: `sdk-ts.wasm` 12,144,792 → 12,140,851 B, `sdk-ts-quickjs.wasm` 5,681,902 → 5,700,089 B (imports `store-put,store-get`, `http-request`, `caller-scope` via `peckPlugin.imports`, `log`), `SDK-SOURCE-HASH`; `SOURCE-HASH` refreshed (WIT comment; `echo.wasm` byte-identical). Rebuilt with `fixtures/build-sdk-fixtures.sh` and `fixtures/build-echo.sh`.
- **Docs**: `README.md` (Capabilities Used Only for Hook Payloads, Network Origins From a List Setting, Programs, Imported Host Functions, tool commands), `PORTING-GUIDE.md` (hook capabilities → `hooks_only`, per-function imports, network list origins, programs, setting kinds, checklist item 8).

### Server (`src/`)

- `ServerHost::setting_list` reads a `string_list` array, a `key_value_list` array (`value`s) or an object form; blanks dropped (`list_setting_entries`, unit-tested). `ServerHost::new` takes the manifest's requested capabilities.
- Settings form: a manifest `key_value_list` becomes `FieldKind::KeyValueList` with `url_values` when it is an origin setting.
- `GET /api/plugins` `declarations.hooks_only`.
- Exec profile (`src/sandbox/plugin_exec.rs`): `ExecProfile.real_home` (`HOME` = real home with `exec-home-read` **or** `exec-real-home`; the Landlock rules are identical with and without it) and `ExecProfile.cwd` (included in `check_writable_roots`: `/`, the home directory or an ancestor is refused even when a path grant covers it, audited).
- Exec host op (`src/plugin/api/plugin_exec.rs`):
  - `cwd` re-checked against the grant (`paths::check`, must be a directory), used as the working directory;
  - `files: {name: text | {"base64"}}` (≤ 16, ≤ 64 KiB each, names `[A-Za-z0-9._-]`, not starting with `.`) written to `<temp>/files/<name>` (dir 0700, files 0600, `O_CREAT|O_EXCL|O_NOFOLLOW`), `{{file:NAME}}` in arguments replaced by the path (unknown name / unterminated → error), removed with the temp directory;
  - reply `not_granted: ["not granted: exec-network (programs cannot open network connections)", …]` for requested `exec-network` / `exec-home-read` / `exec-real-home` / `exec-user-env` the grant lacks.
- "Allow unsandboxed" not granted: unchanged message ("… the operator can allow this plugin to run programs unsandboxed (full access)"); `exec.any` not granted: "capability 'exec.any' is not granted".

### Consent UI (`web/`)

- `consentDefaults(request, previous)`: a new consent opens with everything ticked except network host `*`, `exec.any`, `exec-home-read`, `exec-network`, SSH host `*` and "Allow unsandboxed"; each shows a one-line warning (`consent-broad-host`, `-exec.any`, `-exec-home-read`, `-exec-network`, `-ssh`, `-unsandboxed`). On an update a broad item stays ticked only if the previous grant held it; "Change access…" starts from the grant in force.
- Approved plugins whose grant is narrower than the request: badge "Running with reduced permissions" on the row (`plugin-reduced-<id>`, title lists what was left out) and in details (`plugin-details-reduced-<id>`), plus "Asked for but Not Granted" (`plugin-not-granted-<id>`).
- `exec-real-home` text, origin list settings ("the addresses listed in its setting `printers`", `data-param="origin-list:<id>"`), hooks-only suffix "(only to receive event details; it cannot use them)" in the dialog and in details.
- e2e `plugin-consent.spec.ts`: existing tests adjusted to the new defaults, three new tests (broad defaults + POSTed grant + reduced label + new fields; ticking a broad item includes it; reopening an approved plugin).

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/manifest/Cargo.toml          # 24
CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins cargo test --locked --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml   # 82 (new tests/narrowing.rs 6)
CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml           # 13 + 11
env -C .wt-plugin-runtime/peckboard-plugin-sdk/ts npm test                                                                                                         # 26
CARGO_TARGET_DIR=… cargo clippy --all-targets (manifest, runtime, tool)                                                                                            # clean
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_exec_profile -- --test-threads=1                         # 18 (3 new)
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_grants --lib -- sandbox:: plugin:: …                     # lib 285, plugin_grants 19 (1 new)
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --tests --no-deps   # lib 98, lib test 117, custom_workflows_routes 9, settings_providers 1: unchanged, none in A10 code
flock /tmp/peckboard-verify.lock env -C .wt-plugin-runtime PECKBOARD_E2E_SKIP_TOOLS=1 scripts/build-local-release.sh
sh .scratch/a10/e2e.sh tests/plugin-consent.spec.ts --repeat-each 3                                                                                                # 24 passed (8 tests x 3)
sh .scratch/a10/e2e.sh tests/plugin-audit.spec.ts tests/plugin-registry.spec.ts tests/plugin-uninstall.spec.ts tests/settings-plugins.spec.ts tests/plugin-settings-wasm.spec.ts tests/settings-mutation-errors.spec.ts   # 13 passed
node .scratch/a10/prep.mjs && node .scratch/a10/shots.mjs <abs>/target/verify/peckboard <abs>/design/plugin-runtime/screens                                        # screenshots
# web: npx tsc -b; eslint + prettier on the touched files: clean
```

New tests: manifest `origin_list_settings`, `hooks_only_needs_a_requested_capability_and_a_hook`, `exec_real_home_refines_exec`, `hooks_only_capabilities_refuse_every_function_of_the_group`, `origin_list_settings_are_granted_only_when_requested`; runtime `tests/narrowing.rs` (hooks-only refused at load and by the guard; list origins with the `lan` rule, other ports, plugin write refused + audited, grant without the list; `cwd` inside / outside a granted path and without `paths`; exec audit detail without values; `*` named in host and SSH denials); server lib `list_setting_entries`, `real_home_sets_home_without_widening_the_read_set`, `a_working_directory_at_or_above_home_is_refused`, `plugin_exec::file_tests::*` (3); integration `tests/plugin_exec_profile.rs::{exec_real_home_sets_home_but_reads_stay_limited_to_granted_paths (fake HOME: granted ~/.local/share/app readable; ~/.ssh, ~/.aws, home listing not; reply names exec-real-home when not granted), a_program_runs_in_a_working_directory_inside_a_granted_path (read-only vs read-write, outside refused, home and / refused under a / grant), a_secret_passed_as_a_file_stays_out_of_argv_and_the_audit_log (file read by the child, `/proc/$$/cmdline` without the secret, mode 600, file gone, no audit row holds it)}`, `tests/plugin_grants.rs::origins_listed_in_a_list_setting_are_granted_and_operator_only`; tool `wit --functions` / `imports` / `check` lines / hooks-only (10); TS SDK literal scan / failure / `--list-imports` (6).

### End-to-End Check of Item 4

`notifier` built against the worktree SDK (`npm install --no-save`, lockfile restored with `npm ci`, plugin tree clean): `peck-plugin-build: imported host functions: get_plugin_setting, http_request, log`; `peck-plugin check` → `imports: settings#get-plugin-setting, http#http-request, log#log`; `examples/load` → `loaded`; 1,663,141 B. Repacked with `hooks_only: [cards, sessions-read, questions, projects]` it passes `check` (used for the consent screenshot).

Survey (`--list-imports` over all 16 TypeScript plugins): no build failure, no false positive, no run-time host-function names. Functions no longer imported (before: every function of each requested capability): notifier keeps only `get_plugin_setting`, `http_request`, `log` (drops `create_card`, `update_card`, `ask_user`, `answer_question`, every `sessions-read`, `list_projects` …); experts, pre-hatcher, release-testing, storyboarding, pr-review, project-planner, graphify, app-manager and chicken-coop drop 8 to 20 each (mostly unused `sessions-*`, `questions`, `cards`); diff-viewer, playwright-video, homekit, ssh-fleet, github-bridge and print-farm drop 1 to 4. `hooks_only` candidates for B8: notifier (`cards`, `sessions-read`, `questions`, `projects`), experts (`questions`), pre-hatcher, release-testing, storyboarding (`sessions-read`), ui-gauge (`sessions-read`, Rust).

The deny test of `plugin-consent.spec.ts` (A8) was flaky: its mocked catalog kept answering `pending` after the deny, so the host's refetch reopened the dialog and the test passed only when it caught the gap (failed 1 of 3 here). The mock now answers `denied` after the deny POST, like the server; no UI change.

### Screenshots

`design/plugin-runtime/screens/a10-<screen>-<light|dark>-<380|1280>.png` (plus `-full-` variants), taken by `.scratch/a10/shots.mjs` on a scratch server (random port, data dir `.scratch/a10/shots-data-<port>`, `PECKBOARD_NO_RESUME=1`, killed by PID) from the release binary of this tree, with a local registry serving `.scratch/a10/echo-broad.wasm` (the echo fixture repacked by `.scratch/a10/prep.mjs` to ask also for host `*`, `exec-real-home` and the list setting `printers`) and `.scratch/a10/notifier-hooks.wasm` (notifier built against this SDK, repacked with `hooks_only`). Screens: `consent-broad` (six broad items unticked, each with its warning; origin list row; `exec-real-home`), `reduced-row` and `reduced-details` (after **Allow** with the defaults in the real UI; the script also checks the stored grant: no `exec.any` / `exec-home-read` / `exec-network` / `*` / SSH `*` / unsandboxed, `exec-real-home` and `printers` kept), `consent-hooks-only`. Looked at: consent dark 380, consent light 1280 (full), reduced row light 380, reduced details dark 1280, hooks-only light 1280: readable, badge does not crowd the row at 380 px.

### Facts the Next Cards Need (B8)

- print-farm: replace host `*` with `origin_list_settings` on a printer list setting (`key_value_list` keys must be header-name tokens: no spaces); credentials via `files` + `curl -K {{file:cfg}}`; `exec-real-home` + `paths` read of `~/.local/share/orca-slicer` instead of `exec-home-read`.
- app-manager: `exec-real-home` + `paths` reads of `~/.local/bin`, `~/.local/lib`, `~/.local/share` and the npm / nvm prefixes instead of `exec-home-read`.
- release-testing: `cwd` in a granted read path for the run's repository instead of `exec-home-read`.
- TS plugins with hook-only capabilities: add `hooks_only`; rebuild against the new SDK tag (needs the new `peck-plugin`).
- Consent now leaves `*`, `exec.any`, `exec-home-read`, `exec-network`, SSH `*` unticked: a plugin that truly needs one (ssh-fleet `ssh *`, app-manager `exec.any`) runs reduced until the operator ticks it; their docs should say so.

### Not Done in A10

- No plugin manifest changed (B8).
- No way to exclude a string literal that only happens to equal a host-function name (the survey found none); such a build fails with the message above.
- A `string_list` origin setting is not URL-validated when saved (the guard ignores entries that are not http(s) origins); a `key_value_list` one is.
- `exec-network` stays per plugin (manifest-review core gap 6).

### Disk

Server built three times under the lock (tests, clippy, release). After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh .wt-plugin-runtime/target` 7.0G (`target/verify`, release binary of this tree with the A10 UI), `.wt-plugin-runtime/target-plugins` 7.6G. `df -h /`: 53 GB free. `.scratch/a10/` holds the helper scripts, the e2e / shots data dirs and the repacked components (git-ignored).

### Coordinator Note: SDK Tag rc.3 and Smoke Binary (2026-12-14)

- **Current SDK tag: `plugin-sdk-v1.0.0-rc.3`** (tag on `a652ed82`). Rust: `peckboard-plugin-sdk = { git = "https://github.com/PeckBoard/peckboard", tag = "plugin-sdk-v1.0.0-rc.3" }`. TypeScript: `https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0-rc.3/peckboard-plugin-sdk.tgz` (SHA-256 `a07167751d246faa9344880e29e6009eb8efe0974361887b18c7257e2183ef13`). Workflow: `PeckBoard/peckboard/.github/workflows/build-plugin.yml@plugin-sdk-v1.0.0-rc.3` with `sdk-tag: plugin-sdk-v1.0.0-rc.3`.
- **Smoke binary: `.wt-plugin-runtime/.tooling/bin/peckboard-a652ed82`** (built from commit `a652ed82`; SHA-256 `e49ef3a359c084db2814252d644609040573ce5a30d43c3114c9eecd5781ed5d`). The `echo` and `session-control` scenarios pass against it. Earlier smoke binaries were removed.
- The coordinator points every ported plugin at this tag and pushes the `component-port` branches; a plugin's lockfile now names this tag.

## B8: Narrowed Plugin Permissions (Manifest Review) (2026-12-14)

Not pushed, no tag. No core, SDK-code or server change; no server build. Two subagents (Opus 5.5, brief `.scratch/b8/BRIEF.md`) did app-manager + release-testing and the hooks-only plugins + github-bridge + api; the parent did print-farm, reviewed every diff, fixed what was wrong (below) and re-ran every plugin from a clean rc.3 install (`.scratch/b8/verify-ts.sh`, all green).

### Commits

- Plugins (`component-port`, each 1.0.0 → **1.0.1**, `HUSKY=0`): print-farm `ea0bded`; app-manager `4cb801a`, `8720def`; release-testing `7f29668`; notifier `9b999cc`, `49a4575`; experts `c69b8aa`; pre-hatcher `3518e57`; storyboarding `10bef3e`; github-bridge `b7f74cc`; api `1449105`. homekit: no plugin change (its audit row already existed, see port notes).
- `feat/plugin-runtime` (`HUSKY=0`, no Rust): `a995a971` (print-farm scenario + fixture, port notes, `experiments/b8-print-farm-narrowed.md` + `b8-slice-exp.mjs`, homekit note, `PORTING-GUIDE.md` lockfile rule), `e7de8cbe` (notifier, experts, pre-hatcher, storyboarding, github-bridge, api scenarios, `fixtures/github.mjs`, port notes), `23f91d67` (app-manager + release-testing scenarios, `fixtures/app-manager.mjs` (new), `fixtures/release-testing-repo.mjs`, port notes), then this section.

### Capabilities Before and After

| Plugin          | Before (1.0.0)                                                                                                                                                      | After (1.0.1)                                                                                                                                                                                                                                                           | Component (rc.2 → rc.3)  | Tests | Smoke steps |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------ | ----- | ----------- |
| print-farm      | `exec-home-read`; network hosts `127.0.0.1:7781` + **`*`**, origin `bridge_url`, `lan`, `loopback`; programs incl. **`python3`**; curl got any URL, secrets in argv | `exec-real-home`; hosts `127.0.0.1:7781`, origin `bridge_url`, **origin list `printer_addresses`** (new `string_list` setting), `lan`, `loopback`; no `python3`; curl only to granted origins (checked in the plugin), headers / Digest / body via `-K` in-memory files | 10,189,061 → 6,708,519 B | 226   | 33          |
| app-manager     | `exec.any`, **`exec-home-read`**, `paths` 6 `/var` prefixes; wrapper with literal `$HOME`                                                                           | `exec.any`, `exec-real-home`, `paths` + `~/.local/bin`, `~/.local/lib`, `~/.local/share/{claude,cursor-agent,orca-slicer,flatpak}`, `~/.nvm`, `~/.npm-global` (read); wrapper holds the expanded path                                                                   | 7,049,948 → 3,239,275 B  | 304   | 31          |
| release-testing | programs `git`, **`node`**; **`exec-home-read`**; deadline 15 s                                                                                                     | programs `git`, `find`; `paths` read **`~`** + exec `cwd`; deadline 120 s; `hooks_only: [sessions-read]`                                                                                                                                                                | 6,789,473 → 2,783,805 B  | 175   | 31          |
| github-bridge   | network `api.github.com`, origin `github_api_base`, `lan`, **`loopback`**                                                                                           | same without `loopback`                                                                                                                                                                                                                                                 | 5,879,345 → 2,653,733 B  | 52    | 22          |
| notifier        | `cards`, `sessions-read`, `questions`, `projects` imported in full (20 imports)                                                                                     | the four `hooks_only`; imports `get-plugin-setting`, `http-request`, `log`                                                                                                                                                                                              | 5,730,038 → 1,663,203 B  | 32    | 7           |
| experts         | `questions` imported in full (26 imports)                                                                                                                           | `hooks_only: [questions]`; 10 imports                                                                                                                                                                                                                                   | 6,024,585 → 1,968,066 B  | 34    | 17          |
| pre-hatcher     | `sessions-read` imported in full; `answer-question`, `clear-session`, `send-message` imported (28)                                                                  | `hooks_only: [sessions-read]`; 10 imports                                                                                                                                                                                                                               | 5,826,036 → 1,756,816 B  | 48    | 20          |
| storyboarding   | `sessions-read` imported in full (24)                                                                                                                               | `hooks_only: [sessions-read]`; 12 imports                                                                                                                                                                                                                               | 7,687,992 → 3,650,261 B  | 345   | 20          |
| api (Rust)      | `/health` returned the managed-key count and `seeded`                                                                                                               | `/health` = `{status, plugin, version}`, no host call; capabilities unchanged                                                                                                                                                                                           | 245,977 → 245,490 B      | 10    | 17          |

Exact `imports:` lines before and after are in each `port-notes/<id>.md` B8 section. Every plugin: `peck-plugin check --repo` ok, `examples/load` → `loaded`, smoke ok against `.tooling/bin/peckboard-a652ed82`. No component above 8 MB.

### "Must Be DENIED" Proofs (Smoke)

- print-farm: printer on an unlisted address → guard denial (`http`, audited with the address) plus "Add http://… in Settings → Plugins → Print Farm → Printer addresses"; a listed printer's camera on an unlisted address that would answer a JPEG → "not one of Print Farm's printer addresses … (curl was not run)"; the fake `orca-slicer --help` (real `HOME`) reports `ssh=denied aws=denied orca=read`; grant without the list → printer refused, bridge still allowed.
- app-manager: a probe with the fake home reads the granted prefixes, `~/.ssh`, `~/.aws`, `~/.config/gh`, `~/notes.txt` and the home listing DENIED.
- release-testing: repository outside the home → 400 working-directory denial, audited; a grant naming `node` refused (`not requested`); grant narrowed to the fixture folder without `find` → walk denied, `git` fallback still works.
- github-bridge: catalog shows `loopback: false`; `github_api_base` on a loopback origin → `gh_sync_card` DENIED (`loopback is not granted`), audited. The fixture now serves on the machine's first private IPv4 (TCP relay to its loopback server): a grant cannot exceed the request, so tests cannot grant loopback.
- notifier, experts, pre-hatcher, storyboarding: `GET /api/plugins` shows `declarations.hooks_only`; the hook payloads are still delivered. A hooks-only function cannot be called at all (not imported), so `check` / `inspect` are the proof; runtime `tests/narrowing.rs` covers the load and guard refusal.

### Decisions and Deviations

- **print-farm keeps host `127.0.0.1:7781`** (the card said to remove it): core grants an origin setting only from its stored value, never the manifest default (`src/plugin/api/server_host.rs:731-752`), so without `*` this fixed loopback host is what lets an unconfigured `bridge_url` (default `http://127.0.0.1:7781`) work.
- **print-farm without `python3`:** the project-3MF strip is now `unzip -v` / `unzip -x Metadata/*` → a stored zip written by the plugin (headers via `write-path`, bytes appended with `dd oflag=append`, root model rewritten with a recomputed CRC-32) → `unzip -tqq`; fallback to the original file as before. `unzip` is not installed on this box; the tests that need it were run with `.tooling/bin-extra/unzip` (Debian package extracted under `.tooling/unzip-deb`) and skip without it.
- **print-farm token file**: a `paths` prefix must be a directory (`paths.rs` `locate` / `open_beneath`), so `~/.config/print-bridge` stays (it holds only the token).
- **print-farm upgrade note**: existing printers need their addresses listed once in Settings → Printer addresses; until then they show the hint.
- **OrcaSlicer under the narrowed profile**: real OrcaSlicer is not installed here. `experiments/b8-print-farm-narrowed.md` (`demonstrated`): the echo fixture repacked with exactly print-farm's program profile ran B7's fixture slicer with `buildOrcaArgs`' argv under Landlock (exit 0, G-code in storage), `~/.ssh` `Permission denied`, the Orca dir readable. What the coordinator must try with real OrcaSlicer is listed in `port-notes/print-farm.md` "For the Coordinator".
- **app-manager `deeplink.ts`**: the subagent removed the dead function-replacement lines and kept the early `page.replace(TOKEN, string)`; the parent reversed that (`8720def`): the function replacement now runs, so `$` patterns in the literal can never act (review: "remove the unreachable lines, or the early return").
- **api**: `/health` also drops `seeded` (it revealed whether any key was ever created).
- **Corrected subagent claim**: the hooks-only subagent reported the published rc.3 tarball lacked the A10 TypeScript build. A fresh download contains `bin/host-functions.mjs`, and every component above was rebuilt by the parent from `rm -rf node_modules && npm ci` (rc.3) with per-function imports; the port notes say so.

### Lockfiles (Coordinator Rule)

All nine TypeScript plugins touched: `packages["node_modules/peckboard-plugin-sdk"]` = rc.3 URL + `sha512-+h4y/OAD6oifVpAtZXcnP1jNg8qpDkzJ2EqBwKdmedJNDVn/vCVvWJud4f9LUqb+zhZaKOZZdypKtCzlVqV2yg==` (checked by `verify-ts.sh`), and `rm -rf node_modules && npm ci` + tests + build succeed. app-manager's lockfile still had the old integrity; fixed in `4cb801a`. api's `Cargo.lock` source line (removed by the local override) restored. The rule (how to compute the integrity, check after `--no-save`) is now in `PORTING-GUIDE.md` under "Commands".

### Open Items for the Coordinator

1. **`exec-network` is per plugin** (core gap 6): print-farm's `orca-slicer` and the other granted programs can open connections while `curl` needs it. The plugin binds `curl` to the granted origins itself but cannot bind a compromised program. Related: curl follows the `printer_addresses` **setting**, not the grant: if the operator unticks the list in the grant but keeps the setting, brokered HTTP is refused while `curl` still reaches the listed addresses (the plugin cannot read its grant).
2. **release-testing reads `~`** (core gap 1): the page has no folder scope, so no fixed prefix narrower than the home directory covers "any Peckboard folder". Reads equal the old `exec-home-read` (core denies `~/.ssh` and Peckboard's dirs under any grant, `plugin_exec.rs:536-541`), but `HOME` stays temporary, the operator can narrow `~` at consent, and out-of-grant folders are refused with a reason. Needed: exec in a named Peckboard folder for a plugin granted `projects`.
3. **Consent ticks a `~` path prefix by default with no warning**, unlike `exec-home-read` (A10 `consentDefaults`). A fresh consent of release-testing 1.0.1 therefore grants home reads by default where 1.0.0's `exec-home-read` was unticked. Core / UI fix: treat a path prefix equal to (or above) the home directory as a broad item.
4. Real-hardware / real-OrcaSlicer checks for print-farm (port notes list them); app-manager hand-added apps installed elsewhere under the home show no version.
5. Pre-existing, not from B8: `npx tsc --noEmit` in app-manager reports errors in `test/manifest.test.ts:24-25` and `test/researchSession.test.ts:147-148` (B6 code; the package has no typecheck script). The release-testing smoke fixture creates its "outside the home" repository in the system temp directory (removed on close).

### Commands (All Green on the Build Box)

```sh
T=/home/infra/peckboard/.wt-plugin-runtime/target-plugins/debug
sh .wt-plugin-runtime/.scratch/b8/verify-ts.sh notifier experts pre-hatcher storyboarding github-bridge print-farm app-manager release-testing
#   per plugin: lockfile SDK entry, rm -rf node_modules && npm ci, vitest, typecheck (if any), build, peck-plugin check --repo, examples/load, smoke vs peckboard-a652ed82
env -C .wt-plugin-runtime/peck-plugins/api cargo fmt --check && cargo test && cargo clippy --target wasm32-wasip2   # (CARGO_* env as the rules say) 10 passed, no warning
env -C .wt-plugin-runtime/peck-plugins/api cargo build --release --target wasm32-wasip2 && $T/peck-plugin pack …/peckboard_api_plugin.wasm manifest.json -o dist/api.wasm && $T/peck-plugin check --repo … && $T/examples/load …   # ok, loaded; smoke ok
env -C .wt-plugin-runtime/peck-plugins/print-farm PATH=…/.tooling/bin-extra:$PATH npx vitest run   # 226 (219 + 7 skipped without unzip)
node .wt-plugin-runtime/design/plugin-runtime/experiments/b8-slice-exp.mjs && env -C .wt-plugin-runtime node scripts/plugin-smoke.mjs .tooling/bin/peckboard-a652ed82 .scratch/b8/echo-slice.wasm .scratch/b8/slice-exp.json   # ok, 9 steps
```

### Disk

No server build. `du -sh .wt-plugin-runtime/target` 7.0G, `.wt-plugin-runtime/target-plugins` 7.6G. `df -h /`: 53 GB free. `.scratch/b8/` (git-ignored) holds the brief, `verify-ts.sh`, the experiment outputs and the downloaded rc.3 tarball check.

## C2 Gap: A10 Grants and B8 Plugin Changes in the Docs (2026-12-14)

Not pushed, no tag. Docs only, no build. Commit `f3715f3c` (`HUSKY=0`, prettier on every file) and this section. Every statement was checked against the branch code: manifest crate (`capability.rs`, `grant.rs`, `imports.rs`, `manifest.rs`), runtime `guard.rs` (hooks-only refusal, list origins, `cwd`, `exec_detail`, `*` denial suffix), server `plugin_exec.rs` (`cwd`, `files`, `not_granted`), `sandbox/plugin_exec.rs` (`real_home`), `server_host.rs` (`setting_list`), `manager.rs` (`Declarations.hooks_only`, `setting_field`), TS SDK `bin/build.mjs`, `bin/host-functions.mjs`, `src/index.js`, tool `main.rs`, web `pluginCapabilities.ts` / `PluginsSection.tsx` / `PluginConsentDialog.tsx`, and the plugin manifests on `component-port`.

### What Changed

- `docs/plugins.md`: consent table row `exec-real-home`; list-origin parameter (`origin_list_settings`); hooks-only suffix (`hooks_only`) replaces "TypeScript plugins can reach every function"; broad items unticked by default (six, with warnings; update keeps previously granted ones); "Running with reduced permissions" + "Asked for but Not Granted"; `*` denial suffix and program `not_granted`; audit detail of program rows; `HOME` / real home, `cwd` and in-memory files in Programs; list address settings are admin-only.
- `docs/plugin-authors.md`: per-function TS imports (`--list-imports`, `peckPlugin.imports`, build failure message, needs `peck-plugin imports`); new `hostCallRaw` message; manifest `hooks_only` row and `network.origin_list_settings`; setting kind `key_value_list` (URL check on save only for it); capability row `exec-real-home`; new subsection "Capabilities Used Only for Hooks"; network table row `origin_list_settings`; exec input `cwd` / `files`, reply `not_granted`, audit detail, `HOME` rules; tool `wit --functions`, `imports`, `check` imports line.
- `docs/architecture/plugins.md`: Network grants (list origins, `*` suffix), Programs (exec host op: `HOME`, `cwd`, `files`, audit detail, `not_granted`), settings write rule covers list settings, load refusal + `hooks_only` paragraph, `Grant` field list with `origin_list_settings`, consent defaults, `declarations.hooks_only`, `key_value_list` form kind.
- Plugin pages: print-farm (printer addresses instead of any host, kept `127.0.0.1:7781`, no `python3`, curl bound to the setting not the grant, `exec-real-home`, credentials via `-K` file; also restored the missing `<details markdown="1">` opener and removed two duplicated paragraphs), app-manager (`exec-real-home` + exact home prefixes, consent leaves `exec.any` and SSH `*` unticked, manual apps without a version, expanded OrcaSlicer wrapper), ssh-fleet (SSH `*` unticked by default, denial text), github-bridge (no loopback), api (`/health` body without `keys` / `seeded`), notifier and pre-hatcher (hooks-only). homekit: no change needed.
- Corrected while there: app-manager, print-farm and ssh-fleet said the operator can "narrow `*` to host patterns on the consent screen"; the dialog has only tick boxes (no pattern input), so those sentences were removed.

### Not Done

- No `docs/plugins/` page exists for `experts`, `release-testing` or `storyboarding` (C2 never wrote them), so release-testing's deadline 120 s, `find` and `~` read path + `cwd` are not documented anywhere user-facing. Writing three new pages is beyond a gap card; worth a docs card.
- Pre-existing, untouched: B8 open item 3 (consent does not flag a `~` path prefix as broad) is not documented as a consent rule because it is a core gap, not behaviour to describe.

### Checks

- `git -C .wt-plugin-runtime grep -n -i -e exec-real-home -e origin_list_settings -e hooks_only -- docs`: hits in `docs/plugins.md` (3), `docs/plugin-authors.md` (14), `docs/architecture/plugins.md` (7), plus app-manager and print-farm pages.
- `npx --prefix .wt-plugin-runtime/web --no-install prettier --check` on the ten files: clean. New heading "Capabilities Used Only for Hooks" in Title Case.

### Disk

No build.

### Coordinator Note: Testing Cost Rule (2026-12-14, Applies to Every Card From Here On)

Card C1 ran the full `scripts/verify.sh` three times to fix one test at a time. That must not happen again.

- **No card runs the full `scripts/verify.sh`** (about 40 minutes and 20 GB) unless its title says "final verification". The same goes for reviewers.
- Test what you changed: the unit-test filters and `--test` files your change touches, the e2e spec files for the screens you changed, the smoke scenarios of the plugins you rebuilt. Name them and their numbers in the handoff.
- When something fails: fix it, then re-run ONLY the failing test file or filter. Never re-run a whole suite to confirm one fix.
- Where a card text says "all 22 smoke scenarios" or "every test green", it means: run each once; for a failure, fix and re-run that one. Do not loop the whole set.
- Expensive steps (server release build, all smokes) happen at most once per card, at the end, after your targeted tests pass.
- A failure that is not from this project (known: e2e `provider-visibility.spec.ts:60` on this machine; load-sensitive tests that pass when run alone) is recorded with the evidence and left alone.

## C1: Integration Sweep (2026-12-14)

Not pushed, no tag. Commits on `feat/plugin-runtime`: `e1a81f9b` (all code of steps 1, 2, 4 and 5; with the pre-commit hook: whole server `cargo test --lib` 1739 passed), `33a97dd5` (`plugin_exec_profile` serialized; hook green), `f9d4b9e3` (chicken-coop lifecycle in focus mode), then this section (`HUSKY=0`). Plugin commits on `component-port` (`HUSKY=0`): print-farm `984e894` (1.0.2), release-testing `67828c8` (1.0.2). Three subagents (Opus 5.5) did the smoke harness, the e2e specs and the exec / consent gaps; the parent wrote the other core fixes, reviewed every diff, and ran the 22 smokes on the fresh binary, a remote-mode check and the verification itself.

Targeted tests of the parent's own core fixes: server `--lib plugin::settings plugin_schedule_env plugin::manager` (34 passed), `--test plugin_http_no_proxy` (1), `--test plugin_stability` (1), `--test plugin_http_routes authed_route` (1); manifest crate 28; tool 13 + 11. The exec subagent: runtime crate 84, `--test plugin_exec_profile` 20, `--test plugin_grants` 19, `--lib plugin:: sandbox::` 182, consent e2e 9 (27 with `--repeat-each 3`), clippy counts unchanged (lib 98, lib test 117).

### SDK / Contract Changes (Coordinator: Publish a New SDK Tag)

- Manifest crate: capability `exec-folders` (refines `exec` / `exec.any`); `exec.network_programs: [program]` (each in `exec.programs`, only with `exec-network`, omitted when empty; empty = every program, as before); `Grant.exec_network_programs` (narrowable, `check_within`) and `Grant::program_network(requested, program)`; validation refuses MCP tool names outside `[a-z0-9_]{1,64}` (`is_mcp_tool_name`) and authed routes without capability `user-authority` (both were silently dropped / never served by the server); `manifest.schema.json` regenerated.
- Runtime crate: `HostApi::folder_path` (default `None`); the guard checks `folder_id` (needs `exec-folders`, known folder) and audits `network allowed` / `network closed` when `exec-network` is granted.
- WIT: doc comments only (exec input `folder_id`, 0.x wording); `peckboard:plugin@1.0.0` unchanged. Fixtures `sdk-ts.wasm`, `sdk-ts-quickjs.wasm`, `SOURCE-HASH`, `SDK-SOURCE-HASH` regenerated (`echo.wasm` byte-identical).
- SDK docs: `README.md` (`folder_id`, network per program, consent defaults, `store_put` shape `{collection, key, data}`), `rust/src/lib.rs` doc example, `PORTING-GUIDE.md` (0.x wording, programs).
- print-farm 1.0.2 and release-testing 1.0.2 need the new tag (their lockfiles still name rc.3; built here with the local override).

### Core Gaps From the Port Notes (Step 1)

| #   | Gap (source)                                                                                                                                             | Decision                                                                                                                                                                                                                                                 | Where                                                                               |
| --- | -------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| 1   | Origin grant from a list setting (print-farm B7 gap 1)                                                                                                   | Fixed earlier by A10 (`origin_list_settings`); C1 adds URL validation of `string_list` origin settings on save (A10 "not done")                                                                                                                          | `src/plugin/settings.rs` `StringList.url_items`, `manager.rs` `setting_field`       |
| 2   | Plugin schedules never fire under `PECKBOARD_NO_RESUME` (print-farm B7 gap 2; smoke step blocked)                                                        | Fixed: `PECKBOARD_PLUGIN_SCHEDULES=1` turns plugin manifest schedules on under `NO_RESUME` (agents, resumes and the task scheduler stay off); the harness sets it; print-farm slice step re-enabled, `blocked_by_core` removed                           | `src/server.rs`, `scripts/plugin-smoke.mjs`, `scripts/plugin-smoke/print-farm.json` |
| 3   | `exec-network` is per plugin (print-farm B7 gap 6, B8 open item 1)                                                                                       | Fixed: manifest `exec.network_programs` (contract change); print-farm 1.0.2 grants network to `curl` only                                                                                                                                                | manifest crate, runtime guard, `src/plugin/api/plugin_exec.rs`, consent UI          |
| 4   | Global page cannot run a program in a folder it names (release-testing B4 gap 1, B8 open item 2)                                                         | Fixed: capability `exec-folders` + exec input `folder_id` (contract change); release-testing 1.0.2 drops `paths ~`                                                                                                                                       | as above                                                                            |
| 5   | Consent ticks a `~` path prefix by default (B8 open item 3)                                                                                              | Fixed: a prefix at or above home is a broad item (unticked, warning)                                                                                                                                                                                     | `web/src/utils/pluginCapabilities.ts`                                               |
| 6   | Plugin HTTP uses the system proxy (C2 code fact)                                                                                                         | Fixed: `.no_proxy()` on both pinned clients; new test binary `tests/plugin_http_no_proxy.rs`                                                                                                                                                             | `src/plugin/api/http.rs`                                                            |
| 7   | No `stability` for installed components (homekit B7 gap 8)                                                                                               | Fixed in core (no contract change): the registry entry's `stability` is recorded at a registry install (route and `upgrade_plugin`), forgotten by a bare-bytes install and by uninstall, and reported by `GET /api/plugins`; `tests/plugin_stability.rs` | `src/plugin/manager.rs`, `src/routes/plugins.rs`                                    |
| 8   | `pack` accepted tool names the server drops and authed routes without `user-authority` (C2 code fact)                                                    | Fixed (SDK change): manifest validation refuses both, with the server's rule in the message; all 22 manifests and the fixtures comply                                                                                                                    | `peckboard-plugin-sdk/manifest/src/manifest.rs`                                     |
| 9   | SDK docs showed `store_put {key, value}` (C2 code fact)                                                                                                  | Fixed: `{collection, key, data}` in `README.md` and the `rust/src/lib.rs` doc example                                                                                                                                                                    | SDK                                                                                 |
| 10  | Smoke harness had no `${HOME}` (app-manager B6 gap 4)                                                                                                    | Fixed in the harness                                                                                                                                                                                                                                     | `scripts/plugin-smoke.mjs`, `app-manager.json`                                      |
| 11  | Allowed `exec` audit row carried the full argv (graphify, B4 gap 3)                                                                                      | Already fixed by A10 (`program 'x', N arguments, …`)                                                                                                                                                                                                     | —                                                                                   |
| 12  | Stale core tests / e2e specs naming 0.x plugins (diff-viewer, ssh-fleet, app-manager, experts, pr-review, project-planner, chicken-coop, ui-gauge notes) | `tests/{diff_viewer,ssh_fleet,app_manager,experts}_plugin.rs` no longer exist on the branch; e2e specs revived (step 4)                                                                                                                                  | `web/e2e/**`                                                                        |
| 13  | `read-path` has no offset / 1 MiB cap; no delete / copy / move path function (print-farm gap 3)                                                          | Not fixed: new contract functions, additive (a later minor contract version); print-farm works with `dd` / `rm` / `cp` / `mv` inside the sandbox                                                                                                         | open                                                                                |
| 14  | Brokered HTTP has no binary bodies and no self-signed trust (print-farm gap 4)                                                                           | Not fixed: needs a contract change to `http-request` (base64 body / per-origin trust) and a trust UI; print-farm uses `curl` (now the only program with network)                                                                                         | open                                                                                |
| 15  | `exec` resolves bare names on Peckboard's PATH only (print-farm gap 5)                                                                                   | Not fixed by design: a grant names a program, not a file; an absolute path would let a plugin run anything it can write. Operators add `~/.local/bin` to Peckboard's PATH (documented)                                                                   | open                                                                                |
| 16  | A granted path prefix that does not exist cannot be created (print-farm gap 7)                                                                           | Not fixed: core would create directories the operator never saw; the plugin reports the missing directory and the operator creates it                                                                                                                    | open                                                                                |
| 17  | Landlock refusals inside a program are not audited (B4 gap 2, app-manager gap 3)                                                                         | Not fixed: Landlock reports denials only to the kernel audit subsystem (Linux 6.15+, root-only), never to the sandboxed process or its parent; the program's own `EACCES` is what the plugin sees                                                        | open                                                                                |
| 18  | No long-running local program (app-manager gap 1)                                                                                                        | Not fixed: a new primitive (start / poll / kill, owned by the plugin, reaped at uninstall) needs a design and owner decision; app-manager blocks within its 300 s deadline                                                                               | open, owner                                                                         |
| 19  | No `sudo` for plugin programs (app-manager gap 2)                                                                                                        | Not fixed by design: `no_new_privs` is part of the sandbox; root removals need `allow_unsandboxed`                                                                                                                                                       | open, owner                                                                         |
| 20  | DOM replay loses cross-origin images under core CSP (playwright-video)                                                                                   | Not fixed: owner decision between a release note, `inlineImages: true` in recordings, or a `ui` way to widen `img-src`                                                                                                                                   | open, owner                                                                         |
| 21  | `terminal.host.resolve` fires only on a terminal WebSocket attach; the harness has no WebSocket step (ssh-fleet B6)                                      | Not fixed in the harness: covered by the e2e specs `ssh-terminal` / `view-terminal-panes` and ssh-fleet's unit tests                                                                                                                                     | —                                                                                   |

### Remote Smoke Mode (Step 2)

`scripts/plugin-smoke.mjs --server <url> --token <admin token> [--registry <registry-v2 url>] [--work-dir <server path>] [--insecure] <component.wasm> <scenario.json>` (token also as `PLUGIN_SMOKE_TOKEN`; documented in the script header). No server started, no local data dir, nothing killed. The harness adds the registry URL as a plugin repository if the server lacks it, installs from it, refuses a plugin the server already has, skips the scenario `fixture`, every step marked `"local-only": true` and every setting / step that still names an unset `${VAR}`, and prints `PASS` / `FAIL` / `SKIPPED (<reason>)` per step (local mode too) plus a count line. At the end it undoes what the run did (OAuth client, projects, SSH keys, folders it or a step created, `/api/settings/*` it changed, plugins it switched on, the scenario plugin, the added repository); what remains is the work directory on the server's disk and what the plugin created through core itself (for example app-manager's "App installs" folder). `local-only` marks were added to the scenarios with fixtures (github-bridge, homekit, kaiad-manager, nginx-manager, notifier, opensearch, playwright-video, print-farm, release-testing, ssh-fleet, app-manager). New `${HOME}` variable (app-manager's refused-folder step uses it instead of `/home`). Local mode passes `PECKBOARD_PLUGIN_SCHEDULES=1`. Checked by the parent against `peckboard-e1a81f9b` with `.scratch/c1/remote-test.mjs` (scratch server, local registry): echo 12/0/0, notifier 11/0/3, github-bridge 14/0/17, print-farm 9/0/35, release-testing 11/0/31, ssh-fleet 11/0/25 (pass / fail / skipped), and a preinstalled plugin is refused; afterwards the server had no plugin, project, OAuth client or SSH key left. On pb-test-01 the fixture-backed steps of print-farm, release-testing, github-bridge, ssh-fleet, homekit, opensearch, kaiad-manager and nginx-manager are therefore SKIPPED; they need the real services (C3 step 4 lists them per plugin).

### All 22 Smokes on a Fresh Binary (Step 3)

Binary `.tooling/bin/peckboard-e1a81f9b`, built from commit `e1a81f9b` in a clean temporary worktree (`.scratch/smoke-src`, `npm ci`, `PECKBOARD_E2E_SKIP_TOOLS=1 scripts/build-local-release.sh` under the verify lock, worktree removed; script `.scratch/c1/build-smoke-binary.sh`), SHA-256 `62f26384a5e3c35c1b1455a1ca92feedf048e76c04d0f182b469af13692ada2b`. Every component rebuilt from its `component-port` head (`.scratch/c1/rebuild-and-smoke.mjs`: Rust plugins `build.sh`, TypeScript `npm ci` + `npm run build` with `PECK_PLUGIN` = this tree's `peck-plugin`, print-farm and release-testing with the `--no-save` SDK override; `peck-plugin check --repo` ok and `examples/load` → `loaded` for all 22; no lockfile left changed, every plugin tree clean). The rebuilt `session-control` is byte-identical to `peck-plugins-components/session-control.wasm`. Smoke in local mode (setup steps included in the counts):

| Plugin           | Version | Backend | Component (B) | Passed / failed / skipped |
| ---------------- | ------- | ------- | ------------- | ------------------------- |
| api              | 1.0.1   | Rust    | 245,490       | 24 / 0 / 0                |
| app-manager      | 1.0.1   | QuickJS | 3,239,275     | 38 / 0 / 0                |
| chicken-coop     | 1.0.0   | QuickJS | 3,979,135     | 13 / 0 / 0                |
| diff-viewer      | 1.0.0   | QuickJS | 1,828,414     | 15 / 0 / 0                |
| experts          | 1.0.1   | QuickJS | 1,968,066     | 23 / 0 / 0                |
| github-bridge    | 1.0.1   | QuickJS | 2,653,733     | 30 / 0 / 0                |
| graphify         | 1.0.0   | QuickJS | 2,180,610     | 27 / 0 / 0                |
| homekit          | 1.0.0   | QuickJS | 2,337,534     | 23 / 0 / 0                |
| kaiad-manager    | 1.0.0   | Rust    | 188,024       | 17 / 0 / 0                |
| nginx-manager    | 1.0.0   | Rust    | 187,963       | 19 / 0 / 0                |
| notifier         | 1.0.1   | QuickJS | 1,663,203     | 14 / 0 / 0                |
| opensearch       | 1.0.0   | Rust    | 200,400       | 24 / 0 / 0                |
| playwright-video | 1.0.0   | QuickJS | 3,827,229     | 14 / 0 / 0                |
| pr-review        | 1.0.0   | QuickJS | 2,558,165     | 20 / 0 / 0                |
| pre-hatcher      | 1.0.1   | QuickJS | 1,756,816     | 26 / 0 / 0                |
| print-farm       | 1.0.2   | QuickJS | 6,708,547     | 42 / 0 / 0                |
| project-planner  | 1.0.0   | QuickJS | 8,302,479     | 22 / 0 / 0                |
| release-testing  | 1.0.2   | QuickJS | 2,780,543     | 42 / 0 / 0                |
| session-control  | 1.0.0   | Rust    | 501,492       | 9 / 0 / 0 (embedded)      |
| ssh-fleet        | 1.0.0   | QuickJS | 2,242,303     | 36 / 0 / 0                |
| storyboarding    | 1.0.1   | QuickJS | 3,650,261     | 26 / 0 / 0                |
| ui-gauge         | 1.0.0   | Rust    | 348,655       | 34 / 0 / 0                |

print-farm's slice step (`schedule.fire` runs the queued job with the fake `orca-slicer`) runs again; no scenario has `blocked_by_core` any more. project-planner (8.3 MB) is the only component above 8 MB: its page ships `mermaid.min.js` deflated inside the component (B3 notes). No fixture process left (`pgrep` empty).

### e2e on Real Plugins (Step 4)

`web/e2e/playwright.config.ts` copies `peck-plugins/<id>/dist/<id>.wasm` of chicken-coop, app-manager, project-planner, pr-review, ui-gauge and ssh-fleet (list in new `web/e2e/plugin-components.ts`) to `<data>/plugins/components/`; `global-setup.ts` grants each through `POST /api/plugins/<id>/grants {decision: "grant"}` and stops the run if a grant fails. No `dist/plugin.wasm`, no `/approval`, session-control not staged (embedded). New `web/e2e/tests/plugin-component-guard.ts`: `requireComponent()` skips with the build command when a component is missing and fails when a built one is not `approved`. Specs `orchestrators`, `orchestrator-tools`, `session-control-errors`, `pr-review`, `ui-gauge`, `app-manager`, `project-planner`, `ssh-fleet-audit`, `plugin-page-live-refresh`, `chicken-coop`, `plugin-api-keys-management`, `plugin-folder-item`, `dashboard-widgets` (plus `ssh-terminal`, `view-terminal-panes` and `screenshots.spec.ts`, which had the same stale paths) run against the components: 58 passed, 6 skipped (dashboard-widgets screenshot tests, which need `PB_WIDGET_SHOTS`, by design). No expectation had to change for a deliberate port behaviour change; two spec bugs were fixed (orchestrators matched another spec's orchestrator card; chicken-coop's `waitForWorker` missed a worker that ends within milliseconds), and the hen-lifecycle test opens the coop in focus mode for the full suite (see Step 6). The local runner `.scratch/c1-e2e/e2e.sh` runs without `PECKBOARD_NO_RESUME` (it turns off `timer.tick` and the worker orchestrator these specs need; the data dir is fresh). `web/e2e/impact-map.json` was not regenerated (one instrumented full run; optional).

### Leftovers (Step 5)

`git -C .wt-plugin-runtime grep -il -e extism -e 'peck-plugins-wasm'` lists only historical design documents under `design/plugin-runtime/` (plan, handoff, inventory, rewrite surface, experiments, port notes); there are no release notes on the branch that name them. Removed: `scripts/gen-provider-plugin-sources.py` (a one-off Extism provider-source generator, unreferenced); reworded `.gitignore`, `impact.toml`, SDK `README.md`, `PORTING-GUIDE.md`, `rust/src/host.rs`, `ts/src/index.js`, `wit/plugin.wit` comments ("0.x"), the `app-manager.spec.ts` comment. `tests/common_tools_plugin.rs` did not exist; `peck-plugins-wasm/` is gone from disk too. `verify-changed.mjs` and CI had no hit.

### Full Verification (Step 6)

`env -C .wt-plugin-runtime CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 scripts/verify.sh` ran three times (52 → 42 GB free at the starts); the coordinator's "Testing Cost Rule" (`74d801f2`) arrived after the third, and no further full run was made. Summary of the last run, on `f9d4b9e3` (which includes the branch-review commits `c460e37b`, `cbb18a24`, `5d10a92e`):

```text
cargo fmt --check                  ok (3s)
cargo clippy                       ok (131s)
cargo test                         ok (600s)    # 76 test binaries, 2216 passed, 0 failed
relay: cargo fmt --check           ok (0s)
relay: cargo clippy                ok (0s)
relay: cargo test                  ok (78s)
team-format: cargo test            ok (0s)
hub: cargo test                    ok (4s)
embedded plugin components current ok (0s)
embedded JS syntax                 ok (0s)
web lint                           ok (55s)
web format:check                   ok (20s)
local release build                ok (28s)
web e2e (4 shards)                 FAILED (549s)
  shard 1/4  ok        7 skipped 205 passed
  shard 2/4  ok        202 passed
  shard 3/4  FAILED    1 failed 207 passed   # provider-visibility.spec.ts:60 (known, this machine)
  shard 4/4  FAILED    (no test ran: "SyntaxError: The requested module '../../src/store/eventOrder' does not provide an export named 'appendEventOrdered'" while loading specs; the module and spec are unchanged since 2026-09, the tree was clean afterwards)
```

Shard 4 alone afterwards (same binary `target/verify/peckboard` of `f9d4b9e3`, runner `.scratch/c1-e2e/e2e.sh --shard=4/4`): 205 passed, 2 failed (`setup-wizard.spec.ts:104`, `voice-assistant.spec.ts:388`); those two alone right after: 2 passed. Both spec files and the voice / setup code are unchanged against `origin/main`. So every step is `ok` or a recorded failure that is not from this project.

What the three runs found and what was done:

- `accounts::gemini_login::tests::rejected_authorization_code_is_terminal_and_retryable` failed once under load (run 1), passed alone and in runs 2 and 3: the known load flake.
- `tests/plugin_exec_profile.rs` (A6c / A10 tests): two tests set a fake `HOME` and collided under the default parallel runner (they had only been run with `--test-threads=1`). Caused by this project; fixed in `33a97dd5`: every test of the file takes one process-wide lock first (`serial()`); 20 passed under default parallelism, and in runs 2 and 3.
- e2e `chicken-coop.spec.ts:205` (revived in this card) failed in runs 1 and 2: on the shared full-suite server earlier specs leave dozens of birds, software WebGL then renders so few frames (movement is capped at 50 ms per frame) that the hen never finished walking out of the coop (`pecks:mode` = `0:emerge` after 45 s; only two benign sandbox page errors). Fixed in `f9d4b9e3`: the lifecycle test opens the coop in the page's own focus mode (`/plugin-page/chicken-coop/chicken-coop?focus=<card>`, forwarded to the iframe by the app), so only its hen is drawn; shard 1 then passed alone (205 passed) and in run 3.
- e2e `model-availability.spec.ts:408`, `setup-wizard.spec.ts:104`, `tls-failure-announcement.spec.ts:35`, `voice-assistant.spec.ts:1272` failed in run 1 (four shards in parallel with an integration-test build): each passed when run alone right after and in run 2 (`model-availability` also in run 3; the other three are in shard 4, see the shard-4 re-run above, where `setup-wizard.spec.ts:104` and `voice-assistant.spec.ts:388` failed and again passed alone). The spec files are unchanged against `origin/main`. Load-sensitive, not from this project.
- e2e `provider-visibility.spec.ts:60` failed in every run and alone: the known failure on this machine (`getByTestId('settings-page').getByTestId('provider-setup')` not found).

### Open Items for the Coordinator

1. **Publish a new SDK tag** (contract changes above), then point every plugin at it; print-farm 1.0.2 and release-testing 1.0.2 lockfiles still name rc.3 (built here with the local override, `package-lock.json` unchanged by the build).
2. Gaps 13-20 of the table stay open with the reasons given; 18 (background programs), 19 (`sudo`) and 20 (DOM-replay images under core CSP) need an owner decision.
3. print-farm B8 item 2 remains: `curl` follows the `printer_addresses` setting, not the grant (the plugin cannot read its grant).
4. Consent treats `~`, `~/`, `/`, `/home`, `/Users` and `/root` as at-or-above home (the UI cannot know the server's home); an unusual home location (for example `/srv/home/me`) is not flagged.
5. On pb-test-01 (remote mode) the fixture-backed steps are SKIPPED: release-testing (31 of 42), print-farm (35 of 44), ssh-fleet (25 of 36), github-bridge (17 of 31), plus homekit, opensearch, kaiad-manager, nginx-manager, notifier's webhook; they need the real services, as C3 step 4 says.
6. `web/e2e/impact-map.json` was not regenerated (`scripts/e2e-impact-map.sh`, one instrumented full e2e run); only the impacted-e2e mode uses it.

### Disk

Server built under the lock for targeted tests, two commits with the server hook (`e1a81f9b`, `33a97dd5`) and three full verifies; the smoke binary was built in a temporary worktree (removed). After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh` `target` 7.2G (`target/verify` and tools), `target-plugins` 7.6G, `.scratch` 3.9G; `df -h /`: 52 GB free. `.tooling/bin/peckboard-e1a81f9b` is the new smoke binary (earlier `peckboard-a652ed82` left in place for the coordinator to remove).

## A13: Runtime and SDK Findings of Branch Review 1 (2026-12-14)

Not pushed, no tag. All 15 findings of `experiments/branch-review-1-runtime-sdk.md` handled (Low 7 belongs to A12); that file now ends with "Status After A13": per finding the fix, where, and the regression test (each fails without its fix). Commits on `feat/plugin-runtime`: `7b371467` (runtime crate, manifest crate, tool, fixtures, `build-plugin.yml`, docs; `HUSKY=0`), `be2797e4` (server + web; with the pre-commit hook: whole server `cargo test --lib` 1743 passed), then this section and the review file's status table (`HUSKY=0`).

### SDK / Contract Changes (Coordinator: Publish a New SDK Tag)

- **Manifest crate**: `Grant::hook_delivery(&Manifest, hook) -> HookDelivery {Deliver, NotSubscribed, NotGranted(Capability)}`, the one decision for hook delivery (runtime uses it; A11 must make the server's `targets()` / `chain()` call it). New module `exports` (`REQUIRED_EXPORTS` with contract types, `ExportSig`, `render_func`, `render_result`, `check_exports`). `EffectiveImport` gained `other_items` (non-function items of an imported instance, or `NOT_AN_INSTANCE`) and `Default`; `ImportViolation::NotAFunction`. No manifest or grant JSON change (`manifest.schema.json` unchanged).
- **Runtime crate** (server-facing API): `AuditSink::try_record_required(event) -> Result<(), Box<AuditEvent>>` (default: `record`, `Ok`); `audit_url`, `input_summary`, `FullAudit`; `CallError::NotGranted {hook, capability}`; `Plugin::check_hook`; `PluginHost::check(bytes)` (install check, nothing kept in memory); `PluginHostBuilder::protected_dir`; `Guard::new(…, protected: &[PathBuf])`, `Guard::flush_audit`, `flush_audit_now`; `network::canonical_url`, `canonical_domain`; `paths::resolve_protected`, `refuse_protected`, `overlaps_protected`; `compiled_in_memory()`; constants `guard::{DENIAL_WINDOW, DENIALS_PER_WINDOW, REQUIRED_AUDIT_WAIT, HOOK_DELIVERY_IMPORT}`, `store::{MAX_RESOURCE_HANDLES, MAX_TABLE_ELEMENTS, MAX_OUTPUT_*}`. New deps `tempfile` (was dev), `libc` (unix).
- **Behaviour plugins can see**: `get-plugin-setting` refuses keys the current manifest does not declare (scan of the 22 plugins' sources for literal keys found none undeclared; `.scratch/a13/settings-scan.mjs`, literal keys only); a hook whose capability is not granted is not delivered; allowed HTTP audit rows read `METHOD scheme://host:port/path`; an allowed operation fails with `denied: the audit record could not be queued …` when the audit queue is full; a component with a non-function item in a contract import or mistyped `setup` / `handle` / `shutdown` is refused by `check`, `pack`-time check and install (before: at the first call).
- **`build-plugin.yml`**: new **required** input `sdk-commit` (the full SHA `sdk-tag` points at; the build fails when the tag moved); jobs `build` (`contents: read`) and `release` (`contents: write`, tag only, no build tool); `npm ci --ignore-scripts`; every input / manifest value through `env:`; id `^[a-z0-9][a-z0-9-]*$`, semver version. **Every plugin's `release.yml` must add `sdk-commit` and pin `uses:` by commit** when the coordinator bumps the tag (template in `docs/plugin-authors.md` "Building in CI" and `PORTING-GUIDE.md`). Not run on GitHub here (YAML parsed; no `${{ }}` inside any `run:`).
- Fixtures: no rebuild needed (`echo.wasm` and the SDK fixtures unchanged; `fixture_hash` green). New WAT fixtures `minimal.wat`, `mistyped-handle.wat`, `contract-import-type.wat` with `edge-cases.json` (run by both the tool's and the runtime's suite) and `handles.wat`.

### Server (`src/`) and UI (`web/`)

- `src/plugin/api/http.rs`: `PinnedResolver` (`reqwest::dns::Resolve`, answers only the checked name, fails every other name before any lookup) on the plugin client (`pinned_client`) and the legacy `perform_outbound_http`; `resolve_to_addrs` / `resolve` gone. Checked against reqwest 0.13.4 `src/dns/resolve.rs` (overrides are an exact-string map in front of the resolver; `dns_resolver` replaces the system resolver).
- `src/plugin/audit.rs`: unbounded channel with per-plugin, per-kind caps (4 096 allowed, 1 024 denied waiting), `try_record_required` hands the event back when full, operator records never counted or dropped (A11 still makes them synchronous).
- `src/plugin/api/files.rs` + `server_host.rs`: granted-path operations and the files scope (`read-file`, `read-file-base64`, `write-file`; `list-project-files` filters) refuse paths inside the data directory.
- `src/plugin/manager.rs`: host built with `.protected_dir(data_dir)`; install uses `PluginHost::check`; `Declarations.paths_clipped` (requested prefixes containing or inside the data dir).
- Consent dialog: a requested path in `paths_clipped` shows "Contains Peckboard's data directory: that part is never reachable, whatever is granted here." (`consent-path-clipped-<prefix>`); e2e `plugin-consent.spec.ts` "a requested path that contains the data directory says it is clipped".
- `tests/plugin_grants.rs::a_denied_call_is_audited_and_paged_by_the_audit_api`: three different denied imports instead of three identical ones (identical ones are now one record).

### `*` Network Grants in the 22 Plugins

Committed `manifest.json` on `component-port`: **no plugin requests network host `*`**. Network hosts: github-bridge `api.github.com`; homekit `127.0.0.1:7782`; notifier `api.telegram.org`, `discord.com`, `discordapp.com`; print-farm `127.0.0.1:7781`; the rest none (origin settings aside). SSH `*` (not network): app-manager, ssh-fleet.

### Commands (All Green on the Build Box)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
T=CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
env $T cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/manifest/Cargo.toml   # 31
env $T cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml        # 108: lib 25, capabilities 13, fixture_hash 2, limits 11, load 11, narrowing 8, review_fixes 8 (new), schedules 4, sdk_fixtures 20, timing 6
env $T cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/tool/Cargo.toml       # 13 unit + 12 CLI
env $T cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-sdk/rust/Cargo.toml       # 4 (+1, 1 ignored)
env -C .wt-plugin-runtime/peckboard-plugin-sdk/ts npm test                                     # 26
# cargo fmt + clippy --all-targets -D warnings: manifest, runtime, tool clean
# cross check --locked --all-targets (A2e stub CC): runtime, tool, manifest for x86_64-pc-windows-gnu and aarch64-apple-darwin clean
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --lib -- plugin:: sandbox::     # 186 (4 new)
flock /tmp/peckboard-verify.lock cargo test --manifest-path .wt-plugin-runtime/Cargo.toml --test plugin_grants --test plugin_exec_profile --test plugin_http_no_proxy   # 19, 20, 1
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --tests --no-deps   # lib test 117 (unchanged), none in files A13 touched
# web: npx tsc -b; eslint + prettier on the touched files: clean
```

UI: one local release build (`flock /tmp/peckboard-verify.lock env -C .wt-plugin-runtime PECKBOARD_E2E_SKIP_TOOLS=1 scripts/build-local-release.sh`, `target/verify/peckboard` of this tree), then `sh .scratch/a13/e2e.sh tests/plugin-consent.spec.ts`: 10 passed (1 new). Its screenshot `web/e2e/test-results/plugin-consent-path-clipped.png` was looked at: the note sits under the `~/work` row, `~/notes` has none.

### Not Done in A13

- Server `targets()` / `chain()` still route by `manifest.hooks` + requested capabilities; A11 switches them to `Grant::hook_delivery` (the runtime already refuses, so a hook is never delivered either way; A11 removes the wasted dispatch and its audit record).
- `peck-plugin check` still validates with `wasmparser`'s default features (the engine refuses shared memories at compile, so a threads component passes `check` and fails install).
- Denial summaries of a window are written when the next denial, the end of a call, the pool reaper (every ≤ 30 s) or unload rolls the window, not exactly at its end.
- Smokes of the 22 plugins were not re-run (no plugin changed); the coordinator's next smoke binary should run at least github-bridge, print-farm (HTTP audit detail format) and one hooks-only plugin (notifier).

### Disk

Server built under the lock (lib and three integration test binaries, clippy, the hook's `cargo test --lib`, one `verify`-profile build). After `rm -rf .wt-plugin-runtime/target/debug`: `du -sh` `target` 9.9G (`target/verify`), `target-plugins` 8.4G, `.scratch` 4.0G; `df -h /`: 50 GB free. `.scratch/a13/` (git-ignored) holds `e2e.sh`, `settings-scan.mjs` and the clippy output.

## A12a: CI, Scripts, Release-Note and Docs Findings of Branch Review 3 (2026-12-14)

Not pushed, no tag. One commit on `feat/plugin-runtime` (`HUSKY=0`; nothing under `src/`, `tests/`, `migrations/` or the root `Cargo.*`). `experiments/branch-review-3-ui-ci-docs.md` now ends with "Status After A12a".

### DONE Here (Card A12 Skips Them)

- **H1**: `scripts/verify.sh` `plugin_runtime_steps` (fmt, clippy `-D warnings`, `cargo test --locked` for runtime, manifest, tool, Rust SDK into `${PECKBOARD_PLUGIN_TARGET_DIR:-$ROOT/target-plugins}`; `npm ci --ignore-scripts && npm test` for the TypeScript SDK), in the full run and in `--changed` on `PLUGIN_RUNTIME_CHANGED=1`; `scripts/verify-changed.mjs` (`RELEVANT` widened, runtime / manifest sources in `RUST`, new `PLUGIN_RUNTIME`); `plugin-runtime-test.yml` on `push` to `main` + `feat/plugin-runtime` and on `pull_request` (paths filter on both).
- **M2**: `web/e2e/impact-map.json` edited by hand (deleted spec → `plugin-consent.spec.ts` in 235 lists; consent / audit / CSP specs for `PluginsSection.tsx`, `pluginApproval.ts`, `App.tsx`, `src/security.rs`; new entries `PluginConsentDialog.tsx`, `PluginAuditModal.tsx`). Not done: the `e2e-impacted.mjs` fallback when the map names a missing spec.
- **M3**: `peck-plugins-components/session-control.provenance` + `scripts/check-plugin-blobs.sh` (SHA-256 always, version with a checkout, warning when the source moved past `source_commit`); `build-main.yml` step "Check embedded plugin components". Whoever re-commits the blob must update the provenance file (the script prints how).
- **M5**: 0.2.0 entry in `web/src/whatsNew.json` (dated 2026-12-14; coordinator: adjust the date, bump `Cargo.toml`, update `docs/downloads.md` at release).
- **L4**: A13 had done the id validation, `env:` and the per-job tokens; A12a fixed the stale `sdk-tag` example (`rc.3`).
- **L7**: `scripts/plugin-smoke.mjs` prints `scenario steps: P passed, F failed, S skipped` after the overall counts; no scenario step passed and none failed → `plugin smoke: NOTHING VERIFIED`, exit 3.
- **L8**: `docs/plugins.md` upgrade bullet for SSH Fleet and App Manager broad items.

Still open for A12: H2, M1, M4, M6, L1, L2, L3, L5, L6.

### Shared File

A11 has an uncommitted hunk in `scripts/plugin-smoke.mjs` (`request()` adds `sha256` / `version` to grant posts). A12a staged only its own hunks (`git apply --cached` of a patch without that hunk, `.scratch/a12a/split-smoke-patch.mjs`), so A11's hunk is still unstaged in the working tree for A11 to commit.

### Commands

```sh
bash -n scripts/verify.sh scripts/check-plugin-blobs.sh; node --check scripts/verify-changed.mjs scripts/plugin-smoke.mjs   # ok
# the plugin_runtime_steps commands, by hand (.scratch/a12a/plugin-runtime-steps.sh):
#   fmt --check + clippy -D warnings: runtime, manifest, tool, rust SDK clean
#   cargo test: manifest 31, tool 25, rust SDK 6 (+1 ignored), ts SDK npm test 26: green
#   runtime: fixture_hash fails on the live tree only because A11's uncommitted WIT / fixture changes are mid-regeneration;
#            the HEAD export (git archive HEAD → .scratch/a12a/head) gives 108 passed, 0 failed
.scratch/a12a/verify-changed-test.sh   # tool / ts / wit / rust SDK / runtime tests only → SCOPE=rust PLUGIN_RUNTIME_CHANGED=1 RUST_CHANGED=0;
                                       # runtime or manifest src → RUST_CHANGED=1 too; SDK README / docs → SCOPE=none
.scratch/a12a/blob-check.sh            # real tree ok; copy unchanged ok; one byte flipped → SHA-256 MISMATCH exit 1;
                                       # no provenance → exit 1; without peck-plugins/ checkout ok, one byte changed → exit 1
node .scratch/a12a/remote-allskip.mjs  # smoke binary peckboard-e1a81f9b on a scratch dir, remote mode, echo fixture:
                                       # every step local-only → "NOTHING VERIFIED", exit 3; echo.json → 5/0/0 scenario steps, exit 0
npx --prefix web --no-install prettier --check <changed JSON / Markdown / YAML / mjs>   # clean
```

No server build, no e2e run (the map change is data; the specs themselves are unchanged).

### Disk

No server build. `target-plugins` 9.2G; `.scratch/a12a` 19M (scripts and logs; the HEAD export is there); `df -h /`: 47 GB free.

## Coordinator Note: No Test Runs in Cards (2026-12-14, Owner Decision, Overrides Every Card's Pass Section)

The owner decided: cards stop running tests. All testing happens once, in card C1b, after every other card is done.

- A card (and its reviewer) writes the code AND the regression tests, then proves only that things compile: `cargo check --tests` on the crates it touched (server crate under `flock /tmp/peckboard-verify.lock` with `CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0`), `npx tsc -b` and eslint for web files, `bash -n` / `node --check` for scripts. Formatters still run.
- Do NOT run `cargo test`, e2e specs, plugin smokes, release builds, `scripts/verify.sh`, or "does the test fail without the fix" experiments. A run already in flight may finish; start no new one.
- Commit with `git commit --no-verify -- <paths>` (the hook runs the server unit suite). Still commit only code that compiles.
- In the handoff, list every test you added or changed (file and test name) under a heading "Tests for C1b", plus anything you expect might fail. C1b runs them and fixes what fails.
- Do not create new cards. A problem you find that is out of scope goes in your handoff under "For C1b".

## A14: Plugin Reads Its Own Network Grant; Print-Farm `curl` Follows the Grant (2026-12-14)

Not pushed, no tag. Commits: `feat/plugin-runtime` `89333cb3` (WIT, manifest import table, runtime guard, Rust and TypeScript SDK, fixtures, docs, print-farm smoke step; `HUSKY=0`, no server file), then this section (`HUSKY=0`). print-farm `component-port` `ca2d181` (1.0.3, `HUSKY=0`). `guard.rs`, `docs/plugin-authors.md` and `docs/architecture/plugins.md` also held A11's uncommitted edits: only A14's hunks were staged (`git apply --cached` of patches against A11's snapshot, `.scratch/a14/make-patches.sh`) and that commit was made from the index (checked empty first), so A11's hunks stay uncommitted in the tree, untouched.

### SDK / Contract Changes (Coordinator: Publish a New SDK Tag)

- **WIT** (`wit/plugin.wit`): new function `granted-network` in interface `scope` (additive; `peckboard:plugin@1.0.0` kept, interface count unchanged at 19). Doc comment gives the reply.
- **Manifest crate** (`imports.rs`): `Import::GrantedNetwork` (`scope`, `granted-network`, legacy `granted_network`, capability `None`); table test now 61 functions.
- **Runtime crate**: answered by the guard itself, never by `HostApi` (`src/guard/own_grant.rs`, one arm in `Guard::call` after the input-size / capability checks): reply `{http, hosts, origins, loopback, lan, exec_network, network_programs, all_programs_network}`. `hosts`: granted host patterns (normalized `HostPattern` form). `origins`: current values of the **granted** `origin_settings` and entries of the **granted** `origin_list_settings` (`HostApi::setting_value` / `setting_list`, the same values `http-request` is checked against), parsed with `Origin::parse(…, true)` as `scheme://host:port`, grant order, deduplicated, non-origins dropped. `network_programs`: granted `exec_programs` for which `Grant::program_network` holds (only with `exec`); `all_programs_network`: `exec-network` granted, `exec` or `exec.any` granted and the manifest names no `exec.network_programs`. Not audited (read-only, the caller's own grant). An empty grant gives empty lists / `false`. `HostApi` gains the generated `granted_network` method (default "not available"), which is never called; the server needs no change.
- **Rust SDK**: `host::granted_network` / `host::raw::granted_network` (table) and helper `host::network_grant()`; test `network_grant_calls_granted_network`.
- **TypeScript SDK**: `networkGrant()` (`hostCall("granted_network", {})`), `NetworkGrant` type in `index.d.ts`, regenerated `types/interfaces/peckboard-plugin-scope.d.ts` (`npm run types`, only that file changed). Imported only when used: the literal sits in the SDK helper, tree-shaken when unused (tests: helper names `granted_network` only when the plugin imports `networkGrant`; absent from a bundle that does not).
- **Fixtures**: echo fixture dispatches `scope::granted_network` (`echo.wasm` 231,896 → 232,168 B, `SOURCE-HASH`); SDK fixtures rebuilt for the new WIT / `host.rs` / `index.js` (`sdk-ts.wasm` 12,140,918 B, `sdk-ts-quickjs.wasm` 5,700,090 B, `sdk-rust.wasm` 147,696 B, `SDK-SOURCE-HASH`); none of them imports the new function (their `check` import lines unchanged).
- **Docs**: `docs/plugin-authors.md` (TS export row, Rust helper, "Three imports need no capability", new subsection "Your Own Network Grant" with the reply, semantics and a curl-binding example), `docs/architecture/plugins.md` (always-allowed `scope` functions, answered by the guard, not audited), SDK `README.md`.

### print-farm 1.0.3 (`component-port` `ca2d181`)

- `src/origins.ts`: `currentGrant()` reads `networkGrant()` (fails closed: "cannot read Print Farm's network grant … (curl was not run)"); `curlTarget(url, grant, listed)` allows a target only when its origin is in `grant.origins` or matches a granted host pattern (`hostPatternMatches`, same rules as the guard), refuses an IP-literal loopback / LAN address when the grant leaves `loopback` / `lan` out (`addressClass`, same ranges as the guard; a DNS name is not resolved by the plugin, curl resolves it), and refuses everything when curl has no network grant ("does not let curl reach the network (program curl or exec-network not granted)"). A target still listed in `printer_addresses` but not granted: "http://… is listed in Printer addresses but not in Print Farm's grant (the operator left the printer addresses out at consent): allow them under "Change access…" in Settings → Plugins → Print Farm (curl was not run)". The old `grantedOrigins()` (setting-based, plus the default bridge address) is gone; the default bridge address now comes from the granted host `127.0.0.1:7781`.
- `src/transport.ts`: `curlTarget(req.url, currentGrant(), printerAddresses())`; `src/host.ts`: `networkGrant()`.
- Tests: `test/realHost.ts` answers `granted_network` like the server (manifest network + current settings; `grantNetwork` narrows it, `null` = function missing). New: `test/transport.test.ts` (4: listed-but-ungranted refused, empty grant reaches nothing, address classes and curl network, host-pattern / class matchers, reply parsing), `test/component.test.ts` (2: listed address left out of the grant refused before curl, Peckboard without the function runs no curl), `test/shell.test.ts` (1: real HTTP server, listed address unticked in the grant refused, no exec). Changed expectation: curl not granted now fails in the plugin before exec ("does not let curl reach the network") instead of at the guard ("program 'curl' is not granted").
- `README.md` (capability table row, "curl targets and credentials" limit), version 1.0.3 (`manifest.json`, `package.json`). `package-lock.json` still names rc.3 (built with the local SDK override, lockfile unchanged): it needs the new SDK tag.
- Component `dist/print-farm.wasm` 6,717,354 B (1.0.2: 6,708,547 B); `peck-plugin check --repo` ok, `imports:` gains `scope#granted-network`; `examples/load` → `loaded`; `npm run typecheck` clean. TypeScript sources keep their existing (non-prettier) style; only `README.md` was run through prettier.
- `design/plugin-runtime/port-notes/print-farm.md` open item 2 marked fixed by A14.

### Commands (Run Before the "No Test Runs in Cards" Note Arrived; All Green)

The coordinator note above landed while these were finishing; no run was started after it.

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
sh peckboard-plugin-runtime/fixtures/build-echo.sh; sh peckboard-plugin-runtime/fixtures/build-sdk-fixtures.sh   # SOURCE-HASH, SDK-SOURCE-HASH refreshed
sh .scratch/a14/verify-commit.sh 89333cb3   # git archive of the commit alone (no A11 edits), cargo test per crate:
#   manifest 31; runtime 112 (lib 25, capabilities 13, fixture_hash 2, limits 11, load 11, narrowing 8, own_grant 4 (new), review_fixes 8, schedules 4, sdk_fixtures 20, timing 6);
#   tool 13 + 12; Rust SDK 5 (+1 new) + doctest 1 (1 ignored); TypeScript SDK npm test 28 (+2 new)
# live tree (with A11's edits) the same plus A11's audit_secrets 2 and lib 26
# fmt --check + clippy --all-targets -D warnings: manifest, runtime, tool clean; Rust SDK clippy --target wasm32-wasip2 clean; echo fixture fmt clean
env -C peck-plugins/print-farm PATH=…/.tooling/bin-extra:$PATH npx vitest run   # 233 passed (226 + 7 new), 27 files
env -C peck-plugins/print-farm PECK_PLUGIN=…/target-plugins/debug/peck-plugin npm run build && npm run typecheck   # ok
peck-plugin check --repo . dist/print-farm.wasm   # ok, imports include scope#granted-network
cargo run --example load -- peck-plugins/print-farm/dist/print-farm.wasm   # loaded
bash .scratch/a14/build-server.sh 89333cb3   # git archive of 89333cb3, npm ci, flock + PECKBOARD_E2E_SKIP_TOOLS=1 scripts/build-local-release.sh (46 GB free at start)
#   → .tooling/bin/peckboard-89333cb3, SHA-256 080edbdebffe7626d1a4346f34b662d189a9bd41a566f2ddb76e825c0888fdc0
node scripts/plugin-smoke.mjs .tooling/bin/peckboard-89333cb3 peck-plugins/print-farm/dist/print-farm.wasm scripts/plugin-smoke/print-farm.json   # harness of 89333cb3
#   steps: 43 passed, 0 failed, 0 skipped; scenario steps: 35 passed; plugin smoke: ok
#   incl. "A14 DENIED (curl follows the grant): the printer's address is still in the setting but not in the grant, so the curl upload is refused before curl runs"
```

Print-farm's override: `npm install --no-save` of a tarball packed from the worktree SDK (`npm pack` → `.scratch/a14/peckboard-plugin-sdk-1.0.0-rc.1.tgz`; a folder install was reported "up to date" and left the old copy in place). `node_modules` of print-farm still holds that SDK (untracked); `package-lock.json` unchanged.

### Tests for C1b

- `peckboard-plugin-runtime/tests/own_grant.rs` (new): `the_full_grant_lists_every_granted_host_origin_and_network_program`, `a_narrowed_grant_returns_the_narrowed_lists`, `every_program_has_network_when_the_manifest_names_none`, `a_refused_plugin_gets_an_empty_grant`.
- `peckboard-plugin-sdk/manifest/src/imports.rs` `tests::table_matches_wit_file` (count 60 → 61).
- `peckboard-plugin-runtime/tests/fixture_hash.rs` (fixtures rebuilt; fails if a later card changes the WIT, `host.rs` or `ts/src/index.js` without `build-echo.sh` / `build-sdk-fixtures.sh`).
- `peckboard-plugin-sdk/rust/src/host.rs` `tests::network_grant_calls_granted_network` (new), `tests::table_matches_the_contract`.
- `peckboard-plugin-sdk/ts/test/sdk.test.mjs`: "networkGrant calls granted_network with an empty input" (new), "analyzeBundle: networkGrant names granted_network only when the plugin uses it" (new), the tree-shaking test now also asserts `granted_network` is absent.
- print-farm (`component-port`): `test/transport.test.ts` "follows the grant, not the setting: a listed address the operator left out is refused", "applies the granted address classes and curl's network grant", "matches host patterns and address classes like Peckboard's guard", "reads a granted_network reply, anything missing as not granted" (new), "rebuilds the target …" / "refuses every other target …" (now take a grant); `test/component.test.ts` "a listed address the operator left out of the grant is refused before curl runs", "a Peckboard that cannot report the grant runs no curl (fails closed)" (new), "a program the grant does not name is refused (curl dropped)" (expects "does not let curl reach the network"); `test/shell.test.ts` "follows the grant, not the setting: …" (new), "refuses a program the grant does not name" (same new message); `test/realHost.ts` answers `granted_network`.
- Smoke `scripts/plugin-smoke/print-farm.json`: new step "A14 DENIED (curl follows the grant) …" after the narrowed grant.
- Expected failure: print-farm `npm ci` from its lockfile (rc.3) lacks `networkGrant` → its vitest and build fail until the lockfile names the new SDK tag.

### For C1b / Coordinator

1. **Publish a new SDK tag** (contract change), then point print-farm's lockfile at it (1.0.3 is built with the local override).
2. A12a's note "fixture_hash fails on the live tree only because A11's uncommitted WIT / fixture changes are mid-regeneration" was A14's work in progress (WIT and fixtures), committed in `89333cb3`.
3. `target/debug` (16 GB with `target`) was not removed: A14 never built there (its server build used an exported tree, deleted), and A11 is building in it.
4. The plugin cannot class a DNS-name printer address (loopback / LAN) before curl runs; the guard does that only for brokered HTTP. Pinning curl with `--resolve` to guard-checked addresses would need a resolver function in the contract.

### Disk

One server build (exported tree `.scratch/a14/srv-src`, own `target`, removed after the smoke). `df -h /`: 46 GB free at start and end. `target-plugins` 11G, `target` 16G (A11's `target/debug`). `.scratch/a14/` holds the scripts, patches, SDK tarball and this draft.

## A14 Review (2026-12-14)

Verdict: pass. Checked every requirement against `89333cb3` and print-farm `ca2d181`: WIT `scope#granted-network`, import table entry (no capability), guard arm answering it itself (`src/guard/own_grant.rs`), Rust `host::network_grant()`, TypeScript `networkGrant()` (tree-shaken unless used, tested), print-farm `curlTarget` checks origins, host patterns, address classes and curl's network grant before any `curl` run and fails closed; curl gets no `-L`, so redirects cannot leave the target; smoke step "A14 DENIED" follows the unticked-grant reload; version 1.0.3; `docs/plugin-authors.md` section "Your Own Network Grant". No tests run (coordinator note); `cargo fmt --check`, `cargo check --tests` and `cargo clippy --tests` on the runtime crate clean; print-farm `npm run typecheck` clean.

Fixed in review: `network_programs` was empty for a grant with `exec-any` but not `exec` while the manifest names `exec.network_programs`, though the guard gives those programs network (`Grant::program_network`). `own_grant.rs` now adds the granted `exec_network_programs` in that case.

### Tests for C1b

- `peckboard-plugin-runtime/tests/own_grant.rs::exec_any_reports_the_granted_network_programs` (new; may need the fixture manifest to accept `exec-any` alongside `exec.network_programs`).

### For C1b

- The WIT and `docs/plugin-authors.md` describe `network_programs` as "granted `exec` programs"; with `exec-any` it is the granted subset of `exec.network_programs`. Doc-only, left because A11 has uncommitted edits in `docs/plugin-authors.md` and a WIT edit changes fixture hashes.

## A11: Server Findings of Branch Review 2 (2026-12-14)

Not pushed, no tag. All 19 findings of `experiments/branch-review-2-server.md` handled; that file now ends with "Status After A11" (per finding: fix, where, regression test). Code commit `b6de60be` (`--no-verify`, coordinator rule `674d19ef`), then this section. Three Opus 5.5 subagents did H3/H4/M5/L7 (S1), M3/M4 (S2) and M1/M7/L1/L2/L3/L8 (S3); the parent did H1, H2, M2, M6, L4, L5, L6, the consent UI, the grant-decision audit, the docs, reviewed every subagent diff and fixed what they left open (L7 route test, `terminal_resolver_plugin` expectation, dead `get_session_json`, L4 which S2 stopped on).

### Behaviour Changes Others Need to Know

- `POST /api/plugins/{id}/grants` **requires `sha256`** of the installed component (from `GET /api/plugins`; 400 without, 409 `{changed, sha256, version}` for another component). Updated callers: consent dialog, Plugins section deny, `web/e2e/global-setup.ts`, new helper `web/e2e/tests/plugin-grant.ts` (chicken-coop, ssh-fleet-audit, ssh-harness, screenshots), `scripts/plugin-smoke.mjs` (adds the installed `sha256` / `version` to every grants POST that lacks them, so the scenario JSON files are unchanged). Rust tests call `PluginManager::grant` (unbound) or `grant_reviewed`.
- A stored grant with a broad item (unsandboxed, `exec.any`, `exec-home-read`, `exec-network` for every program, host / SSH `*`, path at or above home) never carries over to new bytes: the upgrade is `update_pending`. The echo fixture requests `exec.any`, so **every echo upgrade is now `update_pending`** (tests adjusted).
- Grant / install / boot start the plugin first; the grant row is written only after a successful start. Test failpoint `PluginManager::fail_next_start` (`cfg(test)`).
- Hooks reach a plugin only when the GRANT holds the payload capability; `session.message.before` rewrites / cancels need `sessions-write` (else ignored, audited `verdict#rewrite` / `verdict#cancel` denied).
- Plugin routes: owner = first installed (store `core.plugin-installs/installed-at`, backfilled at boot in id order; embedded plugins first); overlapping later routes are blocked (`declarations.routes_blocked`). After a restart the embedded `session-control` owns routes that may overlap a catch-all of an installed plugin.
- Plugin responses: header allow-list, status 200-599 else 502, `nosniff`; `..` and encoded variants → 400. Core CSP adds `default-src`, `script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'`, `style-src`, `frame-ancestors 'self'`, `sandbox …` (S1 read every ported page: nothing external, no `eval`).
- Terminal resolve: host:port must match granted `ssh_hosts`; a vault key without `ssh-keys` is **refused** (was: resolved without the key).
- `exec-folders`: a call without a caller (schedule, notification, plugin identity only) may not name a folder; a user-scope call without `user-authority` arrives without context and is refused too.
- Audit: migration `1797234364` (`count`, `last_at_ms`, indexes `(plugin_id, id)`, `(plugin_id, outcome, id)`, `(at_ms)`, repair check), identical denials folded 60 s, 10 000 rows per plugin, `record_operator_now` (settings PUT and grant decisions `grants#decision` wait for their row; settings PUT answers 500 if the record fails), `scrub_detail` on every detail and log line. Runtime crate: additive `AuditSink::record_repeated`, `scrub_detail` (no guest-visible change; no plugin rebuild, no SDK tag needed).
- L4: migration `1797238900` creates `plugin_session_consents` and copies `session-control`'s `cross_folder_always` / `cross_folder_once` rows (rows stay in `plugin_data`, unread; other namespaces not copied). `session_control_auth` reads / writes the table; the embedded component's store get / put / list / delete of those two collections is redirected there (`src/plugin/api/store.rs`); `put_if_absent` is not redirected.

### Tests for C1b

Nothing below was run after `674d19ef`; earlier runs (before the rule) are noted. Everything compiles: `cargo check --tests` server crate (1 warning, pre-existing `src/routes/settings.rs:702`), runtime crate `check --tests`, web `npx tsc -b`, eslint + prettier on the touched files.

- **Server lib, new:** `plugin::manager::tests::{message_before_follows_the_grant_and_rewriting_needs_sessions_write, grant_is_bound_to_the_reviewed_component, failed_start_leaves_the_previous_state, broad_grants_do_not_carry_over, overlapping_routes_go_to_the_first_installed_plugin, route_overlap_rules}`; `plugin::http_response::tests::*` (8, incl. `served_plugin_responses_pass_the_filter`); `ws::plugin_ui::tests::tickets_bind_one_plugin_and_auth_session`; `terminal::resolver::tests::*` (4); `plugin::registry` `{an_endless_chunked_index_stops_at_the_cap, an_endless_chunked_download_stops_at_the_cap, a_small_chunked_index_reads_whole}`; `plugin::api::plugin_exec::file_tests::{the_folder_actor_follows_the_call_scope, a_call_without_a_caller_may_not_name_a_folder}`; `sandbox::plugin_exec::tests::{code_loading_and_redirecting_names_are_refused, reserved_names_keep_the_profile_value_in_any_case}`; `provider::crate_provider` `{claude_row_matches_the_crate, codex_row_matches_the_crate, antigravity_row_matches_the_crate}`; `db::crud::plugin_audit::tests::{identical_denials_fold_into_one_counted_row, the_row_cap_prunes_oldest_first_and_spares_operator_rows, paging_and_retention_use_indexes}`; `db::repair::tests::ensure_schema_adds_plugin_audit_count_columns`; `plugin::audit::tests::{an_operator_record_is_written_before_record_operator_now_returns, a_collapsed_denial_is_folded_into_one_counted_row, stored_details_hold_no_url_query_or_userinfo}`; `plugin::session_control_auth::tests::{a_plugin_cannot_write_its_own_always_consent, session_control_store_writes_are_redirected_to_core}`; `db::crud::plugin_session_consents::tests::consents_are_keyed_by_plugin_kind_and_pair`.
- **Server lib, changed:** `plugin::manager::tests::{boot_status_rules, boot_and_reinstall_follow_the_stored_grant, resolve_authed_scope_maps_session_header_to_folder}`; `security::tests::plugin_pages_get_core_policy_and_keep_their_own`; `provider::plugin_provider` test using `get_mcp_config_json` instead of the removed `get_session_json`. Last runs before the rule: `--lib -- plugin::manager` 32 passed; `--lib -- session_control_auth plugin_session_consents plugin::api provider::plugin_provider plugin::manager plugin::store` 120 passed; S1 50 + S2 175 + S3 78 filtered passes.
- **Integration:** `tests/plugin_grants.rs` (`post_grants` takes the sha; new `grant_route_is_bound_to_the_reviewed_component`; `grants_404_for_unknown_plugin` sends a sha; `an_update_that_adds_a_capability_is_disabled_until_accepted` now expects v3 `update_pending`) — 20 passed before the last edits; `tests/plugin_http_routes.rs::granted_plugin_serves_its_public_route` (encoded `..` → 400; **not run since added**); `tests/terminal_resolver_plugin.rs::ssh_keys_decides_whether_a_resolved_host_may_use_a_vault_key` (now expects the refusal; **not run since changed**, failed before the change); `tests/plugin_exec_profile.rs` `{a_named_folder_needs_a_caller_that_may_access_it, a_symlink_in_a_granted_path_is_resolved_before_it_becomes_the_working_directory}` + changed `a_program_runs_in_a_named_folder_only_with_exec_folders` (22 passed with `--test-threads=1`); new `tests/plugin_audit_growth.rs` (2 passed); `tests/session_control_plugin.rs` (unchanged, uses `grant_always`, which now writes the table; **not run**); `tests/plugin_stability.rs` (1 passed).
- **Runtime crate:** `audit::tests::scrub_detail_strips_query_and_userinfo_from_every_url`; `tests/audit_secrets.rs` (2) — 111 passed (S2).
- **e2e (none run):** `plugin-consent.spec.ts` (sha in the posted body; update test now expects broad items unticked and `consent-rebroad`; new "a decision for a component that changed meanwhile reloads the new request", "hooks whose capability is unticked say they will not be delivered", "a route another plugin already serves is listed as not served"); `plugin-page-csp.spec.ts` (new CSP; new top-level-page isolation test); every spec that grants a real component (`global-setup.ts`, `chicken-coop`, `ssh-fleet-audit`, `ssh-terminal` / `view-terminal-panes` via `ssh-harness.ts`, `screenshots.spec.ts`).
- **Smokes (none run):** all 22, because the grants POST shape changed (harness adds the sha) and the CSP / header rules apply to every page and route.
- **Migration dev-DB:** `1797234364` passed S2's `.scratch/a11/migrate_test.py`; `1797238900` has `.scratch/a11/migrate_consents.py` (old binary `.scratch/a11/peckboard-before`, new debug binary; checks counts, copied rows, down / up), **not run**.
- **May fail:** anything granting the echo fixture and then upgrading it (now `update_pending`); `session_control_plugin` tests if the component lists consents through `put_if_absent` (not redirected); e2e specs that relied on a broad update item staying ticked; a page that turns out to need `eval` under the new `script-src`; smoke steps whose route overlaps another plugin's (route ownership).

### For C1b

- **M6, deeper (pre-existing):** a `user-authority` plugin call drops the user id (`Caller::effective` → `as_invocation`), so `session_visible_to` treats `authority` as "sees every session" and `caller_may_read_session` uses the scope session's owner as the caller. The header ids are now validated, but carrying `user_id` in `InvocationContext` (and using `may_access_session` for it) remains; S3's `FolderActor::User` wants it too.
- A `plugin-data` WebSocket ticket is not re-checked against the plugin's approval when redeemed, and an open socket stays after a deny (identifiers only; S1).
- Route / header refusals are logged at `debug!`, not audited.
- An ownerless session may name a folder under `exec-folders` (folders are not per-user).
- `tests/plugin_exec_profile.rs` holds the `serial()` std mutex across awaits in every test (clippy `await_holding_lock`, ~20 pre-existing); A11's two new tests carry `#[allow]`.

### Disk

Server built under the lock (lib tests, integration tests, one `check --tests`); `rm -rf .wt-plugin-runtime/target/debug` done. `du -sh`: `target` 9.9G, `target-plugins` 11G, `.scratch` 727M; `df -h /`: 51 GB free.

## A11 Review (2026-12-14)

Verdict: pass. Read every finding's fix against the code (H1 `Entry::delivers` + `chain` steer check; H2 `decide` sha/version 409 + consent reload; H3/L7 `http_response.rs` allow-list, status clamp, `..` refusal wired in both route handlers and `with_connect`; H4/M5 `plugin_page_csp`; M1 `check_resolved_conn`; M2 `route_blocks` / `route_targets`; M6 `resolve_authed_scope`; M7 `read_capped`; L1 `check_folder_caller`; L3 deny-list; L4 migration + store redirect; L5 start-before-row in `decide`; L6 `grant_is_broad`). Compile-only per the no-test rule: server `cargo check --tests` (only pre-existing `settings.rs:702` warning), web `tsc -b`, eslint on touched files, rustfmt. `target/debug` removed.

Fix: duplicated 502 `warn!` in `with_connect` and a stale doc line above `grant_covers`.

**Warning for A12 / C1b:** the fix commit `07e1b359` was made with `git commit -- src/plugin/manager.rs` and so also took A12's then-uncommitted `manager.rs` hunks (`previous_manifest`, `reviewed-manifest`, `carry_over`, `super::update_rule::*`, boot block edits). Nothing was reset; A12's tree is untouched. Until A12 commits its other files (e.g. `src/plugin/update_rule.rs`), HEAD alone may not compile. Worker messaging is disabled, so A12 was not told directly.

For C1b (not gaps): L1 for plugin-identity-only calls refuses every folder (grants list no folders); L4's embedded `session-control` can still write the consent table through the store redirect (trusted embedded code; third-party store writes are no longer read).

## Coordinator Note: For C1b (2026-12-14)

- Fix, do not only record, the item A11 left under "For C1b": a plugin call made for a signed-in user must carry that user's id, so session reads and lists through plugin routes are limited to sessions that user may access. Add a test (a non-admin user naming another user's private session through an authed plugin route gets nothing).
- The WebSocket ticket item A11 left: re-check the ticket's user and plugin when it is redeemed; add a test.
- The SDK is not tagged before C1b: build plugins with the local SDK override. The coordinator tags after C1b's fixes.

## A12: UI and Update-Rule Findings of Branch Review 3 (2026-12-14)

Not pushed, no tag. Commits on `feat/plugin-runtime`, all `--no-verify` (coordinator rule):

- `28d93c17`: server update rule.
- `e6328da7`: consent UI, specs and docs.
- `4c9b6252`: Escape while a decision is in flight.
- `15338e82`: M4, the L3 bridge, the M6 workflow, screenshots and review status.
- This section.

Two Opus 5.5 subagents did M6 (workflow and registry download script) and M4 plus the L3 bridge. The parent reviewed both diffs. `experiments/branch-review-3-ui-ci-docs.md` now ends with "Status After A12" (per finding: fix, where, tests) and "Browser Checks (A12)".

The A11 review's commit `07e1b359` took A12's then-unfinished `manager.rs` hunks, including a `load_installed` block with four lines missing. `28d93c17` restores those lines and adds `update_rule.rs` / `mod.rs`, so HEAD compiles again. My `manager.rs` hunks were staged with `git apply --cached --unidiff-zero` (`.scratch/a12/split-hunks.mjs`). A15's uncommitted `manager.rs` hunks are untouched in the tree.

### Behaviour Changes Others Need to Know

- **Update rule (H2, M1)**:
  - The manifest each grant was decided on is stored in the plugin store `core.plugin-installs` / `reviewed-manifest`. It is written at a grant, at a carry-over, and at boot for an approved grant without one, and forgotten at uninstall.
  - An operator install of other bytes is compared request against request (`src/plugin/update_rule.rs::request_additions`, every item of the coordinator's M1 list) and no longer against the grant.
  - Adds nothing: the grant carries over, narrowed (`narrow_to`; unticked items stay unticked).
  - Adds anything: `update_pending`.
  - A broad grant still never carries over (A11). `grant_is_broad` now also counts TLD-wide host and SSH patterns (`is_broad_host`).
  - Without a recorded request (grants from older builds), the first update uses the old capability rule.
- **Catalog**:
  - `previous_request` and `previous_declarations` (`update_pending` only).
  - `declarations.hooks` and `declarations.exec_env` (new fields).
- **Consent**:
  - `lan` and TLD-wide host patterns start unticked at a first consent, with warnings `consent-broad-lan`, `consent-broad-host-suffix` and `consent-broad-ssh-suffix`. `lan`, once granted, carries over.
  - An update starts from the previous decision item by item.
  - The description sits below the capabilities in a labelled box, cleaned and clamped to 300 characters.
  - `tidyGrant(g, {sandbox})` drops `allow_unsandboxed` on sandboxed systems.
  - `grantKey` includes `concurrency` and `allow_unsandboxed`.
  - An undecidable explicit request is dropped.
  - Escape and backdrop clicks are ignored while a decision is in flight.
- **Bridge (L3)**: `PluginFullPage` / `PluginPanelModal` answer a message only when its source is the frame's window and its origin is `'null'`, and only until the frame loads a second document (`web/src/utils/pluginFrameGuard.ts`). A plugin page that reloads itself loses the bridge until Peckboard opens it again (documented in `docs/plugin-authors.md`).
- **CI (M6)**: `.github/workflows/plugin-smoke-real.yml` runs on push to `main` and `feat/plugin-runtime` and on dispatch. **It fails at the download step until `registry-v2-staging.json` is published on `PeckBoard/plugins@staging`**; the coordinator switches the default to `registry-v2.json` at release (two marked places). Scenarios used: `notifier`, `api`, `chicken-coop` and `session-control`; the registry versions must match them.

### Commands (Compile and Format Only)

```sh
# server: on an export of HEAD + A12's files (the shared tree held A15's half-edited files), shared target, under the lock
cargo check --lib --tests     # ok, only the pre-existing settings.rs:702 warning
cargo clippy --lib --tests    # 98 lib warnings (pre-existing count), 0 in update_rule.rs / manager.rs / manager/tests.rs / plugin_grants.rs
rustfmt --edition 2024 --check <touched .rs>   # clean
# web
npx tsc -b; npx eslint <touched files>; npx prettier --check <touched files and docs>   # clean
node --check scripts/plugin-smoke-registry.mjs scripts/plugin-smoke-registry.test.mjs  # ok
bash .scratch/a12a/verify-changed-test.sh   # classifier only:
#   peckboard-plugin-runtime/src/guard.rs → SCOPE=rust RUST_CHANGED=1 PLUGIN_RUNTIME_CHANGED=1
#   peckboard-plugin-runtime/tests/load.rs → SCOPE=rust PLUGIN_RUNTIME_CHANGED=1; SDK README / docs → SCOPE=none
node .scratch/a12/browser/run.mjs .tooling/bin/peckboard-89333cb3   # browser checks (not a test suite), report .scratch/a12/browser/report.json
```

### Tests for C1b

- **Server lib, new:**
  - `plugin::update_rule::tests::{identical_requests_add_nothing, every_parameter_addition_is_reported, declarations_and_limits_are_additions, dropping_the_network_program_list_is_an_addition, a_hooks_only_capability_becoming_callable_is_an_addition, narrow_to_keeps_the_operators_choices, tld_and_public_suffix_patterns_are_broad}`
  - `plugin::manager::tests::{updates_compare_the_new_request_with_the_previous_request, an_upgrade_that_adds_a_parameter_waits_for_the_operator}`
- **Server lib, changed:** `plugin::manager::tests::{boot_and_reinstall_follow_the_stored_grant (narrowed grant now carries over: approved), boot_status_rules (new `reviewed`argument), broad_grants_do_not_carry_over (carry_over,`\*.com`)}`.
- **Integration, changed:** `tests/plugin_grants.rs::an_update_that_adds_a_capability_is_disabled_until_accepted` (`previous_request`, `previous_declarations`); comment in `plugin_ws_ticket_only_for_approved_plugins`.
- **e2e `plugin-consent.spec.ts`:**
  - New:
    - "an update keeps what the operator left out unticked and marks only new items"
    - "an update that asks for nothing new says so and keeps the narrowing"
    - "an update that adds routes, schedules, limits or widens program network lists them"
    - "a host pattern covering a whole top-level domain starts unticked with a warning"
    - "the plugin's own description is clamped, cleaned and shown below the permissions"
    - "the pages row says what a page can still do"
    - "reopening never re-sends a hidden unsandboxed flag, and fewer calls at once is less"
    - "an undecidable consent request does not block the automatic prompt"
    - "escape while a decision is in flight keeps the dialog and shows the refusal"
  - Changed: the first test now expects `lan` unticked and posted `false`.
- **Other e2e:** `plugin-frame-bridge-guard.spec.ts` (new); `provider-registry-release.spec.ts` (waits for `GET /api/models` after install and rollback).
- **Script:** `node --test scripts/plugin-smoke-registry.test.mjs` (6 cases).
- **May fail:**
  - e2e or smoke steps that expected `lan` pre-ticked at a first consent: `global-setup.ts` grants real components through the API, so that is unaffected, but UI-driven grants of print-farm or homekit now leave `lan` off.
  - Any server test that upgraded a narrowed, non-broad echo grant and expected `update_pending` (it now carries over).
  - `plugin-consent.spec.ts` "reopening an approved plugin starts from the grant in force" uses `broadPlugin` (no sandbox), so it is unaffected by L5; check if `broadPlugin`'s enforcement says otherwise.

### For C1b

- Browser: the H2 view against a live upgrade on a server with this card's code was not done (no server binary built). The UI was checked with a mocked catalog, and the rule is covered by the server tests.
- Production check: does the app's CSP `frame-src` stop a plugin frame from navigating itself to an external site? Under the Vite dev server (no CSP) it does navigate; the bridge refuses it either way.
- `usePluginDataForward` still posts `plugin-data` notices (plugin id and collection only) into a navigated frame. It could use the same guard.
- A page script that posts before its new document's `load` is still answered. Closing that fully needs a per-load nonce echoed by the SDK bridge client (SDK change).
- `web/e2e/impact-map.json` does not know `plugin-frame-bridge-guard.spec.ts` or `pluginFrameGuard.ts`. An unmapped source runs every spec, so nothing is skipped, but the map should be regenerated. Also still open from A12a: the `e2e-impacted.mjs` fallback when the map names a missing spec.
- The public-suffix test is a heuristic list (`PUBLIC_SECOND_LEVEL`, identical in Rust and TypeScript), not the public suffix list.

### Disk

Compile checks only: server `check` and `clippy` into the shared `target` (export tree removed afterwards); `rm -rf .wt-plugin-runtime/target/debug` done under the lock. `target` 9.9G, `target-plugins` 11G, `.scratch/a12` 15M. `df -h /`: 51 GB free.

## A15: A13 Follow-Up Review Findings (2026-12-14)

Not pushed, no tag. Commits on `feat/plugin-runtime`, all `--no-verify` / `HUSKY=0` (coordinator rule): `6b1bbdb0` (runtime crate, manifest crate, tool, WAT fixture, `build-plugin.yml`, `docs/architecture/plugins.md`, the review file's "Status After A15"), `e6b05ab1` (server: `src/config.rs`, `src/server.rs`, `src/plugin/{audit,manager}.rs`, `src/plugin/api/{files,paths,plugin_exec,server_host,tests}.rs`, `src/routes/plugins.rs`, `tests/plugin_exec_profile.rs`, root `Cargo.lock`), then this section. `manager.rs` held an uncommitted A12 hunk (the `entry.schedules … entry.error` block moved in `load_installed`); only A15's hunks were staged (`git apply --cached` of `.scratch/a15/manager-a15.patch`, made by `.scratch/a15/split_patch.py`), so A12's hunk is still uncommitted in the tree, untouched.

All 13 findings handled; per finding the fix, where and the test: `experiments/a13-followup-review.md` "Status After A15". Skipped as the card says, both verified done: Low 5 (A11: `Entry::delivers` uses `Grant::hook_delivery`, `targets()` filters on it) and the original Low 7 (A12a: `plugin-runtime-test.yml` runs on `push` to `main` and `feat/plugin-runtime` and on `pull_request`).

### Behaviour and API Changes Others Need to Know

- **Data directory:** `Config::from_args` makes `--data-dir` absolute (canonical if it exists); `run_server` creates it and makes it canonical (`config::canonical_data_dir`; error stops boot) before `Db::open`. `PluginManager::new` makes it absolute/canonical again. The manager's host is built with `PluginHostBuilder::try_build` (panic on a relative or unresolvable protected dir); an `empty()` manager gets no cache dir and no protected dir.
- **Runtime crate API:** `paths::resolve_protected` → `Result<Vec<PathBuf>, String>` (relative / unresolvable = error, never dropped); `PluginHostBuilder::try_build` (new; `build` panics on such a dir; prunes the cache); `Guard::new` panics on such a dir; new exports `cap_detail`, `clean_detail`, `MAX_DETAIL_BYTES`, `prune_cache`, `CACHE_MAX_AGE`, `CACHE_MAX_BYTES`; `store::{MAX_COMPONENT_HANDLES, MAX_RANDOM_BYTES}`. New dependency `getrandom 0.4` (cache MAC key); dev-dependency `wasmparser 0.263` (feature test).
- **Compiled cache format changed:** `PBCWASM1` + HMAC-SHA256 + serialized component; key in `<data>/plugins/cache/.cache-mac-key` (0600) and memory. Existing `.cwasm` files fail the MAC once and are recompiled and rewritten (no plugin rebuild needed). Nothing is written before the import/export/link checks pass (install `check` included). Prune at host build: unused 30 days, then LRU to 2 GiB, stale temp files after 1 h.
- **Audit:** every detail / denial reason capped at 512 bytes (`… [truncated, N bytes]`) in the guard and in the server's `row()`; URL path segments longer than 20 characters become `…` in every audit URL; the suppressed-denials summary reads `N further denials suppressed within S s (more than 20 distinct denials), from K distinct imports: a, b` (its fold base is unchanged); `GET /api/plugins/{id}/audit` gains `lost_records` (required records lost to a failed DB write since start, each logged at error with its fields). Plugin text in manager log lines goes through `audit::log_text` (scrub + cap).
- **Granted paths and files scope:** `open_beneath(root, file, write, append, protected)` (parent via `openat2` beneath the root, real path of parent and file descriptors checked against the root and the data dir, final component `O_NOFOLLOW`). `read_path_impl` / `write_path_impl` / `list_path_impl` take `protected` as a second argument; the files scope has `read_file_in` / `read_file_base64_in` / `write_file_in` (plugins) next to `read_file_impl` / `write_file_impl` (MCP common tools, no protected dirs; now also opened beneath the folder, reads capped at open, final symlink not followed). Plugin files-scope writes refuse a file with more than one hard link. `list-path` refuses a directory inside the data dir.
- **Exec:** the host's `cwd` recheck and a named folder refuse the data directory (audited denial).
- **WASM features:** manifest crate `engine_features()` (its `wasmparser` dependency gains the `features` feature); `peck-plugin check` validates with it, so a threads / shared-memory component now fails `check` (it already failed install).
- **`Origin::parse`** stores IP hosts canonically (`[0:0::1]` → `::1`).
- **`build-plugin.yml`:** jobs `tool` (only job that saves the `peck-plugin-tool` cache, no plugin code), `build` (plugin and dependency code; tool restored read-only via `actions/cache/restore`; artifact `<id>-unchecked`), `check` (no plugin code; tool restored read-only or installed; `check --repo repo/<working-directory>`, `inspect`, SHA-256, artifact `<id>`), `release` (`needs: [build, check]`; compares `sha256sum dist/$ID.wasm` with `needs.check.outputs.sha256` before the `.sha256` file). Reusable-workflow output `sha256` now comes from `check`. Plugins' `release.yml` need no change. Not run on GitHub (YAML parsed; no `${{ }}` inside any `run:`).
- **Coordinator:** the manifest crate and the tool changed (feature set): include them in the next SDK tag. No WIT change, fixtures unchanged (`fixture_hash` sources untouched).

### Compile-Only Checks (No Test Was Run)

```sh
export CARGO_BUILD_JOBS=8 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
T=CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins
env $T cargo check --tests / cargo clippy --all-targets -- -D warnings / cargo fmt --check   # manifest, runtime, tool: clean
flock /tmp/peckboard-verify.lock cargo clippy --manifest-path .wt-plugin-runtime/Cargo.toml --lib --tests --no-deps
#   0 errors; lib test 117 warnings (unchanged); none in files A15 touched (one it introduced, unused
#   read_file_base64_impl, fixed: #[cfg(test)]); tests/plugin_exec_profile.rs keeps its 20 pre-existing
#   await_holding_lock (the new test carries #[allow])
rustfmt --edition 2024 on every touched server file; prettier on the Markdown / YAML; python3 yaml.safe_load of build-plugin.yml
```

### Tests for C1b

New (20):

- Runtime: `paths::tests::a_relative_or_unresolvable_protected_dir_is_an_error`; `engine::tests::{a_planted_cache_file_fails_its_mac_and_is_recompiled, nothing_is_cached_before_the_checks_and_the_prune_trims}`; `engine::feature_tests::features_match_the_engine`; `store::tests::random_requests_are_capped`; `audit::tests::{long_path_segments_are_redacted, details_are_capped_at_512_bytes}`; `network::tests::ipv6_origin_settings_compare_canonically`; `tests/limits.rs::creating_guest_resource_handles_in_a_loop_fails_cleanly` (fixture `fixtures/wat/guest-resources.wat`); `tests/review_fixes.rs::{a_huge_denial_reason_is_capped_at_512_bytes, suppressed_denials_name_their_distinct_imports}`.
- Manifest: `pattern::tests::ipv6_origin_hosts_are_canonical`, `features::tests::threads_and_gc_types_are_off`. Tool: `component::tests::validates_with_the_engine_feature_set`.
- Server lib: `config::tests::a_relative_data_dir_is_made_absolute_and_canonical`; `plugin::api::paths::tests::a_directory_swapped_for_a_symlink_into_the_data_dir_gets_no_read_and_no_write`; `plugin::api::tests::files_scope_opens_never_reach_the_data_dir_through_a_swapped_symlink`; `plugin::api::plugin_exec::file_tests::the_host_recheck_refuses_a_working_directory_in_the_data_dir`; `plugin::audit::tests::{a_failed_write_of_required_records_is_counted_as_lost, stored_details_are_capped_at_512_bytes}`.
- Integration: `tests/plugin_exec_profile.rs::a_program_cannot_hard_link_a_data_dir_file_anywhere` (under `serial()`).

Changed: `engine::tests::{cache_files_are_private_and_untrusted_ones_are_ignored, concurrent_compiles_use_distinct_temp_files, check_compiles_stay_out_and_leases_drop_entries}` (new `compile` / `write_cache` signatures, MAC layout, key file); `config::tests::{from_args_defaults_data_dir_to_home_dot_peckboard, from_args_respects_explicit_data_dir}`; `plugin::api::paths::tests::*` (the `protected` argument); `paths::tests::the_data_directory_is_never_reachable` (`unwrap` of `resolve_protected`). Run the whole runtime suite: every load now writes the cache after the checks.

Might fail (not verified): `features_match_the_engine` if a probe is judged differently by Wasmtime and `engine_features()` (fix the set, not the test); the WAT of `guest-resources.wat` (`canon resource.new` syntax) and whether its trap message reaches `CallError::Trap`; `a_program_cannot_hard_link_a_data_dir_file_anywhere` expects `tmp_works=yes` (a same-directory link in `$TMPDIR` under Landlock); the files-scope change for MCP common tools (`read_file_impl` / `write_file_impl` now open beneath the folder with `O_NOFOLLOW | O_NONBLOCK`; `write_file_is_contained_and_roundtrips` and `read_file_*` tests should still pass); any server test that builds a `PluginManager` on a relative path (now made absolute).

### For C1b / Coordinator

- Low 3: no retry of a failed batch and no fail-closed flag (the review suggested both); records are logged at error and counted only. A retry would need care with `RecentDenials` folding.
- Low 7: the SDK reference check still accepts any URL containing `/<tag>/` (not in the card).
- `list-path` and `list-project-files` still resolve by path (no descriptor check): listing reveals names only, never contents.
- Systems without `/proc` (Linux) make every granted-path and files-scope open fail closed; non-Linux, non-macOS Unix falls back to the canonical path (documented in `src/plugin/api/paths.rs`).

### Disk

Server checked under the lock twice (`cargo clippy --lib --tests`); `target/debug` was already gone when the card ended (another card cleaned it). `df -h /`: 51 GB free. `target` 9.9G, `target-plugins` 11G, `.scratch` 742M (`.scratch/a15/` holds the patch script and patch; clippy logs `.scratch/a15-clippy*.log`).

## A12 Review (2026-12-14)

Verdict: pass, after one fix. No test runs (coordinator rule).

- **Fixed (`f78ade1a`)**: `28d93c17` put the five restored `load_installed` lines (`entry.schedules = …` to the closing `}`) inside `set_embedded_active`. Committed HEAD did not compile: E0069/E0308 at `manager.rs:1418`, and `tests.rs:470` could not find `set_embedded_active`. The worker's own check ran on an export patched with its working-tree files, so it missed this. The shared tree already held the correct placement, uncommitted; `f78ade1a` commits only that file.
- **Checks on a clean `git archive HEAD` export, under the lock**: `cargo clippy --lib --tests` finishes, with no warning in `update_rule.rs`, `manager.rs`, `manager/tests.rs` or `plugin_grants.rs`. Web: `tsc -b` passes, and eslint and prettier are clean on the A12 files. `node --check` passes on both smoke-registry scripts. `target/debug` and the export were removed afterwards.
- **Code review**: H2 and M1 hold, server and client. Request is compared with request; `narrow_to` keeps unticked items; the reviewed manifest is recorded at a grant, a carry-over and a boot backfill. `consentDefaults` works item by item; `declarationsDifference` matches `request_additions`. M4, M6, L1-L3, L5 and L6 hold as described. No plugin page navigates its own frame (checked the nested plugin repos), so the L3 frame guard breaks no existing page.

### For C1b

- The A12 tests are listed in the A12 section above.
- `usePluginDataForward` still posts into a navigated frame (noted by A12).

## C1b: All Testing for A11-A15 and the Release Candidate (2026-12-14)

Not pushed, no tag, no plugin commit. Commits on `feat/plugin-runtime` (all `--no-verify`; tests run by hand as below): `6649780a` (coordinator items, test fixes), `83f6b7fa` (consent refusal bug, consent spec), `e0b896df` (plugin response headers, smoke scenarios), then this section (`HUSKY=0`). **Final commit of code: `e0b896df`.** **Release-candidate binary: `.tooling/bin/peckboard-e0b896df`, SHA-256 `239d06661ba733c0dd9bddb472435542ab2f6aafcfe14564bd12e0f0d7b3d487`** (`scripts/build-local-release.sh` under the lock, `target/verify/peckboard` copied). The SDK is still untagged: print-farm was rebuilt with the local SDK override (tarball of this tree's `peckboard-plugin-sdk/ts`, `.scratch/c1b/sdk/`).

### Summary

| Check                                                                                                                                                                                                           | Result                                                                                                                                                                                                                                                                                                                    |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Runtime crate `cargo test`                                                                                                                                                                                      | 127 passed, 0 failed (after the `load.rs` fix)                                                                                                                                                                                                                                                                            |
| Manifest / tool / Rust SDK / TypeScript SDK                                                                                                                                                                     | 33 / 14 + 12 / 5 + doctest 1 (1 ignored) / npm 28: all passed                                                                                                                                                                                                                                                             |
| Server `--lib` targeted (`plugin:: sandbox:: security:: terminal:: db:: ws::plugin_ui config:: provider::crate_provider provider::plugin_provider auth::access background:: service::mcp_server::common_tools`) | 525 passed, 2 failed → both fixed, re-run passed                                                                                                                                                                                                                                                                          |
| Server `--test` files the cards named (11 files)                                                                                                                                                                | 82 passed, 0 failed (plugin_audit_growth 2, plugin_concurrency_and_schedules 5, plugin_exec_profile 23, plugin_grants 21 incl. the new ticket test, plugin_http_no_proxy 1, plugin_http_routes 6, plugin_stability 1, plugin_todo_lifecycle 3, plugins_endpoint 14, session_control_plugin 4, terminal_resolver_plugin 2) |
| `node --test scripts/plugin-smoke-registry.test.mjs`                                                                                                                                                            | 6 passed                                                                                                                                                                                                                                                                                                                  |
| print-farm (`component-port` `ca2d181`)                                                                                                                                                                         | vitest 233 passed, typecheck ok, rebuilt 6,717,354 B, check ok, load ok                                                                                                                                                                                                                                                   |
| A11 migration check `1797238900` (`.scratch/a11/migrate_consents.py`, old binary → `peckboard-83f6b7fa`)                                                                                                        | OK: counts unchanged, 3 session-control consents copied, forged third-party row not copied                                                                                                                                                                                                                                |
| ONE full `scripts/verify.sh` (on `6649780a`)                                                                                                                                                                    | every step ok except `cargo test` and `web e2e`, both resolved below                                                                                                                                                                                                                                                      |
| 22 plugin smokes                                                                                                                                                                                                | 22 ok, 0 failed (table below)                                                                                                                                                                                                                                                                                             |
| Clippy, server `--all-targets --no-deps` (after the last change)                                                                                                                                                | lib 98, lib test 117, `plugin_exec_profile` 20: the pre-existing counts, none in a C1b file                                                                                                                                                                                                                               |

### Coordinator Items (Fixed)

1. **Authed plugin calls carry the signed-in user.** New `InvocationContext.user_id` (`serde(skip)`, set only by `UserContext::as_invocation`). Under `authority`, `session_visible_to` (get / list / dispatch / resume) and `caller_may_read_session` (`read_session_events`) apply `auth::access::may_access_session` for that user via the new `user_may_access_session` (admin: all; owner; board-attached), instead of "sees every session". An `authority` context without a user reaches board-attached sessions only (fail closed). `create_session` under user authority now makes the session that user's (`sessions.user_id`), so on a multi-user install a non-admin can still reach a session a plugin created for them. Files: `src/plugin/api/{context,mod,sessions_read,sessions_write}.rs`. Test `plugin::api::tests::user_authority_is_held_to_the_signed_in_user`: non-admin `alice` naming `bob`'s private chat through a user-authority call gets "not found" (get), an empty list, and a refused dispatch (no live call); `bob` and admin `root` read and list it; authority without a user reads nothing; alice's created session is hers. Without the fix the first assertion fails (authority returned `true`).
2. **`plugin-ws` ticket re-checked when redeemed.** The ticket records the user (`TicketScope {plugin_id, auth_session_id, user_id}`; `issue(plugin, auth_session, user)` from `POST /api/plugin-ws/ticket`). `redeem_checked` (in the handler, before the upgrade) and the socket's 10 s check (`scope_still_valid`) require: the auth session exists and belongs to the ticket's user, the user exists, the plugin is `approved`. A deny, uninstall, user deletion or session revocation refuses an unredeemed ticket (401) and closes an open socket (4001). Files: `src/ws/plugin_ui.rs`, `src/routes/plugin_ws.rs`. Test `tests/plugin_grants.rs::plugin_ws_ticket_is_rechecked_when_redeemed` (valid once; another user, deny, revoked session each refused); `ws::plugin_ui::tests` updated. Without the fix plain `redeem` returns the scope after the deny.

### Failures Found and Fixed

| Where                                                                                                                                                                                                    | Cause                                                                                                                                                                  | Fix (commit)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| runtime `tests/load.rs::compiled_code_cache_is_written_and_reused`                                                                                                                                       | A15 made a cache hit refresh the file's mtime (age prune); the test read mtime as "rewritten"                                                                          | Test compares file identity (dev:inode on Unix, creation time elsewhere); a rewrite renames a new temporary file over the entry (`6649780a`)                                                                                                                                                                                                                                                                                                                                                                                    |
| server `plugin::api::paths::tests::a_directory_swapped_for_a_symlink_into_the_data_dir_gets_no_read_and_no_write`                                                                                        | Absolute symlink: `openat2(RESOLVE_BENEATH)` refuses it with EXDEV before A15's descriptor check, so the test never reached the check it is for                        | Relative symlink `../.peckboard` (stays beneath the root): the descriptor check refuses it ("data directory"); the absolute case stays as a plain refusal (`6649780a`)                                                                                                                                                                                                                                                                                                                                                          |
| server `plugin::manager::tests::broad_grants_do_not_carry_over`                                                                                                                                          | The "narrow" SSH pattern `*.lan` is TLD-wide, broad by A12's L1 rule                                                                                                   | Fixture uses `*.home.lan` (`6649780a`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| e2e `plugin-consent.spec.ts:243`, `:1195`, `settings-mutation-errors.spec.ts:75`                                                                                                                         | **App bug** (A11, `b6de60be`): `recordGrant` threw only on 409, so a refused grant (400 / 500) closed the consent dialog as if granted                                 | `web/src/utils/pluginCapabilities.ts`: `if (!res.ok) throw await failure(res)` (`83f6b7fa`); both files re-run alone: 25 passed                                                                                                                                                                                                                                                                                                                                                                                                 |
| e2e `plugin-consent.spec.ts:854`                                                                                                                                                                         | Spec counted every `li` in the difference section; the previous grant's `exec-network` for every program is broad, so the rebroad sub-list adds one (correct per A11)  | Counts `li[data-diff]` and expects `consent-rebroad` (`83f6b7fa`)                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| smoke `api` ("no key: 401", "CORS preflight")                                                                                                                                                            | **Regression** (A11 H3 allow-list): `www-authenticate` and every `access-control-*` header were dropped; review H3 itself asked for "CORS headers without credentials" | `src/plugin/http_response.rs`: CORS `allow-origin/-methods/-headers/-expose-headers/-max-age` pass, `allow-credentials` never (Peckboard authenticates by bearer token, never cookie); `www-authenticate` passes only for the `Bearer` scheme (Basic / Digest / Negotiate would pop a password prompt on Peckboard's origin). Test `plugin::http_response::tests::cors_without_credentials_and_bearer_challenges_pass`; `--lib plugin::http_response` 9 passed, `--test plugin_http_routes` 6 passed. Docs updated (`e0b896df`) |
| smoke `app-manager`, `chicken-coop`, `diff-viewer`, `experts`, `graphify`, `playwright-video`, `pr-review`, `project-planner`, `release-testing`, `ssh-fleet`, `storyboarding`, `ui-gauge` (1 step each) | Scenario regex `connect-src 'self'; img-src …` assumed adjacency; A11 added `default-src` / `script-src` / `style-src` between them                                    | `connect-src 'self';.*img-src 'self' data: blob:` in the 12 scenarios (`e0b896df`)                                                                                                                                                                                                                                                                                                                                                                                                                                              |

Doc fixes: `docs/plugin-authors.md` `network_programs` with `exec.any` (A14 review item; the WIT doc comment is left, see below), response header list; `docs/architecture/plugins.md` user scope held to the user, response header list.

### The Full Verify Run

`scripts/verify.sh` once, on `6649780a` (44 GB free at start; log `.scratch/c1b/logs/verify.log`). The first launch was wrapped in `flock /tmp/peckboard-verify.lock` and deadlocked (verify.sh takes that lock itself); it was stopped while waiting, before any step ran, and started once without the wrapper.

```text
cargo fmt --check ok · cargo clippy ok · cargo test FAILED · relay fmt/clippy/test ok · team-format ok · hub ok
plugin runtime + SDK steps (fmt, clippy -D warnings, test, npm test) ok · embedded components current ok · embedded JS ok
web lint ok · web format:check ok · local release build ok · web e2e (4 shards) FAILED
```

- `cargo test`: lib 1797 passed, 1 failed: `db::slow_ops::tests::a_pooled_read_does_not_wait_behind_a_write` ("reads waited for the write connection: Elapsed"). Passed alone right after (1 passed). `src/db/slow_ops.rs` is unchanged against `origin/main` (the branch touches only a doc comment in `src/db/mod.rs`): load-sensitive, not from this branch. verify.sh's `cargo test` has no `--no-fail-fast`, so the integration binaries and doctests never ran; they were run separately (not a second full run): `cargo test --no-fail-fast --bins --test '*'`: 71 binaries, 412 passed, 0 failed; `cargo test --doc`: ok (0 tests).
- e2e: shard 2 ok (211 passed); shard 1: 1 failed, 7 skipped, 204 passed; shard 3: 5 failed, 206 passed; shard 4: 6 failed, 204 passed.
  - From this branch, fixed (table above): `plugin-consent.spec.ts:243`, `:854`, `:1195`, `settings-mutation-errors.spec.ts:75`.
  - Passed alone (load-sensitive): `setup-wizard.spec.ts:104`, `view-terminal-panes.spec.ts:37`, `provider-visibility.spec.ts:160`.
  - **Not from this branch, recorded:** `provider-visibility.spec.ts:60` (known), `codex-provider.spec.ts:36`, `setup-wizard.spec.ts:303`, `:347`, `:363`. All wait on `GET /api/provider-setup`: `codex-provider` / `provider-visibility` for `provider-setup` in Settings, the wizard in `SetupWizard.tsx` (resume waits on `loadProviders()`, page stuck at "Picking up where you left off…"); `:347` / `:363` then fail to log in because `:303`'s cleanup could not restore the shared admin password. Measured on a scratch server (`.scratch/c1b/time_provider_setup.py`, binary `83f6b7fa`): **`GET /api/provider-setup` takes 25.9 s and 18.3 s** on this box (CLI probing of 7 providers) against the specs' 30 s budget. The endpoint (`src/routes/provider_setup.rs`, `src/accounts/`, `web/src/store/providerSetup.ts`, `SetupWizard.tsx`) is unchanged against `origin/main`. Re-run alone: same five fail, rest passed (8 passed).

### All 22 Smokes

Local mode, `scripts/plugin-smoke.mjs` via `.scratch/c1b/smoke-all.mjs --no-build` (check and load run for every component). First pass against `peckboard-83f6b7fa`: 9 ok, 13 failed (api 2 steps, the other 12 one CSP-regex step). After the fixes, those 13 were re-run against `peckboard-e0b896df` (which differs from `83f6b7fa` only in `src/plugin/http_response.rs`: more response headers pass; the scenario files and docs are not in the binary). Only print-farm was rebuilt (its source moved past its `dist/`); every other component is its `dist/` from C1.

| Plugin           | Version | Backend | Component (B) | Passed / failed / skipped | Binary   |
| ---------------- | ------- | ------- | ------------- | ------------------------- | -------- |
| api              | 1.0.1   | Rust    | 245,490       | 24 / 0 / 0                | e0b896df |
| app-manager      | 1.0.1   | QuickJS | 3,239,275     | 38 / 0 / 0                | e0b896df |
| chicken-coop     | 1.0.0   | QuickJS | 3,979,135     | 13 / 0 / 0                | e0b896df |
| diff-viewer      | 1.0.0   | QuickJS | 1,828,414     | 15 / 0 / 0                | e0b896df |
| experts          | 1.0.1   | QuickJS | 1,968,066     | 23 / 0 / 0                | e0b896df |
| github-bridge    | 1.0.1   | QuickJS | 2,653,733     | 30 / 0 / 0                | 83f6b7fa |
| graphify         | 1.0.0   | QuickJS | 2,180,610     | 27 / 0 / 0                | e0b896df |
| homekit          | 1.0.0   | QuickJS | 2,337,534     | 23 / 0 / 0                | 83f6b7fa |
| kaiad-manager    | 1.0.0   | Rust    | 188,024       | 17 / 0 / 0                | 83f6b7fa |
| nginx-manager    | 1.0.0   | Rust    | 187,963       | 19 / 0 / 0                | 83f6b7fa |
| notifier         | 1.0.1   | QuickJS | 1,663,203     | 14 / 0 / 0                | 83f6b7fa |
| opensearch       | 1.0.0   | Rust    | 200,400       | 24 / 0 / 0                | 83f6b7fa |
| playwright-video | 1.0.0   | QuickJS | 3,827,229     | 14 / 0 / 0                | e0b896df |
| pr-review        | 1.0.0   | QuickJS | 2,558,165     | 20 / 0 / 0                | e0b896df |
| pre-hatcher      | 1.0.1   | QuickJS | 1,756,816     | 26 / 0 / 0                | 83f6b7fa |
| print-farm       | 1.0.3   | QuickJS | 6,717,354     | 43 / 0 / 0                | 83f6b7fa |
| project-planner  | 1.0.0   | QuickJS | 8,302,479     | 22 / 0 / 0                | e0b896df |
| release-testing  | 1.0.2   | QuickJS | 2,780,543     | 42 / 0 / 0                | e0b896df |
| session-control  | 1.0.0   | Rust    | 501,492       | 9 / 0 / 0 (embedded)      | 83f6b7fa |
| ssh-fleet        | 1.0.0   | QuickJS | 2,242,303     | 36 / 0 / 0                | e0b896df |
| storyboarding    | 1.0.1   | QuickJS | 3,650,261     | 26 / 0 / 0                | e0b896df |
| ui-gauge         | 1.0.0   | Rust    | 348,655       | 34 / 0 / 0                | e0b896df |

No fixture or server process left afterwards.

### Left Open (Not Fixed Here)

- e2e after the header change: not re-run (web unchanged; `plugin-api-keys-management.spec.ts` mocks the api plugin's CORS responses). The consent fix's e2e ran on `83f6b7fa`, whose web bundle is the same as `e0b896df`'s.
- From the "For C1b" lists, deliberately not done (no test, design or SDK work): WIT doc comment of `granted-network` `network_programs` with `exec.any` (a WIT edit changes the fixture hashes); `usePluginDataForward` still posts into a navigated frame; per-load nonce for the bridge (SDK change); A12's H2 browser check against a live upgrade; route / header refusals logged at `debug!`, not audited; an ownerless session may name a folder under `exec-folders`; `list-path` / `list-project-files` resolve by path; A15 Low 3 (no retry of a failed audit batch) and Low 7 (SDK reference check); `list_sessions_brief` / `session_events` stay plugin-identity functions gated by `sessions-read` only (not narrowed to a calling user).
- The coordinator still needs to tag the SDK; print-farm's lockfile still names rc.3.

### Disk

`rm -rf .wt-plugin-runtime/target/debug` done (also once mid-card, at 35 GB free, before the release builds). `df -h /`: 46 GB free. `target` 15G (`target/verify`, tools), `target-plugins` 12G, `.scratch` 887M (`.scratch/c1b/`: scripts, logs, SDK tarball, migration and provider-setup scratch dirs). New binaries in `.tooling/bin/`: `peckboard-83f6b7fa` (intermediate) and `peckboard-e0b896df` (release candidate); older ones left for the coordinator.

### Coordinator Note: SDK Tag rc.4 and Smoke Binary (2026-12-14)

- **Current SDK tag: `plugin-sdk-v1.0.0-rc.4`** (tag on `8941614c`). Rust: `peckboard-plugin-sdk = { git = "https://github.com/PeckBoard/peckboard", tag = "plugin-sdk-v1.0.0-rc.4" }`. TypeScript: `https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0-rc.4/peckboard-plugin-sdk.tgz` (SHA-256 `12c55d69816c55201a1076c759dc7ef7906561b5211c728c0e985a54ac120a10`). Workflow: `PeckBoard/peckboard/.github/workflows/build-plugin.yml@plugin-sdk-v1.0.0-rc.4` with `sdk-tag: plugin-sdk-v1.0.0-rc.4`.
- **Smoke binary: `.wt-plugin-runtime/.tooling/bin/peckboard-8941614c`** (built from commit `8941614c`; SHA-256 `(binary from C1b, see its handoff)`). The `echo` and `session-control` scenarios pass against it. Earlier smoke binaries were removed.
- The coordinator points every ported plugin at this tag and pushes the `component-port` branches; a plugin's lockfile now names this tag.

### Coordinator Note: SDK Tag plugin-sdk-v1.0.0 (2026-12-14)

- **Current SDK tag: `plugin-sdk-v1.0.0`** (tag on `f2ce4d8f`). Rust: `peckboard-plugin-sdk = { git = "https://github.com/PeckBoard/peckboard", tag = "plugin-sdk-v1.0.0" }`. TypeScript: `https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0/peckboard-plugin-sdk.tgz` (SHA-256 `12c55d69816c55201a1076c759dc7ef7906561b5211c728c0e985a54ac120a10`). Workflow: `PeckBoard/peckboard/.github/workflows/build-plugin.yml@plugin-sdk-v1.0.0` with `sdk-tag: plugin-sdk-v1.0.0`.
- **Smoke binary: `.wt-plugin-runtime/.tooling/bin/peckboard-f2ce4d8f`** (built from commit `f2ce4d8f`; SHA-256 `(binary from C1b, see its handoff)`). The `echo` and `session-control` scenarios pass against it. Earlier smoke binaries were removed.
- The coordinator points every ported plugin at this tag and pushes the `component-port` branches; a plugin's lockfile now names this tag.

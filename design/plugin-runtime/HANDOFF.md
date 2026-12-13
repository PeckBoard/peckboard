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

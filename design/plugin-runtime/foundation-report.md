# Foundation Report

Measurements of REWRITE-PLAN.md A2 Step 5, taken 2026-12-13 on the build box with `peckboard-plugin-runtime/examples/measure.rs`:

```sh
env CARGO_BUILD_JOBS=8 CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins \
  cargo build --release --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example measure
.wt-plugin-runtime/target-plugins/release/examples/measure \
  peckboard-plugin-runtime/fixtures/echo.wasm peckboard-plugin-runtime/fixtures/sdk-rust.wasm peckboard-plugin-runtime/fixtures/sdk-ts.wasm --runs 5
```

Machine: Linux x86_64, 64 CPUs, shared with the live Peckboard and other work. Load average (1 / 5 / 15 min) 11.46 / 16.14 / 18.10 before and 11.99 / 16.10 / 18.07 after the runs, i.e. about a quarter of the CPUs busy. Wasmtime 51.0.1, Cranelift, release build; the measuring process drives the plugin runtime from a 2-worker Tokio runtime.

## Results (5 Runs; Median / Worst)

| Figure                                          | `echo.wasm` (Rust, A1) | `sdk-rust.wasm` (Rust SDK) | `sdk-ts.wasm` (TypeScript SDK) |
| ----------------------------------------------- | ---------------------- | -------------------------- | ------------------------------ |
| Component size                                  | 218,594 B (0.22 MB)    | 144,038 B (0.14 MB)        | 12,127,486 B (12.13 MB)        |
| Cold compile (empty code cache)                 | 58.4 / 62.1 ms         | 24.8 / 28.2 ms             | 1326 / 1359 ms                 |
| Cached load (`.cwasm` on disk)                  | 1.42 / 2.38 ms         | 0.89 / 1.03 ms             | 58.2 / 59.6 ms                 |
| New instance (instantiate + `init`, cache warm) | 0.28 / 0.39 ms         | 0.31 / 0.37 ms             | 4.37 / 5.31 ms                 |
| Pooled call overhead (one `echo` call)          | 47.8 / 58.7 µs         | 39.3 / 51.8 µs             | 117 / 152 µs                   |
| Resident memory per idle instance               | 0.05 / 0.11 MiB        | 0.03 / 0.03 MiB            | 2.27 / 2.35 MiB                |
| Initial linear memory (declared)                | 17 pages (1.06 MiB)    | 17 pages (1.06 MiB)        | 145 pages (9.06 MiB)           |

How each figure is taken:

- **Cold compile**: `PluginHost::load` with an empty cache directory and the process-wide compiled-component map cleared (`clear_memory_cache`): manifest read, Cranelift compile, cache write, import / export checks, pre-link.
- **Cached load**: the same with the `.cwasm` file present (read into memory and deserialized, never mapped).
- **New instance**: `Plugin::warm` on a freshly loaded plugin: instantiation plus the guest's `init` (the TypeScript `init` also makes one `log` host call; the Rust SDK fixture's too).
- **Pooled call overhead**: mean of 200 sequential `echo` calls on an idle pooled instance, end to end from the caller (spawn on the plugin runtime, guest call, JSON in and out).
- **Resident memory per idle instance**: growth of the process's resident set (`/proc/self/statm`) after 8 overlapping calls created 8 instances that then sit idle, divided by 8. Pages of the initial memory image that an instance never writes are shared copy-on-write between instances, so this is the marginal cost of an instance after light calls; a plugin that fills its heap pays more, up to its `memory_mib` budget. The declared initial linear memory (from the component) is the size each instance starts with, mostly untouched.

## Consequences

- **TypeScript idle instances stay far below 64 MB** (2.3 MiB marginal, 9 MiB initial linear memory), so the plan's default cap of `concurrency` 2 for TypeScript plugins **does not apply**; TypeScript plugins use the manifest's `concurrency` like Rust ones.
- A TypeScript plugin costs about 1.3 s of compile on first install or engine change, and about 58 ms per load from the code cache; boot with 16 TypeScript plugins spends about 1 s loading from the cache (in parallel on the plugin runtime it is less). The compiled-code cache is therefore worth keeping warm across restarts (A7 evicts on uninstall / upgrade only).
- New instances are cheap enough (≤ 5.3 ms worst for TypeScript, < 0.4 ms for Rust) that growing a pool under load needs no pre-warming beyond the existing one-instance warm.
- Per-call overhead is 40-120 µs, small against any host operation that touches the database or the network.
- Component size: TypeScript components are about 12 MB each (SpiderMonkey); 16 of them are about 195 MB of registry downloads and disk. The QuickJS backend would be about 1.4 MB but cannot build the contract today (`experiments/ts-toolchain.md`).

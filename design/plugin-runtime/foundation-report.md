# Foundation Report

Measurements of REWRITE-PLAN.md A2 Step 5, taken 2026-12-13 on the build box with `peckboard-plugin-runtime/examples/measure.rs` (A2; QuickJS column and the real-plugin table added by A2c the same day):

```sh
env CARGO_BUILD_JOBS=8 CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_TARGET_DIR=/home/infra/peckboard/.wt-plugin-runtime/target-plugins \
  cargo build --release --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --example measure
.wt-plugin-runtime/target-plugins/release/examples/measure \
  peckboard-plugin-runtime/fixtures/echo.wasm peckboard-plugin-runtime/fixtures/sdk-rust.wasm \
  peckboard-plugin-runtime/fixtures/sdk-ts.wasm peckboard-plugin-runtime/fixtures/sdk-ts-quickjs.wasm --runs 5
```

Machine: Linux x86_64, 64 CPUs, shared with the live Peckboard and other work. Load average (1 / 5 / 15 min) about 11-12 / 16 / 18 during the A2 runs and 23-24 / 26-27 / 18 during the A2c runs (QuickJS column; the StarlingMonkey fixture was re-measured then too: 4.33 / 5.63 ms new instance, 64.2 ms cached load, 1459 ms cold compile, 2.28 MiB idle, i.e. within a few percent of the A2 figures below). Wasmtime 51.0.1, Cranelift, release build; the measuring process drives the plugin runtime from a 2-worker Tokio runtime.

## Results (5 Runs; Median / Worst)

| Figure                                           | `echo.wasm` (Rust, A1) | `sdk-rust.wasm` (Rust SDK) | `sdk-ts.wasm` (TypeScript SDK, StarlingMonkey) | `sdk-ts-quickjs.wasm` (TypeScript SDK, QuickJS, default) |
| ------------------------------------------------ | ---------------------- | -------------------------- | ---------------------------------------------- | -------------------------------------------------------- |
| Component size                                   | 218,594 B (0.22 MB)    | 144,038 B (0.14 MB)        | 12,127,486 B (12.13 MB)                        | 1,578,815 B (1.58 MB)                                    |
| Cold compile (empty code cache)                  | 58.4 / 62.1 ms         | 24.8 / 28.2 ms             | 1326 / 1359 ms                                 | 258 / 335 ms                                             |
| Cached load (`.cwasm` on disk)                   | 1.42 / 2.38 ms         | 0.89 / 1.03 ms             | 58.2 / 59.6 ms                                 | 5.32 / 6.21 ms                                           |
| New instance (instantiate + `setup`, cache warm) | 0.28 / 0.39 ms         | 0.31 / 0.37 ms             | 4.37 / 5.31 ms                                 | 0.76 / 0.82 ms                                           |
| Pooled call overhead (one `echo` call)           | 47.8 / 58.7 µs         | 39.3 / 51.8 µs             | 117 / 152 µs                                   | 52.0 / 68.5 µs                                           |
| Resident memory per idle instance                | 0.05 / 0.11 MiB        | 0.03 / 0.03 MiB            | 2.27 / 2.35 MiB                                | 0.46 / 0.46 MiB                                          |
| Initial linear memory (declared)                 | 17 pages (1.06 MiB)    | 17 pages (1.06 MiB)        | 145 pages (9.06 MiB)                           | 24 pages (1.5 MiB)                                       |

### Real Plugin Code (A2c)

The unported print-farm sources (whole module graph, including its 709 KB three.js page bundle) behind a stub entry, built with `peck-plugin-build` per backend (`experiments/ts-toolchain.md`, "Real-Plugin Probes"). Load average about 14-15 / 24 / 17.

| Figure                            | print-farm, StarlingMonkey | print-farm, QuickJS |
| --------------------------------- | -------------------------- | ------------------- |
| Component size                    | 20,126,760 B (above 15 MB) | 7,163,773 B         |
| Cold compile                      | 1314 / 1384 ms             | 224 / 230 ms        |
| Cached load                       | 56.1 / 79.9 ms             | 17.3 / 18.4 ms      |
| New instance                      | 6.45 / 9.67 ms             | 3.19 / 4.97 ms      |
| Pooled call overhead              | 98.6 / 115 µs              | 49.6 / 64.4 µs      |
| Resident memory per idle instance | 3.03 / 3.13 MiB            | 1.58 / 1.59 MiB     |
| Page route (735 KB response)      | out of memory at 128 MiB   | ok at 128 MiB       |

How each figure is taken:

- **Cold compile**: `PluginHost::load` with an empty cache directory and the process-wide compiled-component map cleared (`clear_memory_cache`): manifest read, Cranelift compile, cache write, import / export checks, pre-link.
- **Cached load**: the same with the `.cwasm` file present (read into memory and deserialized, never mapped).
- **New instance**: `Plugin::warm` on a freshly loaded plugin: instantiation plus the guest's `setup` (the TypeScript `setup` also makes one `log` host call; the Rust SDK fixture's too).
- **Pooled call overhead**: mean of 200 sequential `echo` calls on an idle pooled instance, end to end from the caller (spawn on the plugin runtime, guest call, JSON in and out).
- **Resident memory per idle instance**: growth of the process's resident set (`/proc/self/statm`) after 8 overlapping calls created 8 instances that then sit idle, divided by 8. Pages of the initial memory image that an instance never writes are shared copy-on-write between instances, so this is the marginal cost of an instance after light calls; a plugin that fills its heap pays more, up to its `memory_mib` budget. The declared initial linear memory (from the component) is the size each instance starts with, mostly untouched.

## Consequences

- **TypeScript idle instances stay far below 64 MB** on both backends (QuickJS 0.46 MiB, StarlingMonkey 2.3 MiB marginal), so the plan's default cap of `concurrency` 2 for TypeScript plugins **does not apply**; TypeScript plugins use the manifest's `concurrency` like Rust ones.
- **Default backend QuickJS** (A2c): components about 8x smaller (1.6 MB against 12 MB for the fixture, 7.2 MB against 20.1 MB for print-farm), cached load about 10x faster (5 ms against 58-64 ms), new instances 5x faster, a fifth of the idle memory. 16 TypeScript plugins load from the cache in well under 0.3 s.
- With StarlingMonkey a TypeScript plugin costs about 1.3 s of compile on first install or engine change (QuickJS about 0.25 s); the compiled-code cache stays worth keeping warm across restarts (A7 evicts on uninstall / upgrade only).
- New instances are cheap enough (≤ 10 ms worst for any TypeScript build measured, < 0.4 ms for Rust) that growing a pool under load needs no pre-warming beyond the existing one-instance warm.
- Per-call overhead is 40-130 µs, small against any host operation that touches the database or the network.
- A large plugin on StarlingMonkey can exceed the 15 MB component size the plan uses as a limit (print-farm: 20.1 MB) and needs a `memory_mib` above 128 for large responses; plugins that switch to StarlingMonkey should check both.

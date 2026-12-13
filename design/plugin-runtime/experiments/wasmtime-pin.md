# Experiment: Wasmtime Pin

**Result: demonstrated.** `peckboard-plugin-runtime` pins `wasmtime`, `wasmtime-wasi` and `wasmtime-wasi-io` to `=51.0.1`.

## Question

Which Wasmtime line is in support on the start day (2026-12-13), is not affected by RUSTSEC-2026-0634 / RUSTSEC-2026-0637, builds with the box's toolchain, and keeps `aws-lc-sys` out of the tree?

## Evidence

- Release policy (<https://docs.wasmtime.dev/stability-release.html>, read 2026-12-13): a major release on the 20th of each month; releases are supported for 2 months, every 12th release (24, 36, 48) is LTS for 24 months; release candidates get no advisories and "should never be a permanent dependency".
- Supported on 2026-12-13: 51 (released 2026-11-20), 50 (EOL 2026-12-20, one week away), LTS 48 and 36. `52.0.0-rc.1` exists (2026-12-05) and is excluded as a release candidate; it also needs Rust 1.98 (`rust_version` on crates.io), and the box has rustc 1.97.1.
- RUSTSEC-2026-0634 (Cranelift spillslot offsets) and RUSTSEC-2026-0637 (Cranelift jump offsets), both CVSS 9.8, patched in `>=36.0.24 <37`, `>=48.0.11 <49`, `>=50.0.4 <51`, `>=51.0.1` (rustsec.org, read 2026-12-13). `51.0.1` (published 2026-12-04) is the newest patched release of the newest supported line.
- `51.0.1` declares `rust_version = 1.97.0`; it builds with rustc 1.97.1 here.
- Choice of 51 over LTS 48: 51 is the newest stable line, so the cards that follow pick up the latest component-model fixes; its support ends 2027-01-20, so the coordinator moves to 52 (or the then-current line) with the next security update. If a long freeze is wanted instead, LTS 48 (`48.0.11`) is the fallback; nothing in the runtime crate uses a 51-only API knowingly.

## Minimal Features

```toml
wasmtime = { version = "=51.0.1", default-features = false, features = [
  "runtime", "cranelift", "component-model", "async", "std",
  "parallel-compilation", "backtrace", "anyhow",
] }
wasmtime-wasi = { version = "=51.0.1", default-features = false, features = ["p2"] }
wasmtime-wasi-io = { version = "=51.0.1", default-features = false }
```

Not enabled: `threads` (so shared memories are refused at compile), `gc`, `component-model-async`, `pooling-allocator`, `cache` (the runtime has its own `<sha256>-<engine>.cwasm` cache), `wat` (only a dev-dependency), `profiling`, `coredump`, `debug-builtins`, `stack-switching`, `winch`, `pulley`. `wasmtime-wasi` without `p1` / `p3`.

## Checks

```text
$ cargo tree --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml -e normal -i aws-lc-sys
error: package ID specification `aws-lc-sys` did not match any packages
```

Direct dependencies (`cargo tree -e normal --depth 1`): peckboard-plugin-manifest 1.0.0-rc.1 (path), serde 1.0.230, serde_json 1.0.157, sha2 0.10.9, thiserror 2.0.21, tokio 1.54.2, tokio-util 0.7.20, tracing 0.1.44, url 2.5.9, wasmtime 51.0.1, wasmtime-wasi 51.0.1, wasmtime-wasi-io 51.0.1.

The server crate still links Wasmtime 50.0.4 through Extism until A5c removes it; the two crates do not share a lockfile.

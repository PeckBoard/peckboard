# Peckboard Mock Plugin

Scripted in-process provider for dev/test scenarios. Native provider crate
that registers the `mock` AI provider with the full mock catalog
(`doc-review`, `echo`, `happy-path`, …) so Peckboard sessions can pick
`mock:*` model ids. A send runs the same scripted `ProviderEvent` sequences
as `src/provider/mock/mod.rs::run_scenario`.

## Build

The crate is bundled into Peckboard as a native library. It also builds as
the signed standalone `peckboard-provider-mock` executable:

```bash
cargo build --release --features provider-executable
# → target/release/peckboard-provider-mock
```

Repository: https://github.com/PeckBoard/mock

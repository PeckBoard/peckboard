# Peckboard Cursor Plugin

Drives sessions through the cursor-agent CLI in print mode. Native provider crate that registers the `cursor` AI provider with the built-in seed catalog (`auto`, Composer, Opus/Sonnet thinking, …); Send drives a real turn: CLI spawn via the host ABI, stream parse, ProviderEvent emit.

## Model Catalog

At runtime this plugin prefers the live CLI/HTTP model list (`discover_models`, default on). Successful discoveries are cached in the plugin data store as a last-good fallback; the compile-time `seed_models()` in `src/models.rs` is the final offline catalog. Refresh checked-in seeds with `scripts/refresh-provider-model-seeds.sh --write` from the repo root.

## Build

The crate is bundled into Peckboard as a native library. It also builds as
the signed standalone `peckboard-provider-cursor` executable:

```bash
cargo build --release --features provider-executable
# → target/release/peckboard-provider-cursor
```

Repository: https://github.com/PeckBoard/cursor

# Peckboard Kimi Plugin

Drives sessions through Moonshot AI's Kimi Code CLI in prompt mode. Native provider crate that registers the `kimi` AI provider with the config-default seed model; Send drives a real turn: CLI spawn via the host ABI, stream parse, ProviderEvent emit.

## Model Catalog

At runtime this plugin prefers the live CLI/HTTP model list (`discover_models`, default on). Successful discoveries are cached in the plugin data store as a last-good fallback; the compile-time `seed_models()` in `src/models.rs` is the final offline catalog. Refresh checked-in seeds with `scripts/refresh-provider-model-seeds.sh --write` from the repo root.

## Build

The crate is bundled into Peckboard as a native library. It also builds as
the signed standalone `peckboard-provider-kimi` executable:

```bash
cargo build --release --features provider-executable
# → target/release/peckboard-provider-kimi
```

Repository: https://github.com/PeckBoard/kimi

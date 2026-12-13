# Peckboard Claude Plugin

Drives sessions via the Claude CLI in stream-json mode. Native provider crate that registers the `claude` AI provider with the static seed catalog (Fable 5.1 / 5, Opus 5.5 / 5 / 4.8 / 4.7 / 4.6, Sonnet 5 / 4.6, Haiku 4.5); Send drives a real turn: CLI spawn via the host ABI, stream parse, ProviderEvent emit.

## Model Catalog

At runtime this plugin prefers the live CLI/HTTP model list (`discover_models`, default on). Successful discoveries are cached in the plugin data store as a last-good fallback; the compile-time `seed_models()` in `src/models.rs` is the final offline catalog. Refresh checked-in seeds with `scripts/refresh-provider-model-seeds.sh --write` from the repo root.

## Build

The crate is bundled into Peckboard as a native library. It also builds as
the signed standalone `peckboard-provider-claude` executable:

```bash
cargo build --release --features provider-executable
# → target/release/peckboard-provider-claude
```

Repository: https://github.com/PeckBoard/claude

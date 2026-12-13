# Peckboard Codex Plugin

Drives sessions via the OpenAI Codex CLI (`codex exec --json`). Sign in with ChatGPT under Settings → Codex Accounts. Native provider crate that registers the `codex` AI provider with the built-in seed catalog (`gpt-5.6-luna`, `gpt-5.6-terra`, …); Send drives a real turn: CLI spawn via the host ABI, stream parse, ProviderEvent emit.

## Model Catalog

At runtime this plugin prefers the live CLI/HTTP model list (`discover_models`, default on). Successful discoveries are cached in the plugin data store as a last-good fallback; the compile-time `seed_models()` in `src/models.rs` is the final offline catalog. Refresh checked-in seeds with `scripts/refresh-provider-model-seeds.sh --write` from the repo root.

## Build

The crate is bundled into Peckboard as a native library. It also builds as
the signed standalone `peckboard-provider-codex` executable:

```bash
cargo build --release --features provider-executable
# → target/release/peckboard-provider-codex
```

Repository: https://github.com/PeckBoard/codex

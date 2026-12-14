# First-Party Provider Builds and Releases

This directory holds the ten first-party agent providers (`antigravity`, `claude`, `codex`, `cursor`, `gemini`, `grok`, `kimi`, `mock`, `ollama`, `openai-compat`) and their shared crates (`native-host`, `provider-protocol`, `provider-runner`). Providers are trusted native code: they are not WebAssembly plugins and are not covered by the plugin permission model.

Each first-party agent provider is a standalone native Rust package. The same crate supplies its native runner (the signed `peckboard-provider-<id>` executable, built with the `provider-executable` feature) and its bundled fallback compiled into Peckboard. Peckboard calls the native runner over a versioned JSON Lines protocol and supervises agent sessions and CLI processes. A provider reaches core only through the host calls its allow table in `src/provider/crate_provider.rs` lists.

## Build a Provider

Use the selected provider’s Cargo manifest and lockfile. This command builds Mock.

```sh
cargo build --release --locked --manifest-path peck-plugins/mock/Cargo.toml \
  --features provider-executable --bin peckboard-provider-mock
```

The executable goes to `peck-plugins/mock/target/release/`. It has an `.exe` extension on Windows. A Peckboard installation needs a signed release manifest to install it.

## Build Peckboard

The regular server build includes bundled providers so existing installations continue to work offline during the rollout. A core-only build pulls no provider implementations into the server. Build the web bundle before compiling either variant.

```sh
cargo build --release --no-default-features --bin peckboard
```

Add `--features desktop` for a core-only desktop build or `--features bundled-providers` for the standard headless build with fallback providers. On a core-only build, install a compatible signed provider package from Settings → Plugins. Install and verify required packages before replacing a bundled build on an offline installation.

The starter demo requires the Mock package on a core-only build. A cached Mock package can keep serving the demo after Mock is disabled in Plugins.

## Publish a Provider

1. Bump the provider crate's version and refresh its own `Cargo.lock`. Run its standalone tests and the end-to-end provider release test.
2. Set the repository Actions secret `PECKBOARD_PROVIDER_SIGNING_PRIVATE_KEY` to the release Ed25519 private key in PEM form. Set the Actions variable `PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY` to the corresponding 32-byte raw public key in hex. Core release builds embed the public key. Self-hosted operators can explicitly set the public key in the Peckboard service environment.
3. Push a tag such as `provider-mock-0.1.1` matching the provider's manifest. The Provider Release workflow builds that provider, signs its release metadata, publishes the assets, and updates the provider catalog. The workflow's manual entry point builds the same artifacts for a dry run.
4. In Settings → Plugins, upgrade an installed provider. Check the installed provider version and run a turn in an existing session. Roll back and verify the previous version works.

Provider tags leave the server's latest-release channel independent. Installed package versions, provider settings, accounts, and session IDs persist across server restarts. A running turn holds its current implementation until it finishes.

## WebAssembly Plugins

WebAssembly plugins (notifier, ssh-fleet, print-farm, …) are not tracked here. Each lives in its own repository (`https://github.com/PeckBoard/<id>`; `api` is `api-plugin`) and is built against the plugin SDK in `peckboard-plugin-sdk/`. For development they may be cloned into `peck-plugins/<id>/`, which `.gitignore` excludes. The one plugin Peckboard ships inside the binary, `session-control`, is committed as a built component in `peck-plugins-components/` (`scripts/check-plugin-blobs.sh` checks its version). See `docs/plugin-authors.md` for building one and `docs/architecture/plugins.md` for how they run.

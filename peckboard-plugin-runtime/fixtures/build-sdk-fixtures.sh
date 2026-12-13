#!/bin/sh
# Rebuild fixtures/sdk-rust.wasm, fixtures/sdk-ts.wasm (StarlingMonkey) and
# fixtures/sdk-ts-quickjs.wasm (QuickJS) from fixtures/sdk-rust and
# fixtures/sdk-ts with the plugin SDKs, and refresh fixtures/SDK-SOURCE-HASH.
# Needs the wasm32-wasip2 target and Node.js 20+. Run from anywhere.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
runtime=$(dirname "$here")
repo=$(dirname "$runtime")
target=${CARGO_TARGET_DIR:-$repo/target-plugins}
export CARGO_TARGET_DIR="$target"

# The tool packs and checks both components.
cargo build --quiet --manifest-path "$repo/peckboard-plugin-sdk/tool/Cargo.toml"
peck_plugin="$target/debug/peck-plugin"

# Rust: build the cdylib component, then pack.
(cd "$here/sdk-rust" && cargo build --quiet --release --target wasm32-wasip2)
"$peck_plugin" pack "$target/wasm32-wasip2/release/sdk_rust_fixture.wasm" \
  "$here/sdk-rust/manifest.json" -o "$here/sdk-rust.wasm"

# TypeScript: the SDK's own build script (peck-plugin wit, jco componentize,
# pack), once per backend.
(cd "$repo/peckboard-plugin-sdk/ts" && npm ci --no-audit --no-fund)
(cd "$here/sdk-ts" && npm install --no-audit --no-fund --no-save \
  && PECK_PLUGIN="$peck_plugin" npm run build \
  && PECK_PLUGIN="$peck_plugin" npm run build:quickjs)

"$peck_plugin" check "$here/sdk-rust.wasm"
"$peck_plugin" check "$here/sdk-ts.wasm"
"$peck_plugin" check "$here/sdk-ts-quickjs.wasm"
PECK_UPDATE_SDK_FIXTURE_HASH=1 cargo test --quiet --manifest-path "$runtime/Cargo.toml" --test fixture_hash -- committed_sdk_components_match_sources
echo "fixtures/sdk-rust.wasm, fixtures/sdk-ts.wasm, fixtures/sdk-ts-quickjs.wasm and fixtures/SDK-SOURCE-HASH updated"

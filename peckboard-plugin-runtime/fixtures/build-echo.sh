#!/bin/sh
# Rebuild fixtures/echo.wasm from fixtures/echo and refresh SOURCE-HASH.
# Run from anywhere; needs the wasm32-wasip2 target.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
runtime=$(dirname "$here")
repo=$(dirname "$runtime")
target=${CARGO_TARGET_DIR:-$repo/target-plugins}
export CARGO_TARGET_DIR="$target"

(cd "$here/echo" && cargo build --release --target wasm32-wasip2)
cargo run --quiet --manifest-path "$repo/peckboard-plugin-sdk/manifest/Cargo.toml" --example embed -- \
  "$target/wasm32-wasip2/release/echo_fixture.wasm" "$here/echo/manifest.json" "$here/echo.wasm"
PECK_UPDATE_FIXTURE_HASH=1 cargo test --quiet --manifest-path "$runtime/Cargo.toml" --test fixture_hash -- committed_component_matches_sources
echo "fixtures/echo.wasm and fixtures/SOURCE-HASH updated"

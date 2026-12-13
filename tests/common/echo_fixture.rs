//! The runtime crate's `echo` component (`peckboard-plugin-runtime/fixtures/
//! echo.wasm`, id `echo-fixture`) as the server's in-repo plugin fixture.
//!
//! Tests change its manifest (custom section) to the shape they need and
//! install it through [`PluginManager::install`]; grants are made with
//! [`PluginManager::grant`]. In the server's verdict protocol the fixture
//! answers MCP tool calls by running `arguments` as an op (`echo`, `spin`
//! `{ms}`, `call` `{iface, func, input}`, …), HTTP routes with a 200 JSON
//! echo, the terminal hooks with a fixture host, and any other hook with an
//! allow (see the fixture's `src/lib.rs`).
//!
//! Included with `#[path = "common/echo_fixture.rs"] mod echo_fixture;`.

#![allow(dead_code)]

use peckboard::plugin::manager::{GrantDecision, PluginManager, WasmPluginInfo};
use peckboard_plugin_runtime::manifest::{Manifest, read_manifest, write_manifest};

/// The fixture's plugin id.
pub const ECHO_ID: &str = "echo-fixture";

/// The committed fixture component.
pub fn echo_bytes() -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("peckboard-plugin-runtime/fixtures/echo.wasm");
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The fixture's own manifest.
pub fn echo_manifest() -> Manifest {
    read_manifest(&echo_bytes()).expect("fixture manifest")
}

/// The fixture component with its manifest changed by `edit` (validated).
pub fn echo_with(edit: impl FnOnce(&mut Manifest)) -> Vec<u8> {
    let bytes = echo_bytes();
    let mut m = read_manifest(&bytes).expect("fixture manifest");
    edit(&mut m);
    m.validate().expect("edited fixture manifest must validate");
    write_manifest(&bytes, &m).expect("write manifest section")
}

/// Install `wasm` under the id its manifest declares (pending).
pub async fn install(plugins: &PluginManager, wasm: &[u8]) -> WasmPluginInfo {
    let id = read_manifest(wasm).expect("manifest").id;
    plugins.install(&id, wasm).await.expect("install fixture")
}

/// Install `wasm` and grant everything it requests.
pub async fn install_granted(plugins: &PluginManager, wasm: &[u8]) -> WasmPluginInfo {
    let id = install(plugins, wasm).await.name;
    let info = plugins
        .grant(&id, GrantDecision::All)
        .await
        .expect("grant fixture")
        .expect("fixture installed");
    assert_eq!(info.status, "approved", "fixture must run: {info:?}");
    assert_eq!(info.error, None, "fixture setup must succeed");
    info
}

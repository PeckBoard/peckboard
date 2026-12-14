//! An installed component reports the `stability` of the registry entry it
//! was installed from (the component manifest has no such field): recorded
//! by a registry install, forgotten by an install of bare bytes and by
//! uninstall.

#[path = "common/echo_fixture.rs"]
mod echo_fixture;

use peckboard::db::Db;
use peckboard::plugin::hooks::PluginStability;
use peckboard::plugin::manager::PluginManager;

async fn stability_of(plugins: &PluginManager, id: &str) -> PluginStability {
    plugins
        .wasm_plugins()
        .await
        .into_iter()
        .find(|p| p.name == id)
        .unwrap_or_else(|| panic!("{id} in the catalog"))
        .stability
}

#[tokio::test]
async fn registry_stability_is_recorded_and_forgotten() {
    let tmp = tempfile::tempdir().unwrap();
    let plugins = PluginManager::new(tmp.path(), Db::in_memory().unwrap());
    let id = echo_fixture::ECHO_ID;
    let wasm = echo_fixture::echo_bytes();

    echo_fixture::install(&plugins, &wasm).await;
    assert_eq!(stability_of(&plugins, id).await, PluginStability::Stable);

    plugins
        .record_stability(id, PluginStability::Experimental)
        .await
        .unwrap();
    assert_eq!(
        stability_of(&plugins, id).await,
        PluginStability::Experimental
    );

    // Bare bytes (no registry entry) forget it.
    echo_fixture::install(&plugins, &wasm).await;
    assert_eq!(stability_of(&plugins, id).await, PluginStability::Stable);

    // Uninstall forgets it too: a reinstall starts stable.
    plugins
        .record_stability(id, PluginStability::Experimental)
        .await
        .unwrap();
    assert!(plugins.uninstall(id).await.unwrap());
    echo_fixture::install(&plugins, &wasm).await;
    assert_eq!(stability_of(&plugins, id).await, PluginStability::Stable);
}

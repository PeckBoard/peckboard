//! The terminal host resolver over a real component plugin (the runtime
//! crate's `echo` fixture subscribed to `terminal.host.resolve` and
//! `terminal.hosts.list`). Proves the old-permission mapping: resolving and
//! listing hosts needs capability `ssh` (old `ssh`), and the resolved
//! connection may use a vault key by id only when the plugin holds
//! `ssh-keys` (old `ssh_keys`).

#[path = "common/echo_fixture.rs"]
mod echo_fixture;

use std::sync::Arc;

use peckboard::db::Db;
use peckboard::plugin::manager::{GrantDecision, PluginManager};
use peckboard::terminal::{HostResolver, PluginHostResolver};
use peckboard_plugin_runtime::manifest::{Capability, Grant};

async fn manager() -> (Arc<PluginManager>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::in_memory().unwrap();
    let plugins = Arc::new(PluginManager::new(dir.path(), db));
    let wasm = echo_fixture::echo_with(|m| {
        m.hooks.push("terminal.host.resolve".into());
        m.hooks.push("terminal.hosts.list".into());
    });
    echo_fixture::install_granted(&plugins, &wasm).await;
    (plugins, dir)
}

/// Re-grant everything the fixture requests except `without`.
async fn grant_without(plugins: &PluginManager, without: Capability) {
    let mut grant = Grant::full(&echo_fixture::echo_manifest());
    grant.capabilities.remove(&without);
    plugins
        .grant(echo_fixture::ECHO_ID, GrantDecision::Grant(Box::new(grant)))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn ssh_keys_decides_whether_a_resolved_host_may_use_a_vault_key() {
    let (plugins, _dir) = manager().await;
    let resolver = PluginHostResolver::new(plugins.clone());

    // Full grant: `ssh` and `ssh-keys`.
    let host = resolver
        .resolve(echo_fixture::ECHO_ID, "vault-key-1")
        .await
        .expect("granted plugin resolves");
    assert_eq!(host.label, "Fixture host");
    assert_eq!(host.conn["host"], "127.0.0.1");
    assert_eq!(host.conn["auth"]["key_id"], "vault-key-1");
    assert!(host.key_ref_allowed, "ssh-keys granted");
    let hosts = resolver.list_hosts().await;
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(hosts[0].plugin_id, echo_fixture::ECHO_ID);
    assert_eq!(hosts[0].id, "fixture-host");

    // `ssh` without `ssh-keys`: a connection naming a vault key is refused
    // (branch review 2, M1); listing hosts still works.
    grant_without(&plugins, Capability::SshKeys).await;
    let err = resolver
        .resolve(echo_fixture::ECHO_ID, "vault-key-1")
        .await
        .err()
        .expect("a vault key needs ssh-keys");
    assert!(err.contains("ssh-keys"), "{err}");
    assert_eq!(resolver.list_hosts().await.len(), 1);
}

#[tokio::test]
async fn resolving_and_listing_hosts_need_ssh() {
    let (plugins, _dir) = manager().await;
    let resolver = PluginHostResolver::new(plugins.clone());
    grant_without(&plugins, Capability::Ssh).await;

    let err = resolver
        .resolve(echo_fixture::ECHO_ID, "h1")
        .await
        .err()
        .expect("no ssh, no host");
    assert!(err.contains(echo_fixture::ECHO_ID), "{err}");
    assert!(resolver.list_hosts().await.is_empty());
}

//! A14: `scope#granted-network` returns the calling plugin's own effective
//! network grant: what the operator granted (not what the manifest asks
//! for), with the origins of its granted origin settings resolved. It needs
//! no capability, is answered by the guard (never by the host) and is not
//! audited.

mod common;

use common::*;
use peckboard_plugin_runtime::manifest::manifest::SettingDef;
use peckboard_plugin_runtime::manifest::{Capability, Grant, Import, Manifest};
use serde_json::{Value, json};

fn with_printers_and_curl(m: &mut Manifest) {
    m.settings.push(
        serde_json::from_value::<SettingDef>(json!({ "id": "printers", "type": "string_list" }))
            .unwrap(),
    );
    m.network.origin_list_settings.push("printers".into());
    m.exec.programs = vec!["git".into(), "curl".into()];
    m.exec.network_programs = vec!["curl".into()];
}

async fn granted(l: &Loaded) -> Value {
    let out = call_import(&l.plugin, "scope", "granted-network", json!({}))
        .await
        .expect("granted-network");
    serde_json::from_str(&out).unwrap()
}

fn fill_settings(l: &Loaded) {
    l.host.settings.lock().unwrap().insert(
        "base_url".into(),
        "https://Bridge.Example.net/api/v1".into(),
    );
    l.host.lists.lock().unwrap().insert(
        "printers".into(),
        vec![
            "http://192.168.1.20:7125".into(),
            "http://192.168.1.21/".into(),
            "http://192.168.1.20:7125/again".into(),
            "not a url".into(),
            "ftp://192.168.1.22".into(),
        ],
    );
}

#[tokio::test]
async fn the_full_grant_lists_every_granted_host_origin_and_network_program() {
    let l = load_fixture(with_printers_and_curl).await;
    fill_settings(&l);
    let g = granted(&l).await;
    assert_eq!(
        g,
        json!({
            "http": true,
            "hosts": ["api.example.com", "*.example.org"],
            // Origin setting first, then the list in order: normalized,
            // duplicates and entries that are not http(s) origins dropped.
            "origins": [
                "https://bridge.example.net:443",
                "http://192.168.1.20:7125",
                "http://192.168.1.21:80",
            ],
            "loopback": true,
            "lan": true,
            "exec_network": true,
            "network_programs": ["curl"],
            "all_programs_network": false,
        })
    );
    // Answered by the guard: the host never sees it, nothing is audited.
    assert_eq!(l.host.calls_to(Import::GrantedNetwork), 0);
    assert!(
        l.audit
            .events()
            .iter()
            .all(|e| e.import != "scope#granted-network"),
        "{:?}",
        l.audit.events()
    );
}

#[tokio::test]
async fn a_narrowed_grant_returns_the_narrowed_lists() {
    // The operator unticked the printer list, one host pattern, LAN and
    // network for programs; the settings still hold their values.
    let l = load_fixture_granted(with_printers_and_curl, |g| {
        g.network.origin_list_settings.clear();
        g.network.hosts = vec!["api.example.com".into()];
        g.network.lan = false;
        g.capabilities.remove(&Capability::ExecNetwork);
        g.exec_network_programs.clear();
    })
    .await;
    fill_settings(&l);
    let g = granted(&l).await;
    assert_eq!(g["hosts"], json!(["api.example.com"]));
    assert_eq!(g["origins"], json!(["https://bridge.example.net:443"]));
    assert_eq!(g["lan"], json!(false));
    assert_eq!(g["loopback"], json!(true));
    assert_eq!(g["exec_network"], json!(false));
    assert_eq!(g["network_programs"], json!([]));
    assert_eq!(g["all_programs_network"], json!(false));

    // The origin setting unticked too: its value is no longer reported.
    let l = load_fixture_granted(with_printers_and_curl, |g| {
        g.network.origin_settings.clear();
    })
    .await;
    fill_settings(&l);
    let g = granted(&l).await;
    assert_eq!(
        g["origins"],
        json!(["http://192.168.1.20:7125", "http://192.168.1.21:80"])
    );
}

#[tokio::test]
async fn every_program_has_network_when_the_manifest_names_none() {
    let l = load_fixture(|m| m.exec.programs = vec!["git".into(), "curl".into()]).await;
    let g = granted(&l).await;
    assert_eq!(g["exec_network"], json!(true));
    assert_eq!(g["network_programs"], json!(["git", "curl"]));
    assert_eq!(g["all_programs_network"], json!(true));
}

#[tokio::test]
async fn exec_any_reports_the_granted_network_programs() {
    // `exec-any` without `exec`: the guard gives network to the granted
    // subset of `exec.network_programs`, so the reply names it.
    let l = load_fixture_granted(
        |m| {
            with_printers_and_curl(m);
            m.capabilities.insert(Capability::ExecAny);
        },
        |g| {
            g.capabilities.remove(&Capability::Exec);
        },
    )
    .await;
    let g = granted(&l).await;
    assert_eq!(g["exec_network"], json!(true));
    assert_eq!(g["network_programs"], json!(["curl"]));
    assert_eq!(g["all_programs_network"], json!(false));
}

#[tokio::test]
async fn a_refused_plugin_gets_an_empty_grant() {
    let mut m = common::fixture_manifest();
    with_printers_and_curl(&mut m);
    let l = load_with(
        &default_host(),
        fixture_bytes(),
        Some(m),
        Some(Grant::default()),
    )
    .await
    .expect("load with an empty grant");
    fill_settings(&l);
    let g = granted(&l).await;
    assert_eq!(
        g,
        json!({
            "http": false,
            "hosts": [],
            "origins": [],
            "loopback": false,
            "lan": false,
            "exec_network": false,
            "network_programs": [],
            "all_programs_network": false,
        })
    );
    assert_eq!(l.host.calls_to(Import::GrantedNetwork), 0);
}

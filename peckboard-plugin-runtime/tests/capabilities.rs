//! The capability guard, exercised from a real guest.

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use peckboard_plugin_runtime::manifest::{Capability, Import, PathMode, PathRequest};
use peckboard_plugin_runtime::{CallError, GuardLimits, Outcome, PluginHost};
use serde_json::json;

fn denied(r: &Result<String, CallError>) -> String {
    match r {
        Err(CallError::Guest(e)) if e.starts_with("denied: ") => e.clone(),
        other => panic!("expected a denial, got {other:?}"),
    }
}

#[tokio::test]
async fn denied_capability_errors_audits_and_skips_the_host() {
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.capabilities.remove(&Capability::Cards);
        },
    )
    .await;
    let r = call_import(&l.plugin, "cards", "list-cards", json!({})).await;
    assert!(denied(&r).contains("capability 'cards' is not granted"));
    assert_eq!(l.host.calls_to(Import::ListCards), 0);
    let d = l.audit.denials();
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].import, "cards#list-cards");
    assert_eq!(d[0].capability.as_deref(), Some("cards"));
    assert_eq!(d[0].hook, "mcp.tool.invoke");
}

#[tokio::test]
async fn granted_capability_reaches_the_host() {
    let l = load_fixture(|_| {}).await;
    let r = call_import(&l.plugin, "cards", "list-cards", json!({"project": "p"}))
        .await
        .unwrap();
    assert_eq!(r, r#"{"import":"cards#list-cards"}"#);
    assert_eq!(l.host.calls_to(Import::ListCards), 1);
    assert_eq!(
        l.host.last_input(Import::ListCards).unwrap(),
        r#"{"project":"p"}"#
    );
    assert!(l.audit.denials().is_empty());
}

#[tokio::test]
async fn always_allowed_imports_need_no_capability() {
    let l = load_fixture_granted(|_| {}, |g| g.capabilities.clear()).await;
    call_import(
        &l.plugin,
        "log",
        "log",
        json!({"level": "info", "message": "hi"}),
    )
    .await
    .unwrap();
    call_import(&l.plugin, "scope", "caller-scope", json!({}))
        .await
        .unwrap();
    assert!(l.audit.denials().is_empty());
}

#[tokio::test]
async fn settings_write_rules() {
    let l = load_fixture(|_| {}).await;
    let set = |key: &str| json!({"key": key, "value": "x"});
    for (key, why) in [
        ("base_url", "names a network origin"),
        ("api_key", "is secret"),
        ("label", "not plugin_writable"),
        ("undeclared", "not declared"),
    ] {
        let r = call_import(&l.plugin, "settings", "set-plugin-setting", set(key)).await;
        assert!(denied(&r).contains(why), "{key}: {r:?}");
    }
    assert_eq!(l.host.calls_to(Import::SetPluginSetting), 0);
    for key in ["note", "state"] {
        call_import(&l.plugin, "settings", "set-plugin-setting", set(key))
            .await
            .unwrap();
    }
    assert_eq!(l.host.calls_to(Import::SetPluginSetting), 2);
    assert_eq!(l.audit.denials().len(), 4);
}

#[tokio::test]
async fn secret_read_needs_the_secret_grant() {
    let l = load_fixture_granted(|_| {}, |g| g.secrets.clear()).await;
    let r = call_import(
        &l.plugin,
        "settings",
        "get-plugin-setting",
        json!({"key": "api_key"}),
    )
    .await;
    assert!(denied(&r).contains("secret setting 'api_key'"));
    call_import(
        &l.plugin,
        "settings",
        "get-plugin-setting",
        json!({"key": "label"}),
    )
    .await
    .unwrap();
    let l = load_fixture(|_| {}).await;
    call_import(
        &l.plugin,
        "settings",
        "get-plugin-setting",
        json!({"key": "api_key"}),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn http_host_and_address_rules() {
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.network.loopback = false;
            g.network.lan = false;
        },
    )
    .await;
    let get = |url: &str| json!({"url": url});
    call_import(
        &l.plugin,
        "http",
        "http-request",
        get("https://api.example.com/v1"),
    )
    .await
    .unwrap();
    let r = call_import(&l.plugin, "http", "http-request", get("https://evil.com/")).await;
    assert!(denied(&r).contains("not in the network grant"));
    let r = call_import(
        &l.plugin,
        "http",
        "http-request",
        get("http://rebind.example.org/"),
    )
    .await;
    assert!(denied(&r).contains("loopback"), "{r:?}");
    let r = call_import(
        &l.plugin,
        "http",
        "http-request",
        get("http://lan.example.org/"),
    )
    .await;
    assert!(denied(&r).contains("local network"), "{r:?}");
    assert_eq!(l.host.calls_to(Import::HttpRequest), 1);
    let allowed: Vec<_> = l
        .audit
        .events()
        .into_iter()
        .filter(|e| e.outcome == Outcome::Allowed)
        .collect();
    assert_eq!(allowed.len(), 1);
    // `scheme://host:port/path` only (A13: no query string or fragment).
    assert_eq!(allowed[0].detail, "GET https://api.example.com:443/v1");
}

#[tokio::test]
async fn http_origin_from_setting() {
    let l = load_fixture(|_| {}).await;
    l.host
        .settings
        .lock()
        .unwrap()
        .insert("base_url".into(), "http://127.0.0.1:9200/api".into());
    call_import(
        &l.plugin,
        "http",
        "http-request",
        json!({"url": "http://127.0.0.1:9200/_cat"}),
    )
    .await
    .unwrap();
    let r = call_import(
        &l.plugin,
        "http",
        "http-request",
        json!({"url": "http://127.0.0.1:9300/"}),
    )
    .await;
    assert!(denied(&r).contains("not in the network grant"));
}

#[tokio::test]
async fn ssh_host_outside_the_pattern_is_denied() {
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.ssh_hosts = vec!["*.lan".into(), "10.0.0.5:2222".into()];
        },
    )
    .await;
    let conn = |host: &str, port: u16| json!({"host": host, "port": port, "username": "u", "auth": {"password": "p"}, "command": "uptime"});
    call_import(&l.plugin, "ssh", "ssh-exec", conn("box.lan", 22))
        .await
        .unwrap();
    call_import(&l.plugin, "ssh", "ssh-probe", conn("10.0.0.5", 2222))
        .await
        .unwrap();
    for (h, p) in [("box.wan", 22), ("10.0.0.5", 22), ("lan", 22)] {
        let r = call_import(&l.plugin, "ssh", "ssh-exec", conn(h, p)).await;
        assert!(
            denied(&r).contains("outside the granted host patterns"),
            "{h}:{p}"
        );
    }
    // A port the guard cannot read as a port number is refused, not checked as 22.
    for port in [json!("2222"), json!(70000), json!(0), json!(-1)] {
        let input = json!({"host": "box.lan", "port": port, "username": "u", "auth": {"password": "p"}, "command": "uptime"});
        let r = call_import(&l.plugin, "ssh", "ssh-exec", input).await;
        assert!(denied(&r).contains("not a valid port number"), "{port}");
    }
    assert_eq!(l.host.calls_to(Import::SshExec), 1);
    let allowed = l
        .audit
        .events()
        .into_iter()
        .filter(|e| e.outcome == Outcome::Allowed)
        .count();
    assert_eq!(allowed, 2);
}

#[tokio::test]
async fn ssh_vault_key_needs_ssh_keys() {
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.capabilities.remove(&Capability::SshKeys);
        },
    )
    .await;
    let r = call_import(
        &l.plugin,
        "ssh",
        "ssh-exec",
        json!({"host": "box", "username": "u", "auth": {"key_id": "k1"}}),
    )
    .await;
    assert!(denied(&r).contains("ssh-keys"));
}

#[tokio::test]
async fn path_outside_prefix_and_symlink_escape_are_denied() {
    let dir = tempfile::tempdir().unwrap();
    let allowed = dir.path().join("allowed");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let prefix = allowed.to_string_lossy().into_owned();
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.paths = vec![PathRequest {
                prefix: prefix.clone(),
                mode: PathMode::Read,
            }];
        },
    )
    .await;
    let path = |p: &std::path::Path| json!({"path": p.to_string_lossy()});
    call_import(
        &l.plugin,
        "paths",
        "read-path",
        path(&allowed.join("a.txt")),
    )
    .await
    .unwrap();
    let r = call_import(
        &l.plugin,
        "paths",
        "read-path",
        path(&outside.join("b.txt")),
    )
    .await;
    assert!(denied(&r).contains("outside the granted read prefixes"));
    let r = call_import(
        &l.plugin,
        "paths",
        "write-path",
        path(&allowed.join("a.txt")),
    )
    .await;
    assert!(denied(&r).contains("write"));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, allowed.join("link")).unwrap();
        let r = call_import(&l.plugin, "paths", "list-path", path(&allowed.join("link"))).await;
        assert!(denied(&r).contains("outside the granted"), "{r:?}");
    }
    assert_eq!(l.host.calls_to(Import::ReadPath), 1);
    // The host receives the resolved path.
    let input = l.host.last_input(Import::ReadPath).unwrap();
    let canon = std::fs::canonicalize(&allowed).unwrap().join("a.txt");
    assert!(
        input.contains(&*canon.to_string_lossy().replace('\\', "\\\\")),
        "{input}"
    );
}

#[tokio::test]
async fn exec_program_rules() {
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.capabilities.remove(&Capability::ExecAny);
        },
    )
    .await;
    call_import(
        &l.plugin,
        "exec",
        "exec",
        json!({"command": "git", "args": ["status"]}),
    )
    .await
    .unwrap();
    let r = call_import(&l.plugin, "exec", "exec", json!({"command": "python3"})).await;
    assert!(denied(&r).contains("program 'python3' is not granted"));
    let r = call_import(&l.plugin, "exec", "exec-any", json!({"command": "sh"})).await;
    assert!(denied(&r).contains("exec.any"));
    assert_eq!(l.host.calls_to(Import::Exec), 1);
}

#[tokio::test]
async fn host_call_input_limit() {
    let host = PluginHost::builder()
        .resolver(resolver())
        .limits(GuardLimits {
            max_input_bytes: 1024,
            max_output_bytes: 1 << 20,
        })
        .build();
    let l = load_with(&host, fixture_bytes(), None, None).await.unwrap();
    let big = "x".repeat(2000);
    let r = call_import(
        &l.plugin,
        "store",
        "store-put",
        json!({"key": "k", "value": big}),
    )
    .await;
    assert!(denied(&r).contains("host-call limit"));
    assert_eq!(l.host.calls_to(Import::StorePut), 0);
}

#[tokio::test]
async fn broker_caps_refuse_the_ninth_request() {
    let l = load_fixture(|m| m.concurrency = 10).await;
    let parked = |p: &std::sync::Arc<peckboard_plugin_runtime::Plugin>| {
        let p = p.clone();
        tokio::spawn(async move {
            call_import(
                &p,
                "http",
                "http-request",
                json!({"url": "https://api.example.com/park"}),
            )
            .await
        })
    };
    let calls: Vec<_> = (0..8).map(|_| parked(&l.plugin)).collect();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while l.host.parked.load(Ordering::SeqCst) < 8 {
        assert!(
            std::time::Instant::now() < deadline,
            "8 requests never parked"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(l.plugin.guard().broker().in_flight(), 8);
    let r = call_import(
        &l.plugin,
        "http",
        "http-request",
        json!({"url": "https://api.example.com/x"}),
    )
    .await;
    assert!(
        denied(&r).contains("too many HTTP requests in flight"),
        "{r:?}"
    );
    l.host.release.notify_waiters();
    for c in calls {
        c.await.unwrap().unwrap();
    }
    assert_eq!(l.plugin.guard().broker().in_flight(), 0);
    assert_eq!(l.plugin.guard().broker().buffered(), 0);
}

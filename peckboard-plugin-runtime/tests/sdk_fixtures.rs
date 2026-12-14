//! Guests built with the plugin SDKs: `fixtures/sdk-rust.wasm` (Rust SDK),
//! `fixtures/sdk-ts.wasm` (TypeScript SDK, StarlingMonkey backend) and
//! `fixtures/sdk-ts-quickjs.wasm` (the same TypeScript sources, QuickJS
//! backend). Rebuild all with `fixtures/build-sdk-fixtures.sh`.
//!
//! These are the qualification checks of the `ts-toolchain` experiment:
//! granted and denied `http`, a store round trip, a deadline and the
//! memory limit, for each SDK and TypeScript backend; plus (A2d)
//! per-instance randomness and the globals plugin code may rely on.

mod common;

use std::time::Duration;

use common::*;
use peckboard_plugin_runtime::manifest::section::read_manifest;
use peckboard_plugin_runtime::manifest::{Capability, Grant, Import, Manifest};
use peckboard_plugin_runtime::{CallError, Outcome};
use serde_json::json;

#[derive(Clone, Copy, Debug)]
enum Sdk {
    Rust,
    Ts,
    TsQuickJs,
}

const ALL: [Sdk; 3] = [Sdk::Rust, Sdk::Ts, Sdk::TsQuickJs];

impl Sdk {
    fn bytes(self) -> Vec<u8> {
        let name = match self {
            Sdk::Rust => "sdk-rust.wasm",
            Sdk::Ts => "sdk-ts.wasm",
            Sdk::TsQuickJs => "sdk-ts-quickjs.wasm",
        };
        let path = format!("{}/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&path)
            .unwrap_or_else(|e| panic!("{path}: {e} (run fixtures/build-sdk-fixtures.sh)"))
    }

    fn manifest(self) -> Manifest {
        read_manifest(&self.bytes()).expect("fixture manifest")
    }
}

async fn load(
    sdk: Sdk,
    edit: impl FnOnce(&mut Manifest),
    grant: impl FnOnce(&mut Grant),
) -> Loaded {
    let mut m = sdk.manifest();
    edit(&mut m);
    let mut g = Grant::full(&m);
    grant(&mut g);
    load_with(&default_host(), sdk.bytes(), Some(m), Some(g))
        .await
        .unwrap_or_else(|e| panic!("{sdk:?}: load: {e}"))
}

fn contract_imports(l: &Loaded) -> Vec<String> {
    l.plugin
        .effective_imports()
        .iter()
        .filter(|i| i.name.starts_with("peckboard:plugin/"))
        .map(|i| format!("{}: {}", i.name, i.functions.join(",")))
        .collect()
}

#[tokio::test]
async fn components_import_only_what_the_manifest_allows() {
    let rust = load(Sdk::Rust, |_| {}, |_| {}).await;
    assert_eq!(
        contract_imports(&rust),
        [
            "peckboard:plugin/store@1.0.0: store-put,store-get",
            "peckboard:plugin/http@1.0.0: http-request",
            "peckboard:plugin/log@1.0.0: log",
        ]
    );
    // TypeScript (A10): only the functions the plugin's code names
    // (`caller_scope` through the fixture's `peckPlugin.imports`), not every
    // function of each requested capability.
    for sdk in [Sdk::Ts, Sdk::TsQuickJs] {
        let ts = load(sdk, |_| {}, |_| {}).await;
        assert_eq!(
            contract_imports(&ts),
            [
                "peckboard:plugin/store@1.0.0: store-put,store-get",
                "peckboard:plugin/http@1.0.0: http-request",
                "peckboard:plugin/scope@1.0.0: caller-scope",
                "peckboard:plugin/log@1.0.0: log",
            ],
            "{sdk:?}"
        );
        check_no_network_wasi(&ts);
    }
    check_no_network_wasi(&rust);
}

fn check_no_network_wasi(l: &Loaded) {
    assert!(
        l.plugin
            .effective_imports()
            .iter()
            .all(|i| !i.name.starts_with("wasi:http") && !i.name.starts_with("wasi:sockets")),
        "{:?}",
        l.plugin.effective_imports()
    );
}

async fn granted_and_denied_http(sdk: Sdk) {
    let l = load(sdk, |_| {}, |_| {}).await;
    let ok = call(
        &l.plugin,
        json!({"op": "http", "url": "https://api.example.com/v1"}),
    )
    .await
    .unwrap_or_else(|e| panic!("{sdk:?}: {e}"));
    assert!(ok.contains("http#http-request"), "{sdk:?}: {ok}");
    let r = call(&l.plugin, json!({"op": "http", "url": "https://evil.com/"})).await;
    assert!(
        matches!(&r, Err(CallError::Guest(e)) if e.contains("denied: ") && e.contains("not in the network grant")),
        "{sdk:?}: {r:?}"
    );
    assert_eq!(l.host.calls_to(Import::HttpRequest), 1, "{sdk:?}");
    let allowed = l
        .audit
        .events()
        .into_iter()
        .filter(|e| e.outcome == Outcome::Allowed)
        .count();
    assert_eq!((allowed, l.audit.denials().len()), (1, 1), "{sdk:?}");

    // The capability itself not granted.
    let l = load(
        sdk,
        |_| {},
        |g| {
            g.capabilities.remove(&Capability::Http);
        },
    )
    .await;
    let r = call(
        &l.plugin,
        json!({"op": "http", "url": "https://api.example.com/v1"}),
    )
    .await;
    assert!(
        matches!(&r, Err(CallError::Guest(e)) if e.contains("capability 'http' is not granted")),
        "{sdk:?}: {r:?}"
    );
    assert_eq!(l.host.calls_to(Import::HttpRequest), 0, "{sdk:?}");
}

#[tokio::test]
async fn rust_http_granted_and_denied() {
    granted_and_denied_http(Sdk::Rust).await;
}

#[tokio::test]
async fn ts_http_granted_and_denied() {
    granted_and_denied_http(Sdk::Ts).await;
}

#[tokio::test]
async fn ts_quickjs_http_granted_and_denied() {
    granted_and_denied_http(Sdk::TsQuickJs).await;
}

async fn store_round_trip(sdk: Sdk) {
    let l = load(sdk, |_| {}, |_| {}).await;
    let r = call(
        &l.plugin,
        json!({"op": "store", "key": "k", "value": {"n": 1, "s": "ü"}}),
    )
    .await
    .unwrap_or_else(|e| panic!("{sdk:?}: {e}"));
    let v: serde_json::Value = serde_json::from_str(&r).unwrap();
    assert_eq!(v, json!({"value": {"n": 1, "s": "ü"}}), "{sdk:?}");
    assert_eq!(l.host.calls_to(Import::StorePut), 1);
    assert_eq!(l.host.calls_to(Import::StoreGet), 1);
}

#[tokio::test]
async fn rust_store_round_trip() {
    store_round_trip(Sdk::Rust).await;
}

#[tokio::test]
async fn ts_store_round_trip() {
    store_round_trip(Sdk::Ts).await;
}

#[tokio::test]
async fn ts_quickjs_store_round_trip() {
    store_round_trip(Sdk::TsQuickJs).await;
}

async fn deadline(sdk: Sdk) {
    let l = load(sdk, |m| m.concurrency = 1, |_| {}).await;
    // Create the instance first, so the deadline measures only the call.
    call(&l.plugin, json!({"op": "echo"})).await.unwrap();
    let start = std::time::Instant::now();
    let r = call_with(&l.plugin, json!({"op": "loop"}), Duration::from_millis(300)).await;
    let took = start.elapsed();
    assert_eq!(r, Err(CallError::Deadline), "{sdk:?}");
    assert!(took < Duration::from_millis(800), "{sdk:?}: {took:?}");
    // The instance was discarded; a fresh one serves the next call.
    assert_eq!(call(&l.plugin, json!({"op": "setups"})).await.unwrap(), "1");
    assert_eq!(l.plugin.instances_created(), 2, "{sdk:?}");
}

#[tokio::test]
async fn rust_deadline() {
    deadline(Sdk::Rust).await;
}

#[tokio::test]
async fn ts_deadline() {
    deadline(Sdk::Ts).await;
}

#[tokio::test]
async fn ts_quickjs_deadline() {
    deadline(Sdk::TsQuickJs).await;
}

async fn memory_limit(sdk: Sdk, budget_mib: u32) {
    let l = load(
        sdk,
        |m| {
            m.memory_mib = budget_mib;
            m.concurrency = 1;
        },
        |_| {},
    )
    .await;
    let small = call(&l.plugin, json!({"op": "alloc", "bytes": 4 << 20})).await;
    assert_eq!(small, Ok((4 << 20).to_string()), "{sdk:?}");
    let big = budget_mib as u64 * 1024 * 1024;
    let r = call(&l.plugin, json!({"op": "alloc", "bytes": big})).await;
    assert!(
        matches!(&r, Err(CallError::Guest(_) | CallError::Trap(_))),
        "{sdk:?}: an allocation of the whole budget must fail: {r:?}"
    );
    // The plugin keeps working (on the same or a fresh instance).
    let r = call(&l.plugin, json!({"op": "echo"})).await;
    assert!(r.is_ok(), "{sdk:?}: {r:?}");
}

#[tokio::test]
async fn rust_memory_limit() {
    memory_limit(Sdk::Rust, 32).await;
}

#[tokio::test]
async fn ts_memory_limit() {
    memory_limit(Sdk::Ts, 128).await;
}

#[tokio::test]
async fn ts_quickjs_memory_limit() {
    memory_limit(Sdk::TsQuickJs, 128).await;
}

#[tokio::test]
async fn verdicts_and_setup() {
    for sdk in ALL {
        let l = load(sdk, |_| {}, |_| {}).await;
        let skip = call(&l.plugin, json!({"op": "verdict"})).await.unwrap();
        assert_eq!(skip, r#"{"verdict":"skip"}"#, "{sdk:?}");
        let cancel = call(&l.plugin, json!({"op": "verdict", "cancel": "no"}))
            .await
            .unwrap();
        assert_eq!(cancel, r#"{"verdict":"cancel","reason":"no"}"#, "{sdk:?}");
        assert_eq!(call(&l.plugin, json!({"op": "setups"})).await.unwrap(), "1");
        // `setup` logged through the always-allowed `log` import.
        assert_eq!(l.host.calls_to(Import::Log), 1, "{sdk:?}");
        let r = call(&l.plugin, json!({"op": "nope"})).await;
        assert!(
            matches!(&r, Err(CallError::Guest(e)) if e.contains("unknown op")),
            "{sdk:?}: {r:?}"
        );
    }
}

/// The fixture's `random` op on a freshly loaded plugin (its own instance).
async fn random_reply(sdk: Sdk) -> serde_json::Value {
    let l = load(sdk, |_| {}, |_| {}).await;
    let r = call(&l.plugin, json!({"op": "random"}))
        .await
        .unwrap_or_else(|e| panic!("{sdk:?}: random: {e}"));
    assert_eq!(l.plugin.instances_created(), 1, "{sdk:?}");
    serde_json::from_str(&r).unwrap_or_else(|e| panic!("{sdk:?}: {e}: {r}"))
}

/// RFC 4122 version 4, lowercase: `xxxxxxxx-xxxx-4xxx-[89ab]xxx-xxxxxxxxxxxx`.
fn is_uuid_v4(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            14 => *c == b'4',
            19 => matches!(c, b'8' | b'9' | b'a' | b'b'),
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

/// Two fresh instances of the same component must not replay one random
/// sequence (a build-time snapshot would, see `experiments/a2c-review.md`).
async fn fresh_instances_get_distinct_randomness(sdk: Sdk) {
    let a = random_reply(sdk).await;
    let b = random_reply(sdk).await;
    let keys: &[&str] = match sdk {
        Sdk::Rust => &["bytes", "hash"],
        Sdk::Ts | Sdk::TsQuickJs => &["math", "uuid", "bytes"],
    };
    for key in keys {
        assert!(!a[key].is_null(), "{sdk:?}: {key} missing: {a}");
        assert_ne!(a[key], b[key], "{sdk:?}: {key} repeats across instances");
    }
    for v in [&a, &b] {
        let bytes = v["bytes"].as_str().unwrap();
        assert_eq!(bytes.len(), 32, "{sdk:?}: {bytes}");
        assert_ne!(bytes, "0".repeat(32), "{sdk:?}");
    }
    if matches!(sdk, Sdk::Ts | Sdk::TsQuickJs) {
        for v in [&a, &b] {
            let uuid = v["uuid"].as_str().unwrap();
            assert!(is_uuid_v4(uuid), "{sdk:?}: not a version-4 UUID: {uuid}");
            let math: Vec<f64> = serde_json::from_value(v["math"].clone()).unwrap();
            assert!(
                math.iter().all(|x| (0.0..1.0).contains(x)),
                "{sdk:?}: {math:?}"
            );
            assert_ne!(math[0], math[1], "{sdk:?}");
        }
    }
}

#[tokio::test]
async fn rust_fresh_instances_get_distinct_randomness() {
    fresh_instances_get_distinct_randomness(Sdk::Rust).await;
}

#[tokio::test]
async fn ts_fresh_instances_get_distinct_randomness() {
    fresh_instances_get_distinct_randomness(Sdk::Ts).await;
}

#[tokio::test]
async fn ts_quickjs_fresh_instances_get_distinct_randomness() {
    fresh_instances_get_distinct_randomness(Sdk::TsQuickJs).await;
}

#[test]
fn uuid_v4_format_check() {
    assert!(is_uuid_v4("0f8fad5b-d9cb-469f-a165-70867728950e"));
    assert!(!is_uuid_v4("0f8fad5b-d9cb-169f-a165-70867728950e"));
    assert!(!is_uuid_v4("0f8fad5b-d9cb-469f-c165-70867728950e"));
    assert!(!is_uuid_v4("0F8FAD5B-D9CB-469F-A165-70867728950E"));
    assert!(!is_uuid_v4("0f8fad5bd9cb469fa16570867728950e"));
}

/// `console`, `URL` and `URLSearchParams` reached through `globalThis`.
async fn globals_through_global_this(sdk: Sdk) {
    let l = load(sdk, |_| {}, |_| {}).await;
    // Create the instance first: its `setup` logs too.
    call(&l.plugin, json!({"op": "echo"})).await.unwrap();
    let logs_before = l.host.calls_to(Import::Log);
    let r = call(&l.plugin, json!({"op": "globals"}))
        .await
        .unwrap_or_else(|e| panic!("{sdk:?}: globals: {e}"));
    let v: serde_json::Value = serde_json::from_str(&r).unwrap();
    assert_eq!(
        v,
        json!({
            "console": "function",
            "sameConsole": true,
            "url": "https://example.com/b?c=1#d",
            "param": "1",
            "query": "a=x+y&b=%C3%BC",
            "crypto": "function",
        }),
        "{sdk:?}"
    );
    if matches!(sdk, Sdk::TsQuickJs) {
        // The SDK's `console` writes through the always-allowed `log`
        // import (StarlingMonkey's own `console` writes to stdout).
        assert_eq!(l.host.calls_to(Import::Log), logs_before + 1, "{sdk:?}");
    }
}

#[tokio::test]
async fn ts_globals_through_global_this() {
    globals_through_global_this(Sdk::Ts).await;
}

#[tokio::test]
async fn ts_quickjs_globals_through_global_this() {
    globals_through_global_this(Sdk::TsQuickJs).await;
}

//! Shared test helpers: the echo fixture, a mock host and load helpers.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use peckboard_plugin_runtime::manifest::section::read_manifest;
use peckboard_plugin_runtime::manifest::{Grant, Import, Manifest};
use peckboard_plugin_runtime::network::StaticResolver;
use peckboard_plugin_runtime::{
    CallError, CallOptions, Cancel, CancelToken, HostApi, HostCx, HostFuture, LoadError, LoadSpec,
    MemoryAudit, Plugin, PluginHost,
};
use tokio::sync::Notify;

pub fn fixture_bytes() -> Vec<u8> {
    std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/echo.wasm"))
        .expect("fixtures/echo.wasm (run fixtures/build-echo.sh)")
}

pub fn fixture_manifest() -> Manifest {
    read_manifest(&fixture_bytes()).expect("fixture manifest")
}

pub fn wat(name: &str) -> Vec<u8> {
    let path = format!("{}/fixtures/wat/{name}", env!("CARGO_MANIFEST_DIR"));
    wat::parse_file(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A minimal valid manifest for WAT components.
pub fn bare_manifest(id: &str) -> Manifest {
    Manifest::from_json(
        serde_json::json!({
            "id": id, "name": id, "version": "0.1.0",
            "hooks": ["mcp.tool.invoke"]
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap()
}

/// What the mock host saw.
#[derive(Default)]
pub struct MockHost {
    pub calls: Mutex<Vec<(Import, String)>>,
    pub parked: AtomicUsize,
    /// Tokens of every parked host call.
    pub tokens: Mutex<Vec<CancelToken>>,
    pub settings: Mutex<HashMap<String, String>>,
    /// List settings (`setting_list`), keyed by setting id.
    pub lists: Mutex<HashMap<String, Vec<String>>>,
    /// Peckboard folders (`folder_path`): id → directory.
    pub folders: Mutex<HashMap<String, String>>,
    /// `store-put` / `store-get` keep values here, keyed by `key`.
    pub store: Mutex<HashMap<String, serde_json::Value>>,
    pub release: Notify,
}
impl MockHost {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn calls_to(&self, import: Import) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(i, _)| *i == import)
            .count()
    }

    pub fn last_input(&self, import: Import) -> Option<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(i, _)| *i == import)
            .map(|(_, s)| s.clone())
    }

    /// How many parked host calls saw their token fire.
    pub fn cancelled(&self) -> usize {
        self.tokens
            .lock()
            .unwrap()
            .iter()
            .filter(|t| t.is_cancelled())
            .count()
    }

    /// Wait until `n` host calls are parked.
    pub async fn wait_parked(&self, n: usize) {
        let deadline = std::time::Instant::now() + HANG_GUARD;
        while self.parked.load(Ordering::SeqCst) < n {
            assert!(
                std::time::Instant::now() < deadline,
                "host calls never parked"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

/// How long the polling waits give a condition before failing: a hang
/// guard only, generous so a loaded machine never fails them.
pub const HANG_GUARD: Duration = Duration::from_secs(60);

/// Wait until `cond` holds (polled every 5 ms), failing after
/// [`HANG_GUARD`].
pub async fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + HANG_GUARD;
    while !cond() {
        assert!(
            std::time::Instant::now() < deadline,
            "never happened: {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

impl HostApi for MockHost {
    fn unhandled<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.calls.lock().unwrap().push((cx.import, input.clone()));
        Box::pin(async move {
            if input.contains("park") {
                // Register as a waiter for `release` before counting the
                // call as parked: a `notify_waiters()` issued as soon as
                // `wait_parked` returns must reach this call.
                let released = self.release.notified();
                tokio::pin!(released);
                released.as_mut().enable();
                self.tokens.lock().unwrap().push(cx.cancel.clone());
                self.parked.fetch_add(1, Ordering::SeqCst);
                tokio::select! {
                    _ = cx.cancel.as_tokio().cancelled() => Err("cancelled".to_string()),
                    _ = released => Ok("{\"released\":true}".to_string()),
                    _ = tokio::time::sleep(Duration::from_secs(30)) => Ok("{}".to_string()),
                }
            } else {
                Ok(format!("{{\"import\":\"{}\"}}", cx.import))
            }
        })
    }
    fn store_put<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.calls.lock().unwrap().push((cx.import, input.clone()));
        let r = serde_json::from_str::<serde_json::Value>(&input)
            .map_err(|e| e.to_string())
            .map(|v| {
                let key = v["key"].as_str().unwrap_or_default().to_string();
                self.store.lock().unwrap().insert(key, v["value"].clone());
                r#"{"ok":true}"#.to_string()
            });
        Box::pin(async move { r })
    }

    fn store_get<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.calls.lock().unwrap().push((cx.import, input.clone()));
        let r = serde_json::from_str::<serde_json::Value>(&input)
            .map_err(|e| e.to_string())
            .map(|v| {
                let key = v["key"].as_str().unwrap_or_default();
                let value = self.store.lock().unwrap().get(key).cloned();
                serde_json::json!({ "value": value }).to_string()
            });
        Box::pin(async move { r })
    }

    fn caller_scope<'a>(&'a self, cx: &'a HostCx, input: String) -> HostFuture<'a> {
        self.calls.lock().unwrap().push((cx.import, input.clone()));
        let tid = format!("{:?}", std::thread::current().id());
        Box::pin(async move { Ok(tid) })
    }

    fn setting_value<'a>(
        &'a self,
        _plugin_id: &'a str,
        key: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
        let v = self.settings.lock().unwrap().get(key).cloned();
        Box::pin(async move { v })
    }

    fn setting_list<'a>(
        &'a self,
        _plugin_id: &'a str,
        key: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>> {
        let v = self
            .lists
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { v })
    }

    fn folder_path<'a>(
        &'a self,
        folder_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
        let v = self.folders.lock().unwrap().get(folder_id).cloned();
        Box::pin(async move { v })
    }
}

pub struct Loaded {
    pub plugin: Arc<Plugin>,
    pub host: Arc<MockHost>,
    pub audit: Arc<MemoryAudit>,
}

pub fn resolver() -> Arc<StaticResolver> {
    Arc::new(
        StaticResolver::default()
            .with("api.example.com", &["93.184.216.34".parse().unwrap()])
            .with("rebind.example.org", &["127.0.0.1".parse().unwrap()])
            .with("lan.example.org", &["192.168.1.20".parse().unwrap()]),
    )
}

pub fn default_host() -> PluginHost {
    PluginHost::builder().resolver(resolver()).build()
}

pub async fn load_with(
    host: &PluginHost,
    bytes: Vec<u8>,
    manifest: Option<Manifest>,
    grant: Option<Grant>,
) -> Result<Loaded, LoadError> {
    let m = manifest.clone().unwrap_or_else(fixture_manifest);
    let grant = grant.unwrap_or_else(|| pinned_grant(&m));
    let api = MockHost::new();
    let audit = Arc::new(MemoryAudit::new());
    let plugin = host
        .load(LoadSpec {
            bytes,
            manifest,
            grant,
            api: api.clone(),
            audit: audit.clone(),
        })
        .await?;
    Ok(Loaded {
        plugin,
        host: api,
        audit,
    })
}

/// A full grant whose two limits are pinned to the manifest's own numbers,
/// as an operator would set them: the tests drive pool sizes and deadlines
/// through the manifest, below the default floors (5 calls, 120 s) that an
/// unset grant would apply (`limits::defaults_*` test those floors).
pub fn pinned_grant(m: &Manifest) -> Grant {
    let mut g = Grant::full(m);
    g.concurrency = Some(m.concurrency);
    g.deadline_secs = Some(m.deadline_secs);
    g
}

/// The fixture with its own manifest, edited by `edit`, and a full grant.
pub async fn load_fixture(edit: impl FnOnce(&mut Manifest)) -> Loaded {
    let mut m = fixture_manifest();
    edit(&mut m);
    load_with(&default_host(), fixture_bytes(), Some(m), None)
        .await
        .expect("load fixture")
}

/// Same, with a grant edited by `edit_grant`.
pub async fn load_fixture_granted(
    edit: impl FnOnce(&mut Manifest),
    edit_grant: impl FnOnce(&mut Grant),
) -> Loaded {
    let mut m = fixture_manifest();
    edit(&mut m);
    let mut g = pinned_grant(&m);
    edit_grant(&mut g);
    load_with(&default_host(), fixture_bytes(), Some(m), Some(g))
        .await
        .expect("load fixture")
}

pub fn op(v: serde_json::Value) -> String {
    v.to_string()
}

pub async fn call(p: &Arc<Plugin>, payload: serde_json::Value) -> Result<String, CallError> {
    p.call(
        "mcp.tool.invoke",
        &payload.to_string(),
        CallOptions::default(),
    )
    .await
}

pub async fn call_with(
    p: &Arc<Plugin>,
    payload: serde_json::Value,
    timeout: Duration,
) -> Result<String, CallError> {
    p.call(
        "mcp.tool.invoke",
        &payload.to_string(),
        CallOptions {
            timeout: Some(timeout),
            context: None,
        },
    )
    .await
}

/// Call one import through the fixture's `call` op.
pub async fn call_import(
    p: &Arc<Plugin>,
    iface: &str,
    func: &str,
    input: serde_json::Value,
) -> Result<String, CallError> {
    let input = match input {
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    };
    call(
        p,
        serde_json::json!({ "op": "call", "iface": iface, "func": func, "input": input }),
    )
    .await
}

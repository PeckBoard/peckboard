//! The plugin manager: the server's facade over the component plugin
//! runtime (`peckboard-plugin-runtime`).
//!
//! Plugins are WebAssembly components of the world `peckboard:plugin`. A
//! component is installed into `<data>/plugins/components/<id>.wasm` as
//! **pending**: its manifest (a custom section) is read and checked, the
//! component compiled and its imports checked against the requested
//! capabilities, but no plugin code runs until the operator grants it
//! capabilities ([`PluginManager::grant`], `POST /api/plugins/{id}/grants`).
//! The grant is stored in `plugin_grants` with the SHA-256 of the exact bytes
//! it was made for. The embedded `session-control` component carries a
//! built-in grant.
//!
//! Calls run on the runtime's own thread pool, one call per instance, a pool
//! of instances per plugin (`concurrency` in the manifest); every host import
//! passes the capability guard before [`ServerHost`] runs it.
//!
//! Dispatch semantics kept from the old runtime: chain hooks
//! ([`PluginManager::dispatch`] and friends) run sequentially across plugins
//! in load order, a modified payload feeding the next plugin and a cancel
//! ending the chain; terminal hooks (HTTP routes, MCP tools) go to the
//! plugin that owns the route or tool. Notifications
//! ([`PluginManager::dispatch_notify`]) go to every subscribed plugin as its
//! own task. [`PluginManager::has_listeners`] reads an atomic bit set, so a
//! hot path with no listener costs one load.
//!
//! Plugin status values (API and `plugin-approval` frames): `pending`
//! (installed, no grant), `approved` (granted and running), `update_pending`
//! (a new version asks for more than its old grant; disabled until the
//! operator accepts the difference), `denied`, `legacy` (an old-runtime
//! `.wasm` moved to `<data>/plugins/legacy/` at boot; needs an update).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use peckboard_plugin_runtime::manifest::hooks::HOOKS;
use peckboard_plugin_runtime::manifest::manifest::SettingDef;
use peckboard_plugin_runtime::manifest::{Capability, Grant, Manifest, read_manifest};
use peckboard_plugin_runtime::{
    AuditSink, CallOptions, LoadSpec, LogAudit, Plugin, PluginHost, ScheduleHandle,
};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use tracing::{info, warn};

use super::api::server_host::{CallScope, LiveSlot, ProviderRegistrySlot, ServerHost};
use super::audit::AuditWriter;
use super::hooks::{
    HTTP_AUTHED_HOOK, HTTP_REQUEST_HOOK, HookResult, MCP_TOOL_INVOKE_HOOK, PluginHttpOutcome,
    PluginHttpResponse, PluginMcpToolEntry, PluginStability, SidebarItemEntry, UiPanelEntry,
    Verdict,
};
use super::permissions;
use crate::db::Db;
use crate::db::crud::{GRANT_DENIED, GRANT_GRANTED};
use crate::plugin::settings::{EnumOption, FieldKind, SettingField, SettingsSchema};

/// First-party plugins whose component ships embedded in the binary, each
/// running under a built-in grant of everything its manifest requests.
pub const FIRST_PARTY_PLUGIN_IDS: &[&str] = &["session-control"];

/// The embedded `session-control` component.
const SESSION_CONTROL_WASM: &[u8] =
    include_bytes!("../../peck-plugins-components/session-control.wasm");

fn embedded_bytes(id: &str) -> Option<&'static [u8]> {
    match id {
        "session-control" => Some(SESSION_CONTROL_WASM),
        _ => None,
    }
}

/// Where a loaded component's bytes come from.
#[derive(Clone)]
enum Source {
    Embedded(&'static [u8]),
    File(PathBuf),
}

impl Source {
    fn bytes(&self) -> std::io::Result<Vec<u8>> {
        match self {
            Source::Embedded(b) => Ok(b.to_vec()),
            Source::File(p) => std::fs::read(p),
        }
    }
}

/// Plugin status values on the API and in `plugin-approval` frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginStatus {
    /// Installed; no grant yet. No plugin code has run.
    Pending,
    /// Granted and running.
    Approved,
    /// A new version requests more than the old grant; disabled until the
    /// operator accepts the difference.
    UpdatePending,
    /// The operator denied it.
    Denied,
    /// An old-runtime plugin file moved aside at boot; needs an update.
    Legacy,
}

impl PluginStatus {
    /// The wire string.
    pub fn as_str(self) -> &'static str {
        match self {
            PluginStatus::Pending => "pending",
            PluginStatus::Approved => "approved",
            PluginStatus::UpdatePending => "update_pending",
            PluginStatus::Denied => "denied",
            PluginStatus::Legacy => "legacy",
        }
    }
}

/// What the operator decides for a plugin.
#[derive(Clone, Debug)]
pub enum GrantDecision {
    /// Grant exactly this (must be within what the manifest requests).
    Grant(Box<Grant>),
    /// Grant everything the manifest requests.
    All,
    /// Deny: the plugin stays installed and inert.
    Deny,
}

/// Per-plugin call counters for the catalog. Updated around every call and
/// read without locks.
#[derive(Default)]
struct CallStats {
    calls: AtomicU64,
    errors: AtomicU64,
    busy_micros: AtomicU64,
    last_call_micros: AtomicU64,
    last_call_unix_ms: AtomicU64,
}

impl CallStats {
    fn record(&self, elapsed: Duration, failed: bool) {
        let micros = elapsed.as_micros().min(u64::MAX as u128) as u64;
        self.calls.fetch_add(1, Ordering::Relaxed);
        if failed {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        self.busy_micros.fetch_add(micros, Ordering::Relaxed);
        self.last_call_micros.store(micros, Ordering::Relaxed);
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        self.last_call_unix_ms.store(now_ms, Ordering::Relaxed);
    }
}

/// Per-plugin usage and instance-pool state the `/api/plugins` catalog
/// reports (the plugin's activity block in Settings).
#[derive(Debug, Clone, Serialize, Default)]
pub struct WasmPluginStats {
    pub calls: u64,
    pub errors: u64,
    /// Most calls the plugin may run at once: its instance pool size (the
    /// manifest's `concurrency`, or less when the grant lowers it). 0 when
    /// not running.
    pub pool_size: u64,
    /// Instances alive now, idle or in a call.
    pub instances_live: u64,
    /// Instances in a call now.
    pub instances_busy: u64,
    /// Instances started since the plugin started (a trapped or timed-out
    /// instance is replaced by a new one).
    pub instances_created: u64,
    /// Total wall-clock time spent in calls, milliseconds.
    pub busy_ms: u64,
    pub last_call_ms: Option<u64>,
    pub last_call_at: Option<String>,
    /// Component size in bytes.
    pub component_bytes: u64,
}

/// One installed plugin in the `/api/plugins` catalog.
#[derive(Debug, Clone, Serialize)]
pub struct WasmPluginInfo {
    /// The plugin id.
    pub name: String,
    pub description: String,
    pub version: String,
    /// Source repository (components carry none; empty).
    pub repository: String,
    /// Hooks the plugin subscribes to.
    pub hooks: Vec<String>,
    /// Capabilities the manifest requests.
    pub permissions: Vec<String>,
    /// Capabilities granted (empty unless approved).
    pub granted: Vec<String>,
    /// Everything the manifest requests, with parameters (hosts, programs,
    /// paths, SSH hosts, secrets): the grant that would give it all.
    pub request: Option<Grant>,
    /// The grant in force, with parameters (`approved` only).
    pub grant: Option<Grant>,
    /// `update_pending`: the stored grant of the previous version, so the
    /// operator sees the difference to accept.
    pub previous_grant: Option<Grant>,
    /// What the manifest declares beyond capabilities (shown at consent).
    pub declarations: Declarations,
    /// For a plugin that requests `exec` / `exec.any`: what this system
    /// does not enforce for its programs.
    pub enforcement: Option<ExecEnforcement>,
    /// Ships inside the binary with a built-in grant.
    pub embedded: bool,
    pub settings_schema: SettingsSchema,
    /// One of the [`PluginStatus`] strings.
    pub status: &'static str,
    /// Why the plugin is not running as expected (setup failure, a manifest
    /// that no longer loads).
    pub error: Option<String>,
    pub stability: PluginStability,
    pub stats: WasmPluginStats,
}

/// Manifest declarations shown at consent next to the capabilities.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Declarations {
    pub mcp_tools: Vec<String>,
    /// `"<METHOD> <path>"`.
    pub public_routes: Vec<String>,
    pub authed_routes: Vec<String>,
    /// Number of UI items (pages, panels).
    pub ui_items: usize,
    /// Origins plugin pages may connect to (`ui.connect`).
    pub ui_connect: Vec<String>,
    /// Plugin pages may open popups (`ui.popups`).
    pub ui_popups: bool,
    /// `(name, every_secs)` of each manifest schedule.
    pub schedules: Vec<(String, u32)>,
    pub concurrency: u8,
    pub memory_mib: u32,
    pub deadline_secs: u32,
    /// Capabilities requested only to receive hook payloads (manifest
    /// `hooks_only`): the plugin cannot call any of their functions.
    pub hooks_only: Vec<Capability>,
    /// Requested path prefixes that contain (or lie inside) Peckboard's
    /// data directory. Such a grant is clipped: nothing inside the data
    /// directory is ever reachable (consent says so).
    pub paths_clipped: Vec<String>,
}

impl Declarations {
    fn of(m: &Manifest, data_dir: &Path) -> Declarations {
        let route = |r: &peckboard_plugin_runtime::manifest::manifest::RouteDecl| {
            format!("{} {}", r.method, r.path)
        };
        let protected =
            peckboard_plugin_runtime::paths::resolve_protected(&[data_dir.to_path_buf()]);
        Declarations {
            mcp_tools: m.mcp_tools.iter().map(|t| t.name.clone()).collect(),
            public_routes: m.routes.public.iter().map(route).collect(),
            authed_routes: m.routes.authed.iter().map(route).collect(),
            ui_items: m.ui.items.len(),
            ui_connect: m.ui.connect.clone(),
            ui_popups: m.ui.popups,
            schedules: m
                .schedules
                .iter()
                .map(|s| (s.name.clone(), s.every_secs))
                .collect(),
            concurrency: m.concurrency,
            memory_mib: m.memory_mib,
            deadline_secs: m.deadline_secs,
            hooks_only: m.hooks_only.iter().copied().collect(),
            paths_clipped: m
                .paths
                .iter()
                .filter(|p| {
                    peckboard_plugin_runtime::paths::overlaps_protected(&p.prefix, &protected)
                })
                .map(|p| p.prefix.clone())
                .collect(),
        }
    }
}

/// What this system enforces for the programs of a plugin that requests
/// `exec` or `exec.any` (`sandbox::plugin_exec::enforcement`).
#[derive(Debug, Clone, Serialize)]
pub struct ExecEnforcement {
    /// An OS sandbox exists. `false`: programs are refused unless the
    /// operator allows this plugin to run them unsandboxed (full access).
    pub sandbox: bool,
    pub platform: &'static str,
    /// Landlock ABI (0 = none).
    pub abi: i32,
    /// Parts of the exec profile not enforced on this system for this
    /// plugin (network parts drop out when `exec-network` is requested).
    pub not_enforced: Vec<NotEnforced>,
    /// Limits that stay open by design on every system (the process list;
    /// with `exec-home-read`, the whole home directory), in plain words.
    pub limits: Vec<KnownLimit>,
}

/// One part of the exec profile this system does not enforce.
#[derive(Debug, Clone, Serialize)]
pub struct NotEnforced {
    pub part: crate::sandbox::plugin_exec::Part,
    pub description: &'static str,
}

/// One limit of the exec profile that stays open by design.
#[derive(Debug, Clone, Serialize)]
pub struct KnownLimit {
    pub limit: crate::sandbox::plugin_exec::Limit,
    pub description: &'static str,
}

/// The system's enforcement, probed once.
fn system_enforcement() -> &'static crate::sandbox::plugin_exec::Enforcement {
    static E: OnceLock<crate::sandbox::plugin_exec::Enforcement> = OnceLock::new();
    E.get_or_init(crate::sandbox::plugin_exec::enforcement)
}

/// The enforcement gaps of a manifest's programs, `None` when it requests
/// no program capability. Network parts drop out when `exec-network` is
/// granted (or, before a grant, requested).
fn exec_enforcement(m: &Manifest, grant: Option<&Grant>) -> Option<ExecEnforcement> {
    if !(m.requests(Capability::Exec) || m.requests(Capability::ExecAny)) {
        return None;
    }
    let network = match grant {
        Some(g) => g.has(Capability::ExecNetwork),
        None => m.requests(Capability::ExecNetwork),
    };
    let home_read = match grant {
        Some(g) => g.has(Capability::ExecHomeRead),
        None => m.requests(Capability::ExecHomeRead),
    };
    let e = system_enforcement();
    Some(ExecEnforcement {
        sandbox: e.sandbox,
        platform: e.platform,
        abi: e.abi,
        not_enforced: e
            .not_enforced_for(network)
            .into_iter()
            .map(|part| NotEnforced {
                part,
                description: part.description(),
            })
            .collect(),
        limits: crate::sandbox::plugin_exec::known_limits(home_read)
            .into_iter()
            .map(|limit| KnownLimit {
                limit,
                description: limit.description(),
            })
            .collect(),
    })
}

/// One plugin known to the manager.
#[derive(Clone)]
struct Entry {
    id: String,
    manifest: Arc<Manifest>,
    sha256: String,
    source: Source,
    size: u64,
    status: PluginStatus,
    embedded: bool,
    /// The grant in force (`Approved` only).
    grant: Option<Grant>,
    /// `UpdatePending`: the grant stored for the previous version.
    previous_grant: Option<Grant>,
    plugin: Option<Arc<Plugin>>,
    error: Option<String>,
    stats: Arc<CallStats>,
    schedules: Vec<Arc<ScheduleHandle>>,
}

impl Entry {
    fn active(&self) -> Option<&Arc<Plugin>> {
        if self.status == PluginStatus::Approved {
            self.plugin.as_ref()
        } else {
            None
        }
    }

    fn subscribes(&self, hook: &str) -> bool {
        self.manifest.hooks.iter().any(|h| h == hook)
    }

    fn granted(&self, cap: Capability) -> bool {
        self.grant.as_ref().is_some_and(|g| g.has(cap))
    }

    fn info(&self, data_dir: &Path) -> WasmPluginInfo {
        let s = &self.stats;
        let calls = s.calls.load(Ordering::Relaxed);
        let last_ms = s.last_call_unix_ms.load(Ordering::Relaxed);
        WasmPluginInfo {
            name: self.id.clone(),
            description: self.manifest.description.clone(),
            version: self.manifest.version.clone(),
            repository: String::new(),
            hooks: self.manifest.hooks.clone(),
            permissions: self
                .manifest
                .capabilities
                .iter()
                .map(|c| c.as_str().to_string())
                .collect(),
            granted: self
                .grant
                .iter()
                .flat_map(|g| g.capabilities.iter().map(|c| c.as_str().to_string()))
                .collect(),
            request: Some(Grant::full(&self.manifest)),
            grant: self.grant.clone(),
            previous_grant: self.previous_grant.clone(),
            declarations: Declarations::of(&self.manifest, data_dir),
            enforcement: exec_enforcement(&self.manifest, self.grant.as_ref()),
            embedded: self.embedded,
            settings_schema: settings_schema(&self.manifest),
            status: self.status.as_str(),
            error: self.error.clone(),
            stats: {
                let pool = self.plugin.as_ref();
                let live = pool.map(|p| p.live_instances() as u64).unwrap_or(0);
                let idle = pool.map(|p| p.idle_instances() as u64).unwrap_or(0);
                WasmPluginStats {
                    calls,
                    errors: s.errors.load(Ordering::Relaxed),
                    pool_size: pool.map(|p| p.pool_size() as u64).unwrap_or(0),
                    instances_live: live,
                    instances_busy: live.saturating_sub(idle),
                    instances_created: pool.map(|p| p.instances_created()).unwrap_or(0),
                    busy_ms: s.busy_micros.load(Ordering::Relaxed) / 1_000,
                    last_call_ms: (calls > 0)
                        .then(|| s.last_call_micros.load(Ordering::Relaxed) / 1_000),
                    last_call_at: (last_ms > 0).then(|| {
                        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(last_ms as i64)
                            .map(|t| t.to_rfc3339())
                            .unwrap_or_default()
                    }),
                    component_bytes: self.size,
                }
            },
            stability: PluginStability::Stable,
        }
    }
}

/// A plugin a dispatch reaches.
struct Target {
    id: String,
    plugin: Arc<Plugin>,
    stats: Arc<CallStats>,
}

/// Bit of a hook in the listener mask.
fn hook_bit(hook: &str) -> Option<u32> {
    HOOKS
        .iter()
        .position(|(h, _)| *h == hook)
        .map(|i| 1u32 << i)
}

/// Process-global plugin manager for fire-and-forget notification hooks.
static NOTIFY_GLOBAL: OnceLock<Arc<PluginManager>> = OnceLock::new();

/// Register the process-wide plugin manager for [`notify`]. Called once from
/// `main.rs` after the manager is created.
pub fn set_notify_global(mgr: Arc<PluginManager>) {
    let _ = NOTIFY_GLOBAL.set(mgr);
}

/// Fire a notification hook on the global plugin manager. No-op when the
/// global has not been set (tests, watchdog). Returns immediately.
pub fn notify(hook: &str, payload: serde_json::Value) {
    if let Some(mgr) = NOTIFY_GLOBAL.get() {
        mgr.dispatch_notify(hook, payload);
    }
}

/// Manages all loaded plugins and dispatches hook calls.
pub struct PluginManager {
    /// Copy-on-write snapshot of every plugin; readers clone the `Arc`.
    entries: RwLock<Arc<Vec<Arc<Entry>>>>,
    /// Bit `i` set when an approved plugin subscribes to `HOOKS[i]`.
    listeners: AtomicU32,
    /// Serializes install / grant / uninstall / load.
    write: tokio::sync::Mutex<()>,
    /// Old-runtime plugin ids found in `<data>/plugins/legacy/`.
    legacy: RwLock<Vec<String>>,
    plugins_dir: PathBuf,
    db: Option<Db>,
    live: LiveSlot,
    provider_runtime: Arc<crate::provider::plugin_provider::PluginProviderRuntime>,
    provider_registry: ProviderRegistrySlot,
    /// The runtime host; built on first load (an `empty()` manager never
    /// starts the plugin thread pool).
    host: OnceLock<PluginHost>,
    /// Manifest schedules run (set by the server loop that drives
    /// `timer.tick`; never under `PECKBOARD_NO_RESUME`).
    schedules_enabled: AtomicBool,
    /// Embedded plugins the crate catalog switched off.
    embedded_off: RwLock<Vec<String>>,
    /// Test override of every schedule's period.
    /// Test override of every schedule's period.
    schedule_period: RwLock<Option<Duration>>,
    /// Batched `plugin_audit` writer (none for an `empty()` manager).
    audit: Option<Arc<AuditWriter>>,
}

impl PluginManager {
    /// Create a new plugin manager. Does not load plugins yet.
    pub fn new(data_dir: &Path, db: Db) -> Self {
        let mut m = PluginManager::empty();
        m.plugins_dir = data_dir.join("plugins");
        m.audit = Some(AuditWriter::start(db.clone()));
        m.db = Some(db);
        m
    }

    /// A plugin manager that hosts no plugins and never loads any (the
    /// watchdog's throwaway `SessionManager`, tests).
    pub fn empty() -> Self {
        PluginManager {
            entries: RwLock::new(Arc::new(Vec::new())),
            listeners: AtomicU32::new(0),
            write: tokio::sync::Mutex::new(()),
            legacy: RwLock::new(Vec::new()),
            plugins_dir: PathBuf::new(),
            db: None,
            live: Arc::new(RwLock::new(None)),
            provider_runtime: Arc::new(
                crate::provider::plugin_provider::PluginProviderRuntime::new(),
            ),
            provider_registry: Arc::new(RwLock::new(None)),
            host: OnceLock::new(),
            schedules_enabled: AtomicBool::new(false),
            embedded_off: RwLock::new(Vec::new()),
            schedule_period: RwLock::new(None),
            audit: None,
        }
    }

    /// The app data dir (`plugins_dir` is `<data_dir>/plugins`).
    pub(crate) fn data_dir(&self) -> PathBuf {
        self.plugins_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.plugins_dir.clone())
    }

    fn components_dir(&self) -> PathBuf {
        self.plugins_dir.join("components")
    }

    /// Shared host-side turn runtime the native crate providers drive.
    pub fn provider_runtime(&self) -> Arc<crate::provider::plugin_provider::PluginProviderRuntime> {
        self.provider_runtime.clone()
    }

    /// Bind the provider registry that `list-models` and provider MCP calls
    /// resolve the catalog from. Stored weakly (providers hold the manager).
    pub fn set_provider_registry(
        &self,
        registry: &Arc<crate::provider::registry::ProviderRegistry>,
    ) {
        if let Ok(mut guard) = self.provider_registry.write() {
            *guard = Some(Arc::downgrade(registry));
        }
    }

    /// The registry bound by [`PluginManager::set_provider_registry`], if any.
    pub(crate) fn bound_provider_registry(
        &self,
    ) -> Option<Arc<crate::provider::registry::ProviderRegistry>> {
        self.provider_registry
            .read()
            .ok()
            .and_then(|g| g.clone())
            .and_then(|w| w.upgrade())
    }

    /// The late-bound [`super::api::LiveHost`], once `set_live_host` has run.
    pub(crate) fn live_host(&self) -> Option<Arc<dyn super::api::LiveHost>> {
        self.live.read().ok().and_then(|g| g.clone())
    }

    /// Bind the live-application bridge. Every loaded and future plugin
    /// sees it (the slot is shared).
    pub fn set_live_host(&self, live: Arc<dyn super::api::LiveHost>) {
        if let Ok(mut guard) = self.live.write() {
            *guard = Some(live);
        }
    }

    fn host(&self) -> &PluginHost {
        self.host.get_or_init(|| {
            PluginHost::builder()
                .cache_dir(self.plugins_dir.join("cache"))
                // No granted path or program working directory reaches the
                // data directory (database, grants, compiled-code cache).
                .protected_dir(self.data_dir())
                .build()
        })
    }

    fn audit_sink(&self) -> Arc<dyn AuditSink> {
        match &self.audit {
            Some(w) => w.clone(),
            None => Arc::new(LogAudit),
        }
    }

    /// Wait until every audit event recorded so far is in `plugin_audit`.
    pub async fn flush_audit(&self) {
        if let Some(w) = &self.audit {
            w.flush().await;
        }
    }

    /// One page of plugin `id`'s audit log, newest first
    /// (`GET /api/plugins/{id}/audit`). Events recorded before the call are
    /// written first, so the page shows what already happened.
    pub async fn audit_log(
        &self,
        id: &str,
        before: Option<i32>,
        outcome: Option<&str>,
        limit: i64,
    ) -> anyhow::Result<Vec<crate::db::models::PluginAuditRow>> {
        let Some(db) = &self.db else {
            return Ok(Vec::new());
        };
        self.flush_audit().await;
        db.list_plugin_audit(id, before, outcome, limit).await
    }

    /// Whether `id` is a plugin this manager knows (installed, embedded or
    /// a legacy file).
    pub fn knows(&self, id: &str) -> bool {
        self.find(id).is_some()
            || self
                .legacy
                .read()
                .map(|g| g.iter().any(|x| x == id))
                .unwrap_or(false)
    }

    /// Audit the operator's writes to plugin `id`'s settings through the
    /// admin settings API. An origin setting (one a network grant names)
    /// takes effect for the plugin's next `http.request` at once (the guard
    /// reads it on every request) and is recorded with its new value; a
    /// secret setting is recorded without its value. Other settings are not
    /// audited.
    pub fn audit_settings_update(
        &self,
        id: &str,
        user: &str,
        updates: &serde_json::Map<String, serde_json::Value>,
    ) {
        let (Some(w), Some(e)) = (&self.audit, self.find(id)) else {
            return;
        };
        for (key, value) in updates {
            let shown = match value {
                serde_json::Value::Null => "cleared".to_string(),
                serde_json::Value::String(s) if s.trim().is_empty() => "cleared".to_string(),
                serde_json::Value::String(s) => format!("set to {s}"),
                other => format!("set to {other}"),
            };
            if e.manifest.is_origin_setting(key) {
                w.record_operator(
                    id,
                    "settings#admin-write",
                    format!("origin setting '{key}' {shown} by operator {user}"),
                );
            } else if e.manifest.setting(key).is_some_and(|d| d.secret) {
                let what = if shown == "cleared" {
                    "cleared"
                } else {
                    "changed"
                };
                w.record_operator(
                    id,
                    "settings#admin-write",
                    format!("secret setting '{key}' {what} by operator {user}"),
                );
            }
        }
    }

    fn snapshot(&self) -> Arc<Vec<Arc<Entry>>> {
        self.entries
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Replace the snapshot and recompute the listener mask.
    fn publish(&self, list: Vec<Arc<Entry>>) {
        let mut mask = 0u32;
        for e in list.iter().filter(|e| e.active().is_some()) {
            for h in &e.manifest.hooks {
                mask |= hook_bit(h).unwrap_or(0);
            }
        }
        match self.entries.write() {
            Ok(mut g) => *g = Arc::new(list),
            Err(e) => *e.into_inner() = Arc::new(list),
        }
        self.listeners.store(mask, Ordering::Release);
    }

    /// Replace (or add) one entry.
    fn put(&self, entry: Entry) {
        let mut list: Vec<Arc<Entry>> = self.snapshot().as_ref().clone();
        match list.iter().position(|e| e.id == entry.id) {
            Some(i) => list[i] = Arc::new(entry),
            None => list.push(Arc::new(entry)),
        }
        self.publish(list);
    }

    fn remove(&self, id: &str) -> Option<Arc<Entry>> {
        let mut list: Vec<Arc<Entry>> = self.snapshot().as_ref().clone();
        let pos = list.iter().position(|e| e.id == id)?;
        let old = list.remove(pos);
        self.publish(list);
        Some(old)
    }

    fn find(&self, id: &str) -> Option<Arc<Entry>> {
        self.snapshot().iter().find(|e| e.id == id).cloned()
    }

    fn targets(&self, hook: &str) -> Vec<Target> {
        self.snapshot()
            .iter()
            .filter(|e| e.subscribes(hook))
            .filter_map(|e| {
                e.active().map(|p| Target {
                    id: e.id.clone(),
                    plugin: p.clone(),
                    stats: e.stats.clone(),
                })
            })
            .collect()
    }

    /// Load a component with `grant` and run its `setup` once.
    async fn start(
        &self,
        id: &str,
        bytes: Vec<u8>,
        grant: Grant,
    ) -> Result<(Arc<Plugin>, Option<String>), String> {
        let Some(db) = self.db.clone() else {
            return Err("this plugin manager cannot run plugins".into());
        };
        // `exec.env`: the names a plugin may set (with its own values) for
        // its programs; `exec.network_programs`: the programs that may
        // connect under `exec-network` (empty: all). The requested
        // capabilities name what the operator left out of the grant in
        // program replies.
        let (exec_env, network_programs, requested) = read_manifest(&bytes)
            .map(|m| (m.exec.env, m.exec.network_programs, m.capabilities))
            .unwrap_or_default();
        let audit = self.audit_sink();
        let api = Arc::new(ServerHost::new(
            db,
            id,
            self.data_dir(),
            grant.clone(),
            exec_env,
            network_programs,
            requested,
            self.live.clone(),
            self.provider_registry.clone(),
            audit.clone(),
        ));
        let plugin = self
            .host()
            .load(LoadSpec {
                bytes,
                manifest: None,
                grant,
                api,
                audit,
            })
            .await
            .map_err(|e| e.to_string())?;
        let setup_error = match plugin.warm().await {
            Ok(()) => None,
            Err(e) => {
                warn!("Plugin '{id}' setup failed: {e}");
                Some(e.to_string())
            }
        };
        Ok((plugin, setup_error))
    }

    fn schedules_for(&self, plugin: &Arc<Plugin>) -> Vec<Arc<ScheduleHandle>> {
        if self.schedules_enabled.load(Ordering::Acquire) {
            self.run_schedules(plugin)
        } else {
            Vec::new()
        }
    }

    fn run_schedules(&self, plugin: &Arc<Plugin>) -> Vec<Arc<ScheduleHandle>> {
        let period = self.schedule_period.read().ok().and_then(|g| *g);
        match period {
            Some(period) => plugin.start_schedules_with(
                plugin
                    .manifest()
                    .schedules
                    .iter()
                    .map(|s| (s.name.clone(), period))
                    .collect(),
            ),
            None => plugin.start_schedules(),
        }
    }

    /// Run every manifest schedule started from now on with `period`
    /// instead of its declared one. Tests only: the manifest minimum is
    /// 5 s.
    #[doc(hidden)]
    pub fn set_schedule_period_for_tests(&self, period: Duration) {
        if let Ok(mut g) = self.schedule_period.write() {
            *g = Some(period);
        }
    }

    /// The schedules running for plugin `id` (empty when none run).
    pub fn schedules_of(&self, id: &str) -> Vec<Arc<ScheduleHandle>> {
        self.find(id)
            .map(|e| e.schedules.clone())
            .unwrap_or_default()
    }

    /// Start manifest schedules for every approved plugin, now and on every
    /// later grant. Called by the server loop that fires `timer.tick`, so
    /// both are off under `PECKBOARD_NO_RESUME`.
    pub async fn enable_schedules(&self) {
        let _w = self.write.lock().await;
        if self.schedules_enabled.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut list: Vec<Arc<Entry>> = self.snapshot().as_ref().clone();
        for slot in list.iter_mut() {
            if let Some(p) = slot.active().cloned()
                && slot.schedules.is_empty()
            {
                let mut e = Entry::clone(slot);
                e.schedules = self.run_schedules(&p);
                *slot = Arc::new(e);
            }
        }
        self.publish(list);
    }

    /// Boot: move old-runtime plugin files aside, load the embedded
    /// components with their built-in grant, and load every installed
    /// component in the state its stored grant puts it in.
    pub async fn load_all(&self) -> anyhow::Result<()> {
        let _w = self.write.lock().await;
        std::fs::create_dir_all(&self.plugins_dir)?;
        std::fs::create_dir_all(self.components_dir())?;
        let moved = move_legacy_files(&self.plugins_dir)?;
        for name in &moved {
            info!("Old-runtime plugin file {name} moved to plugins/legacy/ (needs an update)");
        }
        let legacy = list_legacy(&self.plugins_dir.join("legacy"));
        if let Ok(mut g) = self.legacy.write() {
            *g = legacy;
        }

        let mut list = Vec::new();
        for id in FIRST_PARTY_PLUGIN_IDS {
            match self.load_embedded(id).await {
                Ok(e) => list.push(Arc::new(e)),
                Err(e) => warn!("First-party plugin '{id}' did not load: {e}"),
            }
        }

        let mut files: Vec<PathBuf> = std::fs::read_dir(self.components_dir())?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "wasm"))
            .collect();
        files.sort();
        for path in files {
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if FIRST_PARTY_PLUGIN_IDS.contains(&id.as_str()) || !is_safe_plugin_id(&id) {
                warn!("Ignoring plugin file {}", path.display());
                continue;
            }
            match self.load_installed(&id, &path).await {
                Ok(e) => {
                    info!("Plugin '{id}' loaded: {}", e.status.as_str());
                    list.push(Arc::new(e));
                }
                Err(e) => warn!("Plugin file {} did not load: {e}", path.display()),
            }
        }
        info!("Loaded {} plugin(s)", list.len());
        self.publish(list);
        Ok(())
    }

    async fn load_embedded(&self, id: &str) -> Result<Entry, String> {
        let bytes = embedded_bytes(id).ok_or("no embedded component")?;
        let manifest = read_manifest(bytes).map_err(|e| e.to_string())?;
        if manifest.id != id {
            return Err(format!("embedded component declares id '{}'", manifest.id));
        }
        let grant = Grant::full(&manifest);
        let off = self
            .embedded_off
            .read()
            .map(|g| g.iter().any(|x| x == id))
            .unwrap_or(false);
        let mut entry = Entry {
            id: id.to_string(),
            manifest: Arc::new(manifest),
            sha256: sha256_hex(bytes),
            source: Source::Embedded(bytes),
            size: bytes.len() as u64,
            status: PluginStatus::Denied,
            embedded: true,
            grant: None,
            previous_grant: None,
            plugin: None,
            error: None,
            stats: Arc::default(),
            schedules: Vec::new(),
        };
        if !off {
            let (plugin, error) = self.start(id, bytes.to_vec(), grant.clone()).await?;
            entry.schedules = self.schedules_for(&plugin);
            entry.status = PluginStatus::Approved;
            entry.grant = Some(grant);
            entry.plugin = Some(plugin);
            entry.error = error;
        }
        Ok(entry)
    }

    async fn load_installed(&self, id: &str, path: &Path) -> Result<Entry, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let manifest = read_manifest(&bytes).map_err(|e| e.to_string())?;
        if manifest.id != id {
            return Err(format!("component declares id '{}'", manifest.id));
        }
        let sha = sha256_hex(&bytes);
        let row = match &self.db {
            Some(db) => db.get_plugin_grant(id).await.map_err(|e| e.to_string())?,
            None => None,
        };
        let mut entry = Entry {
            id: id.to_string(),
            manifest: Arc::new(manifest),
            sha256: sha.clone(),
            source: Source::File(path.to_path_buf()),
            size: bytes.len() as u64,
            status: PluginStatus::Pending,
            embedded: false,
            grant: None,
            previous_grant: None,
            plugin: None,
            error: None,
            stats: Arc::default(),
            schedules: Vec::new(),
        };
        let Some(row) = row else {
            return Ok(entry);
        };
        let stored: Option<Grant> = serde_json::from_str(&row.grant_json).ok();
        let same_bytes = row.sha256 == sha;
        let operator_installed = match (&self.db, same_bytes) {
            (Some(db), false) => operator_install_sha(db, id).await.as_deref() == Some(&sha),
            _ => false,
        };
        entry.status = boot_status(
            &row.status,
            same_bytes,
            operator_installed,
            stored.as_ref(),
            &entry.manifest,
        );
        if entry.status == PluginStatus::UpdatePending {
            entry.previous_grant = stored.clone();
        }
        if entry.status == PluginStatus::Approved {
            let grant = stored.unwrap_or_default();
            if !same_bytes
                && let Some(db) = &self.db
                && let Ok(json) = serde_json::to_string(&grant)
            {
                // An operator install within the old grant whose row was
                // not moved yet (the server stopped in between).
                db.set_plugin_grant(id, &sha, GRANT_GRANTED, &json)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            match self.start(id, bytes, grant.clone()).await {
                Ok((plugin, error)) => {
                    entry.schedules = self.schedules_for(&plugin);
                    entry.grant = Some(grant);
                    entry.plugin = Some(plugin);
                    entry.error = error;
                }
                Err(e) => {
                    entry.status = PluginStatus::Pending;
                    entry.error = Some(e);
                }
            }
        }
        Ok(entry)
    }

    /// Switch an embedded plugin on or off (the crate catalog's install /
    /// uninstall of `session-control`). Off unloads it; on loads it again
    /// with its built-in grant.
    pub async fn set_embedded_active(&self, id: &str, active: bool) {
        if !FIRST_PARTY_PLUGIN_IDS.contains(&id) {
            return;
        }
        let _w = self.write.lock().await;
        if let Ok(mut g) = self.embedded_off.write() {
            g.retain(|x| x != id);
            if !active {
                g.push(id.to_string());
            }
        }
        let current = self.find(id);
        let running = current.as_ref().is_some_and(|e| e.active().is_some());
        if running == active && current.is_some() {
            return;
        }
        if let Some(old) = current.as_ref().and_then(|e| e.plugin.clone()) {
            old.unload().await;
        }
        match self.load_embedded(id).await {
            Ok(e) => self.put(e),
            Err(e) => warn!("First-party plugin '{id}' did not load: {e}"),
        }
    }

    // ── Dispatch ─────────────────────────────────────────────────────────

    async fn call(
        &self,
        t: &Target,
        hook: &str,
        payload: &serde_json::Value,
        scope: Option<CallScope>,
    ) -> Result<String, String> {
        let opts = CallOptions {
            timeout: None,
            context: scope.map(|s| s.to_value()),
        };
        let started = Instant::now();
        let r = t.plugin.call(hook, &payload.to_string(), opts).await;
        t.stats.record(started.elapsed(), r.is_err());
        r.map_err(|e| e.to_string())
    }

    async fn chain(
        &self,
        hook: &str,
        payload: serde_json::Value,
        scope: Option<CallScope>,
    ) -> HookResult {
        let mut current = payload;
        for t in self.targets(hook) {
            match self.call(&t, hook, &current, scope.clone()).await {
                Ok(out) => match serde_json::from_str::<Verdict>(&out) {
                    Ok(Verdict::Allow { payload }) => {
                        if let Some(modified) = payload {
                            current = modified;
                        }
                    }
                    Ok(Verdict::Cancel { reason, data }) => {
                        info!("Plugin '{}' cancelled hook '{hook}': {reason}", t.id);
                        return HookResult::Cancelled {
                            plugin: t.id,
                            reason,
                            data,
                        };
                    }
                    Ok(Verdict::Skip) => {}
                    Err(e) => {
                        warn!(
                            "Plugin '{}' returned invalid verdict for hook '{hook}': {e}",
                            t.id
                        )
                    }
                },
                Err(e) => warn!("Plugin '{}' failed on hook '{hook}': {e}", t.id),
            }
        }
        HookResult::Allowed(current)
    }

    /// Dispatch a chain hook to every subscribed plugin, sequentially in load
    /// order. A modified payload feeds the next plugin; a cancel ends the
    /// chain; failures and invalid verdicts count as skip.
    pub async fn dispatch(&self, hook: &str, payload: serde_json::Value) -> HookResult {
        self.chain(hook, payload, None).await
    }

    /// [`Self::dispatch`] under the authority of an authenticated user,
    /// scoped to a session (`session.message.before`): for each plugin call
    /// the user scope is attached, so a plugin granted `user-authority` may
    /// act in the caller's folder while deciding its verdict.
    pub async fn dispatch_scoped(
        &self,
        hook: &str,
        user_id: &str,
        folder_id: Option<String>,
        project_id: Option<String>,
        session_id: Option<String>,
        payload: serde_json::Value,
    ) -> HookResult {
        let scope = CallScope::User {
            user_id: user_id.to_string(),
            folder_id,
            project_id,
            session_id,
        };
        self.chain(hook, payload, Some(scope)).await
    }

    /// A notification under the authority of an authenticated user (no
    /// folder scope); verdicts ignored, failures logged.
    pub async fn dispatch_authed(&self, hook: &str, user_id: &str, payload: serde_json::Value) {
        let scope = CallScope::User {
            user_id: user_id.to_string(),
            folder_id: None,
            project_id: None,
            session_id: None,
        };
        for t in self.targets(hook) {
            if let Err(e) = self.call(&t, hook, &payload, Some(scope.clone())).await {
                warn!("Plugin '{}' failed on authed hook '{hook}': {e}", t.id);
            }
        }
    }

    /// Fire a notification hook: every subscribed plugin gets it as its own
    /// task, so a slow plugin delays nobody. Returns immediately; verdicts
    /// are ignored.
    pub fn dispatch_notify(&self, hook: &str, payload: serde_json::Value) {
        if !self.has_listeners_now(hook) {
            return;
        }
        let payload = Arc::new(payload);
        for t in self.targets(hook) {
            let hook = hook.to_string();
            let payload = payload.clone();
            tokio::spawn(async move {
                let started = Instant::now();
                let r = t
                    .plugin
                    .call(&hook, &payload.to_string(), CallOptions::default())
                    .await;
                t.stats.record(started.elapsed(), r.is_err());
                if let Err(e) = r {
                    warn!("Plugin '{}' failed on notify hook '{hook}': {e}", t.id);
                }
            });
        }
    }

    /// Call `hook` on exactly one plugin and return the payload it answered
    /// with (the terminal host resolver). `Err` when the plugin is not
    /// active, does not subscribe to the hook, lacks `required`, fails,
    /// cancels (the reason is returned) or answers without a payload.
    pub async fn call_plugin_hook(
        &self,
        plugin_id: &str,
        hook: &str,
        required: Capability,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let Some(e) = self.find(plugin_id) else {
            return Err(format!("plugin '{plugin_id}' is not installed"));
        };
        let Some(plugin) = e.active().cloned() else {
            return Err(format!("plugin '{plugin_id}' is not active"));
        };
        if !e.subscribes(hook) {
            return Err(format!("plugin '{plugin_id}' does not handle {hook}"));
        }
        if !e.granted(required) {
            return Err(format!(
                "plugin '{plugin_id}' lacks the '{required}' capability"
            ));
        }
        let t = Target {
            id: e.id.clone(),
            plugin,
            stats: e.stats.clone(),
        };
        let out = self
            .call(&t, hook, &payload, None)
            .await
            .map_err(|err| format!("plugin '{plugin_id}' failed on {hook}: {err}"))?;
        match serde_json::from_str::<Verdict>(&out) {
            Ok(Verdict::Allow {
                payload: Some(payload),
            }) => Ok(payload),
            Ok(Verdict::Cancel { reason, .. }) => Err(reason),
            Ok(_) => Err(format!("plugin '{plugin_id}' gave no answer to {hook}")),
            Err(err) => Err(format!("plugin '{plugin_id}' answered {hook} badly: {err}")),
        }
    }

    /// Call `hook` on every active plugin that subscribes to it and holds
    /// `required`, collecting each `(plugin_id, payload)` answer.
    pub async fn collect_hook(
        &self,
        hook: &str,
        required: Capability,
        payload: serde_json::Value,
    ) -> Vec<(String, serde_json::Value)> {
        let ids: Vec<String> = self
            .snapshot()
            .iter()
            .filter(|e| e.active().is_some() && e.subscribes(hook) && e.granted(required))
            .map(|e| e.id.clone())
            .collect();
        let mut out = Vec::new();
        for id in ids {
            match self
                .call_plugin_hook(&id, hook, required, payload.clone())
                .await
            {
                Ok(answer) => out.push((id, answer)),
                Err(e) => warn!("{e}"),
            }
        }
        out
    }

    /// Whether `plugin_id` is active and was granted `capability`.
    pub async fn plugin_has_permission(&self, plugin_id: &str, capability: Capability) -> bool {
        self.find(plugin_id)
            .is_some_and(|e| e.active().is_some() && e.granted(capability))
    }

    /// Serve a public `/plugin-api/*` request through the plugin that
    /// declares a matching public route (hook `http.request.before`).
    /// `Allow` is the response, `Cancel` a 500, skip tries the next plugin;
    /// no route gives [`PluginHttpOutcome::NoRoute`].
    pub async fn serve_http(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
    ) -> PluginHttpOutcome {
        let targets =
            self.route_targets(HTTP_REQUEST_HOOK, method, path, |m| &m.routes.public, None);
        if targets.is_empty() {
            return PluginHttpOutcome::NoRoute;
        }
        let payload = serde_json::json!({
            "method": method, "path": path, "query": query, "headers": headers, "body": body,
        });
        self.serve(HTTP_REQUEST_HOOK, method, path, targets, payload, None)
            .await
    }

    /// Serve an authenticated `/api/plugin-ui/*` request through the plugin
    /// that declares a matching authed route (hook `http.request.authed`)
    /// and was granted `user-authority`. The call runs with the user's scope
    /// (folder resolved from the `x-peckboard-*-id` headers).
    pub async fn serve_http_authed(
        &self,
        user_id: &str,
        method: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        body: &str,
    ) -> PluginHttpOutcome {
        let targets = self.route_targets(
            HTTP_AUTHED_HOOK,
            method,
            path,
            |m| &m.routes.authed,
            Some(permissions::USER_AUTHORITY),
        );
        if targets.is_empty() {
            return PluginHttpOutcome::NoRoute;
        }
        let payload = serde_json::json!({
            "method": method, "path": path, "query": query, "headers": headers, "body": body,
            "user": { "id": user_id },
        });
        let scope = self.resolve_authed_scope(headers).await;
        let scope = CallScope::User {
            user_id: user_id.to_string(),
            folder_id: scope.folder_id,
            project_id: scope.project_id,
            session_id: scope.session_id,
        };
        self.serve(
            HTTP_AUTHED_HOOK,
            method,
            path,
            targets,
            payload,
            Some(scope),
        )
        .await
    }

    fn route_targets(
        &self,
        hook: &str,
        method: &str,
        path: &str,
        routes: impl Fn(&Manifest) -> &Vec<peckboard_plugin_runtime::manifest::manifest::RouteDecl>,
        required: Option<Capability>,
    ) -> Vec<(Target, BTreeMap<String, String>)> {
        self.snapshot()
            .iter()
            .filter(|e| e.subscribes(hook) && required.is_none_or(|c| e.granted(c)))
            .filter_map(|e| {
                let plugin = e.active()?.clone();
                let params = routes(&e.manifest).iter().find_map(|r| {
                    match_http_route(&format!("{} {}", r.method, r.path), method, path)
                })?;
                Some((
                    Target {
                        id: e.id.clone(),
                        plugin,
                        stats: e.stats.clone(),
                    },
                    params,
                ))
            })
            .collect()
    }

    async fn serve(
        &self,
        hook: &str,
        method: &str,
        path: &str,
        targets: Vec<(Target, BTreeMap<String, String>)>,
        payload: serde_json::Value,
        scope: Option<CallScope>,
    ) -> PluginHttpOutcome {
        for (t, params) in targets {
            let mut req = payload.clone();
            req["params"] = serde_json::json!(params);
            match self.call(&t, hook, &req, scope.clone()).await {
                Ok(out) => match serde_json::from_str::<Verdict>(&out) {
                    Ok(Verdict::Allow { payload }) => {
                        return with_connect(
                            verdict_to_outcome(payload.unwrap_or_default(), &t.id),
                            &t.plugin.manifest().ui.connect,
                        );
                    }
                    Ok(Verdict::Cancel { reason, .. }) => {
                        info!(
                            "Plugin '{}' cancelled route '{method} {path}': {reason}",
                            t.id
                        );
                        return with_connect(
                            error_outcome(500, &reason),
                            &t.plugin.manifest().ui.connect,
                        );
                    }
                    Ok(Verdict::Skip) => {}
                    Err(e) => warn!(
                        "Plugin '{}' returned invalid verdict for '{path}': {e}",
                        t.id
                    ),
                },
                Err(e) => warn!("Plugin '{}' failed serving '{path}': {e}", t.id),
            }
        }
        error_outcome(500, "plugin did not produce a response")
    }

    /// Resolve the folder scope of an authed plugin request from its
    /// headers. Most specific wins: `x-peckboard-session-id`, then
    /// `x-peckboard-project-id`, then `x-peckboard-folder-id`. The folder is
    /// taken from the looked-up row, never from the header; an unknown id
    /// yields an empty scope.
    async fn resolve_authed_scope(&self, headers: &BTreeMap<String, String>) -> AuthedScope {
        let Some(db) = self.db.as_ref() else {
            return AuthedScope::default();
        };
        let header = |name: &str| {
            headers
                .get(name)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        if let Some(sid) = header("x-peckboard-session-id")
            && let Ok(Some(session)) = db.get_session(&sid).await
        {
            return AuthedScope {
                folder_id: Some(session.folder_id),
                project_id: session.project_id,
                session_id: Some(session.id),
            };
        }
        if let Some(pid) = header("x-peckboard-project-id")
            && let Ok(Some(project)) = db.get_project(&pid).await
        {
            return AuthedScope {
                folder_id: Some(project.folder_id),
                project_id: Some(project.id),
                session_id: None,
            };
        }
        if let Some(fid) = header("x-peckboard-folder-id")
            && let Ok(Some(folder)) = db.get_folder(&fid).await
        {
            return AuthedScope {
                folder_id: Some(folder.id),
                project_id: None,
                session_id: None,
            };
        }
        AuthedScope::default()
    }

    fn has_listeners_now(&self, hook: &str) -> bool {
        hook_bit(hook).is_some_and(|b| self.listeners.load(Ordering::Acquire) & b != 0)
    }

    /// Whether any approved plugin subscribes to `hook`. Lock-free: one
    /// atomic load, so a hot path without listeners costs nothing.
    pub async fn has_listeners(&self, hook: &str) -> bool {
        self.has_listeners_now(hook)
    }

    // ── Catalog ──────────────────────────────────────────────────────────

    /// Every installed plugin and every legacy file, for `/api/plugins`.
    pub async fn wasm_plugins(&self) -> Vec<WasmPluginInfo> {
        let data_dir = self.data_dir();
        let mut out: Vec<WasmPluginInfo> =
            self.snapshot().iter().map(|e| e.info(&data_dir)).collect();
        // The component carries no stability: the registry entry it was
        // installed from does (recorded at install).
        if let Some(db) = &self.db {
            let experimental = experimental_ids(db).await;
            for p in out.iter_mut() {
                if experimental.contains(&p.name) {
                    p.stability = PluginStability::Experimental;
                }
            }
        }
        let legacy = self.legacy.read().map(|g| g.clone()).unwrap_or_default();
        for id in legacy {
            if out.iter().any(|p| p.name == id) {
                continue;
            }
            out.push(WasmPluginInfo {
                name: id,
                description: "Built for the old plugin runtime; install the new version.".into(),
                version: String::new(),
                repository: String::new(),
                hooks: Vec::new(),
                permissions: Vec::new(),
                granted: Vec::new(),
                request: None,
                grant: None,
                previous_grant: None,
                declarations: Declarations::default(),
                enforcement: None,
                embedded: false,
                settings_schema: SettingsSchema::default(),
                status: PluginStatus::Legacy.as_str(),
                error: None,
                stability: PluginStability::Stable,
                stats: WasmPluginStats::default(),
            });
        }
        out
    }

    /// The settings schema a plugin's manifest declares (hidden settings
    /// left out), whatever its status.
    pub async fn settings_schema_for(&self, plugin_id: &str) -> Option<SettingsSchema> {
        self.find(plugin_id).map(|e| settings_schema(&e.manifest))
    }

    /// Ids of every known plugin.
    pub async fn loaded_plugins(&self) -> Vec<String> {
        self.snapshot().iter().map(|e| e.id.clone()).collect()
    }

    /// Hooks of the active plugins, hook → plugin ids.
    pub async fn registered_hooks(&self) -> HashMap<String, Vec<String>> {
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for e in self.snapshot().iter().filter(|e| e.active().is_some()) {
            for hook in &e.manifest.hooks {
                map.entry(hook.clone()).or_default().push(e.id.clone());
            }
        }
        map
    }

    /// The UI items of the active plugins: `(plugin, ui.popups, item)`.
    fn items(&self) -> Vec<(String, bool, UiItem)> {
        let mut out = Vec::new();
        for e in self.snapshot().iter().filter(|e| e.active().is_some()) {
            for raw in &e.manifest.ui.items {
                match serde_json::from_value::<UiItem>(raw.clone()) {
                    Ok(item) => out.push((e.id.clone(), e.manifest.ui.popups, item)),
                    Err(err) => warn!("Plugin '{}' declares an unreadable ui item: {err}", e.id),
                }
            }
        }
        out
    }

    /// UI panels (`ui.items` of kind `panel`) of the active plugins. A panel
    /// without id / title or whose path leaves `/plugin-api/` is dropped.
    pub async fn ui_panels(&self) -> Vec<UiPanelEntry> {
        self.items()
            .into_iter()
            .filter(|(_, _, i)| i.kind == "panel")
            .filter_map(|(plugin, popups, i)| {
                let title = i.title.clone().or(i.label.clone()).unwrap_or_default();
                if i.id.trim().is_empty() || title.trim().is_empty() {
                    warn!("Plugin '{plugin}' declares a panel with an empty id/title; skipping");
                    return None;
                }
                if !is_valid_panel_path(&i.path) {
                    warn!(
                        "Plugin '{plugin}' panel '{}' has invalid path '{}'; skipping",
                        i.id, i.path
                    );
                    return None;
                }
                Some(UiPanelEntry {
                    plugin,
                    id: i.id,
                    title,
                    path: i.path,
                    popups,
                })
            })
            .collect()
    }

    fn page_items(&self, kind: &str) -> Vec<SidebarItemEntry> {
        self.items()
            .into_iter()
            .filter(|(_, _, i)| i.kind == kind)
            .filter_map(|(plugin, popups, i)| {
                let label = i.label.clone().or(i.title.clone()).unwrap_or_default();
                if i.id.trim().is_empty() || label.trim().is_empty() {
                    warn!(
                        "Plugin '{plugin}' declares a {kind} item with an empty id/label; skipping"
                    );
                    return None;
                }
                if !is_valid_panel_path(&i.path) {
                    warn!(
                        "Plugin '{plugin}' {kind} item '{}' has invalid path '{}'; skipping",
                        i.id, i.path
                    );
                    return None;
                }
                let icon = accept_item_icon(i.icon.as_deref());
                if i.icon.is_some() && icon.is_none() {
                    warn!(
                        "Plugin '{plugin}' {kind} item '{}' icon rejected; using the default",
                        i.id
                    );
                }
                Some(SidebarItemEntry {
                    plugin,
                    id: i.id,
                    label,
                    icon,
                    path: i.path,
                    repo_scoped: i.repo_scoped,
                    popups,
                })
            })
            .collect()
    }

    /// Left-rail entries (`ui.items` of kind `sidebar`).
    pub async fn sidebar_items(&self) -> Vec<SidebarItemEntry> {
        self.page_items("sidebar")
    }

    /// Project-page entries (kind `project`).
    pub async fn project_items(&self) -> Vec<SidebarItemEntry> {
        self.page_items("project")
    }

    /// Session-page entries (kind `session`).
    pub async fn session_items(&self) -> Vec<SidebarItemEntry> {
        self.page_items("session")
    }

    /// Folders-page entries (kind `folder`).
    pub async fn folder_items(&self) -> Vec<SidebarItemEntry> {
        self.page_items("folder")
    }

    /// Every MCP tool of the active plugins, first claim of a name wins.
    /// Tools of a plugin that requests `sessions-control` (old permission
    /// `session_control`) are hidden from worker sessions.
    pub async fn mcp_tools(&self) -> Vec<PluginMcpToolEntry> {
        let mut out: Vec<PluginMcpToolEntry> = Vec::new();
        for e in self.snapshot().iter().filter(|e| e.active().is_some()) {
            if !e.subscribes(MCP_TOOL_INVOKE_HOOK) {
                continue;
            }
            let worker_allowed = !e.manifest.requests(permissions::WORKER_FORBIDDEN);
            for tool in &e.manifest.mcp_tools {
                if !is_safe_mcp_tool_name(&tool.name) {
                    warn!(
                        "Plugin '{}' mcp tool '{}' has an invalid name; dropping",
                        e.id, tool.name
                    );
                    continue;
                }
                if out.iter().any(|t| t.name == tool.name) {
                    warn!(
                        "Plugin '{}' mcp tool '{}' collides with another plugin's tool; dropping",
                        e.id, tool.name
                    );
                    continue;
                }
                out.push(PluginMcpToolEntry {
                    plugin: e.id.clone(),
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    input_schema: tool.input_schema.clone().unwrap_or(serde_json::Value::Null),
                    worker_allowed,
                });
            }
        }
        out
    }

    /// Dispatch an MCP tool call to the active plugin that declared the
    /// tool (`mcp.tool.invoke`, payload `{tool, arguments, context}`). The
    /// caller scope comes from `context` (built by `routes/mcp.rs` from the
    /// verified MCP token), attached host-side. `None` when no active plugin
    /// declares the tool.
    pub async fn invoke_mcp_tool(
        &self,
        tool_name: &str,
        arguments: serde_json::Value,
        context: serde_json::Value,
    ) -> Option<anyhow::Result<serde_json::Value>> {
        let e = self
            .snapshot()
            .iter()
            .find(|e| {
                e.active().is_some()
                    && e.subscribes(MCP_TOOL_INVOKE_HOOK)
                    && e.manifest.mcp_tools.iter().any(|t| t.name == tool_name)
            })?
            .clone();
        let t = Target {
            id: e.id.clone(),
            plugin: e.active()?.clone(),
            stats: e.stats.clone(),
        };
        let scope = serde_json::from_value::<super::api::InvocationContext>(context.clone())
            .ok()
            .map(|inv| CallScope::invocation(&inv));
        let payload = serde_json::json!({
            "tool": tool_name, "arguments": arguments, "context": context,
        });
        let name = &t.id;
        let out = match self.call(&t, MCP_TOOL_INVOKE_HOOK, &payload, scope).await {
            Ok(o) => o,
            Err(err) => {
                return Some(Err(anyhow::anyhow!(
                    "plugin '{name}' failed to handle tool '{tool_name}': {err}"
                )));
            }
        };
        Some(match serde_json::from_str::<Verdict>(&out) {
            Ok(Verdict::Allow { payload }) => Ok(payload.unwrap_or(serde_json::Value::Null)),
            Ok(Verdict::Cancel { reason, .. }) => Err(anyhow::anyhow!(
                "plugin '{name}' cancelled tool call: {reason}"
            )),
            Ok(Verdict::Skip) => Err(anyhow::anyhow!(
                "plugin '{name}' skipped tool '{tool_name}'"
            )),
            Err(err) => Err(anyhow::anyhow!(
                "plugin '{name}' returned an invalid verdict for tool '{tool_name}': {err}"
            )),
        })
    }

    // ── Install, grant, uninstall ────────────────────────────────────────

    /// Install (or upgrade) a component whose bytes the caller already
    /// checked against the registry's SHA-256. The manifest is read and
    /// validated, the component compiled and its imports and exports
    /// checked (no plugin code runs), and the file stored under
    /// `<data>/plugins/components/<id>.wasm`. A first install is
    /// **pending** until [`Self::grant`]. An upgrade whose requests stay
    /// within the old grant keeps running under it; one that asks for more
    /// is `update_pending`.
    pub async fn install(&self, id: &str, wasm: &[u8]) -> anyhow::Result<WasmPluginInfo> {
        if !is_safe_plugin_id(id) {
            anyhow::bail!("invalid plugin id '{id}' (expected ^[a-z0-9_-]+$)");
        }
        if FIRST_PARTY_PLUGIN_IDS.contains(&id) {
            anyhow::bail!("'{id}' is a built-in plugin and cannot be replaced");
        }
        let Some(db) = self.db.clone() else {
            anyhow::bail!("this plugin manager cannot install plugins");
        };
        let manifest = read_manifest(wasm).map_err(|e| anyhow::anyhow!("{e}"))?;
        if manifest.id != id {
            anyhow::bail!("component declares id '{}', not '{id}'", manifest.id);
        }
        // The refusal rules: compile and check imports / exports. Nothing
        // runs; the compiled code goes to the disk cache only (an install
        // check keeps nothing in memory).
        self.host()
            .check(wasm.to_vec())
            .await
            .map_err(|e| anyhow::anyhow!("component refused: {e}"))?;

        let _w = self.write.lock().await;
        let dir = self.components_dir();
        std::fs::create_dir_all(&dir)?;
        let dest = dir.join(format!("{id}.wasm"));
        let tmp = dir.join(format!(".{id}.wasm.tmp"));
        std::fs::write(&tmp, wasm)?;
        std::fs::rename(&tmp, &dest)?;
        let sha = sha256_hex(wasm);
        // These bytes came from an operator install: at boot, a component
        // whose bytes differ from its grant follows the update rules only
        // when they match this record; otherwise it loads pending.
        record_operator_install(&db, id, &sha).await?;
        // Stability comes from the registry entry, not the component: an
        // install of bare bytes forgets it ([`Self::record_stability`] sets
        // it again for a registry install).
        store_stability(&db, id, PluginStability::Stable).await?;

        if let Some(old) = self.find(id).and_then(|e| e.plugin.clone()) {
            old.unload().await;
        }
        let previous: Option<Grant> = db
            .get_plugin_grant(id)
            .await?
            .filter(|r| r.status == GRANT_GRANTED)
            .and_then(|r| serde_json::from_str(&r.grant_json).ok());
        let mut entry = Entry {
            id: id.to_string(),
            manifest: Arc::new(manifest),
            sha256: sha.clone(),
            source: Source::File(dest),
            size: wasm.len() as u64,
            status: PluginStatus::Pending,
            embedded: false,
            grant: None,
            previous_grant: None,
            plugin: None,
            error: None,
            stats: Arc::default(),
            schedules: Vec::new(),
        };
        if let Some(grant) = previous {
            if grant_covers(&grant, &entry.manifest) {
                // An operator install within the old grant: it carries over
                // to the new bytes.
                db.set_plugin_grant(id, &sha, GRANT_GRANTED, &serde_json::to_string(&grant)?)
                    .await?;
                match self.start(id, wasm.to_vec(), grant.clone()).await {
                    Ok((plugin, error)) => {
                        entry.schedules = self.schedules_for(&plugin);
                        entry.status = PluginStatus::Approved;
                        entry.grant = Some(grant);
                        entry.plugin = Some(plugin);
                        entry.error = error;
                    }
                    Err(e) => entry.error = Some(e),
                }
            } else {
                entry.status = PluginStatus::UpdatePending;
                entry.previous_grant = Some(grant);
            }
        }
        let info = entry.info(&self.data_dir());
        self.put(entry);
        info!("Installed plugin '{id}' ({})", info.status);
        Ok(info)
    }

    /// Record the operator's decision for an installed plugin and apply it:
    /// a grant (checked to be within the manifest's request) is stored in
    /// `plugin_grants` with the component's SHA-256 and the plugin starts;
    /// a denial stops it. The one function behind
    /// `POST /api/plugins/{id}/grants`. `None` when no such plugin exists.
    pub async fn grant(
        &self,
        id: &str,
        decision: GrantDecision,
    ) -> anyhow::Result<Option<WasmPluginInfo>> {
        let _w = self.write.lock().await;
        let Some(e) = self.find(id) else {
            return Ok(None);
        };
        if e.embedded {
            anyhow::bail!("'{id}' is a built-in plugin with a built-in grant");
        }
        let Some(db) = self.db.clone() else {
            anyhow::bail!("this plugin manager cannot grant plugins");
        };
        // Validate the decision before touching the running plugin: a
        // refused grant (400) must leave an approved plugin running.
        let granted = match decision {
            GrantDecision::Deny => None,
            GrantDecision::All => Some(Grant::full(&e.manifest)),
            GrantDecision::Grant(g) => Some(*g),
        };
        let bytes = match &granted {
            Some(grant) => {
                grant.check_within(&e.manifest)?;
                let bytes = e.source.bytes()?;
                if sha256_hex(&bytes) != e.sha256 {
                    anyhow::bail!("the component of '{id}' changed on disk; reinstall it");
                }
                Some(bytes)
            }
            None => None,
        };
        let mut entry = Entry {
            id: e.id.clone(),
            manifest: e.manifest.clone(),
            sha256: e.sha256.clone(),
            source: e.source.clone(),
            size: e.size,
            status: PluginStatus::Denied,
            embedded: false,
            grant: None,
            previous_grant: None,
            plugin: None,
            error: None,
            stats: e.stats.clone(),
            schedules: Vec::new(),
        };
        let (Some(grant), Some(bytes)) = (granted, bytes) else {
            db.set_plugin_grant(id, &e.sha256, GRANT_DENIED, "{}")
                .await?;
            if let Some(old) = e.plugin.clone() {
                old.unload().await;
            }
            let info = entry.info(&self.data_dir());
            self.put(entry);
            return Ok(Some(info));
        };
        db.set_plugin_grant(
            id,
            &e.sha256,
            GRANT_GRANTED,
            &serde_json::to_string(&grant)?,
        )
        .await?;
        if let Some(old) = e.plugin.clone() {
            old.unload().await;
        }
        match self.start(id, bytes, grant.clone()).await {
            Ok((plugin, error)) => {
                entry.schedules = self.schedules_for(&plugin);
                entry.status = PluginStatus::Approved;
                entry.grant = Some(grant);
                entry.plugin = Some(plugin);
                entry.error = error;
            }
            Err(err) => {
                entry.status = PluginStatus::Pending;
                entry.error = Some(err);
            }
        }
        let info = entry.info(&self.data_dir());
        self.put(entry);
        Ok(Some(info))
    }

    /// Resolve `id` in the configured registries, download and check its
    /// SHA-256, and [`Self::install`] it (the `upgrade_plugin` MCP tool).
    pub async fn install_from_registry(
        &self,
        id: &str,
        repository: Option<&str>,
    ) -> anyhow::Result<WasmPluginInfo> {
        use super::registry;

        if super::crates::is_crate_plugin_id(id) || FIRST_PARTY_PLUGIN_IDS.contains(&id) {
            anyhow::bail!(
                "'{id}' is a bundled first-party plugin and cannot be upgraded from a registry"
            );
        }
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("this plugin manager cannot install plugins"))?;
        let mut repos: Vec<String> = Vec::new();
        if let Some((_, url)) = registry::env_repository() {
            repos.push(url);
        }
        for row in db.list_plugin_repositories().await? {
            if !repos.iter().any(|u| u == &row.url) {
                repos.push(row.url);
            }
        }
        if let Some(want) = repository {
            repos.retain(|u| u == want);
        }
        if repos.is_empty() {
            anyhow::bail!("no plugin registry configured");
        }
        let client = crate::http_client::client();
        let mut found: Option<registry::RegistryEntry> = None;
        for url in &repos {
            if let Ok(index) = registry::fetch_index(&client, url).await
                && let Some(entry) = index.into_v2_listings().0.into_iter().find(|e| e.id == id)
            {
                found = Some(entry);
                break;
            }
        }
        let Some(entry) = found else {
            anyhow::bail!("no plugin '{id}' in the registry");
        };
        let running = registry::peckboard_version();
        if !registry::is_compatible(running, entry.min_peckboard.as_deref()) {
            anyhow::bail!(
                "plugin '{id}' requires Peckboard >= {} (running {running})",
                entry.min_peckboard.as_deref().unwrap_or("?")
            );
        }
        let bytes = registry::download_and_verify(&client, &entry.url, &entry.sha256)
            .await
            .map_err(|e| anyhow::anyhow!("download failed: {e}"))?;
        let mut info = self.install(&entry.id, &bytes).await?;
        self.record_stability(&entry.id, entry.stability).await?;
        info.stability = entry.stability;
        Ok(info)
    }
    /// Record the `stability` of the registry entry `id` was just installed
    /// from (the component manifest has none); the catalog reports it.
    pub async fn record_stability(
        &self,
        id: &str,
        stability: PluginStability,
    ) -> anyhow::Result<()> {
        match &self.db {
            Some(db) => store_stability(db, id, stability).await,
            None => Ok(()),
        }
    }

    /// Uninstall a plugin (or remove a legacy file): stop it, delete its
    /// component, its grant and its settings, so a reinstall starts clean.
    /// `false` when nothing with that id exists. Built-in plugins are
    /// switched off through the crate catalog instead.
    pub async fn uninstall(&self, id: &str) -> anyhow::Result<bool> {
        if !is_safe_plugin_id(id) {
            anyhow::bail!("invalid plugin id '{id}' (expected ^[a-z0-9_-]+$)");
        }
        let _w = self.write.lock().await;
        if FIRST_PARTY_PLUGIN_IDS.contains(&id) {
            return Ok(false);
        }
        let removed = match self.remove(id) {
            Some(old) => {
                if let Some(p) = old.plugin.clone() {
                    p.unload().await;
                }
                remove_file_if_present(&self.components_dir().join(format!("{id}.wasm")))?;
                true
            }
            None => false,
        };
        let legacy_file = self.plugins_dir.join("legacy").join(format!("{id}.wasm"));
        let was_legacy = legacy_file.is_file();
        if was_legacy {
            remove_file_if_present(&legacy_file)?;
            if let Ok(mut g) = self.legacy.write() {
                g.retain(|x| x != id);
            }
        }
        if !removed && !was_legacy {
            return Ok(false);
        }
        if let Some(db) = &self.db {
            db.delete_plugin_grant(id).await?;
            db.delete_plugin_settings(id).await?;
            forget_operator_install(db, id).await?;
            store_stability(db, id, PluginStability::Stable).await?;
        }
        info!("Uninstalled plugin '{id}'");
        Ok(true)
    }

    /// Stop every plugin (server shutdown).
    pub async fn shutdown(&self) {
        let _w = self.write.lock().await;
        let list = self.snapshot();
        for e in list.iter() {
            if let Some(p) = &e.plugin {
                p.unload().await;
            }
        }
        self.publish(Vec::new());
        info!("All plugins shut down");
    }

    /// Deliver `hook` to one active plugin and return its raw answer (tests:
    /// the fixture component answers with plain strings, not verdicts).
    #[cfg(test)]
    pub(crate) async fn call_raw(
        &self,
        id: &str,
        hook: &str,
        payload: serde_json::Value,
        scope: Option<CallScope>,
    ) -> Result<String, String> {
        let e = self.find(id).ok_or("no such plugin")?;
        let t = Target {
            id: e.id.clone(),
            plugin: e.active().ok_or("plugin is not active")?.clone(),
            stats: e.stats.clone(),
        };
        self.call(&t, hook, &payload, scope).await
    }

    /// The status of one plugin (tests).
    #[cfg(test)]
    pub(crate) fn status_of(&self, id: &str) -> Option<PluginStatus> {
        self.find(id).map(|e| e.status)
    }
}

/// The status an installed component loads in, from its stored decision
/// (the update rules). A grant counts for the exact bytes it was made for.
/// Other bytes that an operator install put there (`operator_installed`)
/// keep running when the old grant covers every capability they request,
/// and are `update_pending` when they request a new one. Bytes changed
/// outside an operator install load `pending`: the operator decides anew.
fn boot_status(
    row_status: &str,
    same_bytes: bool,
    operator_installed: bool,
    stored: Option<&Grant>,
    manifest: &Manifest,
) -> PluginStatus {
    match (row_status, same_bytes, stored) {
        (s, true, _) if s == GRANT_DENIED => PluginStatus::Denied,
        (s, true, Some(g)) if s == GRANT_GRANTED && g.check_within(manifest).is_ok() => {
            PluginStatus::Approved
        }
        (s, false, Some(g)) if s == GRANT_GRANTED && operator_installed => {
            if grant_covers(g, manifest) {
                PluginStatus::Approved
            } else {
                PluginStatus::UpdatePending
            }
        }
        _ => PluginStatus::Pending,
    }
}

/// Store namespace of the operator-install records.
const INSTALLS_NS: &str = "core.plugin-installs";
const INSTALLS_COLLECTION: &str = "operator";

/// Remember that the operator installed component bytes `sha` for `id`.
async fn record_operator_install(db: &Db, id: &str, sha: &str) -> anyhow::Result<()> {
    let (db, id, data) = (db.clone(), id.to_string(), serde_json::to_string(sha)?);
    tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(INSTALLS_NS, INSTALLS_COLLECTION, &id, &data)
    })
    .await?
}

/// The SHA-256 of the last operator install of `id`, if recorded.
async fn operator_install_sha(db: &Db, id: &str) -> Option<String> {
    let (db, id) = (db.clone(), id.to_string());
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(INSTALLS_NS, INSTALLS_COLLECTION, &id)
    })
    .await
    .ok()?
    .ok()??;
    serde_json::from_str(&raw).ok()
}

/// Forget the operator-install record of `id` (uninstall).
async fn forget_operator_install(db: &Db, id: &str) -> anyhow::Result<()> {
    let (db, id) = (db.clone(), id.to_string());
    tokio::task::spawn_blocking(move || {
        db.plugin_store_delete_blocking(INSTALLS_NS, INSTALLS_COLLECTION, &id)
    })
    .await??;
    Ok(())
}

/// Store collection of the registry `stability` of installed plugins (only
/// non-stable values are kept).
const STABILITY_COLLECTION: &str = "stability";

/// Record (or, for `Stable`, forget) the registry stability of `id`.
async fn store_stability(db: &Db, id: &str, stability: PluginStability) -> anyhow::Result<()> {
    let (db, id) = (db.clone(), id.to_string());
    tokio::task::spawn_blocking(move || {
        if stability.is_experimental() {
            let data = serde_json::to_string(&stability)?;
            db.plugin_store_put_blocking(INSTALLS_NS, STABILITY_COLLECTION, &id, &data)
        } else {
            db.plugin_store_delete_blocking(INSTALLS_NS, STABILITY_COLLECTION, &id)
                .map(|_| ())
        }
    })
    .await?
}

/// Ids whose recorded registry stability is experimental.
async fn experimental_ids(db: &Db) -> Vec<String> {
    let db = db.clone();
    tokio::task::spawn_blocking(move || {
        db.plugin_store_list_blocking(INSTALLS_NS, STABILITY_COLLECTION)
    })
    .await
    .ok()
    .and_then(|r| r.ok())
    .unwrap_or_default()
    .into_iter()
    .filter(|(_, raw)| {
        serde_json::from_str::<PluginStability>(raw)
            .map(|s| s.is_experimental())
            .unwrap_or(false)
    })
    .map(|(id, _)| id)
    .collect()
}
/// Whether `grant` still fits `manifest` and covers every capability it
/// requests (an upgrade that keeps running under the old grant).
fn grant_covers(grant: &Grant, manifest: &Manifest) -> bool {
    grant.check_within(manifest).is_ok() && manifest.capabilities.iter().all(|c| grant.has(*c))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

fn remove_file_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Move old-runtime plugin files (`<plugins>/*.wasm` and `*.superseded`)
/// into `<plugins>/legacy/`. Returns the moved file names. A file already
/// present in `legacy/` is replaced.
pub(crate) fn move_legacy_files(plugins_dir: &Path) -> std::io::Result<Vec<String>> {
    let legacy = plugins_dir.join("legacy");
    let mut moved = Vec::new();
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return Ok(moved);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if !(name.ends_with(".wasm") || name.ends_with(".superseded")) || name.starts_with('.') {
            continue;
        }
        std::fs::create_dir_all(&legacy)?;
        std::fs::rename(&path, legacy.join(&name))?;
        moved.push(name);
    }
    moved.sort();
    Ok(moved)
}

/// Plugin ids of the `.wasm` files in `legacy/` (crate-provider ids left
/// out: those are built in now).
fn list_legacy(dir: &Path) -> Vec<String> {
    let mut ids: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "wasm") {
                p.file_stem().and_then(|s| s.to_str()).map(str::to_string)
            } else {
                None
            }
        })
        .filter(|id| is_safe_plugin_id(id) && !crate::plugin::crates::is_crate_provider_id(id))
        .filter(|id| !FIRST_PARTY_PLUGIN_IDS.contains(&id.as_str()))
        .collect();
    ids.sort();
    ids
}

/// The Settings-form schema of a manifest's settings (hidden ones left out).
fn settings_schema(m: &Manifest) -> SettingsSchema {
    SettingsSchema::new(
        m.settings
            .iter()
            .filter(|d| !d.hidden)
            .map(|d| setting_field(d, m.is_origin_setting(&d.id)))
            .collect(),
    )
}

/// One manifest setting as a Settings-form field. `origin`: the setting
/// names network origins (a `key_value_list` then validates each value as
/// an http(s) URL when saved).
fn setting_field(d: &SettingDef, origin: bool) -> SettingField {
    let default_str = d
        .default
        .as_ref()
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let placeholder = (!d.placeholder.is_empty()).then(|| d.placeholder.clone());
    let kind = match d.kind.as_str() {
        "url" if !d.secret => FieldKind::Url {
            default: default_str,
            placeholder,
        },
        "number" => FieldKind::Integer {
            default: d.default.as_ref().and_then(|v| v.as_i64()),
            min: None,
            max: None,
        },
        "boolean" => FieldKind::Boolean {
            default: d
                .default
                .as_ref()
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        },
        "select" => FieldKind::Enum {
            options: d
                .options
                .iter()
                .map(|o| EnumOption {
                    value: o.clone(),
                    label: o.clone(),
                })
                .collect(),
            default: default_str,
        },
        "string_list" => FieldKind::StringList {
            item_placeholder: placeholder,
            // An origin list setting holds http(s) origins only.
            url_items: origin,
        },
        "key_value_list" => FieldKind::KeyValueList {
            secret_values: false,
            url_values: origin,
            key_placeholder: None,
            value_placeholder: placeholder,
        },
        _ => FieldKind::String {
            secret: d.secret,
            default: default_str,
            placeholder,
        },
    };
    SettingField {
        key: d.id.clone(),
        title: if d.label.trim().is_empty() {
            d.id.clone()
        } else {
            d.label.clone()
        },
        description: (!d.description.is_empty()).then(|| d.description.clone()),
        required: false,
        kind,
    }
}

/// One `ui.items` entry. `kind` is `sidebar`, `project`, `session`,
/// `folder` (full pages) or `panel` (a Settings panel).
#[derive(Deserialize)]
struct UiItem {
    kind: String,
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    path: String,
    #[serde(default)]
    repo_scoped: bool,
}

/// The folder scope resolved for an authed plugin request.
#[derive(Default)]
struct AuthedScope {
    folder_id: Option<String>,
    project_id: Option<String>,
    session_id: Option<String>,
}

/// Whether `id` is a safe bare plugin id (usable as a file name).
fn is_safe_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Whether `name` is a safe MCP tool name: lowercase ascii, digits and `_`.
fn is_safe_mcp_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Cap on an item's inline-SVG `icon`, in bytes (mirrored client-side in
/// `web/src/utils/pluginIcon.ts`).
const MAX_SIDEBAR_ICON_LEN: usize = 8192;

/// Accept an item icon only when it plausibly is inline SVG within the size
/// cap. Real sanitising happens client-side.
fn accept_item_icon(icon: Option<&str>) -> Option<String> {
    let trimmed = icon?.trim();
    if !trimmed.is_empty() && trimmed.len() <= MAX_SIDEBAR_ICON_LEN && trimmed.starts_with("<svg") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Whether a plugin page path is safe for the host to embed: server-absolute
/// under `/plugin-api/`, no off-origin target, no `..`, no backslash (a
/// browser normalises `\` to `/`).
fn is_valid_panel_path(path: &str) -> bool {
    path.starts_with("/plugin-api/")
        && !path.starts_with("//")
        && !path.contains("://")
        && !path.contains('\\')
        && !path.split('/').any(|seg| seg == "..")
}

/// Match a route declaration `"<METHOD> <PATH_PATTERN>"` (method `*` for
/// any; `:param` segments; a trailing `*` / `*name` catch-all) against a
/// request; the captured params on a match.
fn match_http_route(decl: &str, method: &str, path: &str) -> Option<BTreeMap<String, String>> {
    let decl = decl.trim();
    let mut it = decl.splitn(2, char::is_whitespace);
    let first = it.next()?.trim();
    let (method_pat, path_pat) = match it.next() {
        Some(rest) => (first, rest.trim()),
        None => ("*", first),
    };
    if method_pat != "*" && !method_pat.eq_ignore_ascii_case(method) {
        return None;
    }
    let pat_segs: Vec<&str> = path_pat.split('/').filter(|s| !s.is_empty()).collect();
    let req_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut params = BTreeMap::new();
    let mut i = 0;
    while i < pat_segs.len() {
        let ps = pat_segs[i];
        if let Some(name) = ps.strip_prefix('*') {
            let key = if name.is_empty() { "*" } else { name };
            params.insert(key.to_string(), req_segs[i.min(req_segs.len())..].join("/"));
            return Some(params);
        }
        if i >= req_segs.len() {
            return None;
        }
        if let Some(name) = ps.strip_prefix(':') {
            params.insert(name.to_string(), req_segs[i].to_string());
        } else if ps != req_segs[i] {
            return None;
        }
        i += 1;
    }
    if req_segs.len() != pat_segs.len() {
        return None;
    }
    Some(params)
}

/// Turn a plugin's `Allow` payload into an HTTP outcome (a
/// [`PluginHttpResponse`]): a string body verbatim; any other JSON value
/// serialised with `content-type: application/json` unless the plugin set
/// one; a malformed payload is a 500.
fn verdict_to_outcome(payload: serde_json::Value, plugin: &str) -> PluginHttpOutcome {
    let resp: PluginHttpResponse = match serde_json::from_value(payload) {
        Ok(r) => r,
        Err(e) => {
            warn!("Plugin '{plugin}' returned malformed http response: {e}");
            return error_outcome(500, "plugin returned a malformed response");
        }
    };
    let mut headers: Vec<(String, String)> = resp
        .headers
        .into_iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v))
        .collect();
    let has_content_type = headers.iter().any(|(k, _)| k == "content-type");
    let body = match resp.body {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::String(s) => s.into_bytes(),
        other => {
            if !has_content_type {
                headers.push(("content-type".to_string(), "application/json".to_string()));
            }
            serde_json::to_vec(&other).unwrap_or_default()
        }
    };
    PluginHttpOutcome::Served {
        status: resp.status,
        headers,
        body,
        connect: Vec::new(),
    }
}

/// A JSON `{"error": ...}` HTTP outcome.
fn error_outcome(status: u16, message: &str) -> PluginHttpOutcome {
    PluginHttpOutcome::Served {
        status,
        headers: vec![("content-type".to_string(), "application/json".to_string())],
        body: serde_json::json!({ "error": message })
            .to_string()
            .into_bytes(),
        connect: Vec::new(),
    }
}

/// `outcome` carrying the serving plugin's `ui.connect` origins.
fn with_connect(outcome: PluginHttpOutcome, origins: &[String]) -> PluginHttpOutcome {
    match outcome {
        PluginHttpOutcome::Served {
            status,
            headers,
            body,
            ..
        } => PluginHttpOutcome::Served {
            status,
            headers,
            body,
            connect: origins.to_vec(),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests;

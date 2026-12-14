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
use peckboard_plugin_runtime::manifest::{
    Capability, Grant, HookDelivery, Manifest, read_manifest,
};
use peckboard_plugin_runtime::{
    AuditEvent, AuditSink, CallOptions, LoadSpec, LogAudit, Outcome as AuditOutcome, Plugin,
    PluginHost, ScheduleHandle,
};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use tracing::{info, warn};

use super::api::server_host::{CallScope, LiveSlot, ProviderRegistrySlot, ServerHost};
use super::audit::AuditWriter;
use super::hooks::{
    HTTP_AUTHED_HOOK, HTTP_REQUEST_HOOK, HookResult, MCP_TOOL_INVOKE_HOOK, MESSAGE_BEFORE_HOOK,
    PluginHttpOutcome, PluginHttpResponse, PluginMcpToolEntry, PluginStability, SidebarItemEntry,
    UiPanelEntry, Verdict,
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

/// What the consent screen showed the operator: the component (SHA-256)
/// and manifest version a decision was made for. A decision for other
/// bytes is refused with [`ComponentChanged`] (HTTP 409).
#[derive(Clone, Debug, Default)]
pub struct Reviewed {
    pub sha256: String,
    /// The manifest version shown (checked when given).
    pub version: Option<String>,
}

/// The installed component is not the one the operator reviewed: it was
/// upgraded or replaced while the consent screen was open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentChanged {
    pub plugin: String,
    /// SHA-256 of the component installed now.
    pub sha256: String,
    /// Its manifest version.
    pub version: String,
}

impl std::fmt::Display for ComponentChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the component of '{}' changed since it was reviewed (now version {}); \
             review its request again",
            self.plugin, self.version
        )
    }
}

impl std::error::Error for ComponentChanged {}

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
    /// SHA-256 of the installed component: the consent screen sends it
    /// back with the decision, which binds the grant to these bytes.
    pub sha256: String,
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
    /// `update_pending`: everything the previous version requested (the
    /// request the stored grant was decided on). What is new in this
    /// version is `request` minus this, never `request` minus the grant:
    /// an item the operator left unticked before is not new.
    pub previous_request: Option<Grant>,
    /// `update_pending`: the previous version's declarations.
    pub previous_declarations: Option<Declarations>,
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
    /// How many calls it handles at once and how long one may run: what
    /// applies now, what the plugin asks for, and whether the operator set
    /// it. `None` for an entry that is not a component (a legacy plugin).
    pub limits: Option<PluginLimits>,
}

/// The two operator-adjustable limits of a plugin (Settings → Plugins).
#[derive(Clone, Debug, Serialize)]
pub struct PluginLimits {
    /// In force: the operator's number, else the default.
    pub calls_at_once: u8,
    pub call_deadline_secs: u32,
    /// What applies when the operator sets nothing: the manifest's number
    /// raised to the floor (5 calls, 120 s).
    pub default_calls_at_once: u8,
    pub default_call_deadline_secs: u32,
    /// What the plugin's manifest asks for.
    pub plugin_calls_at_once: u8,
    pub plugin_call_deadline_secs: u32,
    /// The operator's own values (`null`: not set).
    pub set_calls_at_once: Option<u8>,
    pub set_call_deadline_secs: Option<u32>,
    pub max_calls_at_once: u8,
    pub max_call_deadline_secs: u32,
}

impl PluginLimits {
    fn of(m: &Manifest, grant: Option<&Grant>) -> Self {
        use peckboard_plugin_runtime::manifest::manifest::{MAX_CONCURRENCY, MAX_DEADLINE_SECS};
        let unset = Grant::default();
        let g = grant.unwrap_or(&unset);
        PluginLimits {
            calls_at_once: g.calls_at_once(m),
            call_deadline_secs: g.call_deadline_secs(m),
            default_calls_at_once: unset.calls_at_once(m),
            default_call_deadline_secs: unset.call_deadline_secs(m),
            plugin_calls_at_once: m.concurrency,
            plugin_call_deadline_secs: m.deadline_secs,
            set_calls_at_once: g.concurrency,
            set_call_deadline_secs: g.deadline_secs,
            max_calls_at_once: MAX_CONCURRENCY,
            max_call_deadline_secs: MAX_DEADLINE_SECS,
        }
    }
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
    /// Hook subscriptions (the catalog entry's `hooks` too).
    pub hooks: Vec<String>,
    /// Environment variable names passed to its programs (`exec.env`).
    pub exec_env: Vec<String>,
    /// Capabilities requested only to receive hook payloads (manifest
    /// `hooks_only`): the plugin cannot call any of their functions.
    pub hooks_only: Vec<Capability>,
    /// Requested path prefixes that contain (or lie inside) Peckboard's
    /// data directory. Such a grant is clipped: nothing inside the data
    /// directory is ever reachable (consent says so).
    pub paths_clipped: Vec<String>,
    /// Declared routes that overlap a route of a plugin installed earlier:
    /// they are never served for this plugin (see [`route_blocks`]).
    pub routes_blocked: Vec<BlockedRoute>,
    /// Per subscribed hook, the capabilities that must be GRANTED for it to
    /// be delivered (consent shows an unticked one as "not delivered").
    pub hook_capabilities: BTreeMap<String, Vec<Capability>>,
    /// Per subscribed hook whose verdict may rewrite or take the event, the
    /// further capability that needs (`session.message.before` →
    /// `sessions-write`); without it the verdict is ignored.
    pub hook_steer: BTreeMap<String, Capability>,
}

/// A declared route of a plugin that another plugin owns.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BlockedRoute {
    /// `"public"` (`/plugin-api/*`) or `"authed"` (`/api/plugin-ui/*`).
    pub surface: &'static str,
    /// The blocked declaration, `"<METHOD> <path>"`.
    pub route: String,
    /// The plugin that owns an overlapping route.
    pub owner: String,
    /// The owner's overlapping declaration.
    pub owner_route: String,
}

impl Declarations {
    fn of(m: &Manifest, data_dir: &Path) -> Declarations {
        let route = |r: &peckboard_plugin_runtime::manifest::manifest::RouteDecl| {
            format!("{} {}", r.method, r.path)
        };
        let protected = super::api::files::protected_dirs(data_dir);
        Declarations {
            mcp_tools: m.mcp_tools.iter().map(|t| t.name.clone()).collect(),
            hook_capabilities: m
                .hooks
                .iter()
                .map(|h| {
                    let caps = peckboard_plugin_runtime::manifest::hooks::hook_capabilities(h)
                        .unwrap_or_default()
                        .to_vec();
                    (h.clone(), caps)
                })
                .collect(),
            hook_steer: m
                .hooks
                .iter()
                .filter_map(|h| verdict_capability(h).map(|c| (h.clone(), c)))
                .collect(),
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
            hooks: m.hooks.clone(),
            exec_env: m.exec.env.clone(),
            hooks_only: m.hooks_only.iter().copied().collect(),
            paths_clipped: m
                .paths
                .iter()
                .filter(|p| {
                    peckboard_plugin_runtime::paths::overlaps_protected(&p.prefix, &protected)
                })
                .map(|p| p.prefix.clone())
                .collect(),
            routes_blocked: Vec::new(),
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
    /// `UpdatePending`: the manifest the stored grant was decided on (the
    /// previous request), when recorded.
    previous_manifest: Option<Arc<Manifest>>,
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

    /// Whether `hook` is delivered to this plugin: it is active, subscribes
    /// to the hook, and its GRANT (not merely its request) holds every
    /// capability the hook's payload needs ([`Grant::hook_delivery`], the
    /// same decision the runtime makes before a call).
    fn delivers(&self, hook: &str) -> bool {
        self.active().is_some()
            && self
                .grant
                .as_ref()
                .is_some_and(|g| g.hook_delivery(&self.manifest, hook) == HookDelivery::Deliver)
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
            sha256: self.sha256.clone(),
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
            previous_request: self.previous_manifest.as_deref().map(Grant::full),
            previous_declarations: self
                .previous_manifest
                .as_deref()
                .map(|m| Declarations::of(m, data_dir)),
            declarations: Declarations::of(&self.manifest, data_dir),
            limits: Some(PluginLimits::of(&self.manifest, self.grant.as_ref())),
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

/// The capability a plugin needs, beyond the one that delivers the hook,
/// for its verdict to rewrite the payload or cancel a chain hook:
/// `session.message.before` is delivered with `sessions-read`, but taking or
/// rewriting the user's turn needs `sessions-write`.
fn verdict_capability(hook: &str) -> Option<Capability> {
    (hook == MESSAGE_BEFORE_HOOK).then_some(Capability::SessionsWrite)
}

/// The route surface a hook serves: `authed` (`/api/plugin-ui/*`) or
/// `public` (`/plugin-api/*`).
fn route_surface(hook: &str) -> &'static str {
    if hook == HTTP_AUTHED_HOOK {
        "authed"
    } else {
        "public"
    }
}

/// Whether some request matches both route declarations (method `*` or
/// equal; path patterns as [`match_http_route`] reads them: `:param` is one
/// segment, a `*` / `*name` segment matches the rest, zero segments
/// included).
fn routes_overlap(a: &str, b: &str) -> bool {
    fn split(decl: &str) -> (&str, Vec<&str>) {
        let decl = decl.trim();
        let mut it = decl.splitn(2, char::is_whitespace);
        let first = it.next().unwrap_or("").trim();
        let (method, path) = match it.next() {
            Some(rest) => (first, rest.trim()),
            None => ("*", first),
        };
        (method, path.split('/').filter(|s| !s.is_empty()).collect())
    }
    fn segs(a: &[&str], b: &[&str]) -> bool {
        match (a.first(), b.first()) {
            (Some(x), _) if x.starts_with('*') => true,
            (_, Some(y)) if y.starts_with('*') => true,
            (None, None) => true,
            (None, _) | (_, None) => false,
            (Some(x), Some(y)) => {
                (x.starts_with(':') || y.starts_with(':') || x == y) && segs(&a[1..], &b[1..])
            }
        }
    }
    let ((ma, pa), (mb, pb)) = (split(a), split(b));
    (ma == "*" || mb == "*" || ma.eq_ignore_ascii_case(mb)) && segs(&pa, &pb)
}

/// Route ownership: plugins are taken in install order (embedded plugins
/// first, then by first-install time from `order`, then by id); a declared
/// route that overlaps a route an earlier plugin owns is blocked for the
/// later plugin, otherwise the plugin owns it. Every installed plugin
/// counts whatever its status, so ownership does not move when an earlier
/// plugin is paused or denied (only its uninstall frees its routes) and
/// never depends on load order.
fn route_blocks(
    list: &[Arc<Entry>],
    order: &HashMap<String, i64>,
) -> HashMap<String, Vec<BlockedRoute>> {
    let mut sorted: Vec<&Arc<Entry>> = list.iter().collect();
    sorted.sort_by_key(|e| {
        (
            !e.embedded,
            order.get(&e.id).copied().unwrap_or(i64::MAX),
            e.id.clone(),
        )
    });
    // (surface, declaration, owner)
    let mut owned: Vec<(&'static str, String, String)> = Vec::new();
    let mut blocks: HashMap<String, Vec<BlockedRoute>> = HashMap::new();
    for e in sorted {
        let mut mine = Vec::new();
        for (surface, decls) in [
            ("public", &e.manifest.routes.public),
            ("authed", &e.manifest.routes.authed),
        ] {
            for r in decls {
                let decl = format!("{} {}", r.method, r.path);
                match owned
                    .iter()
                    .find(|(s, d, _)| *s == surface && routes_overlap(d, &decl))
                {
                    Some((_, owner_route, owner)) => {
                        blocks.entry(e.id.clone()).or_default().push(BlockedRoute {
                            surface,
                            route: decl,
                            owner: owner.clone(),
                            owner_route: owner_route.clone(),
                        })
                    }
                    None => mine.push((surface, decl, e.id.clone())),
                }
            }
        }
        owned.extend(mine);
    }
    blocks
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
    schedule_period: RwLock<Option<Duration>>,
    /// Batched `plugin_audit` writer (none for an `empty()` manager).
    audit: Option<Arc<AuditWriter>>,
    /// When each installed plugin was first installed (ms; the route
    /// ownership order). Embedded plugins are not listed: they come first.
    install_order: RwLock<HashMap<String, i64>>,
    /// Per plugin id, its declared routes that an earlier-installed plugin
    /// owns (recomputed on every [`Self::publish`]).
    route_blocks: RwLock<Arc<HashMap<String, Vec<BlockedRoute>>>>,
    /// Tests: the next [`Self::start`] fails.
    #[cfg(test)]
    fail_next_start: AtomicBool,
}

impl PluginManager {
    /// Create a new plugin manager. Does not load plugins yet. The data
    /// directory is made absolute and canonical here (boot already hands a
    /// canonical one): the plugin host's data-directory protection compares
    /// resolved absolute paths.
    pub fn new(data_dir: &Path, db: Db) -> Self {
        let data_dir =
            crate::config::absolute_data_dir(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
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
            install_order: RwLock::new(HashMap::new()),
            route_blocks: RwLock::new(Arc::new(HashMap::new())),
            #[cfg(test)]
            fail_next_start: AtomicBool::new(false),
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
            let mut b = PluginHost::builder();
            // No granted path or program working directory reaches the
            // data directory (database, grants, compiled-code cache). An
            // `empty()` manager has no data directory (and loads nothing).
            if !self.plugins_dir.as_os_str().is_empty() {
                b = b
                    .cache_dir(self.plugins_dir.join("cache"))
                    .protected_dir(self.data_dir());
            }
            // A relative or unresolvable data directory is a hard error:
            // the protection must never be silently off.
            b.try_build()
                .unwrap_or_else(|e| panic!("plugin host: data directory protection: {e}"))
        })
    }

    /// Required audit records (allowed program, SSH, HTTP, path and
    /// session-control operations) of plugin `id` that were queued but
    /// could not be written to the database since the server started
    /// (`lost_records` in `GET /api/plugins/{id}/audit`).
    pub fn audit_lost_records(&self, id: &str) -> u64 {
        self.audit.as_ref().map_or(0, |w| w.lost_records(id))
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
    /// reads it on every request) and is recorded with its new value as
    /// `scheme://host:port/path`; a secret setting is recorded without its
    /// value. Other settings are not audited. Returns once every record is
    /// written (`Err`: one could not be).
    pub async fn audit_settings_update(
        &self,
        id: &str,
        user: &str,
        updates: &serde_json::Map<String, serde_json::Value>,
    ) -> anyhow::Result<()> {
        let (Some(w), Some(e)) = (self.audit.clone(), self.find(id)) else {
            return Ok(());
        };
        // An origin is recorded as `scheme://host:port/path` (no query or
        // user information); a value that is not a URL by its length only.
        fn origin_form(s: &str) -> String {
            match reqwest::Url::parse(s.trim()) {
                Ok(u) if u.host().is_some() => peckboard_plugin_runtime::audit_url(&u),
                _ => format!("a value that is not a URL ({} bytes)", s.len()),
            }
        }
        let mut first_err = None;
        for (key, value) in updates {
            let cleared = match value {
                serde_json::Value::Null => true,
                serde_json::Value::String(s) => s.trim().is_empty(),
                serde_json::Value::Array(a) => a.is_empty(),
                _ => false,
            };
            let detail = if e.manifest.is_origin_setting(key) {
                let shown = match value {
                    _ if cleared => "cleared".to_string(),
                    serde_json::Value::String(s) => format!("set to {}", origin_form(s)),
                    serde_json::Value::Array(a) => {
                        let items: Vec<String> = a
                            .iter()
                            .map(|v| match v.as_str() {
                                Some(s) => origin_form(s),
                                None => "a value that is not a URL".to_string(),
                            })
                            .collect();
                        format!("set to [{}]", items.join(", "))
                    }
                    _ => "set to a value that is not a URL".to_string(),
                };
                format!("origin setting '{key}' {shown} by operator {user}")
            } else if e.manifest.setting(key).is_some_and(|d| d.secret) {
                let what = if cleared { "cleared" } else { "changed" };
                format!("secret setting '{key}' {what} by operator {user}")
            } else {
                continue;
            };
            if let Err(err) = w
                .record_operator_now(id, "settings#admin-write", detail)
                .await
            {
                tracing::error!("plugin {id}: settings audit record not written: {err}");
                first_err.get_or_insert(err);
            }
        }
        first_err.map_or(Ok(()), Err)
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
        for e in list.iter() {
            for h in e.manifest.hooks.iter().filter(|h| e.delivers(h)) {
                mask |= hook_bit(h).unwrap_or(0);
            }
        }
        // Route ownership first, so a request never sees a new plugin
        // without its blocks.
        let blocks = {
            let order = self
                .install_order
                .read()
                .map(|g| g.clone())
                .unwrap_or_default();
            route_blocks(&list, &order)
        };
        match self.route_blocks.write() {
            Ok(mut g) => *g = Arc::new(blocks),
            Err(e) => *e.into_inner() = Arc::new(blocks),
        }
        match self.entries.write() {
            Ok(mut g) => *g = Arc::new(list),
            Err(e) => *e.into_inner() = Arc::new(list),
        }
        self.listeners.store(mask, Ordering::Release);
    }

    /// The declared routes of `id` that another plugin owns.
    fn blocked_routes(&self, id: &str) -> Vec<BlockedRoute> {
        self.route_blocks
            .read()
            .ok()
            .and_then(|g| g.get(id).cloned())
            .unwrap_or_default()
    }

    /// Remember when `id` was first installed (recorded now when it never
    /// was; `seq` orders plugins recorded in the same millisecond).
    async fn note_installed_seq(&self, db: &Db, id: &str, seq: i64) -> anyhow::Result<()> {
        // Strictly after every plugin known so far, so two installs in the
        // same millisecond still keep their order.
        let latest = self
            .install_order
            .read()
            .ok()
            .and_then(|g| g.values().copied().max())
            .unwrap_or(i64::MIN);
        let now = chrono::Utc::now()
            .timestamp_millis()
            .saturating_add(seq)
            .max(latest.saturating_add(1));
        let at = installed_at_or(db, id, now).await?;
        if let Ok(mut g) = self.install_order.write() {
            g.insert(id.to_string(), at);
        }
        Ok(())
    }

    async fn note_installed(&self, db: &Db, id: &str) -> anyhow::Result<()> {
        self.note_installed_seq(db, id, 0).await
    }

    /// `info` of `e` with the routes another plugin owns filled in.
    fn info_of(&self, e: &Entry) -> WasmPluginInfo {
        let mut info = e.info(&self.data_dir());
        info.declarations.routes_blocked = self.blocked_routes(&e.id);
        info
    }

    /// Replace (or add) one entry; its info as published (route blocks
    /// included).
    fn put(&self, entry: Entry) -> WasmPluginInfo {
        let entry = Arc::new(entry);
        let mut list: Vec<Arc<Entry>> = self.snapshot().as_ref().clone();
        match list.iter().position(|e| e.id == entry.id) {
            Some(i) => list[i] = entry.clone(),
            None => list.push(entry.clone()),
        }
        self.publish(list);
        self.info_of(&entry)
    }

    fn remove(&self, id: &str) -> Option<Arc<Entry>> {
        let mut list: Vec<Arc<Entry>> = self.snapshot().as_ref().clone();
        let pos = list.iter().position(|e| e.id == id)?;
        let old = list.remove(pos);
        self.publish(list);
        Some(old)
    }

    /// Instances in a running plugin's pool (its "calls at once"); `None`
    /// when the plugin is not installed or not running.
    pub fn pool_size(&self, id: &str) -> Option<usize> {
        self.find(id)?.plugin.as_ref().map(|p| p.pool_size())
    }

    fn find(&self, id: &str) -> Option<Arc<Entry>> {
        self.snapshot().iter().find(|e| e.id == id).cloned()
    }

    /// The plugins `hook` is delivered to, in load order: active, subscribed
    /// and granted the capability the hook's payload needs.
    fn targets(&self, hook: &str) -> Vec<Target> {
        self.snapshot()
            .iter()
            .filter(|e| e.delivers(hook))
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
        #[cfg(test)]
        if self.fail_next_start.swap(false, Ordering::AcqRel) {
            return Err("start failure injected by a test".into());
        }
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
                warn!("Plugin '{id}' setup failed: {}", super::audit::log_text(&e));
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
        // Route ownership follows first-install time; a plugin installed
        // before that time was recorded gets one now, in id order.
        if let Some(db) = self.db.clone() {
            for (seq, e) in list.iter().filter(|e| !e.embedded).enumerate() {
                if let Err(err) = self.note_installed_seq(&db, &e.id, seq as i64).await {
                    warn!("Plugin '{}': install time not recorded: {err}", e.id);
                }
            }
        }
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
            previous_manifest: None,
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
            previous_manifest: None,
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
        // The request the stored grant was decided on (the update rule
        // compares the new request with it).
        let reviewed = match &self.db {
            Some(db) if row.status == GRANT_GRANTED => reviewed_manifest(db, id).await,
            _ => None,
        };
        entry.status = boot_status(
            &row.status,
            same_bytes,
            operator_installed,
            stored.as_ref(),
            reviewed.as_ref(),
            &entry.manifest,
        );
        if entry.status == PluginStatus::UpdatePending {
            entry.previous_grant = stored.clone();
            entry.previous_manifest = reviewed.clone().map(Arc::new);
        }
        if entry.status == PluginStatus::Approved {
            let stored = stored.unwrap_or_default();
            // Other bytes: the stored grant narrowed to the new request
            // (what it no longer asks for is dropped; nothing is added).
            let grant = if same_bytes {
                stored
            } else {
                carry_over(&stored, reviewed.as_ref(), &entry.manifest).unwrap_or(stored)
            };
            match self.start(id, bytes, grant.clone()).await {
                Ok((plugin, error)) => {
                    if let Some(db) = &self.db
                        && (!same_bytes || reviewed.is_none())
                    {
                        // The request this grant now stands for: recorded
                        // for grants made before the record existed, and
                        // moved with the grant below.
                        record_reviewed_manifest(db, id, &entry.manifest).await;
                    }
                    if !same_bytes
                        && let Some(db) = &self.db
                        && let Ok(json) = serde_json::to_string(&grant)
                    {
                        // An operator install within the old grant whose
                        // row was not moved yet (the server stopped in
                        // between); moved once the new bytes run.
                        if let Err(e) = db.set_plugin_grant(id, &sha, GRANT_GRANTED, &json).await {
                            plugin.unload().await;
                            return Err(e.to_string());
                        }
                    }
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
            Ok(e) => {
                self.put(e);
            }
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
        let steer = verdict_capability(hook);
        for t in self.targets(hook) {
            // A plugin that may read the payload but not steer the hook
            // (`session.message.before` without `sessions-write`) has its
            // rewrite or cancel ignored, and the attempt audited as denied.
            let may_steer = steer.is_none_or(|c| t.plugin.grant().has(c));
            match self.call(&t, hook, &current, scope.clone()).await {
                Ok(out) => match serde_json::from_str::<Verdict>(&out) {
                    Ok(Verdict::Allow { payload }) => {
                        if let Some(modified) = payload {
                            if may_steer {
                                current = modified;
                            } else {
                                self.deny_steer(&t.id, hook, "rewrite", steer);
                            }
                        }
                    }
                    Ok(Verdict::Cancel { reason, data }) => {
                        if !may_steer {
                            self.deny_steer(&t.id, hook, "cancel", steer);
                            continue;
                        }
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
                Err(e) => warn!(
                    "Plugin '{}' failed on hook '{hook}': {}",
                    t.id,
                    super::audit::log_text(&e)
                ),
            }
        }
        HookResult::Allowed(current)
    }

    /// Record (and log) a rewrite or cancel that a plugin's grant does not
    /// allow on a chain hook; the verdict is treated as skip.
    fn deny_steer(&self, id: &str, hook: &str, what: &str, needs: Option<Capability>) {
        let needs = needs.map(|c| c.as_str()).unwrap_or("");
        warn!("Plugin '{id}' tried to {what} hook '{hook}' without '{needs}'; ignored");
        self.audit_sink().record(AuditEvent {
            plugin_id: id.to_string(),
            call_id: 0,
            hook: hook.to_string(),
            import: format!("verdict#{what}"),
            capability: Some(needs.to_string()),
            outcome: AuditOutcome::Denied,
            detail: format!("{what} of '{hook}' ignored: capability '{needs}' not granted"),
            at_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        });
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
                warn!(
                    "Plugin '{}' failed on authed hook '{hook}': {}",
                    t.id,
                    super::audit::log_text(&e)
                );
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
                    warn!(
                        "Plugin '{}' failed on notify hook '{hook}': {}",
                        t.id,
                        super::audit::log_text(&e)
                    );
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
        match e.grant.as_ref().map(|g| g.hook_delivery(&e.manifest, hook)) {
            Some(HookDelivery::Deliver) => {}
            Some(HookDelivery::NotGranted(cap)) => {
                return Err(format!(
                    "plugin '{plugin_id}' was not granted '{cap}', which {hook} needs"
                ));
            }
            _ => return Err(format!("plugin '{plugin_id}' does not handle {hook}")),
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
            .filter(|e| e.delivers(hook) && e.granted(required))
            .map(|e| e.id.clone())
            .collect();
        let mut out = Vec::new();
        for id in ids {
            match self
                .call_plugin_hook(&id, hook, required, payload.clone())
                .await
            {
                Ok(answer) => out.push((id, answer)),
                Err(e) => warn!("{}", super::audit::log_text(&e)),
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
        let scope = match self.resolve_authed_scope(user_id, headers).await {
            Ok(scope) => scope,
            Err(refused) => {
                warn!(
                    "Authed plugin route '{method} {path}' refused for user {user_id}: {refused}"
                );
                return error_outcome(403, &refused);
            }
        };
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

    /// The plugin that serves `method path`: active, granted `required`,
    /// and declaring a matching route that no earlier-installed plugin owns
    /// ([`route_blocks`]). Ownership is exclusive, so at most one plugin
    /// matches and the answer never depends on load order.
    fn route_targets(
        &self,
        hook: &str,
        method: &str,
        path: &str,
        routes: impl Fn(&Manifest) -> &Vec<peckboard_plugin_runtime::manifest::manifest::RouteDecl>,
        required: Option<Capability>,
    ) -> Vec<(Target, BTreeMap<String, String>)> {
        let surface = route_surface(hook);
        let blocks = self
            .route_blocks
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        self.snapshot()
            .iter()
            .filter(|e| e.delivers(hook) && required.is_none_or(|c| e.granted(c)))
            .filter_map(|e| {
                let plugin = e.active()?.clone();
                let blocked = blocks.get(&e.id);
                let params = routes(&e.manifest).iter().find_map(|r| {
                    let decl = format!("{} {}", r.method, r.path);
                    if blocked
                        .is_some_and(|b| b.iter().any(|x| x.surface == surface && x.route == decl))
                    {
                        return None;
                    }
                    match_http_route(&decl, method, path)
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
                            &t.id,
                            t.plugin.manifest(),
                        );
                    }
                    Ok(Verdict::Cancel { reason, .. }) => {
                        info!(
                            "Plugin '{}' cancelled route '{method} {path}': {reason}",
                            t.id
                        );
                        return with_connect(
                            error_outcome(500, &reason),
                            &t.id,
                            t.plugin.manifest(),
                        );
                    }
                    Ok(Verdict::Skip) => {}
                    Err(e) => warn!(
                        "Plugin '{}' returned invalid verdict for '{path}': {e}",
                        t.id
                    ),
                },
                Err(e) => warn!(
                    "Plugin '{}' failed serving '{path}': {}",
                    t.id,
                    super::audit::log_text(&e)
                ),
            }
        }
        error_outcome(500, "plugin did not produce a response")
    }

    /// Resolve the folder scope of an authed plugin request from its
    /// headers. Most specific wins: `x-peckboard-session-id`, then
    /// `x-peckboard-project-id`, then `x-peckboard-folder-id`. The folder is
    /// taken from the looked-up row, never from the header; an unknown id
    /// yields an empty scope.
    /// Each id the client names is checked against what the logged-in user
    /// may access: a session through [`crate::auth::access::may_access_session`]
    /// (a session the user may not open refuses the request, `Err`, rather
    /// than falling back to a wider scope); projects and folders are shared
    /// by every logged-in user in Peckboard (`src/auth/access.rs`), so they
    /// need only exist.
    async fn resolve_authed_scope(
        &self,
        user_id: &str,
        headers: &BTreeMap<String, String>,
    ) -> Result<AuthedScope, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(AuthedScope::default());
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
            let is_admin = matches!(
                db.get_user(user_id).await,
                Ok(Some(u)) if u.role == "admin"
            );
            if !crate::auth::access::may_access_session(
                is_admin,
                user_id,
                session.user_id.as_deref(),
                session.project_id.as_deref(),
            ) {
                return Err("the session named by x-peckboard-session-id is not yours".into());
            }
            return Ok(AuthedScope {
                folder_id: Some(session.folder_id),
                project_id: session.project_id,
                session_id: Some(session.id),
            });
        }
        if let Some(pid) = header("x-peckboard-project-id")
            && let Ok(Some(project)) = db.get_project(&pid).await
        {
            return Ok(AuthedScope {
                folder_id: Some(project.folder_id),
                project_id: Some(project.id),
                session_id: None,
            });
        }
        if let Some(fid) = header("x-peckboard-folder-id")
            && let Ok(Some(folder)) = db.get_folder(&fid).await
        {
            return Ok(AuthedScope {
                folder_id: Some(folder.id),
                project_id: None,
                session_id: None,
            });
        }
        Ok(AuthedScope::default())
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
        let mut out: Vec<WasmPluginInfo> =
            self.snapshot().iter().map(|e| self.info_of(e)).collect();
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
                sha256: String::new(),
                repository: String::new(),
                hooks: Vec::new(),
                permissions: Vec::new(),
                granted: Vec::new(),
                request: None,
                grant: None,
                previous_grant: None,
                previous_request: None,
                previous_declarations: None,
                declarations: Declarations::default(),
                enforcement: None,
                embedded: false,
                settings_schema: SettingsSchema::default(),
                status: PluginStatus::Legacy.as_str(),
                error: None,
                stability: PluginStability::Stable,
                stats: WasmPluginStats::default(),
                limits: None,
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
        let sha = sha256_hex(wasm);
        let previous: Option<Grant> = db
            .get_plugin_grant(id)
            .await?
            .filter(|r| r.status == GRANT_GRANTED)
            .and_then(|r| serde_json::from_str(&r.grant_json).ok());
        let manifest = Arc::new(manifest);
        // The request the stored grant was decided on; for a grant made
        // before that record existed, the manifest the plugin now runs
        // under that grant.
        let reviewed: Option<Manifest> = match previous {
            Some(_) => match reviewed_manifest(&db, id).await {
                Some(m) => Some(m),
                None => self
                    .find(id)
                    .filter(|e| e.status == PluginStatus::Approved)
                    .map(|e| Manifest::clone(&e.manifest)),
            },
            None => None,
        };
        // An operator install whose request adds nothing to the previous
        // request carries the old grant over to the new bytes, narrowed to
        // the new request (the update rule, [`carry_over`]). The new
        // version is started FIRST, while the previous one keeps running;
        // only a successful start replaces the file, the grant row and the
        // running instance. A failed start leaves everything as it was and
        // is reported.
        let carried = match previous
            .as_ref()
            .and_then(|g| carry_over(g, reviewed.as_ref(), &manifest))
        {
            Some(grant) => {
                let started = self
                    .start(id, wasm.to_vec(), grant.clone())
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "the new version of '{id}' did not start ({e}); \
                             the installed version is unchanged"
                        )
                    })?;
                Some((grant, started))
            }
            None => None,
        };
        if carried.is_none()
            && previous.is_some()
            && let Some(prev) = &reviewed
        {
            let adds = super::update_rule::request_additions(prev, &manifest);
            if !adds.is_empty() {
                info!(
                    "Plugin '{id}' {} asks for more than {}: {}",
                    manifest.version,
                    prev.version,
                    adds.join("; ")
                );
            }
        }

        let dir = self.components_dir();
        let dest = dir.join(format!("{id}.wasm"));
        let tmp = dir.join(format!(".{id}.wasm.tmp"));
        let stored = async {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(&tmp, wasm)?;
            // These bytes came from an operator install: at boot, a
            // component whose bytes differ from its grant follows the
            // update rules only when they match this record; otherwise it
            // loads pending.
            record_operator_install(&db, id, &sha).await?;
            std::fs::rename(&tmp, &dest)?;
            // Stability comes from the registry entry, not the component:
            // an install of bare bytes forgets it
            // ([`Self::record_stability`] sets it again for a registry
            // install).
            store_stability(&db, id, PluginStability::Stable).await?;
            if let Some((grant, _)) = &carried {
                db.set_plugin_grant(id, &sha, GRANT_GRANTED, &serde_json::to_string(grant)?)
                    .await?;
                // The grant now stands for this request.
                record_reviewed_manifest(&db, id, &manifest).await;
            }
            self.note_installed(&db, id).await?;
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = stored {
            let _ = std::fs::remove_file(&tmp);
            if let Some((_, (plugin, _))) = carried {
                plugin.unload().await;
            }
            return Err(e);
        }

        if let Some(old) = self.find(id).and_then(|e| e.plugin.clone()) {
            old.unload().await;
        }
        let mut entry = Entry {
            id: id.to_string(),
            manifest,
            sha256: sha.clone(),
            source: Source::File(dest),
            size: wasm.len() as u64,
            status: PluginStatus::Pending,
            embedded: false,
            grant: None,
            previous_grant: None,
            previous_manifest: None,
            plugin: None,
            error: None,
            stats: Arc::default(),
            schedules: Vec::new(),
        };
        match (carried, previous) {
            (Some((grant, (plugin, error))), _) => {
                entry.schedules = self.schedules_for(&plugin);
                entry.status = PluginStatus::Approved;
                entry.grant = Some(grant);
                entry.plugin = Some(plugin);
                entry.error = error;
            }
            (None, Some(grant)) => {
                entry.status = PluginStatus::UpdatePending;
                entry.previous_grant = Some(grant);
                entry.previous_manifest = reviewed.map(Arc::new);
            }
            (None, None) => {}
        }
        let info = self.put(entry);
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
        self.decide(id, decision, None).await
    }

    /// Set how many calls a plugin handles at once and how long one call
    /// may run (`None`: back to the default, the manifest's number raised
    /// to the floor). Not a permission: the plugin keeps its grant and
    /// restarts with the new pool and deadline. Refused for a plugin that is
    /// not allowed yet (nothing runs to limit) and for a built-in plugin.
    /// The one function behind `PUT /api/plugins/{id}/limits`. `None` when
    /// no such plugin exists.
    pub async fn set_limits(
        &self,
        id: &str,
        calls_at_once: Option<u8>,
        call_deadline_secs: Option<u32>,
    ) -> anyhow::Result<Option<WasmPluginInfo>> {
        let Some(e) = self.find(id) else {
            return Ok(None);
        };
        if e.embedded {
            anyhow::bail!("'{id}' is a built-in plugin; its limits are fixed");
        }
        let Some(mut grant) = e.grant.clone() else {
            anyhow::bail!("allow '{id}' first; its limits apply once it runs");
        };
        grant.concurrency = calls_at_once;
        grant.deadline_secs = call_deadline_secs;
        grant.check_within(&e.manifest)?;
        let info = self
            .decide(id, GrantDecision::Grant(Box::new(grant.clone())), None)
            .await?;
        if info.is_some() {
            self.audit_decision(
                id,
                format!(
                    "limits set by the operator: {} calls at once, {} s per call",
                    grant.calls_at_once(&e.manifest),
                    grant.call_deadline_secs(&e.manifest)
                ),
            )
            .await;
        }
        Ok(info)
    }

    /// [`Self::grant`] bound to what the consent screen showed: refused
    /// with [`ComponentChanged`] (HTTP 409) when the installed component is
    /// not the reviewed one (an upgrade or reinstall landed while the
    /// screen was open), so a decision never applies to bytes, or a
    /// request, the operator did not see.
    pub async fn grant_reviewed(
        &self,
        id: &str,
        decision: GrantDecision,
        reviewed: &Reviewed,
    ) -> anyhow::Result<Option<WasmPluginInfo>> {
        self.decide(id, decision, Some(reviewed)).await
    }

    async fn decide(
        &self,
        id: &str,
        decision: GrantDecision,
        reviewed: Option<&Reviewed>,
    ) -> anyhow::Result<Option<WasmPluginInfo>> {
        let _w = self.write.lock().await;
        let Some(e) = self.find(id) else {
            return Ok(None);
        };
        if e.embedded {
            anyhow::bail!("'{id}' is a built-in plugin with a built-in grant");
        }
        if let Some(r) = reviewed {
            let version_differs = r
                .version
                .as_deref()
                .is_some_and(|v| v != e.manifest.version);
            if !r.sha256.eq_ignore_ascii_case(&e.sha256) || version_differs {
                return Err(ComponentChanged {
                    plugin: id.to_string(),
                    sha256: e.sha256.clone(),
                    version: e.manifest.version.clone(),
                }
                .into());
            }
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
            previous_manifest: None,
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
            self.audit_decision(
                id,
                format!(
                    "denied by the operator for version {} (component {})",
                    e.manifest.version,
                    short_sha(&e.sha256)
                ),
            )
            .await;
            return Ok(Some(self.put(entry)));
        };
        // Start under the new grant FIRST (the previous instance, if any,
        // keeps running): the grant row is written only once the plugin
        // runs. A failed start leaves the previous state (status, grant
        // row, running instance) and reports the failure.
        let (plugin, error) = match self.start(id, bytes, grant.clone()).await {
            Ok(started) => started,
            Err(err) => {
                warn!("Plugin '{id}' did not start under the new grant: {err}");
                let mut same = Entry::clone(&e);
                same.error = Some(format!("did not start under the new grant: {err}"));
                return Ok(Some(self.put(same)));
            }
        };
        if let Err(err) = db
            .set_plugin_grant(
                id,
                &e.sha256,
                GRANT_GRANTED,
                &serde_json::to_string(&grant)?,
            )
            .await
        {
            plugin.unload().await;
            return Err(err);
        }
        // The request this decision was made on: the next update is compared
        // with it (the update rule), not with this possibly narrowed grant.
        record_reviewed_manifest(&db, id, &e.manifest).await;
        if let Some(old) = e.plugin.clone() {
            old.unload().await;
        }
        let mut caps: Vec<&str> = grant.capabilities.iter().map(|c| c.as_str()).collect();
        caps.sort_unstable();
        self.audit_decision(
            id,
            format!(
                "granted by the operator for version {} (component {}): {}",
                e.manifest.version,
                short_sha(&e.sha256),
                if caps.is_empty() {
                    "no capabilities".to_string()
                } else {
                    caps.join(", ")
                }
            ),
        )
        .await;
        entry.schedules = self.schedules_for(&plugin);
        entry.status = PluginStatus::Approved;
        entry.grant = Some(grant);
        entry.plugin = Some(plugin);
        entry.error = error;
        Ok(Some(self.put(entry)))
    }

    /// Write the operator record of a grant decision and wait for it (an
    /// operator record is never dropped; a write failure is logged).
    async fn audit_decision(&self, id: &str, detail: String) {
        if let Some(w) = &self.audit
            && let Err(e) = w.record_operator_now(id, "grants#decision", detail).await
        {
            tracing::error!("Plugin '{id}': grant decision not audited: {e}");
        }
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
            if let Ok(index) = registry::fetch_index_following_v2(&client, url).await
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
        if let Ok(mut g) = self.install_order.write() {
            g.remove(id);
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

    /// The SSH host patterns granted to active plugin `id` and whether it
    /// holds `ssh-keys` (the terminal resolver holds a resolved connection
    /// to them). `None` when the plugin is not active or has no grant.
    pub(crate) fn terminal_ssh_grant(&self, id: &str) -> Option<(Vec<String>, bool)> {
        let e = self.find(id)?;
        e.active()?;
        let g = e.grant.as_ref()?;
        Some((
            g.ssh_hosts.clone(),
            g.has(super::permissions::TERMINAL_KEYS),
        ))
    }

    /// Record one audit event outside a plugin call (terminal resolver).
    pub(crate) fn record_audit(&self, event: peckboard_plugin_runtime::AuditEvent) {
        self.audit_sink().record(event);
    }
}

/// The status an installed component loads in, from its stored decision
/// (the update rules). A grant counts for the exact bytes it was made for.
/// Other bytes that an operator install put there (`operator_installed`)
/// keep running when [`carry_over`] carries the old grant over (their
/// request adds nothing to the request the grant was decided on,
/// `reviewed`), and are `update_pending` otherwise. Bytes changed outside
/// an operator install load `pending`: the operator decides anew.
fn boot_status(
    row_status: &str,
    same_bytes: bool,
    operator_installed: bool,
    stored: Option<&Grant>,
    reviewed: Option<&Manifest>,
    manifest: &Manifest,
) -> PluginStatus {
    match (row_status, same_bytes, stored) {
        (s, true, _) if s == GRANT_DENIED => PluginStatus::Denied,
        (s, true, Some(g)) if s == GRANT_GRANTED && g.check_within(manifest).is_ok() => {
            PluginStatus::Approved
        }
        (s, false, Some(g)) if s == GRANT_GRANTED && operator_installed => {
            if carry_over(g, reviewed, manifest).is_some() {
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
        db.plugin_store_delete_blocking(INSTALLS_NS, INSTALLS_COLLECTION, &id)?;
        db.plugin_store_delete_blocking(INSTALLS_NS, REVIEWED_COLLECTION, &id)?;
        db.plugin_store_delete_blocking(INSTALLS_NS, INSTALLED_AT_COLLECTION, &id)
    })
    .await??;
    Ok(())
}

/// Store collection of the manifest each stored grant was decided on (the
/// previous request of the update rule, [`carry_over`]): written when the
/// operator grants, when a grant carries over to new bytes, and at boot for
/// a grant made before the record existed.
const REVIEWED_COLLECTION: &str = "reviewed-manifest";

/// Record `m` as the request the stored grant of `id` stands for. A failed
/// write is logged: the next update then compares with the grant instead
/// (the rule before this record existed).
async fn record_reviewed_manifest(db: &Db, id: &str, m: &Manifest) {
    let (db, key, data) = (db.clone(), id.to_string(), m.to_json());
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(INSTALLS_NS, REVIEWED_COLLECTION, &key, &data)
    })
    .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => warn!("Plugin '{id}': reviewed request not recorded: {e}"),
        Err(e) => warn!("Plugin '{id}': reviewed request not recorded: {e}"),
    }
}

/// The manifest the stored grant of `id` was decided on, if recorded.
async fn reviewed_manifest(db: &Db, id: &str) -> Option<Manifest> {
    let (db, id) = (db.clone(), id.to_string());
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(INSTALLS_NS, REVIEWED_COLLECTION, &id)
    })
    .await
    .ok()?
    .ok()??;
    serde_json::from_str(&raw).ok()
}

/// Store collection of each installed plugin's first-install time (ms):
/// the route ownership order ([`route_blocks`]). Kept across upgrades,
/// forgotten at uninstall.
const INSTALLED_AT_COLLECTION: &str = "installed-at";

/// The first-install time of `id`, recording `now_ms` when none is stored
/// yet (a first install, or a plugin installed before the record existed).
async fn installed_at_or(db: &Db, id: &str, now_ms: i64) -> anyhow::Result<i64> {
    let (db, id) = (db.clone(), id.to_string());
    tokio::task::spawn_blocking(move || {
        let stored = db
            .plugin_store_get_blocking(INSTALLS_NS, INSTALLED_AT_COLLECTION, &id)?
            .and_then(|raw| serde_json::from_str::<i64>(&raw).ok());
        match stored {
            Some(at) => Ok(at),
            None => {
                db.plugin_store_put_blocking(
                    INSTALLS_NS,
                    INSTALLED_AT_COLLECTION,
                    &id,
                    &now_ms.to_string(),
                )?;
                Ok(now_ms)
            }
        }
    })
    .await?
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

/// The update rule: the grant an operator install of new bytes runs under
/// without asking, or `None` when the update needs the operator
/// (`update_pending`).
///
/// With the request the stored grant was decided on (`reviewed`): the
/// update carries over when its request adds nothing to that request
/// ([`super::update_rule::request_additions`], parameter by parameter,
/// declarations and limits included). The grant is narrowed to the new
/// request; what the operator left unticked stays unticked, so narrowing a
/// grant never by itself sends an update to the operator. Without that
/// record (a grant from before it existed): the old rule, the grant must
/// hold every requested capability.
///
/// Either way a grant holding a broad item ([`grant_is_broad`]) never
/// carries over silently: the update consent asks for a fresh tick of
/// each broad item.
fn carry_over(grant: &Grant, reviewed: Option<&Manifest>, manifest: &Manifest) -> Option<Grant> {
    let carried = match reviewed {
        Some(prev) => {
            if !super::update_rule::request_additions(prev, manifest).is_empty() {
                return None;
            }
            super::update_rule::narrow_to(grant, manifest)
        }
        None => {
            let covers = grant.check_within(manifest).is_ok()
                && manifest.capabilities.iter().all(|c| grant.has(*c));
            if !covers {
                return None;
            }
            grant.clone()
        }
    };
    (carried.check_within(manifest).is_ok() && !grant_is_broad(&carried, manifest))
        .then_some(carried)
}

/// Whether `grant` holds an item that never carries over to new bytes: full
/// access without a sandbox, `exec.any`, `exec-home-read`, `exec-network`
/// for every program, a network or SSH host pattern covering everything or
/// a whole top-level domain / public suffix (`*`, `*.com`, `*.co.uk`,
/// [`super::update_rule::is_broad_host`]), or a path prefix at or above the
/// home directory. Mirrors `broadItemsText` / the `neverCarried` checks of
/// `consentDefaults` in `web/src/utils/pluginCapabilities.ts`. (`lan` starts unticked at a first
/// consent but, once granted, carries over.)
fn grant_is_broad(grant: &Grant, manifest: &Manifest) -> bool {
    let broad = |list: &[String]| list.iter().any(|h| super::update_rule::is_broad_host(h));
    grant.allow_unsandboxed
        || grant.has(Capability::ExecAny)
        || grant.has(Capability::ExecHomeRead)
        || (grant.has(Capability::ExecNetwork) && manifest.exec.network_programs.is_empty())
        || broad(&grant.network.hosts)
        || broad(&grant.ssh_hosts)
        || grant.paths.iter().any(|p| is_broad_path(&p.prefix))
}

/// A path prefix at or above the home directory: `~`, `/`, the
/// directories that hold home directories (`/home`, `/Users`, `/root`), or
/// this server's home directory and its ancestors.
fn is_broad_path(prefix: &str) -> bool {
    let p = prefix.trim();
    if p == "~" || (p.starts_with('~') && p.trim_start_matches('~').chars().all(|c| c == '/')) {
        return true;
    }
    if !p.starts_with('/') {
        return false;
    }
    let bare = p.trim_end_matches('/');
    let bare = if bare.is_empty() { "/" } else { bare };
    if ["/", "/home", "/Users", "/root"].contains(&bare) {
        return true;
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .is_some_and(|home| home.starts_with(bare))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

/// The first 12 hex digits of a SHA-256 (audit details).
fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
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
pub(super) fn match_http_route(
    decl: &str,
    method: &str,
    path: &str,
) -> Option<BTreeMap<String, String>> {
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
/// one; a malformed payload is a 500. Status and headers are the plugin's
/// as given: [`with_connect`] applies core's response rules.
pub(super) fn verdict_to_outcome(payload: serde_json::Value, plugin: &str) -> PluginHttpOutcome {
    let resp: PluginHttpResponse = match serde_json::from_value(payload) {
        Ok(r) => r,
        Err(e) => {
            warn!(
                "Plugin '{plugin}' returned malformed http response: {}",
                super::audit::log_text(&e)
            );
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
        popups: false,
    }
}

/// A JSON `{"error": ...}` HTTP outcome (with `nosniff`, like every
/// plugin-route response).
fn error_outcome(status: u16, message: &str) -> PluginHttpOutcome {
    PluginHttpOutcome::Served {
        status,
        headers: vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("x-content-type-options".to_string(), "nosniff".to_string()),
        ],
        body: serde_json::json!({ "error": message })
            .to_string()
            .into_bytes(),
        connect: Vec::new(),
        popups: false,
    }
}

/// `outcome` as core sends it for the plugin `plugin` whose `manifest`
/// served it: a status outside 200-599 becomes a 502, the headers pass the
/// allow-list ([`super::http_response::filter_headers`]), and the page
/// policy inputs (`ui.connect`, `ui.popups`) are attached for core's CSP.
pub(super) fn with_connect(
    outcome: PluginHttpOutcome,
    plugin: &str,
    manifest: &Manifest,
) -> PluginHttpOutcome {
    let PluginHttpOutcome::Served {
        status,
        headers,
        body,
        ..
    } = outcome
    else {
        return outcome;
    };
    let (status, headers, body) = if super::http_response::status_allowed(status) {
        (status, headers, body)
    } else {
        warn!("Plugin '{plugin}' returned HTTP status {status}; answering 502");
        let body = serde_json::json!({ "error": "plugin returned an invalid HTTP status" });
        (
            502,
            vec![("content-type".to_string(), "application/json".to_string())],
            body.to_string().into_bytes(),
        )
    };
    let filtered = super::http_response::filter_headers(headers, body.len(), manifest);
    if !filtered.dropped.is_empty() {
        tracing::debug!(
            "Plugin '{plugin}' response headers dropped: {}",
            filtered.dropped.join(", ")
        );
    }
    PluginHttpOutcome::Served {
        status,
        headers: filtered.headers,
        body,
        connect: manifest.ui.connect.clone(),
        popups: manifest.ui.popups,
    }
}

#[cfg(test)]
mod tests;

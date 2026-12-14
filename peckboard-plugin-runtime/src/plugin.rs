//! Loading plugins and calling them through their instance pool.

use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use peckboard_plugin_manifest::exports::{render_func, render_result};
use peckboard_plugin_manifest::section::read_manifest;
use peckboard_plugin_manifest::{
    EffectiveImport, ExportSig, Grant, GrantError, HookDelivery, ImportViolation, Manifest,
    ManifestError, NOT_AN_INSTANCE, SectionError, check_effective_imports, check_exports,
};
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use wasmtime::component::{
    Component, ComponentExportIndex, Instance, InstancePre, TypedFunc,
    types::{ComponentItem, Type},
};
use wasmtime::{Store, UpdateDeadline};

use crate::audit::AuditSink;
use crate::broker::{HttpBroker, MAX_BUFFERED_BYTES, MAX_IN_FLIGHT};
use crate::cancel::CancelToken;
use crate::engine::{self, CompiledLease, EngineEntry};
use crate::guard::{Guard, GuardLimits};
use crate::host_api::{CallInfo, HostApi};
use crate::network::{Resolver, SystemResolver};
use crate::runtime;
use crate::store::{StoreState, build_linker};

/// Idle instances above one are dropped after this long.
pub const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(300);
/// How long `shutdown` may run per instance at unload.
const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(1);

/// Why a component did not load.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    /// The manifest section is missing or unreadable.
    #[error(transparent)]
    Section(#[from] SectionError),
    /// The manifest breaks the rules.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// The grant exceeds the request.
    #[error(transparent)]
    Grant(#[from] GrantError),
    /// The component does not compile (includes shared memories, which are
    /// refused).
    #[error("{0}")]
    Compile(String),
    /// Imports beyond the requested capabilities or the linkable set.
    #[error("imports refused: {}", .0.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("; "))]
    Imports(Vec<ImportViolation>),
    /// Missing or mistyped `setup`, `handle` or `shutdown`.
    #[error("exports: {0}")]
    Exports(String),
    /// The linker cannot satisfy the component.
    #[error("link: {0}")]
    Link(String),
}

/// Why a call failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    /// The call passed its deadline; the instance was discarded.
    #[error("plugin call deadline exceeded")]
    Deadline,
    /// No instance became free before the deadline.
    #[error("plugin busy")]
    Busy,
    /// The guest trapped (or exited); the instance was discarded.
    #[error("plugin trapped: {0}")]
    Trap(String),
    /// `setup` failed for a new instance.
    #[error("plugin setup failed: {0}")]
    Setup(String),
    /// `handle` returned an error.
    #[error("{0}")]
    Guest(String),
    /// The hook is not in the manifest.
    #[error("plugin is not subscribed to hook '{0}'")]
    NotSubscribed(String),
    /// The hook's payload needs a capability the grant does not hold
    /// (requested is not enough). The plugin never sees the hook.
    #[error("hook '{hook}' is not delivered: capability '{capability}' is not granted")]
    NotGranted {
        /// The hook.
        hook: String,
        /// The first capability it needs that is not granted.
        capability: String,
    },
    /// The plugin was unloaded.
    #[error("plugin unloaded")]
    Unloaded,
    /// The caller went away.
    #[error("plugin call cancelled")]
    Cancelled,
    /// Anything else.
    #[error("plugin runtime error: {0}")]
    Internal(String),
}

/// Per-call options.
#[derive(Clone, Debug, Default)]
pub struct CallOptions {
    /// Deadline from now; defaults to the manifest's `deadline_secs`.
    pub timeout: Option<Duration>,
    /// Caller identity and scope (`InvocationContext` / `UserContext`).
    pub context: Option<serde_json::Value>,
}

/// Configuration shared by every plugin a host loads.
pub struct PluginHost {
    rt: Handle,
    cache_dir: Option<PathBuf>,
    resolver: Arc<dyn Resolver>,
    limits: GuardLimits,
    idle_ttl: Duration,
    broker_in_flight: usize,
    broker_buffered: usize,
    protected: Vec<PathBuf>,
}

/// Builder for [`PluginHost`].
pub struct PluginHostBuilder {
    rt: Option<Handle>,
    cache_dir: Option<PathBuf>,
    resolver: Arc<dyn Resolver>,
    limits: GuardLimits,
    idle_ttl: Duration,
    broker_in_flight: usize,
    broker_buffered: usize,
    protected: Vec<PathBuf>,
}

impl PluginHostBuilder {
    /// Run guests on this runtime instead of the process-global one.
    pub fn runtime(mut self, rt: Handle) -> Self {
        self.rt = Some(rt);
        self
    }
    /// Directory of the compiled-code cache (`<data>/plugins/cache`).
    /// Entries are authenticated with a keyed MAC (the key lives in the
    /// same directory, mode 0600, and in memory); a file that does not
    /// verify is recompiled. The cache is pruned when the host is built
    /// (entries unused for [`engine::CACHE_MAX_AGE`], then oldest first
    /// down to [`engine::CACHE_MAX_BYTES`]).
    pub fn cache_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cache_dir = Some(dir.into());
        self
    }
    /// DNS resolver for network checks.
    pub fn resolver(mut self, r: Arc<dyn Resolver>) -> Self {
        self.resolver = r;
        self
    }
    /// Host-call size limits.
    pub fn limits(mut self, l: GuardLimits) -> Self {
        self.limits = l;
        self
    }
    /// Idle time after which instances above one are dropped.
    pub fn idle_ttl(mut self, d: Duration) -> Self {
        self.idle_ttl = d;
        self
    }
    /// Brokered HTTP caps per plugin.
    pub fn broker_caps(mut self, in_flight: usize, buffered_bytes: usize) -> Self {
        self.broker_in_flight = in_flight;
        self.broker_buffered = buffered_bytes;
        self
    }
    /// A directory no plugin may reach through a granted path or a program
    /// working directory, whatever its grant says (Peckboard's data
    /// directory: the database and the compiled-code cache live there). A
    /// granted prefix that contains it is clipped; one inside it reaches
    /// nothing. It must be absolute: [`Self::try_build`] refuses a relative
    /// or unresolvable one.
    pub fn protected_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.protected.push(dir.into());
        self
    }
    /// Finish. Every protected directory is resolved here
    /// ([`crate::paths::resolve_protected`]); a relative or unresolvable one
    /// is an error, never dropped. With a cache directory, the cache is
    /// pruned.
    pub fn try_build(self) -> Result<PluginHost, String> {
        let protected = crate::paths::resolve_protected(&self.protected)?;
        if let Some(dir) = &self.cache_dir {
            engine::prune_cache(dir, engine::CACHE_MAX_AGE, engine::CACHE_MAX_BYTES);
        }
        Ok(PluginHost {
            rt: self.rt.unwrap_or_else(runtime::global),
            cache_dir: self.cache_dir,
            resolver: self.resolver,
            limits: self.limits,
            idle_ttl: self.idle_ttl,
            broker_in_flight: self.broker_in_flight,
            broker_buffered: self.broker_buffered,
            protected,
        })
    }
    /// Finish ([`Self::try_build`]).
    ///
    /// # Panics
    ///
    /// When a protected directory is relative or cannot be resolved.
    pub fn build(self) -> PluginHost {
        self.try_build()
            .unwrap_or_else(|e| panic!("plugin host: {e}"))
    }
}

/// What to load.
pub struct LoadSpec {
    /// Component bytes.
    pub bytes: Vec<u8>,
    /// Manifest to use instead of the component's custom section (tests).
    pub manifest: Option<Manifest>,
    /// The operator's grant.
    pub grant: Grant,
    /// Host operations.
    pub api: Arc<dyn HostApi>,
    /// Audit sink.
    pub audit: Arc<dyn AuditSink>,
}

#[derive(Clone, Copy)]
struct Exports {
    setup: ComponentExportIndex,
    handle: ComponentExportIndex,
    shutdown: ComponentExportIndex,
}

type SetupFn = TypedFunc<(), (Result<(), String>,)>;
type HandleFn = TypedFunc<(String, String), (Result<String, String>,)>;
type ShutdownFn = TypedFunc<(), ()>;

struct Inst {
    store: Store<StoreState>,
    handle: HandleFn,
    shutdown: ShutdownFn,
    _instance: Instance,
}

struct Idle {
    inst: Inst,
    since: Instant,
}

/// A loaded plugin.
pub struct Plugin {
    id: Arc<str>,
    sha256: String,
    manifest: Arc<Manifest>,
    grant: Arc<Grant>,
    engine: EngineEntry,
    pre: InstancePre<StoreState>,
    exports: Exports,
    guard: Arc<Guard>,
    imports: Vec<EffectiveImport>,
    rt: Handle,
    size: usize,
    sem: Arc<Semaphore>,
    idle: Mutex<Vec<Idle>>,
    live: AtomicUsize,
    created: AtomicU64,
    next_call: AtomicU64,
    unload: CancelToken,
    unloaded: AtomicBool,
    idle_ttl: Duration,
    memory_budget: usize,
    pub(crate) schedule_slots: Arc<Semaphore>,
    /// Hooks refused for a missing grant, so each is audited once per load.
    refused_hooks: Mutex<HashSet<String>>,
    /// This load's use of the in-memory compiled component (dropped at
    /// unload).
    compiled: Mutex<Option<CompiledLease>>,
}

impl std::fmt::Debug for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugin")
            .field("id", &self.id)
            .field("sha256", &self.sha256)
            .finish_non_exhaustive()
    }
}

impl PluginHost {
    /// A host on the process-global runtime with default settings.
    pub fn new() -> PluginHost {
        PluginHost::builder().build()
    }

    /// Start configuring a host.
    pub fn builder() -> PluginHostBuilder {
        PluginHostBuilder {
            rt: None,
            cache_dir: None,
            resolver: Arc::new(SystemResolver),
            limits: GuardLimits::default(),
            idle_ttl: DEFAULT_IDLE_TTL,
            broker_in_flight: MAX_IN_FLIGHT,
            broker_buffered: MAX_BUFFERED_BYTES,
            protected: Vec::new(),
        }
    }

    /// The runtime guests run on.
    pub fn runtime_handle(&self) -> &Handle {
        &self.rt
    }

    /// Load a component: read and validate its manifest, check the grant,
    /// compile (cached), check imports against the requested capabilities
    /// and the linkable set, check exports, and pre-link. No plugin code
    /// runs; the first instance (and its `setup`) is created on first use or
    /// by [`Plugin::warm`].
    pub async fn load(&self, spec: LoadSpec) -> Result<Arc<Plugin>, LoadError> {
        let manifest = match spec.manifest {
            Some(m) => {
                m.validate()?;
                m
            }
            None => read_manifest(&spec.bytes)?,
        };
        spec.grant.check_within(&manifest)?;
        let p = self.prepare(spec.bytes, &manifest, true).await?;

        let id: Arc<str> = Arc::from(manifest.id.as_str());
        let size = spec.grant.calls_at_once(&manifest) as usize;
        let memory_budget = p.memory_budget;
        let manifest = Arc::new(manifest);
        let grant = Arc::new(spec.grant);
        let guard = Arc::new(Guard::new(
            id.clone(),
            manifest.clone(),
            grant.clone(),
            spec.api,
            spec.audit,
            self.resolver.clone(),
            HttpBroker::new(self.broker_in_flight, self.broker_buffered),
            self.limits,
            &self.protected,
        ));
        let plugin = Arc::new(Plugin {
            id,
            sha256: p.sha256,
            manifest,
            grant,
            engine: p.entry,
            pre: p.pre,
            exports: p.exports,
            guard,
            imports: p.imports,
            rt: self.rt.clone(),
            size,
            sem: Arc::new(Semaphore::new(size)),
            idle: Mutex::new(Vec::new()),
            live: AtomicUsize::new(0),
            created: AtomicU64::new(0),
            next_call: AtomicU64::new(1),
            unload: CancelToken::new(),
            unloaded: AtomicBool::new(false),
            idle_ttl: self.idle_ttl,
            memory_budget,
            schedule_slots: Arc::new(Semaphore::new(size.saturating_sub(1).max(1))),
            refused_hooks: Mutex::new(HashSet::new()),
            compiled: Mutex::new(p.lease),
        });
        plugin.spawn_reaper();
        Ok(plugin)
    }

    /// The install-time check: the same manifest, compile, import, export
    /// and link checks as [`PluginHost::load`], without a grant and without
    /// keeping the compiled component in memory. The disk cache is written
    /// only when every check passes (a refused component is never cached).
    /// Returns the component's manifest.
    pub async fn check(&self, bytes: Vec<u8>) -> Result<Manifest, LoadError> {
        let manifest = read_manifest(&bytes)?;
        self.prepare(bytes, &manifest, false).await?;
        Ok(manifest)
    }

    async fn prepare(
        &self,
        bytes: Vec<u8>,
        manifest: &Manifest,
        keep: bool,
    ) -> Result<Prepared, LoadError> {
        let sha256 = engine::sha256_hex(&bytes);
        let memory_budget = manifest.memory_mib as usize * 1024 * 1024;
        let entry = engine::engine_for(memory_budget as u64).map_err(LoadError::Compile)?;
        let cache_dir = self.cache_dir.clone();
        let (entry2, sha2) = (entry.clone(), sha256.clone());
        let (component, lease, fresh) = self
            .rt
            .spawn_blocking(move || {
                engine::compile(&entry2, &sha2, &bytes, cache_dir.as_deref(), keep)
            })
            .await
            .map_err(|e| LoadError::Compile(e.to_string()))?
            .map_err(LoadError::Compile)?;

        let imports = effective_imports(&entry, &component);
        let violations =
            check_effective_imports(&imports, &manifest.capabilities, &manifest.hooks_only);
        if !violations.is_empty() {
            return Err(LoadError::Imports(violations));
        }
        let exports = find_exports(&entry, &component)?;
        let linker = build_linker(&entry.engine).map_err(|e| LoadError::Link(format!("{e:#}")))?;
        let pre = linker
            .instantiate_pre(&component)
            .map_err(|e| LoadError::Link(format!("{e:#}")))?;
        // Only a component that passed every check reaches the disk cache.
        if fresh && let Some(dir) = self.cache_dir.clone() {
            let (entry2, sha2, c) = (entry.clone(), sha256.clone(), component.clone());
            let _ = self
                .rt
                .spawn_blocking(move || engine::store_cache(&entry2, &sha2, &c, &dir))
                .await;
        }
        Ok(Prepared {
            sha256,
            memory_budget,
            entry,
            imports,
            exports,
            pre,
            lease,
        })
    }
}

struct Prepared {
    sha256: String,
    memory_budget: usize,
    entry: EngineEntry,
    imports: Vec<EffectiveImport>,
    exports: Exports,
    pre: InstancePre<StoreState>,
    lease: Option<CompiledLease>,
}

impl Default for PluginHost {
    fn default() -> Self {
        PluginHost::new()
    }
}

/// The effective imports, filled the way `peck-plugin check` fills them
/// (functions of an imported instance; every other item, or
/// [`NOT_AN_INSTANCE`], in `other_items`).
fn effective_imports(entry: &EngineEntry, component: &Component) -> Vec<EffectiveImport> {
    let ty = component.component_type();
    ty.imports(&entry.engine)
        .map(|(name, item)| {
            let mut functions = Vec::new();
            let mut other_items = Vec::new();
            match item.ty {
                ComponentItem::ComponentInstance(inst) => {
                    for (n, e) in inst.exports(&entry.engine) {
                        match e.ty {
                            ComponentItem::ComponentFunc(_) => functions.push(n.to_string()),
                            _ => other_items.push(n.to_string()),
                        }
                    }
                }
                _ => other_items.push(NOT_AN_INSTANCE.to_string()),
            }
            EffectiveImport {
                name: name.to_string(),
                functions,
                other_items,
            }
        })
        .collect()
}

fn render_type(t: &Type) -> String {
    match t {
        Type::String => "string".into(),
        Type::Result(r) => render_result(
            r.ok().map(|t| render_type(&t)).as_deref(),
            r.err().map(|t| render_type(&t)).as_deref(),
        ),
        _ => "other".into(),
    }
}

/// The top-level exports in the text form of
/// [`peckboard_plugin_manifest::exports`].
fn export_sigs(entry: &EngineEntry, component: &Component) -> Vec<ExportSig> {
    component
        .component_type()
        .exports(&entry.engine)
        .map(|(name, e)| ExportSig {
            name: name.to_string(),
            func: match e.ty {
                ComponentItem::ComponentFunc(f) => {
                    let params: Vec<String> = f.params().map(|(_, t)| render_type(&t)).collect();
                    let results: Vec<String> = f.results().map(|t| render_type(&t)).collect();
                    let result = match results.len() {
                        0 => None,
                        1 => Some(results[0].clone()),
                        _ => Some("other".to_string()),
                    };
                    Some(render_func(f.async_(), &params, result.as_deref()))
                }
                _ => None,
            },
        })
        .collect()
}

/// Find `setup`, `handle` and `shutdown`, refusing a component whose
/// exports are missing, not functions or not of the contract's types (the
/// check `peck-plugin check` runs, [`check_exports`]).
fn find_exports(entry: &EngineEntry, component: &Component) -> Result<Exports, LoadError> {
    check_exports(&export_sigs(entry, component))
        .map_err(|problems| LoadError::Exports(problems.join("; ")))?;
    let get = |name: &str| {
        component
            .get_export_index(None, name)
            .ok_or_else(|| LoadError::Exports(format!("missing export '{name}'")))
    };
    Ok(Exports {
        setup: get("setup")?,
        handle: get("handle")?,
        shutdown: get("shutdown")?,
    })
}

fn describe_trap(e: &wasmtime::Error) -> String {
    if let Some(exit) = e.downcast_ref::<wasmtime_wasi::I32Exit>() {
        return format!("guest exited with code {}", exit.0);
    }
    format!("{e:#}")
}

/// A call in progress. Dropping it before completion aborts the plugin call
/// and fires its cancellation token.
pub struct PluginCall {
    state: CallState,
}

enum CallState {
    Ready(Option<Result<String, CallError>>),
    Running {
        join: JoinHandle<Result<String, CallError>>,
        cancel: CancelToken,
        done: bool,
    },
}

impl Future for PluginCall {
    type Output = Result<String, CallError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &mut self.state {
            CallState::Ready(r) => Poll::Ready(
                r.take()
                    .unwrap_or_else(|| Err(CallError::Internal("polled after completion".into()))),
            ),
            CallState::Running { join, done, .. } => match Pin::new(join).poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(r) => {
                    *done = true;
                    Poll::Ready(match r {
                        Ok(r) => r,
                        Err(e) if e.is_cancelled() => Err(CallError::Cancelled),
                        Err(e) => Err(CallError::Internal(e.to_string())),
                    })
                }
            },
        }
    }
}

impl Drop for PluginCall {
    fn drop(&mut self) {
        if let CallState::Running { join, cancel, done } = &self.state
            && !*done
        {
            cancel.cancel();
            join.abort();
        }
    }
}

impl Plugin {
    /// Plugin id.
    pub fn id(&self) -> &str {
        &self.id
    }
    /// SHA-256 (hex) of the component bytes.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    /// The manifest.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    /// The grant.
    pub fn grant(&self) -> &Grant {
        &self.grant
    }
    /// Short id of the engine configuration (part of the cache file name).
    pub fn engine_id(&self) -> &str {
        &self.engine.id
    }
    /// The component's effective imports.
    pub fn effective_imports(&self) -> &[EffectiveImport] {
        &self.imports
    }
    /// Pool size.
    /// The deadline of one call: the operator's limit when set, else the
    /// manifest's raised to the default floor ([`Grant::call_deadline_secs`]).
    pub fn call_deadline(&self) -> Duration {
        Duration::from_secs(self.grant.call_deadline_secs(&self.manifest) as u64)
    }

    pub fn pool_size(&self) -> usize {
        self.size
    }
    /// Instances alive now (idle or in use).
    pub fn live_instances(&self) -> usize {
        self.live.load(Ordering::Acquire)
    }
    /// Idle instances now.
    pub fn idle_instances(&self) -> usize {
        self.idle.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
    /// Instances created since load.
    pub fn instances_created(&self) -> u64 {
        self.created.load(Ordering::Acquire)
    }
    /// The capability guard (tests inspect its broker).
    pub fn guard(&self) -> &Arc<Guard> {
        &self.guard
    }
    /// Whether the plugin was unloaded.
    pub fn is_unloaded(&self) -> bool {
        self.unloaded.load(Ordering::Acquire)
    }
    pub(crate) fn unload_token(&self) -> &CancelToken {
        &self.unload
    }
    pub(crate) fn runtime(&self) -> &Handle {
        &self.rt
    }
    pub(crate) fn try_permit(&self) -> Option<OwnedSemaphorePermit> {
        self.sem.clone().try_acquire_owned().ok()
    }

    /// Whether `hook` may be delivered under the grant
    /// ([`Grant::hook_delivery`], the same decision the server's hook
    /// routing uses). A hook whose payload needs a capability the grant
    /// lacks is refused before any instance is touched: the plugin never
    /// sees it, and the refusal is audited once per load and hook.
    pub fn check_hook(&self, hook: &str) -> Result<(), CallError> {
        match self.grant.hook_delivery(&self.manifest, hook) {
            HookDelivery::Deliver => Ok(()),
            HookDelivery::NotSubscribed => Err(CallError::NotSubscribed(hook.to_string())),
            HookDelivery::NotGranted(cap) => {
                let first = self
                    .refused_hooks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(hook.to_string());
                if first {
                    self.guard.record_hook_refusal(hook, cap);
                }
                Err(CallError::NotGranted {
                    hook: hook.to_string(),
                    capability: cap.as_str().to_string(),
                })
            }
        }
    }

    /// Deliver `hook` with `payload` (JSON). The returned future may be
    /// dropped to abort the call.
    pub fn call(self: &Arc<Self>, hook: &str, payload: &str, opts: CallOptions) -> PluginCall {
        if self.is_unloaded() {
            return PluginCall {
                state: CallState::Ready(Some(Err(CallError::Unloaded))),
            };
        }
        if let Err(e) = self.check_hook(hook) {
            return PluginCall {
                state: CallState::Ready(Some(Err(e))),
            };
        }
        let (join, cancel) = self.spawn_call(hook.to_string(), payload.to_string(), opts, None);
        PluginCall {
            state: CallState::Running {
                join,
                cancel,
                done: false,
            },
        }
    }

    pub(crate) fn spawn_call(
        self: &Arc<Self>,
        hook: String,
        payload: String,
        opts: CallOptions,
        permit: Option<OwnedSemaphorePermit>,
    ) -> (JoinHandle<Result<String, CallError>>, CancelToken) {
        let timeout = opts.timeout.unwrap_or(self.call_deadline());
        let deadline = Instant::now() + timeout;
        let cancel = self.unload.child();
        let me = self.clone();
        let c2 = cancel.clone();
        let join = self.rt.spawn(async move {
            let r = me
                .run(hook, payload, deadline, c2.clone(), opts.context, permit)
                .await;
            if matches!(r, Err(CallError::Deadline)) {
                c2.cancel();
            }
            r
        });
        (join, cancel)
    }

    /// Create one instance (running `setup`) if none exists yet. `setup` runs
    /// on the plugin runtime like every other guest call; dropping the
    /// returned future aborts it and fires its token.
    pub async fn warm(self: &Arc<Self>) -> Result<(), CallError> {
        if self.is_unloaded() {
            return Err(CallError::Unloaded);
        }
        let cancel = self.unload.child();
        let me = self.clone();
        let c2 = cancel.clone();
        let join = self
            .rt
            .spawn(async move { me.warm_inner(c2).await.map(|()| String::new()) });
        PluginCall {
            state: CallState::Running {
                join,
                cancel,
                done: false,
            },
        }
        .await
        .map(|_| ())
    }

    async fn warm_inner(&self, cancel: CancelToken) -> Result<(), CallError> {
        let deadline = Instant::now() + self.call_deadline();
        let permit = self.acquire(deadline).await?;
        if self.idle_instances() > 0 {
            return Ok(());
        }
        let info = self.call_info("setup".into(), deadline, None);
        let fut = self.instantiate(info, cancel.clone());
        let inst = match tokio::time::timeout_at(deadline.into(), fut).await {
            Ok(r) => r?,
            Err(_) => {
                cancel.cancel();
                return Err(CallError::Deadline);
            }
        };
        self.release(inst);
        drop(permit);
        Ok(())
    }

    async fn acquire(&self, deadline: Instant) -> Result<OwnedSemaphorePermit, CallError> {
        match tokio::time::timeout_at(deadline.into(), self.sem.clone().acquire_owned()).await {
            Ok(Ok(p)) => Ok(p),
            Ok(Err(_)) => Err(CallError::Unloaded),
            Err(_) => Err(CallError::Busy),
        }
    }

    fn call_info(
        &self,
        hook: String,
        deadline: Instant,
        context: Option<serde_json::Value>,
    ) -> Arc<CallInfo> {
        Arc::new(CallInfo {
            plugin_id: self.id.clone(),
            call_id: self.next_call.fetch_add(1, Ordering::Relaxed),
            hook,
            context,
            deadline,
        })
    }

    async fn instantiate(
        &self,
        info: Arc<CallInfo>,
        cancel: CancelToken,
    ) -> Result<Inst, CallError> {
        let state = StoreState::new(self.guard.clone(), &self.id, self.memory_budget);
        let mut store = Store::new(&self.engine.engine, state);
        store.limiter(|s| &mut s.limiter);
        // Handles of resources the guest defines itself (`resource.new`)
        // live in Wasmtime's per-instance handle tables, not in the capped
        // host `ResourceTable`: cap them too.
        store.set_max_component_handles(crate::store::MAX_COMPONENT_HANDLES);
        store.epoch_deadline_callback(|mut ctx| {
            if Instant::now() >= ctx.data().deadline {
                ctx.data_mut().deadline_hit = true;
                Err(wasmtime::format_err!("plugin call deadline exceeded"))
            } else {
                Ok(UpdateDeadline::Yield(1))
            }
        });
        store.data_mut().begin(info, cancel);
        store.set_epoch_deadline(1);
        let instance = self.pre.instantiate_async(&mut store).await.map_err(|e| {
            if store.data().deadline_hit {
                CallError::Deadline
            } else if store.data().limiter.refused {
                CallError::Setup(format!("memory budget exceeded: {e:#}"))
            } else {
                CallError::Setup(format!("{e:#}"))
            }
        })?;
        let setup: SetupFn = instance
            .get_typed_func(&mut store, self.exports.setup)
            .map_err(|e| CallError::Setup(format!("setup: {e:#}")))?;
        let handle: HandleFn = instance
            .get_typed_func(&mut store, self.exports.handle)
            .map_err(|e| CallError::Setup(format!("handle: {e:#}")))?;
        let shutdown: ShutdownFn = instance
            .get_typed_func(&mut store, self.exports.shutdown)
            .map_err(|e| CallError::Setup(format!("shutdown: {e:#}")))?;
        match setup.call_async(&mut store, ()).await {
            Ok((Ok(()),)) => {}
            Ok((Err(e),)) => return Err(CallError::Setup(e)),
            Err(e) if store.data().deadline_hit => {
                let _ = e;
                return Err(CallError::Deadline);
            }
            Err(e) => return Err(CallError::Setup(describe_trap(&e))),
        }
        store.data_mut().end();
        self.live.fetch_add(1, Ordering::AcqRel);
        self.created.fetch_add(1, Ordering::AcqRel);
        Ok(Inst {
            store,
            handle,
            shutdown,
            _instance: instance,
        })
    }

    fn take_idle(&self) -> Option<Inst> {
        self.idle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .map(|i| i.inst)
    }

    /// Return an instance to the pool, or discard it once the plugin is
    /// unloaded. The flag is read under the pool lock, and [`Self::unload`]
    /// sets it under the same lock, so an instance released while unload
    /// runs is either taken (and shut down) by unload or discarded here;
    /// it never stays in the pool.
    fn release(&self, inst: Inst) {
        let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_unloaded() {
            drop(idle);
            self.discard(inst);
            return;
        }
        idle.push(Idle {
            inst,
            since: Instant::now(),
        });
    }

    fn discard(&self, inst: Inst) {
        drop(inst);
        self.live.fetch_sub(1, Ordering::AcqRel);
    }

    async fn run(
        self: Arc<Self>,
        hook: String,
        payload: String,
        deadline: Instant,
        cancel: CancelToken,
        context: Option<serde_json::Value>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<String, CallError> {
        // Every delivery path (calls, schedules) passes the grant check.
        self.check_hook(&hook)?;
        let permit = match permit {
            Some(p) => p,
            None => self.acquire(deadline).await?,
        };
        let info = self.call_info(hook.clone(), deadline, context);
        // The instance lives in this slot so that it is discarded (and the
        // live count corrected) whenever this future is dropped mid-call.
        let mut slot = InstSlot {
            plugin: &self,
            inst: None,
        };
        let work = async {
            let inst = match self.take_idle() {
                Some(i) => i,
                None => self.instantiate(info.clone(), cancel.clone()).await?,
            };
            let inst = slot.inst.insert(inst);
            inst.store.data_mut().begin(info.clone(), cancel.clone());
            inst.store.set_epoch_deadline(1);
            let handle = inst.handle;
            let r = handle.call_async(&mut inst.store, (hook, payload)).await;
            match r {
                Ok((r,)) => {
                    let inst = slot.inst.take().expect("instance in slot");
                    let mut inst = inst;
                    inst.store.data_mut().end();
                    self.release(inst);
                    r.map_err(CallError::Guest)
                }
                Err(e) => {
                    let hit = slot
                        .inst
                        .as_ref()
                        .is_some_and(|i| i.store.data().deadline_hit);
                    if let Some(i) = slot.inst.take() {
                        self.discard(i);
                    }
                    if hit {
                        Err(CallError::Deadline)
                    } else {
                        Err(CallError::Trap(describe_trap(&e)))
                    }
                }
            }
        };
        let r = tokio::select! {
            biased;
            _ = cancel.as_tokio().cancelled() => Err(if self.is_unloaded() { CallError::Unloaded } else { CallError::Cancelled }),
            r = tokio::time::timeout_at(deadline.into(), work) => r.unwrap_or(Err(CallError::Deadline)),
        };
        drop(slot);
        drop(permit);
        self.reap();
        // Collapsed denials of this call are written now, not at the next
        // denial.
        self.guard.flush_audit();
        r
    }

    fn spawn_reaper(self: &Arc<Self>) {
        let weak: Weak<Plugin> = Arc::downgrade(self);
        let token = self.unload.clone();
        let period = (self.idle_ttl / 4).clamp(Duration::from_millis(50), Duration::from_secs(30));
        self.rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = token.as_tokio().cancelled() => break,
                    _ = tokio::time::sleep(period) => {}
                }
                match weak.upgrade() {
                    Some(p) => {
                        p.reap();
                        p.guard.flush_audit();
                    }
                    None => break,
                }
            }
        });
    }

    /// Drop idle instances above one that have been idle for the TTL.
    fn reap(&self) {
        let now = Instant::now();
        let mut dropped = Vec::new();
        {
            let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
            // Oldest first; always keep one.
            while idle.len() > 1 && now.duration_since(idle[0].since) >= self.idle_ttl {
                dropped.push(idle.remove(0));
            }
        }
        for d in dropped {
            self.discard(d.inst);
        }
    }

    /// Unload: refuse new calls, fire every call's token, stop schedules and
    /// the reaper, run `shutdown` on idle instances (best effort, on the
    /// plugin runtime) and drop them.
    pub async fn unload(self: &Arc<Self>) {
        // The flag is set under the pool lock (see `release`).
        let idle: Vec<Idle> = {
            let mut idle = self.idle.lock().unwrap_or_else(|e| e.into_inner());
            if self.unloaded.swap(true, Ordering::AcqRel) {
                return;
            }
            std::mem::take(&mut *idle)
        };
        self.unload.cancel();
        self.sem.close();
        // The in-memory compiled component goes once no other load uses it.
        drop(
            self.compiled
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        self.guard.flush_audit_now();
        let me = self.clone();
        let join = self.rt.spawn(async move {
            for Idle { mut inst, .. } in idle {
                let deadline = Instant::now() + SHUTDOWN_DEADLINE;
                let info = me.call_info("shutdown".into(), deadline, None);
                inst.store.data_mut().begin(info, CancelToken::new());
                inst.store.set_epoch_deadline(1);
                let f = inst.shutdown;
                let fut = f.call_async(&mut inst.store, ());
                let _ = tokio::time::timeout(SHUTDOWN_DEADLINE, fut).await;
                me.discard(inst);
            }
        });
        let _ = join.await;
    }
}

struct InstSlot<'a> {
    plugin: &'a Plugin,
    inst: Option<Inst>,
}

impl Drop for InstSlot<'_> {
    fn drop(&mut self) {
        if let Some(i) = self.inst.take() {
            self.plugin.discard(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::MemoryAudit;
    use crate::host_api::StubHost;

    fn echo() -> Vec<u8> {
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/echo.wasm")).unwrap()
    }

    async fn load_echo() -> Arc<Plugin> {
        let bytes = echo();
        let m = read_manifest(&bytes).unwrap();
        PluginHost::new()
            .load(LoadSpec {
                bytes,
                manifest: None,
                grant: Grant::full(&m),
                api: Arc::new(StubHost),
                audit: Arc::new(MemoryAudit::new()),
            })
            .await
            .unwrap()
    }

    /// A call that finishes while unload runs must not leave its instance
    /// in the pool. The release is held at the pool lock while the plugin
    /// is marked unloaded and the pool emptied under that lock, as unload
    /// does; the release must then discard the instance.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn release_racing_unload_discards_the_instance() {
        let p = load_echo().await;
        p.warm().await.unwrap();
        assert_eq!(p.live_instances(), 1);
        let inst = p.take_idle().unwrap();
        let p2 = p.clone();
        let held = p.idle.lock().unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let releaser = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            p2.release(inst);
        });
        started_rx.recv().unwrap();
        // Let the releaser reach the lock (and, without the fix, pass the
        // unloaded check before it).
        std::thread::sleep(Duration::from_millis(100));
        p.unloaded.store(true, Ordering::Release);
        drop(held);
        releaser.join().unwrap();
        assert_eq!(p.idle_instances(), 0, "instance left in the pool");
        assert_eq!(p.live_instances(), 0);
    }
    #[tokio::test]
    async fn unload_gives_back_the_compiled_lease() {
        let p = load_echo().await;
        assert!(p.compiled.lock().unwrap().is_some());
        p.unload().await;
        assert!(
            p.compiled.lock().unwrap().is_none(),
            "the compiled component stayed leased after unload"
        );
    }
}

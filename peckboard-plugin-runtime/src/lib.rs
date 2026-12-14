//! Peckboard plugin runtime.
//!
//! Plugins are WebAssembly components of the world `peckboard:plugin@1.0.0`
//! (`peckboard-plugin-sdk/wit`). A plugin has a pool of instances, each
//! serving one call at a time; calls run on a dedicated, process-global
//! multi-thread Tokio runtime ([`runtime`]) and yield to it every epoch
//! tick (10 ms), so a spinning guest never blocks another call or the
//! server. Every call has a deadline and a cancellation token; every import
//! goes through the capability [`guard::Guard`] before the server's
//! [`HostApi`]; memory is budgeted per instance across all its memories;
//! brokered HTTP has per-plugin caps ([`broker`]); network targets are
//! checked by the pure [`network`] policy.
//!
//! No dependency on the Peckboard server: the server implements
//! [`HostApi`] and [`AuditSink`].

pub mod audit;
pub mod broker;
pub mod cancel;
mod engine;
pub mod guard;
pub mod host_api;
pub mod network;
pub mod paths;
mod plugin;
pub mod runtime;
pub mod schedule;
mod store;

pub use audit::{
    AuditEvent, AuditSink, FullAudit, LogAudit, MAX_DETAIL_BYTES, MemoryAudit, Outcome, audit_url,
    cap_detail, clean_detail, input_summary, scrub_detail,
};
pub use cancel::{Cancel, CancelToken};
pub use engine::{
    CACHE_MAX_AGE, CACHE_MAX_BYTES, clear_memory_cache, compiled_in_memory, prune_cache,
};
pub use guard::GuardLimits;
pub use host_api::{CallInfo, HostApi, HostCx, HostFuture, HostResult, StubHost};
pub use peckboard_plugin_manifest as manifest;
pub use plugin::{
    CallError, CallOptions, DEFAULT_IDLE_TTL, LoadError, LoadSpec, Plugin, PluginCall, PluginHost,
    PluginHostBuilder,
};
pub use schedule::ScheduleHandle;

/// The pinned Wasmtime version.
pub const WASMTIME_VERSION: &str = "51.0.1";

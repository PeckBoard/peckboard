//! Per-instance store state, the memory limiter, WASI linking and the
//! contract linker.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use peckboard_plugin_manifest::Import;
use peckboard_plugin_manifest::imports::{instance_name, interfaces};
use wasmtime::component::{HasData, Linker, ResourceTable};
use wasmtime::{Engine, ResourceLimiter};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::cancel::CancelToken;
use crate::guard::Guard;
use crate::host_api::CallInfo;

/// Most host resources (WASI pollables, streams, ...) one instance may
/// hold at once in its resource table. Creating more fails with a trap.
pub const MAX_RESOURCE_HANDLES: usize = 10_000;
/// Most component-model handles of resources the guest defines itself
/// (`resource.new`, kept in Wasmtime's per-instance handle tables) one
/// store may allocate. Beyond it the guest traps. Wasmtime's default is
/// 100,000.
pub const MAX_COMPONENT_HANDLES: usize = 10_000;
/// Largest `wasi:random` request (`get-random-bytes`,
/// `get-insecure-random-bytes`): the host allocates the whole length before
/// copying it into the guest, so a larger request traps instead. Wasmtime's
/// default is 64 MiB.
pub const MAX_RANDOM_BYTES: u64 = 1024 * 1024;
/// Most elements one table may grow to. Every element is also charged to
/// the instance's memory budget (a pointer's worth each).
pub const MAX_TABLE_ELEMENTS: usize = 65_536;
/// Most tables per instance.
const MAX_TABLES: usize = 16;

/// Guest stdout / stderr forwarded to the log per call, in bytes.
pub const MAX_OUTPUT_BYTES_PER_CALL: usize = 64 * 1024;
/// Guest output lines forwarded to the log per call.
pub const MAX_OUTPUT_LINES_PER_CALL: usize = 256;
/// Guest output lines forwarded per instance and second.
pub const MAX_OUTPUT_LINES_PER_SEC: usize = 100;

/// The call an instance is serving.
#[derive(Clone)]
pub(crate) struct ActiveCall {
    pub info: Arc<CallInfo>,
    pub cancel: CancelToken,
}

/// Budget across every memory and table of one instance, plus count
/// limits.
pub(crate) struct MemoryLimiter {
    budget: usize,
    total: usize,
    /// `total` before the last permitted growth, until Wasmtime reports
    /// that growth failed (then `total` goes back to it).
    before_growth: Option<usize>,
    pub refused: bool,
}

impl MemoryLimiter {
    fn new(budget: usize) -> Self {
        MemoryLimiter {
            budget,
            total: 0,
            before_growth: None,
            refused: false,
        }
    }

    /// Charge growing one item from `current` to `desired` bytes.
    fn grow(&mut self, current: usize, desired: usize, maximum: Option<usize>) -> bool {
        self.before_growth = None;
        // A growth past the item's own maximum fails anyway: never charge it.
        if maximum.is_some_and(|m| desired > m) {
            return false;
        }
        let after = self.total.saturating_sub(current).saturating_add(desired);
        if after > self.budget {
            self.refused = true;
            return false;
        }
        self.before_growth = Some(self.total);
        self.total = after;
        true
    }

    /// A permitted growth failed: undo its charge. Only an allocation
    /// failure of the growth just permitted is undone (Wasmtime reports it
    /// as an I/O error); a failure reported without a preceding permitted
    /// growth (a size the item cannot represent) changes nothing, so a
    /// stale entry can never undo a growth that succeeded.
    fn growth_failed(&mut self, error: &wasmtime::Error) {
        let os_failure = error.downcast_ref::<std::io::Error>().is_some();
        if let Some(before) = self.before_growth.take()
            && os_failure
        {
            self.total = before;
        }
    }
}

impl ResourceLimiter for MemoryLimiter {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(self.grow(current, desired, maximum))
    }

    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.growth_failed(&error);
        Ok(())
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > MAX_TABLE_ELEMENTS {
            self.before_growth = None;
            return Ok(false);
        }
        let size = std::mem::size_of::<usize>();
        Ok(self.grow(
            current.saturating_mul(size),
            desired.saturating_mul(size),
            maximum.map(|m| m.saturating_mul(size)),
        ))
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        self.growth_failed(&error);
        Ok(())
    }

    fn instances(&self) -> usize {
        64
    }

    fn tables(&self) -> usize {
        MAX_TABLES
    }

    fn memories(&self) -> usize {
        16
    }
}

/// `T` of every plugin `Store<T>`.
pub(crate) struct StoreState {
    wasi: WasiCtx,
    table: ResourceTable,
    pub limiter: MemoryLimiter,
    pub guard: Arc<Guard>,
    pub active: Option<ActiveCall>,
    pub deadline: Instant,
    pub deadline_hit: bool,
    output: Arc<OutputBudget>,
}

/// The resource table of one instance, capped at [`MAX_RESOURCE_HANDLES`].
fn new_table() -> ResourceTable {
    let mut table = ResourceTable::new();
    table.set_max_capacity(MAX_RESOURCE_HANDLES);
    table
}

impl StoreState {
    pub fn new(guard: Arc<Guard>, plugin_id: &str, memory_budget: usize) -> Self {
        let output = Arc::new(OutputBudget::new());
        let wasi = new_wasi(plugin_id, &output);
        StoreState {
            wasi,
            table: new_table(),
            limiter: MemoryLimiter::new(memory_budget),
            guard,
            active: None,
            deadline: Instant::now(),
            deadline_hit: false,
            output,
        }
    }

    pub fn begin(&mut self, info: Arc<CallInfo>, cancel: CancelToken) {
        self.deadline = info.deadline;
        self.deadline_hit = false;
        self.output.new_call();
        self.active = Some(ActiveCall { info, cancel });
    }

    pub fn end(&mut self) {
        self.active = None;
    }
}
/// The WASI context of one instance: guest stdout / stderr go to the log
/// (capped), random requests are capped at [`MAX_RANDOM_BYTES`].
fn new_wasi(plugin_id: &str, output: &Arc<OutputBudget>) -> WasiCtx {
    WasiCtx::builder()
        .stdout(wasmtime_wasi::cli::AsyncStdoutStream::new(
            8192,
            LogWriter::new(plugin_id, "stdout", output.clone()),
        ))
        .stderr(wasmtime_wasi::cli::AsyncStdoutStream::new(
            8192,
            LogWriter::new(plugin_id, "stderr", output.clone()),
        ))
        .max_random_size(MAX_RANDOM_BYTES)
        .build()
}

impl WasiView for StoreState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// What one instance may still forward to the log: per call
/// [`MAX_OUTPUT_BYTES_PER_CALL`] / [`MAX_OUTPUT_LINES_PER_CALL`], and
/// [`MAX_OUTPUT_LINES_PER_SEC`] across calls. The rest is dropped, with one
/// "output truncated" line per call.
#[derive(Debug)]
pub(crate) struct OutputBudget {
    bytes: AtomicUsize,
    lines: AtomicUsize,
    truncated: AtomicBool,
    rate: Mutex<(Instant, usize)>,
    /// Lines forwarded to the log since the instance was created (tests).
    forwarded: AtomicU64,
    /// Bytes dropped since the instance was created.
    dropped: AtomicU64,
}

impl OutputBudget {
    fn new() -> Self {
        OutputBudget {
            bytes: AtomicUsize::new(0),
            lines: AtomicUsize::new(0),
            truncated: AtomicBool::new(false),
            rate: Mutex::new((Instant::now(), 0)),
            forwarded: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    fn new_call(&self) {
        self.bytes.store(0, Ordering::Relaxed);
        self.lines.store(0, Ordering::Relaxed);
        self.truncated.store(false, Ordering::Relaxed);
    }

    /// Whether a line of `len` bytes may be forwarded. `Err(true)`: drop
    /// it and write the one "output truncated" line of this call;
    /// `Err(false)`: drop it silently.
    fn admit(&self, len: usize) -> Result<(), bool> {
        let bytes = self.bytes.fetch_add(len, Ordering::Relaxed) + len;
        let lines = self.lines.fetch_add(1, Ordering::Relaxed) + 1;
        let within_rate = {
            let mut r = self.rate.lock().unwrap_or_else(|e| e.into_inner());
            if r.0.elapsed() >= Duration::from_secs(1) {
                *r = (Instant::now(), 0);
            }
            r.1 += 1;
            r.1 <= MAX_OUTPUT_LINES_PER_SEC
        };
        if bytes <= MAX_OUTPUT_BYTES_PER_CALL && lines <= MAX_OUTPUT_LINES_PER_CALL && within_rate {
            self.forwarded.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        self.dropped.fetch_add(len as u64, Ordering::Relaxed);
        Err(!self.truncated.swap(true, Ordering::Relaxed))
    }
}

/// Guest stdout / stderr, forwarded line by line to the log within the
/// instance's [`OutputBudget`].
struct LogWriter {
    plugin: String,
    stream: &'static str,
    buf: Vec<u8>,
    budget: Arc<OutputBudget>,
}

impl LogWriter {
    fn new(plugin: &str, stream: &'static str, budget: Arc<OutputBudget>) -> Self {
        LogWriter {
            plugin: plugin.to_string(),
            stream,
            buf: Vec::new(),
            budget,
        }
    }

    fn emit(&mut self, upto: usize) {
        let line: Vec<u8> = self.buf.drain(..upto).collect();
        match self.budget.admit(line.len()) {
            Ok(()) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches(['\n', '\r']);
                tracing::info!(target: "peckboard::plugin::guest", plugin = %self.plugin, stream = self.stream, "{text}");
            }
            Err(true) => {
                tracing::warn!(target: "peckboard::plugin::guest", plugin = %self.plugin, stream = self.stream, "output truncated: the plugin wrote more than its log allowance; the rest of this call's output is dropped");
            }
            Err(false) => {}
        }
    }
}
impl tokio::io::AsyncWrite for LogWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.buf.extend_from_slice(data);
        while let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
            self.emit(i + 1);
        }
        if self.buf.len() > 4096 {
            let n = self.buf.len();
            self.emit(n);
        }
        Poll::Ready(Ok(data.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        if !self.buf.is_empty() {
            let n = self.buf.len();
            self.emit(n);
        }
        Poll::Ready(Ok(()))
    }
}

struct HasIo;

impl HasData for HasIo {
    type Data<'a> = &'a mut ResourceTable;
}

/// Link the WASI 0.2 interfaces plugins may use: clocks, random, stdio
/// (stdout / stderr to the log, empty stdin), and deny-all environment,
/// exit, terminals and filesystem (no variables, no preopens). Sockets and
/// HTTP are never linked.
fn add_wasi(l: &mut Linker<StoreState>) -> wasmtime::Result<()> {
    use wasmtime_wasi::cli::{WasiCli, WasiCliView as _};
    use wasmtime_wasi::clocks::{WasiClocks, WasiClocksView as _};
    use wasmtime_wasi::filesystem::{WasiFilesystem, WasiFilesystemView as _};
    use wasmtime_wasi::p2::bindings::{cli, clocks, filesystem, random};
    use wasmtime_wasi::random::WasiRandom;
    type T = StoreState;

    wasmtime_wasi_io::bindings::wasi::io::error::add_to_linker::<T, HasIo>(l, |t| t.ctx().table)?;
    wasmtime_wasi_io::bindings::wasi::io::poll::add_to_linker::<T, HasIo>(l, |t| t.ctx().table)?;
    wasmtime_wasi_io::bindings::wasi::io::streams::add_to_linker::<T, HasIo>(l, |t| t.ctx().table)?;
    clocks::wall_clock::add_to_linker::<T, WasiClocks>(l, T::clocks)?;
    clocks::monotonic_clock::add_to_linker::<T, WasiClocks>(l, T::clocks)?;
    random::random::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    random::insecure::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    random::insecure_seed::add_to_linker::<T, WasiRandom>(l, |t| t.ctx().ctx.random())?;
    cli::exit::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::environment::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stdin::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stdout::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::stderr::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_input::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_output::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stdin::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stdout::add_to_linker::<T, WasiCli>(l, T::cli)?;
    cli::terminal_stderr::add_to_linker::<T, WasiCli>(l, T::cli)?;
    filesystem::types::add_to_linker::<T, WasiFilesystem>(l, T::filesystem)?;
    filesystem::preopens::add_to_linker::<T, WasiFilesystem>(l, T::filesystem)?;
    Ok(())
}

/// The full linker: WASI plus every contract import, each routed through
/// the store's guard.
pub(crate) fn build_linker(engine: &Engine) -> wasmtime::Result<Linker<StoreState>> {
    let mut linker = Linker::<StoreState>::new(engine);
    add_wasi(&mut linker)?;
    for iface in interfaces() {
        let mut inst = linker.instance(&instance_name(iface))?;
        for import in Import::ALL
            .iter()
            .copied()
            .filter(|i| i.interface() == iface)
        {
            inst.func_wrap_async(
                import.function(),
                move |store: wasmtime::StoreContextMut<'_, StoreState>, (input,): (String,)| {
                    let guard = store.data().guard.clone();
                    let active = store.data().active.clone();
                    Box::new(async move {
                        let r = match active {
                            Some(a) => guard.call(&a.info, &a.cancel, import, input).await,
                            None => Err("no plugin call is active".to_string()),
                        };
                        Ok((r,))
                    })
                },
            )?;
        }
    }
    Ok(linker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmtime::component::Component;
    #[test]
    fn a_growth_past_the_maximum_or_a_failed_one_costs_nothing() {
        let page = 64 * 1024;
        let mut l = MemoryLimiter::new(16 * page);
        assert!(l.memory_growing(0, page, Some(2 * page)).unwrap());
        // `(memory 1 2)` grown to 4 pages, again and again: refused, free.
        for _ in 0..100 {
            assert!(!l.memory_growing(page, 4 * page, Some(2 * page)).unwrap());
        }
        assert_eq!(l.total, page);
        assert!(!l.refused);
        // Permitted, then the allocation fails: the charge is undone.
        assert!(l.memory_growing(page, 2 * page, Some(2 * page)).unwrap());
        l.memory_grow_failed(wasmtime::Error::new(std::io::Error::other("mmap failed")))
            .unwrap();
        assert_eq!(l.total, page);
        // A failure without a permitted growth before it (a size the
        // memory cannot represent) undoes nothing, not even an older,
        // successful growth.
        assert!(l.memory_growing(page, 2 * page, Some(2 * page)).unwrap());
        l.memory_grow_failed(wasmtime::format_err!("size not representable"))
            .unwrap();
        assert_eq!(l.total, 2 * page);
        l.memory_grow_failed(wasmtime::Error::new(std::io::Error::other("late")))
            .unwrap();
        assert_eq!(l.total, 2 * page);
        // Later legitimate growth still fits the budget.
        assert!(l.memory_growing(0, 14 * page, None).unwrap());
        assert!(!l.memory_growing(0, page, None).unwrap());
    }

    #[test]
    fn tables_are_capped_and_charged_to_the_budget() {
        let ptr = std::mem::size_of::<usize>();
        let mut l = MemoryLimiter::new(1024 * ptr);
        assert!(!l.table_growing(0, MAX_TABLE_ELEMENTS + 1, None).unwrap());
        assert!(l.table_growing(0, 1000, None).unwrap());
        assert_eq!(l.total, 1000 * ptr);
        // Over the budget, though under the element cap.
        assert!(!l.table_growing(1000, 2000, None).unwrap());
        assert!(l.refused);
    }

    #[test]
    fn the_resource_table_is_capped() {
        let mut t = new_table();
        assert_eq!(t.max_capacity(), MAX_RESOURCE_HANDLES);
        for _ in 0..MAX_RESOURCE_HANDLES {
            t.push(0u8).unwrap();
        }
        assert!(t.push(0u8).is_err(), "a handle past the cap was created");
    }
    /// A13 follow-up, could-not-check item: `get-random-bytes(len)` and
    /// `get-insecure-random-bytes(len)` allocate `len` bytes on the host
    /// before copying; a request above [`MAX_RANDOM_BYTES`] fails instead
    /// (Wasmtime's default would allow 64 MiB per request).
    #[test]
    fn random_requests_are_capped() {
        use wasmtime_wasi::p2::bindings::random::{insecure, random};
        let output = Arc::new(OutputBudget::new());
        let mut wasi = new_wasi("p", &output);
        let r = wasi.random();
        assert_eq!(
            random::Host::get_random_bytes(r, 32).unwrap().len(),
            32,
            "a small request is served"
        );
        assert!(random::Host::get_random_bytes(r, MAX_RANDOM_BYTES).is_ok());
        assert!(random::Host::get_random_bytes(r, MAX_RANDOM_BYTES + 1).is_err());
        assert!(random::Host::get_random_bytes(r, 64 << 20).is_err());
        assert!(insecure::Host::get_insecure_random_bytes(r, 64 << 20).is_err());
    }

    #[test]
    fn guest_output_is_capped_per_call_with_one_truncation_line() {
        let b = Arc::new(OutputBudget::new());
        let mut w = LogWriter::new("p", "stdout", b.clone());
        let mut truncations = 0;
        for i in 0..10_000 {
            w.buf.extend_from_slice(format!("line {i}\n").as_bytes());
            let n = w.buf.len();
            let before = b.truncated.load(Ordering::Relaxed);
            w.emit(n);
            if !before && b.truncated.load(Ordering::Relaxed) {
                truncations += 1;
            }
        }
        let forwarded = b.forwarded.load(Ordering::Relaxed) as usize;
        assert!(forwarded <= MAX_OUTPUT_LINES_PER_SEC, "{forwarded}");
        assert!(forwarded > 0);
        assert_eq!(truncations, 1);
        assert!(b.dropped.load(Ordering::Relaxed) > 0);
        // A new call gets one more truncation notice, never an unbounded log.
        b.new_call();
        let mut big = vec![b'x'; MAX_OUTPUT_BYTES_PER_CALL + 10];
        big.push(b'\n');
        w.buf.extend_from_slice(&big);
        let n = w.buf.len();
        w.emit(n);
        assert!(b.truncated.load(Ordering::Relaxed));
    }

    /// Even without the static import check, the linker has no socket or
    /// HTTP interfaces, so such a component cannot be instantiated.
    #[test]
    fn linker_cannot_satisfy_sockets_or_http() {
        let engine = crate::engine::engine_for(64 << 20).unwrap().engine;
        let linker = build_linker(&engine).unwrap();
        for wat in [
            r#"(component (import "wasi:sockets/tcp-create-socket@0.2.6" (instance (export "create-tcp-socket" (func (param "family" u8))))))"#,
            r#"(component (import "wasi:sockets/ip-name-lookup@0.2.6" (instance (export "resolve-addresses" (func (param "name" string))))))"#,
            r#"(component (import "wasi:http/outgoing-handler@0.2.6" (instance (export "handle" (func)))))"#,
        ] {
            let c = Component::from_binary(&engine, &wat::parse_str(wat).unwrap()).unwrap();
            assert!(linker.instantiate_pre(&c).is_err(), "{wat}");
        }
        let ok = r#"(component (import "wasi:clocks/monotonic-clock@0.2.6" (instance (export "now" (func (result u64))))))"#;
        let c = Component::from_binary(&engine, &wat::parse_str(ok).unwrap()).unwrap();
        linker.instantiate_pre(&c).unwrap();
    }
}

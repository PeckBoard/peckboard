//! Per-instance store state, the memory limiter, WASI linking and the
//! contract linker.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use peckboard_plugin_manifest::Import;
use peckboard_plugin_manifest::imports::{instance_name, interfaces};
use wasmtime::component::{HasData, Linker, ResourceTable};
use wasmtime::{Engine, ResourceLimiter};
use wasmtime_wasi::{WasiCtx, WasiCtxView, WasiView};

use crate::cancel::CancelToken;
use crate::guard::Guard;
use crate::host_api::CallInfo;

/// The call an instance is serving.
#[derive(Clone)]
pub(crate) struct ActiveCall {
    pub info: Arc<CallInfo>,
    pub cancel: CancelToken,
}

/// Budget across every memory of one instance, plus count limits.
pub(crate) struct MemoryLimiter {
    budget: usize,
    total: usize,
    pub refused: bool,
}

impl MemoryLimiter {
    fn new(budget: usize) -> Self {
        MemoryLimiter {
            budget,
            total: 0,
            refused: false,
        }
    }
}

impl ResourceLimiter for MemoryLimiter {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let after = self.total.saturating_sub(current).saturating_add(desired);
        if after > self.budget {
            self.refused = true;
            return Ok(false);
        }
        self.total = after;
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(desired <= 100_000)
    }

    fn instances(&self) -> usize {
        64
    }

    fn tables(&self) -> usize {
        64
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
}

impl StoreState {
    pub fn new(guard: Arc<Guard>, plugin_id: &str, memory_budget: usize) -> Self {
        let wasi = WasiCtx::builder()
            .stdout(wasmtime_wasi::cli::AsyncStdoutStream::new(
                8192,
                LogWriter::new(plugin_id, "stdout"),
            ))
            .stderr(wasmtime_wasi::cli::AsyncStdoutStream::new(
                8192,
                LogWriter::new(plugin_id, "stderr"),
            ))
            .build();
        StoreState {
            wasi,
            table: ResourceTable::new(),
            limiter: MemoryLimiter::new(memory_budget),
            guard,
            active: None,
            deadline: Instant::now(),
            deadline_hit: false,
        }
    }

    pub fn begin(&mut self, info: Arc<CallInfo>, cancel: CancelToken) {
        self.deadline = info.deadline;
        self.deadline_hit = false;
        self.active = Some(ActiveCall { info, cancel });
    }

    pub fn end(&mut self) {
        self.active = None;
    }
}

impl WasiView for StoreState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// Guest stdout / stderr, forwarded line by line to the log.
struct LogWriter {
    plugin: String,
    stream: &'static str,
    buf: Vec<u8>,
}

impl LogWriter {
    fn new(plugin: &str, stream: &'static str) -> Self {
        LogWriter {
            plugin: plugin.to_string(),
            stream,
            buf: Vec::new(),
        }
    }

    fn emit(&mut self, upto: usize) {
        let line: Vec<u8> = self.buf.drain(..upto).collect();
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']);
        tracing::info!(target: "peckboard::plugin::guest", plugin = %self.plugin, stream = self.stream, "{text}");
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

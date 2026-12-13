//! The process-global Tokio runtime that runs all guest code, and the epoch
//! ticker.
//!
//! Guest code never runs on the server's runtime. The plugin runtime is a
//! multi-thread Tokio runtime built once on first use and never dropped;
//! its worker count defaults to the CPU count and can be set before first
//! use. Tests may build private runtimes (see
//! [`PluginHostBuilder::runtime`](crate::PluginHostBuilder::runtime)) and
//! must end them with `shutdown_background`.
//!
//! A dedicated thread increments every registered engine's epoch every
//! [`EPOCH_TICK`]; each store yields to the executor at every tick, so a
//! spinning guest never holds a worker thread for longer than one tick.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;

use tokio::runtime::{Builder, Handle, Runtime};
use wasmtime::{Engine, EngineWeak};

/// Epoch period; guests yield this often.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);

static WORKERS: AtomicUsize = AtomicUsize::new(0);
static RUNTIME: OnceLock<Runtime> = OnceLock::new();

/// The plugin runtime has already started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the plugin runtime has already started")]
pub struct AlreadyStarted;

/// Set the worker thread count of the process-global plugin runtime.
/// Only effective before first use.
pub fn set_worker_threads(n: usize) -> Result<(), AlreadyStarted> {
    if RUNTIME.get().is_some() {
        return Err(AlreadyStarted);
    }
    WORKERS.store(n.max(1), Ordering::SeqCst);
    Ok(())
}

/// Default worker count: the number of CPUs.
pub fn default_worker_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

/// Build a plugin runtime (the global one, or a private one for tests).
///
/// Guest calls are long tasks that yield every epoch tick, so each worker
/// checks the shared queue and the timer / I/O drivers on every scheduler
/// tick: with Tokio's defaults (every 61 ticks) a newly spawned call or a
/// timer wake-up could wait 61 guest slices, about 600 ms.
pub fn build_runtime(workers: usize) -> std::io::Result<Runtime> {
    Builder::new_multi_thread()
        .worker_threads(workers.max(1))
        .thread_name("peck-plugin")
        .global_queue_interval(1)
        .event_interval(1)
        .enable_all()
        .build()
}

/// Handle of the process-global plugin runtime (built on first call).
pub fn global() -> Handle {
    RUNTIME
        .get_or_init(|| {
            let n = match WORKERS.load(Ordering::SeqCst) {
                0 => default_worker_threads(),
                n => n,
            };
            build_runtime(n).expect("build the plugin runtime")
        })
        .handle()
        .clone()
}

/// Whether the global plugin runtime has been built.
pub fn global_started() -> bool {
    RUNTIME.get().is_some()
}

static ENGINES: Mutex<Vec<EngineWeak>> = Mutex::new(Vec::new());
static TICKER: Once = Once::new();

/// Register an engine with the epoch ticker (started on first call).
pub(crate) fn register_engine(engine: &Engine) {
    ENGINES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(engine.weak());
    TICKER.call_once(|| {
        std::thread::Builder::new()
            .name("peck-plugin-epoch".into())
            .spawn(|| {
                loop {
                    std::thread::sleep(EPOCH_TICK);
                    ENGINES
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .retain(|w| match w.upgrade() {
                            Some(e) => {
                                e.increment_epoch();
                                true
                            }
                            None => false,
                        });
                }
            })
            .expect("spawn the epoch thread");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_is_built_once_and_not_reconfigurable() {
        let a = global();
        let b = global();
        assert_eq!(a.id(), b.id());
        assert_eq!(set_worker_threads(2), Err(AlreadyStarted));
        assert!(global_started());
    }

    #[tokio::test]
    async fn private_runtime_shutdown_background_does_not_panic() {
        let rt = build_runtime(1).unwrap();
        let v = rt.spawn(async { 7 }).await.unwrap();
        assert_eq!(v, 7);
        rt.shutdown_background();
    }
}

# Experiment: Async Host Imports

**Result: demonstrated.** Host imports are async on the host side; guest exports are called with the async API. The blocking fallback (each call on a blocking thread, blocking host calls) is not needed and not built.

## Question

With Wasmtime 51.0.1, can a guest export called with `TypedFunc::call_async` call host imports defined with `LinkerInstance::func_wrap_async`, where the host future awaits real async work (Tokio timers, a cancellation token, a semaphore), without blocking the worker thread, while epoch interruption yields the guest every tick?

## Setup

- Engine: `Config::epoch_interruption(true)`, component model, `async` feature (no `component-model-async`; the guest-side async ABI is not used). In 51 no separate `async_support` switch is needed: an engine with the `async` feature runs `call_async` and `func_wrap_async` as soon as they are used.
- Every contract import is registered with `func_wrap_async` (`peckboard-plugin-runtime/src/store.rs`, `build_linker`). The closure clones the plugin's `Guard` and the store's active call out of the `StoreContextMut` and returns a `Box<dyn Future + Send>` that awaits `Guard::call` → `HostApi` method.
- Exports `setup` (named `init` until A2c), `handle`, `shutdown` are called with `TypedFunc::call_async` (post-return is automatic in 51).
- Store epoch callback (`store.epoch_deadline_callback`) returns `UpdateDeadline::Yield(1)` until the call's deadline, then an error.
- Guest: `peckboard-plugin-runtime/fixtures/echo` (Rust, `wasm32-wasip2`, wit-bindgen 0.64).

## Evidence

All in `cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml`:

- `capabilities::broker_caps_refuse_the_ninth_request`: eight guest calls on eight instances park inside an async host method (awaiting a `tokio::sync::Notify`) at the same time; a ninth call is refused by the broker; releasing the notify completes all eight. Parked host futures hold no thread.
- `timing::call_parked_in_a_host_operation_gets_deadline_and_cancellation`: a guest parked in an async host method gets `CallError::Deadline` at its 200 ms deadline and the method's `CancelToken` has fired.
- `timing::dropping_the_caller_aborts_the_call_and_fires_its_token`: dropping the caller's future aborts the plugin task while it is parked in the host; the token fires and the instance is discarded.
- `limits::unload_refuses_new_calls_and_cancels_running_ones`: unload fires the token of a parked host call.
- `timing::four_spinning_calls_run_in_parallel_on_several_threads` and `timing::one_worker_thread_still_serves_a_second_call_while_a_guest_spins`: guest code running under `call_async` yields at epoch ticks (numbers in `deadline.md`).
- The fixture reports its OS thread through the `scope.caller-scope` import; the async host method observes the thread the guest runs on (the host future is polled on the guest's fiber), which the parallelism test uses.

## Consequences

- `HostApi` methods are async (`HostFuture`); the server's existing blocking `*_impl` functions must be wrapped with `spawn_blocking` (or made async) when A4/A5c connect them, so they never block a plugin-runtime worker.
- The guard drops the host future when the call's token fires (`tokio::select!` in `Guard::call`); host operations that spawn processes must also watch `HostCx::cancel` and kill their children (A6).

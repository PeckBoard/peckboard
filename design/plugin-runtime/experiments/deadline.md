# Experiment: Deadlines, Yielding and Cancellation

**Result: demonstrated.** Epoch interruption with a 10 ms tick bounds every guest call by its wall-clock deadline, a spinning guest yields its worker thread every tick, and the cancellation token reaches host operations on deadline, caller drop and unload.

## Mechanism

- A dedicated thread (`peck-plugin-epoch`) increments the epoch of every registered engine every 10 ms (`runtime.rs`, `EPOCH_TICK`).
- Each store sets `set_epoch_deadline(1)` before every call and an epoch callback that returns `UpdateDeadline::Yield(1)` until the call's deadline has passed, then marks the store and returns an error (`plugin.rs`, `instantiate`). A guest that never calls the host is therefore stopped within one tick of its deadline, and yields to the executor every tick before that.
- `tokio::time::timeout_at(deadline)` also wraps the call, so a call parked inside a host operation ends at the deadline; the call's `CancelToken` is fired and the host future is dropped.
- The caller's `PluginCall` future aborts the plugin task and fires the token when dropped before completion; unload fires the parent token of every call.
- A trapped, exited or timed-out instance is discarded (never returned to the pool).
- The plugin runtime is a multi-thread Tokio runtime built with `global_queue_interval(1)` and `event_interval(1)`. With Tokio's defaults (61) the first run of the one-worker test measured **291 ms** for the 10 ms call: a worker busy with yielding guests looked at newly spawned tasks only every 61 ticks (about 610 ms of 10 ms slices). With interval 1 the same test measures about 30 ms.

## Measurements

Linux x86_64 build box (64 CPUs, shared, load average 17.6), debug build, `cargo test --manifest-path .wt-plugin-runtime/peckboard-plugin-runtime/Cargo.toml --test timing -- --nocapture`:

| Test                                                                  | Requirement                                                                               | Measured                           |
| --------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | ---------------------------------- |
| `four_spinning_calls_run_in_parallel_on_several_threads`              | 4 × 400 ms on 4 instances < 800 ms, ≥ 2 threads                                           | 400.7 ms on 4 distinct threads     |
| `spinning_guest_never_stalls_another_runtime`                         | gap of a 10 ms ticker on another runtime < 100 ms while a guest spins 2 s                 | worst gap 11.8 ms                  |
| `one_worker_thread_still_serves_a_second_call_while_a_guest_spins`    | 10 ms call < 100 ms next to a 2 s spinner on one worker                                   | 30.2 ms                            |
| `never_yielding_guest_hits_its_deadline_while_another_call_completes` | deadline error within 100 ms of a 200 ms deadline; 2 s call in another instance completes | 201.5 ms; 2 s call returned `spun` |
| `call_parked_in_a_host_operation_gets_deadline_and_cancellation`      | deadline error; host token fired                                                          | error < 400 ms; token fired        |
| `dropping_the_caller_aborts_the_call_and_fires_its_token`             | token fires; instance discarded                                                           | yes                                |

The parallelism test prints `/proc/loadavg` before and after and retries once before failing; it is skipped with a printed notice on machines with fewer than 4 CPUs. macOS arm64 and Windows x86_64 results come from `.github/workflows/plugin-runtime-test.yml` after the coordinator pushes the branch.

## Documented Limits

- Short database operations already started when the token fires may still complete (the server's host operations, A4–A6); the runtime only drops the future.
- `wasi:cli/exit` in WASI 0.2 carries success or failure only; `std::process::exit(3)` arrives as code 1. Either way the call ends with `CallError::Trap("guest exited with code …")` and the instance is discarded.

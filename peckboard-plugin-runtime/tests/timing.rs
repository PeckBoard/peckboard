//! Parallelism, isolation from the server's runtime, yielding, deadlines and
//! caller-drop aborts. Timing tests run one at a time.

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use peckboard_plugin_runtime::runtime::build_runtime;
use peckboard_plugin_runtime::{CallError, CallOptions, Plugin, PluginHost};
use serde_json::json;
use tokio::sync::Mutex;

static SERIAL: Mutex<()> = Mutex::const_new(());

fn loadavg() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "n/a".into())
}

/// Make `n` instances live. Each call parks in a host operation and so holds
/// its instance until all `n` are parked, then all are released: `n`
/// instances whatever the worker count or the epoch thread's timing. (Two
/// overlapping 50 ms spins are not enough: on one worker thread the second
/// call only starts at the first call's next epoch yield, and a loaded
/// macOS runner did not deliver one within 50 ms.)
async fn warm(l: &Loaded, n: usize) {
    let parked = l.host.parked.load(std::sync::atomic::Ordering::SeqCst);
    let calls: Vec<_> = (0..n)
        .map(|_| {
            let p = l.plugin.clone();
            tokio::spawn(
                async move { call_import(&p, "models", "list-models", json!("park")).await },
            )
        })
        .collect();
    l.host.wait_parked(parked + n).await;
    // `notify_waiters` only wakes calls already waiting: repeat until all
    // have returned.
    while !calls.iter().all(|c| c.is_finished()) {
        l.host.release.notify_waiters();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for c in calls {
        c.await.unwrap().unwrap();
    }
    assert_eq!(l.plugin.live_instances(), n);
}

async fn parallel_round(p: &Arc<Plugin>) -> (Duration, HashSet<String>) {
    let start = Instant::now();
    let calls: Vec<_> = (0..4)
        .map(|_| {
            let p = p.clone();
            tokio::spawn(async move { call(&p, json!({"op": "spin-thread", "ms": 400})).await })
        })
        .collect();
    let mut threads = HashSet::new();
    for c in calls {
        threads.insert(c.await.unwrap().unwrap());
    }
    (start.elapsed(), threads)
}

#[tokio::test]
async fn four_spinning_calls_run_in_parallel_on_several_threads() {
    let _s = SERIAL.lock().await;
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    if cpus < 4 {
        println!("skipped: parallelism test needs 4 CPUs, this machine has {cpus}");
        return;
    }
    let l = load_fixture(|m| m.concurrency = 4).await;
    warm(&l, 4).await;
    let mut last = String::new();
    for attempt in 1..=2 {
        let before = loadavg();
        let (elapsed, threads) = parallel_round(&l.plugin).await;
        println!(
            "attempt {attempt}: 4 x 400 ms in {elapsed:?} on {} threads; loadavg before {before}, after {}",
            threads.len(),
            loadavg()
        );
        if elapsed < Duration::from_millis(800) && threads.len() >= 2 {
            return;
        }
        last = format!("{elapsed:?} on {} threads", threads.len());
    }
    panic!("not parallel after a retry: {last}");
}

#[tokio::test]
async fn spinning_guest_never_stalls_another_runtime() {
    let _s = SERIAL.lock().await;
    let l = load_fixture(|_| {}).await;
    l.plugin.warm().await.unwrap();
    let spin = l.plugin.call(
        "mcp.tool.invoke",
        &json!({"op": "spin", "ms": 2000}).to_string(),
        CallOptions::default(),
    );
    let ticker = async {
        let start = Instant::now();
        let mut last = Instant::now();
        let mut worst = Duration::ZERO;
        while start.elapsed() < Duration::from_millis(2000) {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let now = Instant::now();
            worst = worst.max(now - last);
            last = now;
        }
        worst
    };
    let (r, worst) = tokio::join!(spin, ticker);
    r.unwrap();
    println!("worst tick gap {worst:?}");
    assert!(worst < Duration::from_millis(100), "gap {worst:?}");
}

#[tokio::test]
async fn one_worker_thread_still_serves_a_second_call_while_a_guest_spins() {
    let _s = SERIAL.lock().await;
    let rt = build_runtime(1).unwrap();
    let host = PluginHost::builder()
        .runtime(rt.handle().clone())
        .resolver(resolver())
        .build();
    let mut m = fixture_manifest();
    m.concurrency = 2;
    let l = load_with(&host, fixture_bytes(), Some(m), None)
        .await
        .unwrap();
    warm(&l, 2).await;
    // A guest that never yielded would hold the only worker for the whole
    // 2 s spin: the 10 ms call must finish while the guest still spins
    // (checked on every attempt) and within 100 ms. One retry absorbs a
    // single scheduling stall of a loaded CI machine; a missing yield fails
    // the first attempt.
    let mut times = Vec::new();
    let mut overtaken = true;
    for attempt in 1..=2 {
        let before = loadavg();
        let a = async {
            let r = l
                .plugin
                .call(
                    "mcp.tool.invoke",
                    &json!({"op": "spin", "ms": 2000}).to_string(),
                    CallOptions::default(),
                )
                .await;
            (r, Instant::now())
        };
        let b = async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let start = Instant::now();
            let r = call(&l.plugin, json!({"op": "spin", "ms": 10})).await;
            (r, start.elapsed(), Instant::now())
        };
        let ((ra, a_end), (rb, b_time, b_end)) = tokio::join!(a, b);
        println!(
            "attempt {attempt}: 10 ms call took {b_time:?} next to a spinning guest on one worker; \
             loadavg before {before}, after {}",
            loadavg()
        );
        assert_eq!(ra, Ok("spun".to_string()));
        assert_eq!(rb, Ok("spun".to_string()));
        times.push(b_time);
        overtaken = b_end < a_end;
        if !overtaken || b_time < Duration::from_millis(100) {
            break;
        }
    }
    // A runtime may not be dropped inside an async context.
    drop(l);
    rt.shutdown_background();
    assert!(
        overtaken,
        "the 10 ms call only finished after the spinning guest: {times:?}"
    );
    assert!(
        times.iter().any(|t| *t < Duration::from_millis(100)),
        "10 ms call next to a spinning guest: {times:?}"
    );
}

#[tokio::test]
async fn never_yielding_guest_hits_its_deadline_while_another_call_completes() {
    let _s = SERIAL.lock().await;
    let l = load_fixture(|m| m.concurrency = 2).await;
    warm(&l, 2).await;
    let long = l.plugin.call(
        "mcp.tool.invoke",
        &json!({"op": "spin", "ms": 2000}).to_string(),
        CallOptions::default(),
    );
    let looping = async {
        let start = Instant::now();
        let r = call_with(&l.plugin, json!({"op": "loop"}), Duration::from_millis(200)).await;
        (r, start.elapsed())
    };
    let (long_r, (loop_r, elapsed)) = tokio::join!(long, looping);
    assert_eq!(loop_r, Err(CallError::Deadline));
    println!("deadline error after {elapsed:?}");
    assert!(elapsed < Duration::from_millis(300), "{elapsed:?}");
    assert_eq!(long_r.unwrap(), "spun");
    assert_eq!(l.plugin.live_instances(), 1, "timed-out instance discarded");
}

#[tokio::test]
async fn call_parked_in_a_host_operation_gets_deadline_and_cancellation() {
    let _s = SERIAL.lock().await;
    let l = load_fixture(|_| {}).await;
    let start = Instant::now();
    let r = l
        .plugin
        .call(
            "mcp.tool.invoke",
            &json!({"op": "call", "iface": "models", "func": "list-models", "input": "park"})
                .to_string(),
            CallOptions {
                timeout: Some(Duration::from_millis(200)),
                context: None,
            },
        )
        .await;
    assert_eq!(r, Err(CallError::Deadline));
    assert!(
        start.elapsed() < Duration::from_millis(400),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(l.host.parked.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(l.host.cancelled(), 1, "host operation's token fired");
    assert_eq!(l.plugin.live_instances(), 0);
}

#[tokio::test]
async fn dropping_the_caller_aborts_the_call_and_fires_its_token() {
    let _s = SERIAL.lock().await;
    let l = load_fixture(|_| {}).await;
    let fut = l.plugin.call(
        "mcp.tool.invoke",
        &json!({"op": "call", "iface": "models", "func": "list-models", "input": "park"})
            .to_string(),
        CallOptions::default(),
    );
    let host = l.host.clone();
    let caller = tokio::spawn(async move {
        let _ = fut.await;
    });
    host.wait_parked(1).await;
    caller.abort();
    let _ = caller.await;
    let deadline = Instant::now() + Duration::from_secs(2);
    while l.host.cancelled() < 1 || l.plugin.live_instances() > 0 {
        assert!(Instant::now() < deadline, "call not aborted");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The plugin stays usable.
    call(&l.plugin, json!({"op": "echo"})).await.unwrap();
}

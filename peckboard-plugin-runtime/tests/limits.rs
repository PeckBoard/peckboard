//! Memory budget, traps, WASI shims, pool behaviour, unload.

mod common;

use std::time::Duration;

use common::*;
use peckboard_plugin_runtime::manifest::Grant;
use peckboard_plugin_runtime::{CallError, PluginHost};
use serde_json::json;

#[tokio::test]
async fn memory_budget_refuses_allocation_beyond_it() {
    let l = load_fixture(|m| {
        m.memory_mib = 32;
        m.concurrency = 1;
    })
    .await;
    assert_eq!(
        call(&l.plugin, json!({"op": "alloc", "bytes": 8 << 20}))
            .await
            .unwrap(),
        (8 << 20).to_string()
    );
    let r = call(&l.plugin, json!({"op": "alloc", "bytes": 64 << 20})).await;
    assert!(
        matches!(&r, Err(CallError::Guest(e)) if e.contains("allocation")),
        "{r:?}"
    );
    // The instance survives a refused allocation and keeps working.
    call(&l.plugin, json!({"op": "echo"})).await.unwrap();
}

#[tokio::test]
async fn memory_budget_spans_all_memories() {
    let mut m = bare_manifest("memory");
    m.memory_mib = 128;
    let l = load_with(&default_host(), wat("memory.wat"), Some(m.clone()), None)
        .await
        .unwrap();
    let r = call(&l.plugin, json!({})).await;
    assert_eq!(r, Err(CallError::Guest("grow failed".into())));

    m.memory_mib = 120;
    let l = load_with(&default_host(), wat("memory.wat"), Some(m), None)
        .await
        .unwrap();
    let r = call(&l.plugin, json!({})).await;
    assert!(
        matches!(&r, Err(CallError::Setup(e)) if e.contains("memory budget")),
        "{r:?}"
    );
}

/// Host resources (WASI pollables) live outside the memory budget: a guest
/// creating them in a loop must hit the per-instance cap and trap, not
/// grow host memory until the deadline.
#[tokio::test]
async fn creating_host_handles_in_a_loop_fails_cleanly() {
    let l = load_with(
        &default_host(),
        wat("handles.wat"),
        Some(bare_manifest("handles")),
        None,
    )
    .await
    .unwrap();
    let r = call(&l.plugin, json!({})).await;
    assert!(matches!(&r, Err(CallError::Trap(_))), "{r:?}");
    // The instance is discarded with its table; the next call starts over.
    assert_eq!(l.plugin.live_instances(), 0);
    let r = call(&l.plugin, json!({})).await;
    assert!(matches!(&r, Err(CallError::Trap(_))), "{r:?}");
}

/// A13 follow-up, could-not-check item: handles of a resource the guest
/// defines itself (`resource.new`) live in Wasmtime's handle tables, not in
/// the capped host resource table. The store's component-handle cap stops a
/// loop creating them with a trap (Wasmtime's default cap would let the
/// fixture's 50,000 through).
#[tokio::test]
async fn creating_guest_resource_handles_in_a_loop_fails_cleanly() {
    let l = load_with(
        &default_host(),
        wat("guest-resources.wat"),
        Some(bare_manifest("guest-resources")),
        None,
    )
    .await
    .unwrap();
    let r = call(&l.plugin, json!({})).await;
    assert!(matches!(&r, Err(CallError::Trap(_))), "{r:?}");
    assert_eq!(l.plugin.live_instances(), 0);
}

#[tokio::test]
async fn trap_replaces_the_instance() {
    let l = load_fixture(|m| m.concurrency = 1).await;
    assert_eq!(
        call(&l.plugin, json!({"op": "counter"})).await.unwrap(),
        "1"
    );
    assert_eq!(
        call(&l.plugin, json!({"op": "counter"})).await.unwrap(),
        "2"
    );
    let r = call(&l.plugin, json!({"op": "trap"})).await;
    assert!(matches!(r, Err(CallError::Trap(_))), "{r:?}");
    assert_eq!(l.plugin.live_instances(), 0);
    assert_eq!(
        call(&l.plugin, json!({"op": "counter"})).await.unwrap(),
        "1"
    );
    assert_eq!(call(&l.plugin, json!({"op": "setups"})).await.unwrap(), "1");
    assert_eq!(l.plugin.instances_created(), 2);
}

#[tokio::test]
async fn guest_exit_ends_the_call_and_discards_the_instance() {
    let l = load_fixture(|m| m.concurrency = 1).await;
    let r = call(&l.plugin, json!({"op": "exit"})).await;
    // WASI 0.2 `exit` carries only success or failure, so code 3 arrives as 1.
    assert_eq!(r, Err(CallError::Trap("guest exited with code 1".into())));
    assert_eq!(l.plugin.live_instances(), 0);
    call(&l.plugin, json!({"op": "echo"})).await.unwrap();
}

#[tokio::test]
async fn wasi_shims_deny_environment_and_filesystem() {
    let l = load_fixture(|_| {}).await;
    assert_eq!(call(&l.plugin, json!({"op": "env"})).await.unwrap(), "0");
    let r = call(&l.plugin, json!({"op": "fs"})).await;
    assert!(
        matches!(r, Err(CallError::Guest(ref e)) if e.starts_with("fs:")),
        "{r:?}"
    );
    assert_eq!(
        call(&l.plugin, json!({"op": "print"})).await.unwrap(),
        "printed"
    );
}

#[tokio::test]
async fn setup_runs_once_per_instance_and_instances_are_reused() {
    let l = load_fixture(|m| m.concurrency = 2).await;
    for _ in 0..5 {
        assert_eq!(call(&l.plugin, json!({"op": "setups"})).await.unwrap(), "1");
    }
    assert_eq!(l.plugin.instances_created(), 1);
}

#[tokio::test]
async fn unsubscribed_hook_is_refused() {
    let l = load_fixture(|_| {}).await;
    let r = l
        .plugin
        .call("card.step.after", "{}", Default::default())
        .await;
    assert_eq!(r, Err(CallError::NotSubscribed("card.step.after".into())));
}

#[tokio::test]
async fn caller_waits_for_a_free_instance_then_reports_busy() {
    let l = load_fixture(|m| m.concurrency = 1).await;
    // The single instance is held by a call parked in a host operation
    // (released explicitly), not by a timed spin.
    let p = l.plugin.clone();
    let long =
        tokio::spawn(async move { call_import(&p, "models", "list-models", json!("park")).await });
    l.host.wait_parked(1).await;
    // Waits for the parked call to finish, within its own deadline.
    let host = l.host.clone();
    let waiter = call_with(&l.plugin, json!({"op": "echo"}), Duration::from_secs(30));
    let release = async {
        // Released only once the second call is queued behind the first.
        tokio::time::sleep(Duration::from_millis(50)).await;
        host.release.notify_waiters();
    };
    let (waited, ()) = tokio::join!(waiter, release);
    assert!(waited.is_ok(), "{waited:?}");
    long.await.unwrap().unwrap();

    // Busy: the instance stays held for the whole of the second call's
    // deadline.
    let p = l.plugin.clone();
    let long =
        tokio::spawn(async move { call_import(&p, "models", "list-models", json!("park")).await });
    l.host.wait_parked(2).await;
    let busy = call_with(&l.plugin, json!({"op": "echo"}), Duration::from_millis(200)).await;
    assert_eq!(busy, Err(CallError::Busy));
    l.host.release.notify_waiters();
    long.await.unwrap().unwrap();
}

#[tokio::test]
async fn idle_instances_above_one_are_dropped() {
    let host = PluginHost::builder()
        .resolver(resolver())
        .idle_ttl(Duration::from_millis(300))
        .build();
    let mut m = fixture_manifest();
    m.concurrency = 3;
    let l = load_with(&host, fixture_bytes(), Some(m), None)
        .await
        .unwrap();
    let calls: Vec<_> = (0..3)
        .map(|_| {
            let p = l.plugin.clone();
            tokio::spawn(async move { call(&p, json!({"op": "spin", "ms": 200})).await })
        })
        .collect();
    for c in calls {
        c.await.unwrap().unwrap();
    }
    assert_eq!(l.plugin.live_instances(), 3);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while l.plugin.live_instances() > 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "idle instances not reaped"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(l.plugin.idle_instances(), 1);
}

#[tokio::test]
async fn unload_refuses_new_calls_and_cancels_running_ones() {
    let l = load_fixture(|_| {}).await;
    let p = l.plugin.clone();
    let parked =
        tokio::spawn(async move { call_import(&p, "models", "list-models", json!("park")).await });
    l.host.wait_parked(1).await;
    l.plugin.unload().await;
    assert_eq!(parked.await.unwrap(), Err(CallError::Unloaded));
    assert_eq!(l.host.cancelled(), 1);
    assert_eq!(call(&l.plugin, json!({})).await, Err(CallError::Unloaded));
    assert_eq!(l.plugin.live_instances(), 0);
}

/// Owner decision (2026-12-14): a plugin the operator set nothing for
/// handles at least 5 calls at once and gives a call at least 120 s,
/// whatever smaller numbers its manifest asks for; a larger number in the
/// manifest stands; the operator's own number wins in both directions.
#[tokio::test]
async fn defaults_raise_the_manifest_to_five_calls_and_two_minutes() {
    let host = default_host();
    let mut m = fixture_manifest();
    m.concurrency = 1;
    m.deadline_secs = 15;
    let l = load_with(
        &host,
        fixture_bytes(),
        Some(m.clone()),
        Some(Grant::full(&m)),
    )
    .await
    .unwrap();
    assert_eq!(l.plugin.pool_size(), 5);
    assert_eq!(l.plugin.call_deadline(), Duration::from_secs(120));

    m.concurrency = 8;
    m.deadline_secs = 300;
    let l = load_with(
        &host,
        fixture_bytes(),
        Some(m.clone()),
        Some(Grant::full(&m)),
    )
    .await
    .unwrap();
    assert_eq!(l.plugin.pool_size(), 8);
    assert_eq!(l.plugin.call_deadline(), Duration::from_secs(300));

    let mut g = Grant::full(&m);
    g.concurrency = Some(12);
    g.deadline_secs = Some(30);
    let l = load_with(&host, fixture_bytes(), Some(m.clone()), Some(g))
        .await
        .unwrap();
    assert_eq!(l.plugin.pool_size(), 12, "above what the manifest asks for");
    assert_eq!(l.plugin.call_deadline(), Duration::from_secs(30));
}

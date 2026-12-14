//! Schedules: fire, skip while running, stop after unload.
//!
//! Every wait polls for the state it needs ([`wait_until`]) instead of
//! sleeping a fixed time and asserting a count, so a loaded machine only
//! makes the tests slower.

mod common;

use std::time::Duration;

use common::*;

#[tokio::test]
async fn schedule_fires() {
    let l = load_fixture(|_| {}).await;
    let hs = l
        .plugin
        .start_schedules_with(vec![("tick".into(), Duration::from_millis(50))]);
    let h = &hs[0];
    wait_until("three firings, two completed", || {
        h.fired() >= 3 && h.completed() >= 2
    })
    .await;
    assert_eq!(h.failed(), 0);
}

#[tokio::test]
async fn firing_is_skipped_while_the_schedule_still_runs() {
    let l = load_fixture(|_| {}).await;
    // The fixture echoes `{"name": …}`; a call parked in the host keeps the
    // firing running. Use a schedule name that parks.
    let hs = l
        .plugin
        .start_schedules_with(vec![("park".into(), Duration::from_millis(30))]);
    let h = &hs[0];
    wait_until("three skipped firings", || h.skipped() >= 3).await;
    assert!(h.is_running());
    assert_eq!(h.fired(), 1, "only one firing while it runs");
}

#[tokio::test]
async fn schedules_stop_after_unload() {
    let l = load_fixture(|_| {}).await;
    let hs = l
        .plugin
        .start_schedules_with(vec![("tick".into(), Duration::from_millis(30))]);
    wait_until("two firings", || hs[0].fired() >= 2).await;
    l.plugin.unload().await;
    // Let a firing that raced the unload settle, then make sure no new one
    // starts over ten periods (load only makes firings rarer, so this
    // cannot fail spuriously).
    tokio::time::sleep(Duration::from_millis(100)).await;
    let fired = hs[0].fired();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(hs[0].fired(), fired);
}

#[tokio::test]
async fn schedules_leave_an_instance_for_callers() {
    // Pool of 2: schedules may use at most one instance.
    let l = load_fixture(|m| m.concurrency = 2).await;
    let hs = l.plugin.start_schedules_with(vec![
        ("park".into(), Duration::from_millis(20)),
        ("park-too".into(), Duration::from_millis(20)),
    ]);
    // One schedule holds the only schedule slot; the other keeps being
    // skipped for want of one.
    wait_until("one schedule running, the other skipped", || {
        hs.iter().filter(|h| h.is_running()).count() == 1
            && hs.iter().any(|h| !h.is_running() && h.skipped() >= 2)
    })
    .await;
    assert_eq!(hs.iter().filter(|h| h.is_running()).count(), 1);
    call(&l.plugin, serde_json::json!({"op": "echo"}))
        .await
        .unwrap();
}

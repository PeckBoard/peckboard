//! Schedules: fire, skip while running, stop after unload.

mod common;

use std::time::Duration;

use common::*;

#[tokio::test]
async fn schedule_fires() {
    let l = load_fixture(|_| {}).await;
    let hs = l
        .plugin
        .start_schedules_with(vec![("tick".into(), Duration::from_millis(50))]);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let h = &hs[0];
    assert!(h.fired() >= 3, "fired {}", h.fired());
    assert!(h.completed() >= 2);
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
    tokio::time::sleep(Duration::from_millis(300)).await;
    let h = &hs[0];
    assert!(h.is_running());
    assert_eq!(h.fired(), 1, "only one firing while it runs");
    assert!(h.skipped() >= 3, "skipped {}", h.skipped());
}

#[tokio::test]
async fn schedules_stop_after_unload() {
    let l = load_fixture(|_| {}).await;
    let hs = l
        .plugin
        .start_schedules_with(vec![("tick".into(), Duration::from_millis(30))]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    l.plugin.unload().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let fired = hs[0].fired();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(hs[0].fired(), fired);
    assert!(fired >= 2);
}

#[tokio::test]
async fn schedules_leave_an_instance_for_callers() {
    // Pool of 2: schedules may use at most one instance.
    let l = load_fixture(|m| m.concurrency = 2).await;
    let hs = l.plugin.start_schedules_with(vec![
        ("park".into(), Duration::from_millis(20)),
        ("park-too".into(), Duration::from_millis(20)),
    ]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let running = hs.iter().filter(|h| h.is_running()).count();
    assert_eq!(running, 1);
    call(&l.plugin, serde_json::json!({"op": "echo"}))
        .await
        .unwrap();
}

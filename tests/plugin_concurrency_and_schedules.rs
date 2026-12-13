//! Server-side concurrency and background work of component plugins,
//! through `PluginManager` with the runtime crate's `echo` fixture:
//!
//! - two `invoke_mcp_tool` calls to one plugin overlap;
//! - a hook dispatch completes while a 2 s tool call of the same plugin
//!   (concurrency 2) is running;
//! - with concurrency 1 the second call waits for the first and both
//!   succeed;
//! - a manifest schedule fires once the server's boot step
//!   (`server::start_plugin_schedules`) enables schedules, never under
//!   `PECKBOARD_NO_RESUME=1`, and stops when the plugin is uninstalled.

#[path = "common/echo_fixture.rs"]
mod echo_fixture;

use std::sync::Arc;
use std::time::{Duration, Instant};

use peckboard::db::Db;
use peckboard::plugin::hooks::HookResult;
use peckboard::plugin::manager::PluginManager;
use peckboard::restart_resume::resume_disabled;
use serde_json::{Value, json};

async fn manager() -> (Arc<PluginManager>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::in_memory().unwrap();
    (Arc::new(PluginManager::new(dir.path(), db)), dir)
}

async fn spin(plugins: &PluginManager, ms: u64) -> anyhow::Result<Value> {
    plugins
        .invoke_mcp_tool("echo", json!({ "op": "spin", "ms": ms }), json!({}))
        .await
        .expect("fixture serves tool 'echo'")
}

#[tokio::test]
async fn two_tool_calls_to_one_plugin_overlap() {
    let (plugins, _dir) = manager().await;
    let wasm = echo_fixture::echo_with(|m| m.concurrency = 2);
    echo_fixture::install_granted(&plugins, &wasm).await;
    // Warm: both pool instances exist before timing.
    let (a, b) = tokio::join!(spin(&plugins, 10), spin(&plugins, 10));
    a.unwrap();
    b.unwrap();

    let started = Instant::now();
    let (a, b) = tokio::join!(spin(&plugins, 1000), spin(&plugins, 1000));
    let elapsed = started.elapsed();
    assert_eq!(a.unwrap(), json!("spun"));
    assert_eq!(b.unwrap(), json!("spun"));
    assert!(
        elapsed < Duration::from_millis(1800),
        "two 1 s calls took {elapsed:?}: they did not overlap"
    );
}

#[tokio::test]
async fn hook_dispatch_completes_while_a_long_tool_call_runs() {
    let (plugins, _dir) = manager().await;
    let wasm = echo_fixture::echo_with(|m| {
        m.concurrency = 2;
        m.hooks.push("session.agent.ended".into());
    });
    echo_fixture::install_granted(&plugins, &wasm).await;

    let p = plugins.clone();
    let long = tokio::spawn(async move { spin(&p, 2000).await });
    tokio::time::sleep(Duration::from_millis(200)).await;

    let started = Instant::now();
    let r = plugins
        .dispatch("session.agent.ended", json!({ "session_id": "s1" }))
        .await;
    let elapsed = started.elapsed();
    match r {
        HookResult::Allowed(payload) => {
            assert_eq!(payload["fixture"], "session.agent.ended", "{payload}");
            assert_eq!(payload["received"]["session_id"], "s1");
        }
        other => panic!("hook not handled: {other:?}"),
    }
    assert!(
        elapsed < Duration::from_millis(1000),
        "hook waited {elapsed:?} behind the tool call"
    );
    assert!(!long.is_finished(), "the tool call is still running");
    assert_eq!(long.await.unwrap().unwrap(), json!("spun"));
}

#[tokio::test]
async fn with_concurrency_one_the_second_call_waits_and_both_succeed() {
    let (plugins, _dir) = manager().await;
    let wasm = echo_fixture::echo_with(|m| m.concurrency = 1);
    echo_fixture::install_granted(&plugins, &wasm).await;
    spin(&plugins, 10).await.unwrap();

    let started = Instant::now();
    let (a, b) = tokio::join!(spin(&plugins, 500), spin(&plugins, 500));
    let elapsed = started.elapsed();
    assert_eq!(a.unwrap(), json!("spun"));
    assert_eq!(b.unwrap(), json!("spun"));
    assert!(
        elapsed >= Duration::from_millis(950),
        "two 500 ms calls on one instance took {elapsed:?}: they overlapped"
    );
}

/// Wait up to `limit` for `cond`.
async fn wait_for(limit: Duration, cond: impl Fn() -> bool) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cond()
}

#[tokio::test]
async fn schedule_fires_through_the_server_loop_and_stops_at_uninstall() {
    let (plugins, _dir) = manager().await;
    plugins.set_schedule_period_for_tests(Duration::from_millis(150));
    echo_fixture::install_granted(&plugins, &echo_fixture::echo_bytes()).await;
    assert!(
        plugins.schedules_of(echo_fixture::ECHO_ID).is_empty(),
        "schedules start only with the server loop"
    );

    let started = peckboard::server::start_plugin_schedules(&plugins, resume_disabled(None)).await;
    assert!(started);
    let handles = plugins.schedules_of(echo_fixture::ECHO_ID);
    assert_eq!(handles.len(), 1);
    assert_eq!(handles[0].name, "tick");
    let h = handles[0].clone();
    assert!(
        wait_for(Duration::from_secs(3), || h.completed() >= 2).await,
        "schedule fired {} times, completed {}",
        h.fired(),
        h.completed()
    );

    assert!(plugins.uninstall(echo_fixture::ECHO_ID).await.unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after = h.fired();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(h.fired(), after, "schedule kept firing after uninstall");
}

#[tokio::test]
async fn schedules_do_not_fire_under_no_resume() {
    let (plugins, _dir) = manager().await;
    plugins.set_schedule_period_for_tests(Duration::from_millis(150));
    echo_fixture::install_granted(&plugins, &echo_fixture::echo_bytes()).await;

    let no_resume = resume_disabled(Some("1"));
    assert!(no_resume);
    let started = peckboard::server::start_plugin_schedules(&plugins, no_resume).await;
    assert!(!started);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        plugins.schedules_of(echo_fixture::ECHO_ID).is_empty(),
        "no schedule runs under PECKBOARD_NO_RESUME"
    );
    // A later grant does not start them either.
    plugins
        .grant(
            echo_fixture::ECHO_ID,
            peckboard::plugin::manager::GrantDecision::All,
        )
        .await
        .unwrap();
    assert!(plugins.schedules_of(echo_fixture::ECHO_ID).is_empty());
}

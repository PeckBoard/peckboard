//! Server-side concurrency and background work of component plugins,
//! through `PluginManager` with the runtime crate's `echo` fixture:
//!
//! - two `invoke_mcp_tool` calls to one plugin overlap;
//! - a hook dispatch completes while a tool call of the same plugin
//!   (concurrency 2) is running;
//! - with concurrency 1 the second call waits for the first and both
//!   succeed;
//! - a manifest schedule fires once the server's boot step
//!   (`server::start_plugin_schedules`) enables schedules, never under
//!   `PECKBOARD_NO_RESUME=1`, and stops when the plugin is uninstalled.
//!
//! Overlap is shown by construction, not by elapsed time: a call that
//! writes to the plugin store parks inside that host operation (in the
//! [`Gate`] live host) until the test opens the gate, holding its pool
//! instance all the while, so the test knows which calls are inside the
//! plugin at the same moment.

#[path = "common/echo_fixture.rs"]
mod echo_fixture;

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use peckboard::db::Db;
use peckboard::plugin::api::LiveHost;
use peckboard::plugin::hooks::HookResult;
use peckboard::plugin::manager::PluginManager;
use peckboard::restart_resume::resume_disabled;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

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

/// A live host that parks every store notification, i.e. the `store-put`
/// host operation of the call that made it (a blocking-pool thread), until
/// the gate is opened. Each parked call reports its collection first.
struct Gate {
    arrived: UnboundedSender<String>,
    open: Mutex<bool>,
    cv: Condvar,
}

impl LiveHost for Gate {
    fn dispatch_capture(&self, _: String, _: String, _: bool) {}
    fn resume_session(&self, _: String, _: String) {}
    fn notify_plugin_data(&self, _plugin_id: String, collection: String) {
        let _ = self.arrived.send(collection);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.cv.wait(open).unwrap();
        }
    }
}

/// Opens the gate when dropped, so a failing test never leaves a parked
/// thread behind (the runtime would wait for it at shutdown).
struct Opener(Arc<Gate>);

impl Opener {
    fn open(&self) {
        *self.0.open.lock().unwrap() = true;
        self.0.cv.notify_all();
    }
}

impl Drop for Opener {
    fn drop(&mut self) {
        self.open();
    }
}

/// Install a closed [`Gate`] as `plugins`' live host.
fn gate(plugins: &PluginManager) -> (Opener, UnboundedReceiver<String>) {
    let (arrived, rx) = unbounded_channel();
    let gate = Arc::new(Gate {
        arrived,
        open: Mutex::new(false),
        cv: Condvar::new(),
    });
    plugins.set_live_host(gate.clone());
    (Opener(gate), rx)
}

/// A tool call that writes `collection` to the plugin store (and so parks
/// in the gate until it opens).
async fn put(plugins: &PluginManager, collection: &str) -> anyhow::Result<Value> {
    let input = json!({ "collection": collection, "key": "k", "data": { "v": 1 } });
    plugins
        .invoke_mcp_tool(
            "echo",
            json!({ "op": "call", "iface": "store", "func": "store-put", "input": input.to_string() }),
            json!({}),
        )
        .await
        .expect("fixture serves tool 'echo'")
}

type Call = tokio::task::JoinHandle<anyhow::Result<Value>>;

fn spawn_put(plugins: &Arc<PluginManager>, collection: &'static str) -> Call {
    let p = plugins.clone();
    tokio::spawn(async move { put(&p, collection).await })
}

/// Wait until every call in `calls` has parked in the gate; return the
/// collections in arrival order. A call that ends instead (for example
/// "plugin busy" at its deadline, when it never got an instance) fails the
/// test rather than hanging it.
async fn all_parked(rx: &mut UnboundedReceiver<String>, calls: &mut [&mut Call]) -> Vec<String> {
    let mut seen = Vec::new();
    while seen.len() < calls.len() {
        let ended = futures_util::future::select_all(calls.iter_mut().map(|c| &mut **c));
        tokio::select! {
            c = rx.recv() => seen.push(c.expect("the gate is alive")),
            (r, i, _) = ended => panic!("call {i} ended without parking: {r:?}"),
        }
    }
    seen
}

fn assert_stored(r: anyhow::Result<Value>) {
    let v = r.expect("the call succeeds");
    assert_eq!(v["ok"], true, "{v}");
}

#[tokio::test]
async fn two_tool_calls_to_one_plugin_overlap() {
    let (plugins, _dir) = manager().await;
    let (opener, mut rx) = gate(&plugins);
    let wasm = echo_fixture::echo_with(|m| m.concurrency = 2);
    echo_fixture::install_granted(&plugins, &wasm).await;

    let mut a = spawn_put(&plugins, "a");
    let mut b = spawn_put(&plugins, "b");
    // Both are parked inside the plugin at once: neither can leave before
    // the gate opens, so the second arrived while the first was running.
    let mut seen = all_parked(&mut rx, &mut [&mut a, &mut b]).await;
    seen.sort();
    assert_eq!(seen, ["a", "b"]);
    opener.open();
    assert_stored(a.await.unwrap());
    assert_stored(b.await.unwrap());
}

#[tokio::test]
async fn hook_dispatch_completes_while_a_long_tool_call_runs() {
    let (plugins, _dir) = manager().await;
    let (opener, mut rx) = gate(&plugins);
    let wasm = echo_fixture::echo_with(|m| {
        m.concurrency = 2;
        m.hooks.push("session.agent.ended".into());
    });
    echo_fixture::install_granted(&plugins, &wasm).await;

    let mut long = spawn_put(&plugins, "long");
    all_parked(&mut rx, &mut [&mut long]).await;

    // The tool call holds one instance until the gate opens; the hook must
    // be answered by the other one meanwhile (waiting behind the tool call
    // would end in "plugin busy" and an unanswered, passed-through hook).
    let r = plugins
        .dispatch("session.agent.ended", json!({ "session_id": "s1" }))
        .await;
    match r {
        HookResult::Allowed(payload) => {
            assert_eq!(payload["fixture"], "session.agent.ended", "{payload}");
            assert_eq!(payload["received"]["session_id"], "s1");
        }
        other => panic!("hook not handled: {other:?}"),
    }
    assert!(!long.is_finished(), "the tool call is still parked");
    opener.open();
    assert_stored(long.await.unwrap());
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

/// Wait for `cond`. `GUARD` is a hang guard only, generous so a loaded
/// machine does not fail the test.
async fn wait_for(cond: impl Fn() -> bool) -> bool {
    const GUARD: Duration = Duration::from_secs(60);
    let until = Instant::now() + GUARD;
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
    drop(handles);
    assert!(
        wait_for(|| h.completed() >= 2).await,
        "schedule fired {} times, completed {}",
        h.fired(),
        h.completed()
    );

    assert!(plugins.uninstall(echo_fixture::ECHO_ID).await.unwrap());
    // The schedule's loop (and any firing still finishing) holds the
    // handle; once only this test holds it, the loop has ended and nothing
    // can fire any more.
    assert!(
        wait_for(|| Arc::strong_count(&h) == 1).await,
        "the schedule loop still runs after uninstall ({} holders)",
        Arc::strong_count(&h)
    );
    assert!(plugins.schedules_of(echo_fixture::ECHO_ID).is_empty());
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

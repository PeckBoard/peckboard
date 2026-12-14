use std::sync::Weak;

use peckboard_plugin_runtime::manifest::Capability;

use super::*;
use crate::db::models::{NewFolder, NewSession};

/// The runtime's echo fixture (id `echo-fixture`): requests every
/// capability, subscribes to `mcp.tool.invoke` and `schedule.fire`, and
/// answers raw strings (`op` selects the behaviour; `call` calls any
/// import).
const ECHO: &[u8] = include_bytes!("../../../peckboard-plugin-runtime/fixtures/echo.wasm");
const ECHO_ID: &str = "echo-fixture";

fn manager(dir: &Path) -> (PluginManager, Db) {
    let db = Db::in_memory().unwrap();
    (PluginManager::new(dir, db.clone()), db)
}

/// Ask the fixture to call one import.
async fn call_import(
    mgr: &PluginManager,
    iface: &str,
    func: &str,
    input: serde_json::Value,
    scope: Option<CallScope>,
) -> Result<String, String> {
    mgr.call_raw(
        ECHO_ID,
        MCP_TOOL_INVOKE_HOOK,
        serde_json::json!({ "op": "call", "iface": iface, "func": func, "input": input.to_string() }),
        scope,
    )
    .await
}

fn user_scope() -> CallScope {
    CallScope::User {
        user_id: "u1".into(),
        folder_id: Some("f1".into()),
        project_id: None,
        session_id: None,
    }
}

// ── Install → pending → grant ────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn install_is_pending_until_granted_then_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, db) = manager(tmp.path());

    let info = mgr.install(ECHO_ID, ECHO).await.unwrap();
    assert_eq!(info.status, "pending");
    assert!(info.granted.is_empty());
    assert!(
        tmp.path()
            .join("plugins/components/echo-fixture.wasm")
            .is_file()
    );
    assert!(db.get_plugin_grant(ECHO_ID).await.unwrap().is_none());
    // Pending is inert: no listener, no tools, no call.
    assert!(!mgr.has_listeners(MCP_TOOL_INVOKE_HOOK).await);
    assert!(mgr.mcp_tools().await.is_empty());
    assert!(
        mgr.call_raw(ECHO_ID, MCP_TOOL_INVOKE_HOOK, serde_json::json!({}), None)
            .await
            .is_err()
    );

    let info = mgr
        .grant(ECHO_ID, GrantDecision::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.status, "approved");
    assert!(info.granted.contains(&"store".to_string()));
    let row = db.get_plugin_grant(ECHO_ID).await.unwrap().unwrap();
    assert_eq!(row.status, GRANT_GRANTED);
    assert_eq!(row.sha256, sha256_hex(ECHO));
    assert!(mgr.has_listeners(MCP_TOOL_INVOKE_HOOK).await);
    let out = mgr
        .call_raw(
            ECHO_ID,
            MCP_TOOL_INVOKE_HOOK,
            serde_json::json!({ "op": "echo" }),
            None,
        )
        .await
        .unwrap();
    assert!(out.contains("\"hook\":\"mcp.tool.invoke\""), "{out}");

    // Deny: stays installed, stops.
    let info = mgr
        .grant(ECHO_ID, GrantDecision::Deny)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.status, "denied");
    assert!(!mgr.has_listeners(MCP_TOOL_INVOKE_HOOK).await);
    assert_eq!(
        db.get_plugin_grant(ECHO_ID).await.unwrap().unwrap().status,
        GRANT_DENIED
    );

    // Uninstall clears file and grant.
    assert!(mgr.uninstall(ECHO_ID).await.unwrap());
    assert!(
        !tmp.path()
            .join("plugins/components/echo-fixture.wasm")
            .exists()
    );
    assert!(db.get_plugin_grant(ECHO_ID).await.unwrap().is_none());
    assert!(!mgr.uninstall(ECHO_ID).await.unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn install_refuses_bad_ids_and_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, _db) = manager(tmp.path());
    assert!(mgr.install("../evil", ECHO).await.is_err());
    assert!(mgr.install("session-control", ECHO).await.is_err());
    // The manifest names another id.
    assert!(mgr.install("other", ECHO).await.is_err());
    // Not a component.
    assert!(mgr.install(ECHO_ID, b"\0asm\x01\0\0\0").await.is_err());
    assert!(
        !tmp.path()
            .join("plugins/components/echo-fixture.wasm")
            .exists()
    );
    assert!(
        mgr.grant("nope", GrantDecision::All)
            .await
            .unwrap()
            .is_none()
    );
    assert!(PluginManager::empty().install(ECHO_ID, ECHO).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn grant_beyond_the_request_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, db) = manager(tmp.path());
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    let wide = Grant {
        ssh_hosts: vec!["*".into()],
        exec_programs: vec!["rm".into()],
        ..Default::default()
    };
    assert!(
        mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(wide)))
            .await
            .is_err()
    );
    assert!(db.get_plugin_grant(ECHO_ID).await.unwrap().is_none());
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::Pending));
}

/// A refused grant (400 at the route) leaves an approved plugin running
/// under its stored grant.
#[tokio::test(flavor = "multi_thread")]
async fn refused_grant_keeps_an_approved_plugin_running() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, db) = manager(tmp.path());
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    mgr.grant(ECHO_ID, GrantDecision::All)
        .await
        .unwrap()
        .unwrap();
    let wide = Grant {
        ssh_hosts: vec!["*".into()],
        exec_programs: vec!["rm".into()],
        ..Default::default()
    };
    assert!(
        mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(wide)))
            .await
            .is_err()
    );
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::Approved));
    assert_eq!(
        db.get_plugin_grant(ECHO_ID).await.unwrap().unwrap().status,
        GRANT_GRANTED
    );
    mgr.call_raw(
        ECHO_ID,
        MCP_TOOL_INVOKE_HOOK,
        serde_json::json!({ "op": "echo" }),
        None,
    )
    .await
    .unwrap();
}

/// The stored grant survives a restart for the same bytes; changed bytes
/// load pending; a reinstall within the grant keeps running; a narrower
/// grant than the request makes an upgrade `update_pending`.
#[tokio::test(flavor = "multi_thread")]
async fn boot_and_reinstall_follow_the_stored_grant() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::in_memory().unwrap();
    let mgr = PluginManager::new(tmp.path(), db.clone());
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    mgr.grant(ECHO_ID, GrantDecision::All).await.unwrap();
    mgr.shutdown().await;

    let mgr = PluginManager::new(tmp.path(), db.clone());
    mgr.load_all().await.unwrap();
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::Approved));
    mgr.shutdown().await;

    // Same component, different bytes, written behind the manager's back.
    let mut changed = ECHO.to_vec();
    changed.extend_from_slice(&[0, 4, 3, b'p', b'a', b'd']); // a trailing custom section "pad"
    std::fs::write(
        tmp.path().join("plugins/components/echo-fixture.wasm"),
        &changed,
    )
    .unwrap();
    let mgr = PluginManager::new(tmp.path(), db.clone());
    mgr.load_all().await.unwrap();
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::Pending));

    // An operator install of those bytes within the old grant keeps it.
    // An operator install of those bytes does NOT carry the old grant over
    // silently: the fixture requests (and was granted) broad items such as
    // `exec.any`, which need a fresh tick on the update consent (L6).
    let info = mgr.install(ECHO_ID, &changed).await.unwrap();
    assert_eq!(info.status, "update_pending");
    // The difference view gets the previous REQUEST (recorded at the grant).
    assert_eq!(
        info.previous_request,
        Some(Grant::full(&read_manifest(ECHO).unwrap()))
    );
    assert!(info.previous_declarations.is_some());
    assert_eq!(
        db.get_plugin_grant(ECHO_ID).await.unwrap().unwrap().sha256,
        sha256_hex(ECHO)
    );
    // A narrower (non-broad) grant, then an upgrade asking for nothing new:
    // it carries over, still narrowed (H2: narrowing alone never sends an
    // update to the operator).
    let mut narrow = Grant::default();
    narrow.capabilities.insert(Capability::Store);
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(narrow.clone())))
        .await
        .unwrap();
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::Approved));
    let info = mgr.install(ECHO_ID, ECHO).await.unwrap();
    assert_eq!(info.status, "approved");
    assert_eq!(info.grant, Some(narrow.clone()));
    assert!(info.previous_request.is_none());
    let row = db.get_plugin_grant(ECHO_ID).await.unwrap().unwrap();
    assert_eq!(row.sha256, sha256_hex(ECHO));
    assert_eq!(
        serde_json::from_str::<Grant>(&row.grant_json).unwrap(),
        narrow
    );
    // Still approved, still narrowed, after a restart.
    mgr.shutdown().await;
    let mgr = PluginManager::new(tmp.path(), db.clone());
    mgr.load_all().await.unwrap();
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::Approved));
    mgr.shutdown().await;
}

/// H2 / M1 through install and boot: an upgrade whose request adds a
/// parameter is `update_pending` (disabled) and carries the previous
/// request; one that adds nothing keeps the narrowed grant.
#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_that_adds_a_parameter_waits_for_the_operator() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::in_memory().unwrap();
    let mgr = PluginManager::new(tmp.path(), db.clone());
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    let mut narrow = Grant::default();
    narrow.capabilities.insert(Capability::Store);
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(narrow)))
        .await
        .unwrap();
    // Same component id, one more network host in the manifest.
    let mut m = read_manifest(ECHO).unwrap();
    m.version = "9.9.9".into();
    m.network.hosts.push("added.example.com".into());
    let wider = peckboard_plugin_runtime::manifest::write_manifest(ECHO, &m).unwrap();
    let info = mgr.install(ECHO_ID, &wider).await.unwrap();
    assert_eq!(info.status, "update_pending");
    let prev = info.previous_request.expect("previous request");
    assert!(
        !prev
            .network
            .hosts
            .contains(&"added.example.com".to_string())
    );
    assert!(
        info.request
            .unwrap()
            .network
            .hosts
            .contains(&"added.example.com".to_string())
    );
    assert!(mgr.mcp_tools().await.iter().all(|t| t.plugin != ECHO_ID));
    // Still waiting after a restart: the recorded request survives.
    mgr.shutdown().await;
    let mgr = PluginManager::new(tmp.path(), db.clone());
    mgr.load_all().await.unwrap();
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::UpdatePending));
    mgr.shutdown().await;
}

#[test]
fn boot_status_rules() {
    let m = read_manifest(ECHO).unwrap();
    let full = Grant::full(&m);
    let mut narrow = Grant::default();
    narrow.capabilities.insert(Capability::Store);
    for op in [false, true] {
        // The exact bytes of the decision: the decision holds.
        assert_eq!(
            boot_status(GRANT_GRANTED, true, op, Some(&full), None, &m),
            PluginStatus::Approved
        );
        assert_eq!(
            boot_status(GRANT_GRANTED, true, op, Some(&narrow), None, &m),
            PluginStatus::Approved
        );
        assert_eq!(
            boot_status(GRANT_DENIED, true, op, None, None, &m),
            PluginStatus::Denied
        );
        assert_eq!(
            boot_status(GRANT_GRANTED, true, op, None, None, &m),
            PluginStatus::Pending
        );
        assert_eq!(
            boot_status(GRANT_DENIED, false, op, None, None, &m),
            PluginStatus::Pending
        );
    }
    // Other bytes from an operator install: the update rules. The fixture's
    // full grant holds broad items (`exec.any`, …): never carried over (L6);
    // the non-broad case is in `broad_grants_do_not_carry_over`.
    for reviewed in [None, Some(&m)] {
        assert_eq!(
            boot_status(GRANT_GRANTED, false, true, Some(&full), reviewed, &m),
            PluginStatus::UpdatePending
        );
    }
    // A narrowed grant: with the recorded previous request (nothing new)
    // it carries over; without one, the old capability rule applies.
    assert_eq!(
        boot_status(GRANT_GRANTED, false, true, Some(&narrow), Some(&m), &m),
        PluginStatus::Approved
    );
    assert_eq!(
        boot_status(GRANT_GRANTED, false, true, Some(&narrow), None, &m),
        PluginStatus::UpdatePending
    );
    // Bytes changed outside an operator install: pending, whatever the grant.
    assert_eq!(
        boot_status(GRANT_GRANTED, false, false, Some(&full), Some(&m), &m),
        PluginStatus::Pending
    );
    assert_eq!(
        boot_status(GRANT_GRANTED, false, false, Some(&narrow), Some(&m), &m),
        PluginStatus::Pending
    );
}

// ── Boot: legacy files, embedded session-control ─────────────────────────

#[test]
fn legacy_files_move_aside() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("plugins");
    std::fs::create_dir_all(dir.join("components")).unwrap();
    std::fs::write(dir.join("notifier.wasm"), b"old").unwrap();
    std::fs::write(dir.join("ssh-fleet.wasm"), b"old").unwrap();
    std::fs::write(dir.join("openai-compat.wasm.superseded"), b"old").unwrap();
    std::fs::write(dir.join("claude.wasm"), b"old").unwrap();
    std::fs::write(dir.join("config.json"), b"{}").unwrap();
    std::fs::write(dir.join(".api.wasm.tmp"), b"partial").unwrap();
    std::fs::write(dir.join("components/echo-fixture.wasm"), b"new").unwrap();

    let moved = move_legacy_files(&dir).unwrap();
    assert_eq!(
        moved,
        [
            "claude.wasm",
            "notifier.wasm",
            "openai-compat.wasm.superseded",
            "ssh-fleet.wasm"
        ]
    );
    for name in &moved {
        assert!(!dir.join(name).exists());
        assert_eq!(
            std::fs::read(dir.join("legacy").join(name)).unwrap(),
            b"old"
        );
    }
    // Everything else stays.
    assert!(dir.join("config.json").exists());
    assert!(dir.join(".api.wasm.tmp").exists());
    assert!(dir.join("components/echo-fixture.wasm").exists());
    // Idempotent.
    assert!(move_legacy_files(&dir).unwrap().is_empty());
    // Listed as legacy: not superseded files, not crate-provider ids.
    assert_eq!(list_legacy(&dir.join("legacy")), ["notifier", "ssh-fleet"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn load_all_moves_legacy_and_runs_embedded_session_control() {
    let tmp = tempfile::tempdir().unwrap();
    let plugins = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(plugins.join("notifier.wasm"), b"old runtime").unwrap();
    std::fs::write(plugins.join("session-control.wasm"), b"old runtime").unwrap();
    let (mgr, _db) = manager(tmp.path());
    mgr.load_all().await.unwrap();

    assert!(plugins.join("legacy/notifier.wasm").is_file());
    assert!(!plugins.join("notifier.wasm").exists());
    let list = mgr.wasm_plugins().await;
    let notifier = list.iter().find(|p| p.name == "notifier").unwrap();
    assert_eq!(notifier.status, "legacy");
    // The old session-control blob is not listed as legacy: it is built in.
    assert_eq!(
        list.iter().filter(|p| p.name == "session-control").count(),
        1
    );
    let sc = list.iter().find(|p| p.name == "session-control").unwrap();
    assert_eq!(sc.status, "approved", "{:?}", sc.error);
    assert!(sc.error.is_none(), "{:?}", sc.error);
    assert!(mgr.has_listeners("timer.tick").await);
    assert!(mgr.has_listeners("session.message.before").await);
    assert!(!mgr.has_listeners("card.step.after").await);
    let tools = mgr.mcp_tools().await;
    assert!(
        tools
            .iter()
            .any(|t| t.name == "send_message" && t.plugin == "session-control")
    );
    // sessions-control (old `session_control`) hides every tool from workers.
    assert!(tools.iter().all(|t| !t.worker_allowed));
    let items = mgr.sidebar_items().await;
    assert!(
        items
            .iter()
            .any(|i| i.id == "orchestrators" && i.icon.is_some())
    );
    assert!(
        mgr.plugin_has_permission("session-control", Capability::UserAuthority)
            .await
    );
    assert!(
        !mgr.plugin_has_permission("session-control", Capability::Ssh)
            .await
    );
    // Built in: no grant changes, no uninstall.
    assert!(
        mgr.grant("session-control", GrantDecision::Deny)
            .await
            .is_err()
    );
    assert!(!mgr.uninstall("session-control").await.unwrap());

    // The crate catalog switches it off and on.
    mgr.set_embedded_active("session-control", false).await;
    assert!(!mgr.has_listeners("timer.tick").await);
    assert!(mgr.mcp_tools().await.is_empty());
    mgr.set_embedded_active("session-control", true).await;
    assert!(mgr.has_listeners("timer.tick").await);

    // Legacy entries can be removed.
    assert!(mgr.uninstall("notifier").await.unwrap());
    assert!(!plugins.join("legacy/notifier.wasm").exists());
    assert!(
        mgr.wasm_plugins()
            .await
            .iter()
            .all(|p| p.name != "notifier")
    );
    mgr.shutdown().await;
}

// ── Settings write rules (guard + host) ──────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn plugin_settings_follow_the_write_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, db) = manager(tmp.path());
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    mgr.grant(ECHO_ID, GrantDecision::All).await.unwrap();
    let set = |key: &str| serde_json::json!({ "key": key, "value": "x" });

    // `plugin_writable`: written.
    call_import(&mgr, "settings", "set-plugin-setting", set("note"), None)
        .await
        .unwrap();
    assert_eq!(
        db.get_plugin_setting_blocking(ECHO_ID, "note").unwrap(),
        Some(serde_json::json!("x"))
    );
    // Secret, origin-of-a-network-grant, not writable, undeclared: refused
    // before the host operation, nothing stored.
    for key in ["api_key", "base_url", "label", "undeclared"] {
        let r = call_import(&mgr, "settings", "set-plugin-setting", set(key), None).await;
        assert!(
            r.as_ref().is_err_and(|e| e.contains("denied")),
            "{key}: {r:?}"
        );
        assert_eq!(
            db.get_plugin_setting_blocking(ECHO_ID, key).unwrap(),
            None,
            "{key}"
        );
    }
    // The operator writes the secret through the admin API (the DB here);
    // the plugin may read it only while `secrets` names it in the grant.
    db.set_plugin_setting(ECHO_ID, "api_key", &serde_json::json!("s3cret"))
        .await
        .unwrap();
    let get = serde_json::json!({ "key": "api_key" });
    let r = call_import(&mgr, "settings", "get-plugin-setting", get.clone(), None).await;
    assert!(r.as_ref().is_ok_and(|v| v.contains("s3cret")), "{r:?}");

    let m = read_manifest(ECHO).unwrap();
    let mut no_secret = Grant::full(&m);
    no_secret.secrets.clear();
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(no_secret)))
        .await
        .unwrap();
    let r = call_import(&mgr, "settings", "get-plugin-setting", get, None).await;
    assert!(r.as_ref().is_err_and(|e| e.contains("denied")), "{r:?}");
    // A non-secret setting stays readable.
    let r = call_import(
        &mgr,
        "settings",
        "get-plugin-setting",
        serde_json::json!({ "key": "note" }),
        None,
    )
    .await;
    assert!(r.is_ok(), "{r:?}");
    mgr.shutdown().await;
}

// ── Old permission → capability ─────────────────────────────────────────

/// The four checks core made on old permission strings, expressed through
/// the capability that replaced each.
#[tokio::test(flavor = "multi_thread")]
async fn old_permission_checks_use_their_capabilities() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, db) = manager(tmp.path());
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "F".into(),
        path: tmp.path().to_string_lossy().to_string(),
        created_at: ts,
    })
    .await
    .unwrap();
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    let m = read_manifest(ECHO).unwrap();

    // Full grant: ssh-keys (old `ssh_keys`) and ssh (old `ssh`) hold.
    mgr.grant(ECHO_ID, GrantDecision::All).await.unwrap();
    assert!(
        mgr.plugin_has_permission(ECHO_ID, permissions::TERMINAL_KEYS)
            .await
    );
    assert!(
        mgr.plugin_has_permission(ECHO_ID, permissions::TERMINAL_HOSTS)
            .await
    );
    // sessions-control (old `session_control`): tools hidden from workers.
    let tools = mgr.mcp_tools().await;
    assert_eq!(tools.len(), 1);
    assert!(!tools[0].worker_allowed);
    // user-authority (old `user_authority`): a user request may create a
    // session (the trusted-caller proof).
    let r = call_import(
        &mgr,
        "sessions-write",
        "create-session",
        serde_json::json!({ "name": "made by plugin" }),
        Some(user_scope()),
    )
    .await
    .unwrap();
    assert!(r.contains("made by plugin"), "{r}");

    // Without user-authority the same request has no trusted caller, and
    // without ssh-keys the terminal check fails.
    let mut g = Grant::full(&m);
    g.capabilities.remove(&Capability::UserAuthority);
    g.capabilities.remove(&Capability::SshKeys);
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(g)))
        .await
        .unwrap();
    assert!(
        !mgr.plugin_has_permission(ECHO_ID, permissions::TERMINAL_KEYS)
            .await
    );
    assert!(
        mgr.plugin_has_permission(ECHO_ID, permissions::TERMINAL_HOSTS)
            .await
    );
    let r = call_import(
        &mgr,
        "sessions-write",
        "create-session",
        serde_json::json!({ "name": "refused" }),
        Some(user_scope()),
    )
    .await
    .unwrap();
    assert!(r.contains("no trusted caller"), "{r}");
    // An invocation scope does not need it.
    let inv = CallScope::Invocation {
        session_id: None,
        project_id: None,
        folder_id: Some("f1".into()),
    };
    let r = call_import(
        &mgr,
        "sessions-write",
        "create-session",
        serde_json::json!({ "name": "from a tool" }),
        Some(inv),
    )
    .await
    .unwrap();
    assert!(r.contains("from a tool"), "{r}");

    // Not granted at all: the guard refuses before the host runs.
    let mut g = Grant::full(&m);
    g.capabilities.remove(&Capability::SessionsWrite);
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(g)))
        .await
        .unwrap();
    let r = call_import(
        &mgr,
        "sessions-write",
        "create-session",
        serde_json::json!({ "name": "nope" }),
        Some(user_scope()),
    )
    .await;
    assert!(
        r.as_ref().is_err_and(|e| e.contains("sessions-write")),
        "{r:?}"
    );
    mgr.shutdown().await;
}

// ── No synchronous re-entry ──────────────────────────────────────────────

/// What the live host saw while the outer call's host operation was running.
#[derive(Debug, PartialEq, Eq)]
struct SeenInsideHostOp {
    /// Instances alive (idle or in use).
    live: usize,
    /// Instances idle, i.e. free for another call.
    idle: usize,
}

/// A live host whose store notification calls back into the same plugin,
/// the way the app's live host would dispatch a hook: on a spawned task.
/// It records the pool state at the moment of the notification (the outer
/// call is then inside its host operation and holds the only instance)
/// and hands the nested call's result back on a channel.
struct ReentrantLive {
    mgr: std::sync::Mutex<Weak<PluginManager>>,
    rt: tokio::runtime::Handle,
    seen: std::sync::Mutex<Option<SeenInsideHostOp>>,
    done: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<String, String>>>>,
}

impl super::super::api::LiveHost for ReentrantLive {
    fn dispatch_capture(&self, _: String, _: String, _: bool) {}
    fn resume_session(&self, _: String, _: String) {}
    fn notify_plugin_data(&self, _plugin_id: String, _collection: String) {
        let mgr = self.mgr.lock().unwrap().upgrade().unwrap();
        let plugin = mgr.find(ECHO_ID).unwrap().plugin.clone().unwrap();
        *self.seen.lock().unwrap() = Some(SeenInsideHostOp {
            live: plugin.live_instances(),
            idle: plugin.idle_instances(),
        });
        let tx = self.done.lock().unwrap().take();
        self.rt.spawn(async move {
            let r = mgr
                .call_raw(
                    ECHO_ID,
                    MCP_TOOL_INVOKE_HOOK,
                    serde_json::json!({ "op": "echo" }),
                    None,
                )
                .await;
            if let Some(tx) = tx {
                let _ = tx.send(r);
            }
        });
    }
}

/// Invariant: no host operation synchronously dispatches a hook into
/// plugins. With a pool of ONE instance, a host call whose side effect
/// reaches back into the same plugin must return first; the nested call
/// then gets the instance. A synchronous dispatch would leave the nested
/// call waiting for the instance its own caller holds, until the plugin's
/// deadline fails it with "plugin busy".
///
/// Proven without clocks: the notification is observed while the outer
/// call holds the only instance (`live 1, idle 0`), so the nested call can
/// succeed only after the outer call released it; both must succeed. The
/// only time bound is the plugin's own call deadline, which turns a
/// deadlock into the `Err` the assertions reject.
#[tokio::test(flavor = "multi_thread")]
async fn no_host_operation_dispatches_a_hook_synchronously() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, _db) = manager(tmp.path());
    let mgr = Arc::new(mgr);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let live = Arc::new(ReentrantLive {
        mgr: std::sync::Mutex::new(Arc::downgrade(&mgr)),
        rt: tokio::runtime::Handle::current(),
        seen: std::sync::Mutex::new(None),
        done: std::sync::Mutex::new(Some(tx)),
    });
    mgr.set_live_host(live.clone());
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    let m = read_manifest(ECHO).unwrap();
    let mut g = Grant::full(&m);
    g.concurrency = Some(1);
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(g)))
        .await
        .unwrap();
    let plugin = mgr.find(ECHO_ID).unwrap().plugin.clone().unwrap();
    assert_eq!(plugin.pool_size(), 1, "the grant caps the pool at one");

    let outer = call_import(
        &mgr,
        "store",
        "store-put",
        serde_json::json!({ "collection": "c", "key": "k", "data": { "v": 1 } }),
        None,
    )
    .await;
    assert!(
        outer.as_ref().is_ok_and(|o| o.contains("\"ok\":true")),
        "{outer:?}"
    );
    // The host operation reached back into the app while the outer call
    // held the only instance (set synchronously inside the call, so it is
    // there once the call has returned).
    assert_eq!(
        live.seen.lock().unwrap().take(),
        Some(SeenInsideHostOp { live: 1, idle: 0 }),
        "the store write notified while the outer call held the instance"
    );
    // Not waiting on any clock: the nested call ends either with the
    // instance (Ok) or with the plugin's own deadline (Err "plugin busy").
    let inner = rx.await.expect("the nested call reported");
    assert!(inner.is_ok(), "nested call: {inner:?}");
    assert_eq!(plugin.live_instances(), 1, "one instance served both calls");
    mgr.shutdown().await;
}

// ── Schedules ───────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn schedules_start_only_when_enabled_and_for_approved_plugins() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, _db) = manager(tmp.path());
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    mgr.enable_schedules().await;
    // Pending: nothing runs.
    assert!(mgr.find(ECHO_ID).unwrap().schedules.is_empty());
    mgr.grant(ECHO_ID, GrantDecision::All).await.unwrap();
    assert_eq!(mgr.find(ECHO_ID).unwrap().schedules.len(), 1);
    mgr.shutdown().await;

    let tmp = tempfile::tempdir().unwrap();
    let (mgr, _db) = manager(tmp.path());
    mgr.install(ECHO_ID, ECHO).await.unwrap();
    mgr.grant(ECHO_ID, GrantDecision::All).await.unwrap();
    // Not enabled (PECKBOARD_NO_RESUME): no schedule.
    assert!(mgr.find(ECHO_ID).unwrap().schedules.is_empty());
    mgr.enable_schedules().await;
    assert_eq!(mgr.find(ECHO_ID).unwrap().schedules.len(), 1);
    mgr.shutdown().await;
}

// ── Manifest → catalog ──────────────────────────────────────────────────

#[test]
fn settings_schema_maps_manifest_kinds_and_hides_hidden() {
    let m = read_manifest(ECHO).unwrap();
    let s = settings_schema(&m);
    let keys: Vec<&str> = s.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(
        keys,
        ["api_key", "base_url", "note", "label"],
        "`state` is hidden"
    );
    assert!(matches!(
        s.fields[0].kind,
        FieldKind::String { secret: true, .. }
    ));
    assert!(matches!(s.fields[1].kind, FieldKind::Url { .. }));
    assert_eq!(
        s.fields[2].title, "note",
        "an unlabelled setting shows its id"
    );
}

#[test]
fn hook_bits_cover_every_hook() {
    for (h, _) in HOOKS {
        assert!(hook_bit(h).is_some(), "{h}");
    }
    assert!(hook_bit("card.create.before").is_none());
}

#[tokio::test]
async fn empty_manager_has_no_listeners_and_starts_no_runtime() {
    let mgr = PluginManager::empty();
    assert!(!mgr.has_listeners("timer.tick").await);
    mgr.dispatch_notify("timer.tick", serde_json::json!({}));
    assert!(matches!(
        mgr.dispatch("session.message.before", serde_json::json!({ "a": 1 }))
            .await,
        HookResult::Allowed(_)
    ));
    assert!(mgr.host.get().is_none());
}

// ── Pure helpers (kept from the old manager) ────────────────────────────

#[test]
fn is_safe_plugin_id_accepts_only_bare_lowercase_ids() {
    assert!(is_safe_plugin_id("api"));
    assert!(is_safe_plugin_id("my-plugin_2"));
    assert!(!is_safe_plugin_id(""));
    assert!(!is_safe_plugin_id(".."));
    assert!(!is_safe_plugin_id("../evil"));
    assert!(!is_safe_plugin_id("a/b"));
    assert!(!is_safe_plugin_id("a.wasm"));
    assert!(!is_safe_plugin_id("API"));
    assert!(!is_safe_plugin_id("a b"));
    assert!(!is_safe_plugin_id(&"x".repeat(65)));
}

#[test]
fn accept_item_icon_gates_shape_and_size() {
    let svg = "  <svg viewBox=\"0 0 24 24\"><path d=\"M0 0h24\"/></svg>  ";
    assert_eq!(accept_item_icon(Some(svg)).as_deref(), Some(svg.trim()));
    assert_eq!(accept_item_icon(None), None);
    assert_eq!(accept_item_icon(Some("   ")), None);
    assert_eq!(accept_item_icon(Some("<img src=x>")), None);
    assert_eq!(accept_item_icon(Some("iVBORw0KGgo=")), None);
    let huge = format!("<svg>{}</svg>", "x".repeat(MAX_SIDEBAR_ICON_LEN));
    assert_eq!(accept_item_icon(Some(&huge)), None);
}

#[tokio::test]
async fn resolve_authed_scope_maps_session_header_to_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "Repo".into(),
        path: tmp.path().to_string_lossy().to_string(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_session(NewSession {
        id: "s1".into(),
        name: "S".into(),
        folder_id: "f1".into(),
        created_at: ts.clone(),
        last_activity: ts.clone(),
        user_id: Some("u1".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    // Another user's private chat session.
    db.create_session(NewSession {
        id: "s2".into(),
        name: "Private".into(),
        folder_id: "f1".into(),
        created_at: ts.clone(),
        last_activity: ts.clone(),
        user_id: Some("u2".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    let mgr = PluginManager::new(tmp.path(), db);
    let resolve = |h: BTreeMap<String, String>| {
        let mgr = &mgr;
        async move { mgr.resolve_authed_scope("u1", &h).await.unwrap() }
    };

    let mut h = BTreeMap::new();
    h.insert("x-peckboard-session-id".to_string(), "s1".to_string());
    let scope = resolve(h).await;
    assert_eq!(scope.folder_id.as_deref(), Some("f1"));
    assert_eq!(scope.session_id.as_deref(), Some("s1"));

    // M6: a session the logged-in user may not open is refused, not used.
    let mut theirs = BTreeMap::new();
    theirs.insert("x-peckboard-session-id".to_string(), "s2".to_string());
    assert!(mgr.resolve_authed_scope("u1", &theirs).await.is_err());
    assert_eq!(
        mgr.resolve_authed_scope("u2", &theirs)
            .await
            .unwrap()
            .session_id
            .as_deref(),
        Some("s2")
    );

    let mut bad = BTreeMap::new();
    bad.insert("x-peckboard-session-id".to_string(), "nope".to_string());
    assert!(resolve(bad).await.folder_id.is_none());
    let none = resolve(BTreeMap::new()).await;
    assert!(none.folder_id.is_none() && none.session_id.is_none());

    let mut fh = BTreeMap::new();
    fh.insert("x-peckboard-folder-id".to_string(), "f1".to_string());
    let fscope = resolve(fh).await;
    assert_eq!(fscope.folder_id.as_deref(), Some("f1"));
    assert!(fscope.project_id.is_none() && fscope.session_id.is_none());

    let mut bad_folder = BTreeMap::new();
    bad_folder.insert("x-peckboard-folder-id".to_string(), "nope".to_string());
    assert!(resolve(bad_folder).await.folder_id.is_none());

    let mut both = BTreeMap::new();
    both.insert("x-peckboard-session-id".to_string(), "s1".to_string());
    both.insert("x-peckboard-folder-id".to_string(), "f1".to_string());
    assert_eq!(resolve(both).await.session_id.as_deref(), Some("s1"));
}

// ── Branch review 2 (A11) ───────────────────────────────────────────────────

/// The echo fixture with its manifest edited by `f`.
fn echo_with(f: impl FnOnce(&mut Manifest)) -> Vec<u8> {
    let mut m = read_manifest(ECHO).unwrap();
    f(&mut m);
    peckboard_plugin_runtime::manifest::write_manifest(ECHO, &m).unwrap()
}

/// Everything `bytes` requests except `caps`.
fn full_without(bytes: &[u8], caps: &[Capability]) -> Grant {
    let mut g = Grant::full(&read_manifest(bytes).unwrap());
    for c in caps {
        g.capabilities.remove(c);
    }
    g
}

fn allowed(r: HookResult) -> serde_json::Value {
    match r {
        HookResult::Allowed(p) => p,
        _ => panic!("hook was not allowed"),
    }
}

/// H1: a hook is delivered only when the capability its payload needs is
/// GRANTED; `session.message.before` with `sessions-read` only is delivered
/// but its rewrite is ignored and audited as denied; `sessions-write` lets
/// it rewrite.
#[tokio::test(flavor = "multi_thread")]
async fn message_before_follows_the_grant_and_rewriting_needs_sessions_write() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, _db) = manager(tmp.path());
    let bytes = echo_with(|m| m.hooks.push(MESSAGE_BEFORE_HOOK.into()));
    mgr.install(ECHO_ID, &bytes).await.unwrap();
    let payload = serde_json::json!({ "text": "hello" });

    // Requested, not granted: never delivered.
    let g = full_without(
        &bytes,
        &[Capability::SessionsRead, Capability::SessionsWrite],
    );
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(g)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::Approved));
    assert!(!mgr.has_listeners(MESSAGE_BEFORE_HOOK).await);
    assert!(mgr.targets(MESSAGE_BEFORE_HOOK).is_empty());
    assert_eq!(
        allowed(mgr.dispatch(MESSAGE_BEFORE_HOOK, payload.clone()).await),
        payload
    );

    // `sessions-read` only: delivered, the rewrite is ignored.
    let g = full_without(&bytes, &[Capability::SessionsWrite]);
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(g)))
        .await
        .unwrap()
        .unwrap();
    assert!(mgr.has_listeners(MESSAGE_BEFORE_HOOK).await);
    assert_eq!(mgr.targets(MESSAGE_BEFORE_HOOK).len(), 1);
    assert_eq!(
        allowed(mgr.dispatch(MESSAGE_BEFORE_HOOK, payload.clone()).await),
        payload
    );
    let denied = mgr
        .audit_log(ECHO_ID, None, Some("denied"), 50)
        .await
        .unwrap();
    assert!(
        denied
            .iter()
            .any(|r| r.import == "verdict#rewrite"
                && r.capability.as_deref() == Some("sessions-write")),
        "{denied:?}"
    );

    // `sessions-write` too: the rewrite applies.
    mgr.grant(ECHO_ID, GrantDecision::All)
        .await
        .unwrap()
        .unwrap();
    let out = allowed(mgr.dispatch(MESSAGE_BEFORE_HOOK, payload.clone()).await);
    assert_eq!(out["fixture"], MESSAGE_BEFORE_HOOK, "{out}");
    mgr.shutdown().await;
}

/// H2: a decision is bound to the reviewed component; another SHA-256 or
/// manifest version is refused with `ComponentChanged` and changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn grant_is_bound_to_the_reviewed_component() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, db) = manager(tmp.path());
    let info = mgr.install(ECHO_ID, ECHO).await.unwrap();
    assert_eq!(info.sha256, sha256_hex(ECHO));

    let stale = Reviewed {
        sha256: "00".repeat(32),
        version: None,
    };
    let err = mgr
        .grant_reviewed(ECHO_ID, GrantDecision::All, &stale)
        .await
        .unwrap_err();
    let changed = err
        .downcast_ref::<ComponentChanged>()
        .expect("ComponentChanged");
    assert_eq!(changed.sha256, info.sha256);
    assert_eq!(changed.version, info.version);
    assert_eq!(mgr.status_of(ECHO_ID), Some(PluginStatus::Pending));
    assert!(db.get_plugin_grant(ECHO_ID).await.unwrap().is_none());

    let wrong_version = Reviewed {
        sha256: info.sha256.clone(),
        version: Some("0.0.0-other".into()),
    };
    assert!(
        mgr.grant_reviewed(ECHO_ID, GrantDecision::All, &wrong_version)
            .await
            .unwrap_err()
            .is::<ComponentChanged>()
    );

    let ok = Reviewed {
        sha256: info.sha256.to_uppercase(),
        version: Some(info.version.clone()),
    };
    let granted = mgr
        .grant_reviewed(ECHO_ID, GrantDecision::All, &ok)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(granted.status, "approved");
    // The decision is an operator record, written before the call returns;
    // the refused attempts wrote none.
    let decisions: Vec<_> = db
        .list_plugin_audit(ECHO_ID, None, None, 50)
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.import == "grants#decision")
        .collect();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert!(
        decisions[0].detail.starts_with("granted by the operator"),
        "{decisions:?}"
    );
    mgr.shutdown().await;
}

/// L5: a grant whose start fails leaves the previous state: no grant row
/// for the new decision, the previous status and running instance kept,
/// and the failure reported.
#[tokio::test(flavor = "multi_thread")]
async fn failed_start_leaves_the_previous_state() {
    let tmp = tempfile::tempdir().unwrap();
    let (mgr, db) = manager(tmp.path());
    mgr.install(ECHO_ID, ECHO).await.unwrap();

    // First grant fails to start: still pending, no row.
    mgr.fail_next_start.store(true, Ordering::Release);
    let info = mgr
        .grant(ECHO_ID, GrantDecision::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.status, "pending");
    assert!(
        info.error
            .as_deref()
            .unwrap_or("")
            .contains("did not start")
    );
    assert!(db.get_plugin_grant(ECHO_ID).await.unwrap().is_none());

    // Approved under a narrow grant; a wider grant that fails to start
    // keeps the narrow one stored and running.
    let mut narrow = Grant::default();
    narrow.capabilities.insert(Capability::Store);
    mgr.grant(ECHO_ID, GrantDecision::Grant(Box::new(narrow.clone())))
        .await
        .unwrap()
        .unwrap();
    mgr.fail_next_start.store(true, Ordering::Release);
    let info = mgr
        .grant(ECHO_ID, GrantDecision::All)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.status, "approved");
    assert_eq!(info.grant.as_ref(), Some(&narrow));
    let row = db.get_plugin_grant(ECHO_ID).await.unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Grant>(&row.grant_json).unwrap(),
        narrow
    );
    mgr.call_raw(
        ECHO_ID,
        MCP_TOOL_INVOKE_HOOK,
        serde_json::json!({ "op": "echo" }),
        None,
    )
    .await
    .unwrap();
    mgr.shutdown().await;
}

/// L6: a stored grant with a broad item never carries over to new bytes
/// silently; a non-broad covering grant does.
#[test]
fn broad_grants_do_not_carry_over() {
    let mut m = read_manifest(ECHO).unwrap();
    m.capabilities = [Capability::Store, Capability::Http, Capability::Ssh]
        .into_iter()
        .collect();
    m.network.hosts = vec!["api.example.com".into(), "*".into()];
    // `*.home.lan`, not `*.lan`: a pattern covering a whole top-level domain
    // is broad itself (A12 L1, `is_broad_host`).
    m.ssh.hosts = vec!["*.home.lan".into(), "*".into()];
    m.paths.clear();
    m.exec.programs.clear();
    m.exec.network_programs.clear();
    m.secrets.clear();
    let mut narrow = Grant::full(&m);
    narrow.network.hosts = vec!["api.example.com".into()];
    narrow.ssh_hosts = vec!["*.home.lan".into()];
    for reviewed in [None, Some(&m)] {
        assert!(carry_over(&narrow, reviewed, &m).is_some());
    }

    let mut star_host = narrow.clone();
    star_host.network.hosts.push("*".into());
    let mut star_ssh = narrow.clone();
    star_ssh.ssh_hosts.push("*".into());
    for reviewed in [None, Some(&m)] {
        assert!(carry_over(&star_host, reviewed, &m).is_none());
        assert!(carry_over(&star_ssh, reviewed, &m).is_none());
    }
    // L1: a pattern covering a whole top-level domain is as broad as `*`.
    let mut tld = m.clone();
    tld.network.hosts.push("*.com".into());
    let mut tld_grant = narrow.clone();
    tld_grant.network.hosts.push("*.com".into());
    assert!(carry_over(&tld_grant, Some(&tld), &tld).is_none());

    // Boot follows the same rule.
    for (g, want) in [
        (&narrow, PluginStatus::Approved),
        (&star_host, PluginStatus::UpdatePending),
    ] {
        for reviewed in [None, Some(&m)] {
            assert_eq!(
                boot_status(GRANT_GRANTED, false, true, Some(g), reviewed, &m),
                want
            );
        }
    }

    assert!(is_broad_path("~") && is_broad_path("~/") && is_broad_path("/"));
    assert!(is_broad_path("/home") && is_broad_path("/home/") && is_broad_path("/Users"));
    assert!(!is_broad_path("~/work") && !is_broad_path("/srv/data"));
    let full = Grant::full(&read_manifest(ECHO).unwrap());
    assert!(grant_is_broad(&full, &read_manifest(ECHO).unwrap()));
}

/// H2 / M1: the update rule compares the new request with the previous
/// REQUEST. A grant the operator narrowed carries over (narrowed as it
/// was) when the update asks for nothing new; anything new in the request
/// (a capability, a parameter, a declaration, a limit, or a dropped
/// per-program network list) makes it `update_pending`.
#[test]
fn updates_compare_the_new_request_with_the_previous_request() {
    let mut prev = read_manifest(ECHO).unwrap();
    prev.capabilities = [
        Capability::Store,
        Capability::Http,
        Capability::Exec,
        Capability::ExecNetwork,
        Capability::SessionsControl,
    ]
    .into_iter()
    .collect();
    prev.network = Default::default();
    prev.network.hosts = vec!["a.example.com".into(), "b.example.com".into()];
    prev.exec.programs = vec!["git".into(), "curl".into()];
    prev.exec.network_programs = vec!["curl".into()];
    prev.exec.env.clear();
    prev.paths.clear();
    prev.ssh.hosts.clear();
    prev.secrets.clear();
    prev.hooks.clear();
    prev.schedules.clear();
    prev.mcp_tools.clear();
    prev.routes = Default::default();
    prev.ui = Default::default();
    // The operator unticked sessions-control and b.example.com.
    let mut narrowed = Grant::full(&prev);
    narrowed.capabilities.remove(&Capability::SessionsControl);
    narrowed.network.hosts = vec!["a.example.com".into()];

    // The same request: carried over, still narrowed (H2).
    let same = prev.clone();
    let carried = carry_over(&narrowed, Some(&prev), &same).expect("carried over");
    assert_eq!(carried, narrowed);
    assert_eq!(
        boot_status(
            GRANT_GRANTED,
            false,
            true,
            Some(&narrowed),
            Some(&prev),
            &same
        ),
        PluginStatus::Approved
    );
    // The old rule (no recorded request) sent this to the operator.
    assert!(carry_over(&narrowed, None, &same).is_none());

    // A request that drops something: carried over, narrowed to it.
    let mut less = prev.clone();
    less.network.hosts = vec!["a.example.com".into()];
    less.exec.programs = vec!["curl".into()];
    less.exec.network_programs = vec!["curl".into()];
    let carried = carry_over(&narrowed, Some(&prev), &less).expect("carried over");
    assert_eq!(carried.exec_programs, vec!["curl".to_string()]);
    carried.check_within(&less).unwrap();

    // Anything new: update_pending (M1).
    let mut host = prev.clone();
    host.network.hosts.push("c.example.com".into());
    let mut program = prev.clone();
    program.exec.programs.push("rsync".into());
    let mut env = prev.clone();
    env.exec.env.push("TOKEN".into());
    let mut lan = prev.clone();
    lan.network.lan = true;
    let mut cap = prev.clone();
    cap.capabilities.insert(Capability::Cards);
    let mut more_calls = prev.clone();
    more_calls.concurrency = prev.concurrency + 1;
    let mut popups = prev.clone();
    popups.ui.popups = true;
    let mut connect = prev.clone();
    connect.ui.connect = vec!["https://cdn.example.com".into()];
    // Dropping the per-program list lets every program connect.
    let mut every_program = prev.clone();
    every_program.exec.network_programs.clear();
    for (what, m) in [
        ("host", &host),
        ("program", &program),
        ("env", &env),
        ("lan", &lan),
        ("capability", &cap),
        ("concurrency", &more_calls),
        ("popups", &popups),
        ("ui.connect", &connect),
        ("network_programs dropped", &every_program),
    ] {
        assert!(
            carry_over(&narrowed, Some(&prev), m).is_none(),
            "{what} must need consent"
        );
        assert_eq!(
            boot_status(GRANT_GRANTED, false, true, Some(&narrowed), Some(&prev), m),
            PluginStatus::UpdatePending,
            "{what}"
        );
    }
}

/// M2: overlapping routes of a later-installed plugin are not served for
/// it, whatever the load order, and its info says who owns them.
#[tokio::test(flavor = "multi_thread")]
async fn overlapping_routes_go_to_the_first_installed_plugin() {
    use peckboard_plugin_runtime::manifest::manifest::RouteDecl;
    let route = |m: &str, p: &str| RouteDecl {
        method: m.into(),
        path: p.into(),
    };
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::in_memory().unwrap();
    // `zzz` is installed first; `aaa` sorts (and loads) first.
    let zzz = echo_with(|m| {
        m.id = "zzz".into();
        m.hooks.push(HTTP_REQUEST_HOOK.into());
        m.routes.public = vec![route("GET", "/plugin-api/shared/:x")];
    });
    let aaa = echo_with(|m| {
        m.id = "aaa".into();
        m.hooks.push(HTTP_REQUEST_HOOK.into());
        m.routes.public = vec![
            route("*", "/plugin-api/*"),
            route("GET", "/plugin-api/shared/:y"),
            route("GET", "/plugin-api/aaa/own"),
        ];
    });
    let mgr = PluginManager::new(tmp.path(), db.clone());
    mgr.install("zzz", &zzz).await.unwrap();
    let info = mgr.install("aaa", &aaa).await.unwrap();
    // `aaa`'s catch-all and its `/shared/:y` overlap `zzz`'s route and are
    // blocked; its literal `/plugin-api/aaa/own` overlaps nothing of `zzz`,
    // so `aaa` owns it.
    let blocked = &info.declarations.routes_blocked;
    assert_eq!(blocked.len(), 2, "{info:?}");
    assert!(blocked.iter().all(|b| b.owner == "zzz"), "{blocked:?}");
    assert_eq!(blocked[0].route, "* /plugin-api/*");
    assert_eq!(blocked[1].route, "GET /plugin-api/shared/:y");
    assert_eq!(info.declarations.routes_blocked[0].route, "* /plugin-api/*");
    for id in ["zzz", "aaa"] {
        mgr.grant(id, GrantDecision::All).await.unwrap().unwrap();
    }
    let owner = |mgr: &PluginManager, path: &str| -> Vec<String> {
        mgr.route_targets(HTTP_REQUEST_HOOK, "GET", path, |m| &m.routes.public, None)
            .into_iter()
            .map(|(t, _)| t.id)
            .collect()
    };
    assert_eq!(owner(&mgr, "/plugin-api/shared/1"), vec!["zzz"]);
    assert_eq!(owner(&mgr, "/plugin-api/aaa/own"), vec!["aaa"]);
    // The blocked catch-all serves nothing for `aaa`.
    assert!(owner(&mgr, "/plugin-api/other").is_empty());
    mgr.shutdown().await;

    // After a restart (load order: `aaa` first) ownership is unchanged.
    let mgr = PluginManager::new(tmp.path(), db.clone());
    mgr.load_all().await.unwrap();
    assert_eq!(owner(&mgr, "/plugin-api/shared/1"), vec!["zzz"]);
    assert_eq!(owner(&mgr, "/plugin-api/aaa/own"), vec!["aaa"]);
    // Uninstalling the owner frees the route.
    mgr.uninstall("zzz").await.unwrap();
    assert_eq!(owner(&mgr, "/plugin-api/shared/1"), vec!["aaa"]);
    mgr.shutdown().await;
}

#[test]
fn route_overlap_rules() {
    assert!(routes_overlap("GET /a/:x", "GET /a/b"));
    assert!(routes_overlap("* /a/b", "POST /a/b"));
    assert!(!routes_overlap("GET /a/b", "POST /a/b"));
    assert!(routes_overlap("GET /a/*", "GET /a"));
    assert!(routes_overlap("GET /a/*rest", "get /a/b/c"));
    assert!(!routes_overlap("GET /a/b", "GET /a/c"));
    assert!(!routes_overlap("GET /a/:x", "GET /a/b/c"));
    assert!(routes_overlap("/a/:x/c", "GET /a/b/:y"));
}
#[test]
fn route_matches_literal_and_method() {
    let p = match_http_route("GET /plugin-api/health", "GET", "/plugin-api/health").unwrap();
    assert!(p.is_empty());
    assert!(match_http_route("get /plugin-api/health", "GET", "/plugin-api/health").is_some());
    assert!(match_http_route("POST /plugin-api/health", "GET", "/plugin-api/health").is_none());
    assert!(match_http_route("GET /plugin-api/health", "GET", "/plugin-api/other").is_none());
}

#[test]
fn route_captures_params() {
    let p = match_http_route("GET /plugin-api/cards/:id", "GET", "/plugin-api/cards/42").unwrap();
    assert_eq!(p.get("id").map(String::as_str), Some("42"));
    assert!(match_http_route("GET /plugin-api/cards/:id", "GET", "/plugin-api/cards").is_none());
    assert!(
        match_http_route(
            "GET /plugin-api/cards/:id",
            "GET",
            "/plugin-api/cards/42/extra"
        )
        .is_none()
    );
}

#[test]
fn route_method_wildcard_and_catch_all() {
    assert!(match_http_route("* /plugin-api/x", "DELETE", "/plugin-api/x").is_some());
    let p = match_http_route("* /plugin-api/*rest", "GET", "/plugin-api/a/b/c").unwrap();
    assert_eq!(p.get("rest").map(String::as_str), Some("a/b/c"));
    let p = match_http_route("GET /plugin-api/*rest", "GET", "/plugin-api").unwrap();
    assert_eq!(p.get("rest").map(String::as_str), Some(""));
}

#[test]
fn allow_string_body_is_verbatim() {
    match verdict_to_outcome(serde_json::json!({ "status": 201, "body": "hello" }), "p") {
        PluginHttpOutcome::Served {
            status,
            headers,
            body,
            ..
        } => {
            assert_eq!(status, 201);
            assert_eq!(body, b"hello");
            assert!(!headers.iter().any(|(k, _)| k == "content-type"));
        }
        other => panic!("expected Served, got {other:?}"),
    }
}

#[test]
fn allow_json_body_sets_content_type_and_defaults_status() {
    match verdict_to_outcome(serde_json::json!({ "body": { "ok": true } }), "p") {
        PluginHttpOutcome::Served {
            status,
            headers,
            body,
            ..
        } => {
            assert_eq!(status, 200);
            assert!(
                headers
                    .iter()
                    .any(|(k, v)| k == "content-type" && v == "application/json")
            );
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v, serde_json::json!({ "ok": true }));
        }
        other => panic!("expected Served, got {other:?}"),
    }
}

#[test]
fn allow_respects_plugin_content_type() {
    let outcome = verdict_to_outcome(
        serde_json::json!({
            "headers": { "Content-Type": "text/plain" },
            "body": { "ignored": "as-json-but-typed-text" }
        }),
        "p",
    );
    let PluginHttpOutcome::Served { headers, .. } = outcome else {
        panic!("expected Served");
    };
    let cts: Vec<_> = headers
        .iter()
        .filter(|(k, _)| k == "content-type")
        .collect();
    assert_eq!(cts.len(), 1);
    assert_eq!(cts[0].1, "text/plain");
}

#[test]
fn malformed_response_is_500() {
    match verdict_to_outcome(serde_json::json!({ "status": "nope" }), "p") {
        PluginHttpOutcome::Served { status, .. } => assert_eq!(status, 500),
        other => panic!("expected Served 500, got {other:?}"),
    }
}

#[test]
fn ui_panel_path_must_stay_under_plugin_api() {
    assert!(is_valid_panel_path("/plugin-api/v1/admin"));
    assert!(is_valid_panel_path("/plugin-api/v1/admin?tab=keys"));
    assert!(!is_valid_panel_path("https://evil.test/admin"));
    assert!(!is_valid_panel_path("//evil.test/admin"));
    assert!(!is_valid_panel_path("https://evil.test/plugin-api/x"));
    assert!(!is_valid_panel_path("/api/projects"));
    assert!(!is_valid_panel_path("/plugin-api"));
    assert!(!is_valid_panel_path("plugin-api/v1/admin"));
    assert!(!is_valid_panel_path(""));
    assert!(!is_valid_panel_path("/plugin-api/../api/projects"));
    assert!(!is_valid_panel_path("/plugin-api/..\\..\\api"));
    assert!(!is_valid_panel_path("/plugin-api/\\evil"));
}

//! A10: narrower grants. Hooks-only capabilities, origins from a list
//! setting, a program's working directory inside a granted path, exec audit
//! details without argument values, and "not granted" messages for broad
//! requests the operator left out.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use peckboard_plugin_runtime::broker::HttpBroker;
use peckboard_plugin_runtime::guard::Guard;
use peckboard_plugin_runtime::manifest::manifest::SettingDef;
use peckboard_plugin_runtime::manifest::{
    Capability, Grant, Import, ImportViolation, PathMode, PathRequest,
};
use peckboard_plugin_runtime::{
    CallError, CallInfo, CancelToken, GuardLimits, LoadError, MemoryAudit, Outcome,
};
use serde_json::json;

/// An absolute folder path on the system the tests run on.
const APP_DIR: &str = if cfg!(windows) {
    r"C:\srv\repos\app"
} else {
    "/srv/repos/app"
};

fn denied(r: &Result<String, CallError>) -> String {
    match r {
        Err(CallError::Guest(e)) if e.starts_with("denied: ") => e.clone(),
        other => panic!("expected a denial, got {other:?}"),
    }
}

#[tokio::test]
async fn a_component_importing_a_hooks_only_capability_is_refused_at_load() {
    let mut m = fixture_manifest();
    m.hooks.push("card.step.after".into());
    m.hooks_only.insert(Capability::Cards);
    let err = match load_with(&default_host(), fixture_bytes(), Some(m), None).await {
        Err(e) => e,
        Ok(_) => panic!("a component importing cards functions loaded with cards hooks_only"),
    };
    let LoadError::Imports(v) = err else {
        panic!("expected an import refusal, got {err:?}");
    };
    assert!(!v.is_empty());
    assert!(
        v.iter().all(|x| matches!(
            x,
            ImportViolation::HooksOnly {
                capability: Capability::Cards,
                ..
            }
        )),
        "{v:?}"
    );
}

#[tokio::test]
async fn the_guard_refuses_every_import_of_a_hooks_only_capability() {
    let mut m = fixture_manifest();
    m.hooks.push("card.step.after".into());
    m.hooks_only.insert(Capability::Cards);
    let grant = Grant::full(&m);
    let audit = Arc::new(MemoryAudit::new());
    let api = MockHost::new();
    let guard = Guard::new(
        Arc::from("echo-fixture"),
        Arc::new(m),
        Arc::new(grant),
        api.clone(),
        audit.clone(),
        resolver(),
        HttpBroker::new(8, 1 << 20),
        GuardLimits::default(),
        &[],
    );
    let call = Arc::new(CallInfo {
        plugin_id: Arc::from("echo-fixture"),
        call_id: 1,
        hook: "card.step.after".into(),
        context: None,
        deadline: Instant::now() + Duration::from_secs(10),
    });
    let cancel = CancelToken::new();
    for import in [Import::ListCards, Import::CreateCard, Import::UpdateCard] {
        let r = guard.call(&call, &cancel, import, "{}".into()).await;
        let e = r.expect_err("hooks-only import allowed");
        assert!(e.contains("hooks_only"), "{e}");
    }
    assert_eq!(api.calls_to(Import::CreateCard), 0);
    assert_eq!(audit.denials().len(), 3);
    // Other capabilities are unaffected.
    guard
        .call(&call, &cancel, Import::ListProjects, "{}".into())
        .await
        .unwrap();
}

fn with_printer_list(m: &mut peckboard_plugin_runtime::manifest::Manifest) {
    m.settings.push(
        serde_json::from_value::<SettingDef>(json!({ "id": "printers", "type": "string_list" }))
            .unwrap(),
    );
    m.network.origin_list_settings.push("printers".into());
}

#[tokio::test]
async fn origins_from_a_list_setting_follow_the_single_origin_rules() {
    // LAN entries need the `lan` flag, like a single origin setting.
    let l = load_fixture_granted(with_printer_list, |g| g.network.lan = false).await;
    l.host.lists.lock().unwrap().insert(
        "printers".into(),
        vec![
            "http://192.168.1.20:7125".into(),
            "https://printer.example.net".into(),
            "not a url".into(),
        ],
    );
    let get = |url: &str| json!({ "url": url });
    let r = call_import(
        &l.plugin,
        "http",
        "http-request",
        get("http://192.168.1.20:7125/api/printer"),
    )
    .await;
    assert!(denied(&r).contains("local network"), "{r:?}");

    let l = load_fixture(with_printer_list).await;
    l.host.lists.lock().unwrap().insert(
        "printers".into(),
        vec!["http://192.168.1.20:7125".into(), "not a url".into()],
    );
    call_import(
        &l.plugin,
        "http",
        "http-request",
        get("http://192.168.1.20:7125/api/printer"),
    )
    .await
    .unwrap();
    // Another port on the same address is not in the list.
    let r = call_import(
        &l.plugin,
        "http",
        "http-request",
        get("http://192.168.1.20:80/"),
    )
    .await;
    assert!(denied(&r).contains("not in the network grant"), "{r:?}");
    assert_eq!(l.host.calls_to(Import::HttpRequest), 1);

    // The plugin cannot rewrite the list.
    let r = call_import(
        &l.plugin,
        "settings",
        "set-plugin-setting",
        json!({ "key": "printers", "value": ["http://evil.example.org"] }),
    )
    .await;
    assert!(denied(&r).contains("names a network origin"), "{r:?}");
    assert_eq!(l.host.calls_to(Import::SetPluginSetting), 0);
    assert!(
        l.audit
            .denials()
            .iter()
            .any(|d| d.import == "settings#set-plugin-setting")
    );

    // An operator grant without the list setting ignores it.
    let l = load_fixture_granted(with_printer_list, |g| {
        g.network.origin_list_settings.clear();
    })
    .await;
    l.host
        .lists
        .lock()
        .unwrap()
        .insert("printers".into(), vec!["http://192.168.1.20:7125".into()]);
    let r = call_import(
        &l.plugin,
        "http",
        "http-request",
        get("http://192.168.1.20:7125/"),
    )
    .await;
    assert!(denied(&r).contains("not in the network grant"), "{r:?}");
}

#[tokio::test]
async fn a_working_directory_must_lie_inside_a_granted_path() {
    let dir = tempfile::tempdir().unwrap();
    let granted = dir.path().join("granted");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(granted.join("repo")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let prefix = granted.to_string_lossy().into_owned();
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.paths = vec![PathRequest {
                prefix: prefix.clone(),
                mode: PathMode::Read,
            }];
        },
    )
    .await;
    let exec = |cwd: &std::path::Path| json!({ "command": "git", "args": ["status"], "cwd": cwd.to_string_lossy() });
    call_import(&l.plugin, "exec", "exec", exec(&granted.join("repo")))
        .await
        .unwrap();
    let input = l.host.last_input(Import::Exec).unwrap();
    let canon = std::fs::canonicalize(granted.join("repo")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&input).unwrap();
    assert_eq!(v["cwd"], json!(canon.to_string_lossy()), "{input}");

    let r = call_import(&l.plugin, "exec", "exec", exec(&outside)).await;
    assert!(denied(&r).contains("working directory"), "{r:?}");
    let r = call_import(
        &l.plugin,
        "exec",
        "exec-any",
        json!({ "command": "sh", "cwd": 7 }),
    )
    .await;
    assert!(denied(&r).contains("cwd must be a string"), "{r:?}");
    assert_eq!(l.host.calls_to(Import::Exec), 1);

    // Without `paths` no working directory is accepted.
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.capabilities.remove(&Capability::Paths);
        },
    )
    .await;
    let r = call_import(&l.plugin, "exec", "exec", exec(&granted)).await;
    assert!(
        denied(&r).contains("capability 'paths' is not granted"),
        "{r:?}"
    );
}

#[tokio::test]
async fn the_exec_audit_detail_names_the_program_and_files_but_no_values() {
    let l = load_fixture(|_| {}).await;
    let secret = "s3cr3t-token-value";
    call_import(
        &l.plugin,
        "exec",
        "exec",
        json!({
            "command": "git",
            "args": ["-c", format!("http.extraHeader=Authorization: {secret}"), "fetch"],
            "files": { "cred": secret, "config": "x" }
        }),
    )
    .await
    .unwrap();
    let allowed: Vec<_> = l
        .audit
        .events()
        .into_iter()
        .filter(|e| e.outcome == Outcome::Allowed && e.import == "exec#exec")
        .collect();
    assert_eq!(allowed.len(), 1);
    let detail = &allowed[0].detail;
    assert_eq!(
        detail, "program 'git', 3 arguments, network allowed, files: config, cred",
        "{detail}"
    );
    assert!(!detail.contains(secret));
}

fn allowed_exec_details(l: &Loaded) -> Vec<String> {
    l.audit
        .events()
        .into_iter()
        .filter(|e| e.outcome == Outcome::Allowed && e.import.starts_with("exec#"))
        .map(|e| e.detail)
        .collect()
}

/// C1: `exec.network_programs` names the programs that keep the network;
/// the audit line says which way each run went.
#[tokio::test]
async fn the_exec_audit_detail_says_whether_the_program_may_connect() {
    let edit = |m: &mut peckboard_plugin_runtime::manifest::Manifest| {
        m.exec.programs = vec!["git".into(), "curl".into()];
        m.exec.network_programs = vec!["curl".into()];
    };
    let l = load_fixture(edit).await;
    for p in ["curl", "git"] {
        call_import(&l.plugin, "exec", "exec", json!({ "command": p }))
            .await
            .unwrap();
    }
    let d = allowed_exec_details(&l);
    assert_eq!(d[0], "program 'curl', 0 arguments, network allowed");
    assert_eq!(d[1], "program 'git', 0 arguments, network closed");

    // The operator narrowed the list away: curl is closed too.
    let l = load_fixture_granted(edit, |g| g.exec_network_programs.clear()).await;
    call_import(&l.plugin, "exec", "exec", json!({ "command": "curl" }))
        .await
        .unwrap();
    assert_eq!(
        allowed_exec_details(&l)[0],
        "program 'curl', 0 arguments, network closed"
    );
}

/// C1: `folder_id` runs a program in a named Peckboard folder, only with
/// `exec-folders`; the folder is named in the audit line.
#[tokio::test]
async fn a_folder_id_needs_exec_folders_and_a_known_folder() {
    let with_folders = |m: &mut peckboard_plugin_runtime::manifest::Manifest| {
        m.capabilities.insert(Capability::ExecFolders);
    };
    let l = load_fixture(with_folders).await;
    l.host
        .folders
        .lock()
        .unwrap()
        .insert("f-1".into(), APP_DIR.into());
    call_import(
        &l.plugin,
        "exec",
        "exec",
        json!({ "command": "git", "args": ["status"], "folder_id": "f-1" }),
    )
    .await
    .unwrap();
    // The host gets the id unchanged; it resolves the folder itself.
    let v: serde_json::Value =
        serde_json::from_str(&l.host.last_input(Import::Exec).unwrap()).unwrap();
    assert_eq!(v["folder_id"], "f-1");
    assert_eq!(
        allowed_exec_details(&l)[0],
        format!("program 'git', 1 argument, network allowed, in folder {APP_DIR} (id f-1)")
    );

    // Unknown id: an error, the program is not run.
    let r = call_import(
        &l.plugin,
        "exec",
        "exec",
        json!({ "command": "git", "folder_id": "nope" }),
    )
    .await;
    match &r {
        Err(CallError::Guest(e)) => assert!(e.contains("unknown folder id 'nope'"), "{e}"),
        other => panic!("expected an error, got {other:?}"),
    }
    // Not a string, or together with `cwd`: refused.
    let r = call_import(
        &l.plugin,
        "exec",
        "exec",
        json!({ "command": "git", "folder_id": 3 }),
    )
    .await;
    assert!(denied(&r).contains("folder_id must be a string"), "{r:?}");
    let r = call_import(
        &l.plugin,
        "exec",
        "exec",
        json!({ "command": "git", "folder_id": "f-1", "cwd": "/srv" }),
    )
    .await;
    assert!(denied(&r).contains("either cwd or folder_id"), "{r:?}");
    assert_eq!(l.host.calls_to(Import::Exec), 1);

    // Without the capability: denied and audited.
    let l = load_fixture_granted(with_folders, |g| {
        g.capabilities.remove(&Capability::ExecFolders);
    })
    .await;
    l.host
        .folders
        .lock()
        .unwrap()
        .insert("f-1".into(), APP_DIR.into());
    let r = call_import(
        &l.plugin,
        "exec",
        "exec-any",
        json!({ "command": "sh", "folder_id": "f-1" }),
    )
    .await;
    assert!(
        denied(&r).contains("needs capability 'exec-folders'"),
        "{r:?}"
    );
    assert_eq!(l.host.calls_to(Import::ExecAny), 0);
    assert!(
        l.audit
            .denials()
            .iter()
            .any(|d| d.detail.contains("exec-folders") && d.import == "exec#exec-any")
    );
}

#[tokio::test]
async fn a_left_out_broad_request_is_named_in_the_denial() {
    let l = load_fixture_granted(
        |m| m.network.hosts.push("*".into()),
        |g| {
            g.network.hosts.retain(|h| h != "*");
            g.ssh_hosts = vec!["*.lan".into()];
        },
    )
    .await;
    let r = call_import(
        &l.plugin,
        "http",
        "http-request",
        json!({ "url": "https://other.example.com/" }),
    )
    .await;
    assert!(
        denied(&r).contains("not granted: network host '*' (any host)"),
        "{r:?}"
    );
    let r = call_import(
        &l.plugin,
        "ssh",
        "ssh-probe",
        json!({ "host": "box.wan", "username": "u", "auth": { "password": "p" } }),
    )
    .await;
    assert!(
        denied(&r).contains("not granted: SSH host '*' (any host)"),
        "{r:?}"
    );
    let l = load_fixture_granted(
        |_| {},
        |g| {
            g.capabilities.remove(&Capability::ExecAny);
        },
    )
    .await;
    let r = call_import(&l.plugin, "exec", "exec-any", json!({ "command": "sh" })).await;
    assert!(
        denied(&r).contains("capability 'exec.any' is not granted"),
        "{r:?}"
    );
}

//! Unit tests of the host operations. They call the operations directly,
//! with the trusted context a caller would pass (moved out of the retired
//! host-binding module in A5c, unchanged).

use std::sync::Arc;

use super::cards::{create_card_impl, list_cards_impl, update_card_impl};
use super::exec::exec_impl;
use super::files::{
    list_project_files_impl, read_file_base64_impl, read_file_impl, write_file_impl,
};
use super::http::{http_fetch_impl, http_request_impl};
use super::models::list_models_impl;
use super::projects::list_projects_impl;
use super::questions::{ask_user_impl, get_answer_impl};
use super::sessions_control::{
    clear_session_impl, interrupt_session_impl, send_message_impl, set_session_model_impl,
};
use super::sessions_orchestrate::{
    orchestrate_create_session_impl, orchestrate_send_impl, orchestrate_session_state_impl,
    orchestrate_set_prompt_impl, orchestrate_terminate_impl,
};
use super::sessions_read::{
    get_session_impl, list_sessions_brief_impl, list_sessions_impl, read_session_events_impl,
    session_events_impl,
};
use super::sessions_write::{
    create_session_impl, dispatch_capture_impl, resume_session_impl, session_meta_set_impl,
    set_session_system_prompt_impl,
};
use super::settings::{get_plugin_setting_impl, set_plugin_setting_impl};
use super::ssh_keys::ssh_key_list_impl;
use super::store::{
    store_delete_impl, store_get_impl, store_list_impl, store_put_if_absent_impl, store_put_impl,
};
use super::{InvocationContext, LiveHost, TrustedCaller, UserContext};
use crate::db::Db;
use std::net::IpAddr;
use std::time::Duration;

use crate::db::models::{NewFolder, NewProject};
use crate::plugin::api::LiveAttachment;
use crate::plugin::api::exec::PLUGIN_EXEC_DIR;
use crate::plugin::api::http::is_blocked_fetch_ip;
use crate::plugin::api::projects::expand_home_path;
use crate::plugin::api::settings::{MAX_SETTING_KEY_LEN, MAX_SETTING_VALUE_LEN};

#[tokio::test]
async fn list_sessions_brief_impl_maps_kind_fields() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "f1".into(),
        path: "/tmp/f1".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    let mk = |id: &str| crate::db::models::NewSession {
        id: id.into(),
        name: id.into(),
        folder_id: "f1".into(),
        created_at: ts.clone(),
        last_activity: ts.clone(),
        ..Default::default()
    };
    db.create_session(crate::db::models::NewSession {
        is_worker: true,
        ..mk("worker")
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        is_expert: true,
        expert_kind: Some("subagent".into()),
        parent_session_id: Some("worker".into()),
        ..mk("chick")
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        is_temp: true,
        ..mk("temp")
    })
    .await
    .unwrap();

    let out = list_sessions_brief_impl(&db);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let rows = v["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "all sessions listed: {out}");
    let by_id = |id: &str| {
        rows.iter()
            .find(|r| r["session_id"] == id)
            .unwrap_or_else(|| panic!("missing {id}: {out}"))
    };
    assert_eq!(by_id("worker")["is_worker"], true);
    assert!(by_id("worker")["card_id"].is_null());
    assert_eq!(by_id("chick")["expert_kind"], "subagent");
    assert_eq!(by_id("chick")["parent_session_id"], "worker");
    assert!(by_id("chick")["subagent_completed_at"].is_null());
    assert_eq!(by_id("temp")["is_temp"], true);
    // Key names present even when null, so the plugin can rely on them.
    assert!(out.contains("\"repeating_task_id\""), "key missing: {out}");
    // Slim: no conversation ids, models, or prompt content.
    assert!(!out.contains("conversation_id"), "payload not slim: {out}");
    assert!(!out.contains("system_prompt"), "payload not slim: {out}");
    assert!(!out.contains("\"model\""), "payload not slim: {out}");
}

#[test]
fn store_impls_roundtrip_and_validate() {
    // Records `notify_plugin_data` so the test can assert exactly which
    // store writes announce themselves to plugin pages.
    struct NotifyRecorder(std::sync::Mutex<Vec<(String, String)>>);
    impl LiveHost for NotifyRecorder {
        fn dispatch_capture(&self, _session_id: String, _prompt: String, _clear_first: bool) {}
        fn resume_session(&self, _session_id: String, _text: String) {}
        fn notify_plugin_data(&self, plugin_id: String, collection: String) {
            self.0.lock().unwrap().push((plugin_id, collection));
        }
    }
    let recorder = NotifyRecorder(std::sync::Mutex::new(Vec::new()));
    let live: Option<&dyn LiveHost> = Some(&recorder);
    let db = Db::in_memory().unwrap();
    let pid = "experts";
    // put → get → list → delete via the host-fn impls (JSON in/out).
    let out = store_put_impl(
        &db,
        pid,
        r#"{"collection":"decisions","key":"d1","data":{"q":"why"}}"#,
        live,
    );
    assert!(out.contains("\"ok\":true"), "put: {out}");
    let got = store_get_impl(&db, pid, r#"{"collection":"decisions","key":"d1"}"#);
    assert!(got.contains("\"why\""), "get: {got}");
    let list = store_list_impl(&db, pid, r#"{"collection":"decisions"}"#);
    assert!(list.contains("\"d1\""), "list: {list}");
    // A contended put-if-absent (key taken, no TTL steal) must not notify.
    let contended = store_put_if_absent_impl(
        &db,
        pid,
        r#"{"collection":"decisions","key":"d1","data":1}"#,
        live,
    );
    assert!(
        contended.contains("\"acquired\":false"),
        "contended: {contended}"
    );
    let del = store_delete_impl(&db, pid, r#"{"collection":"decisions","key":"d1"}"#, live);
    assert!(del.contains("\"deleted\":true"), "delete: {del}");
    // Deleting a missing key is a no-op and must not notify.
    let noop = store_delete_impl(&db, pid, r#"{"collection":"decisions","key":"d1"}"#, live);
    assert!(noop.contains("\"deleted\":false"), "noop delete: {noop}");
    // Missing/oversized identifiers are rejected, not stored.
    let bad = store_put_impl(&db, pid, r#"{"collection":"","key":"k","data":1}"#, live);
    assert!(
        bad.contains("error"),
        "empty collection should error: {bad}"
    );
    // Exactly the effective writes notified: the put and the real delete.
    assert_eq!(
        *recorder.0.lock().unwrap(),
        vec![
            ("experts".to_string(), "decisions".to_string()),
            ("experts".to_string(), "decisions".to_string()),
        ]
    );
}

#[test]
fn session_meta_impls_roundtrip() {
    let db = Db::in_memory().unwrap();
    let set = session_meta_set_impl(
        &db,
        "experts",
        r#"{"session_id":"s1","data":{"kind":"pm"}}"#,
    );
    assert!(set.contains("\"ok\":true"), "set: {set}");
    let get = db
        .plugin_session_meta_get_blocking("s1", "experts")
        .unwrap();
    assert!(get.unwrap().contains("\"pm\""));
    // A session the plugin never tagged has no meta.
    let none = db
        .plugin_session_meta_get_blocking("nope", "experts")
        .unwrap();
    assert!(none.is_none());
}

#[tokio::test]
async fn session_events_impl_returns_slim_tail() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "f1".into(),
        path: "/tmp/f1".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        id: "s1".into(),
        name: "s1".into(),
        folder_id: "f1".into(),
        created_at: ts.clone(),
        last_activity: ts,
        ..Default::default()
    })
    .await
    .unwrap();

    db.append_event("s1", "user", serde_json::json!({ "text": "hi" }))
        .await
        .unwrap();
    db.append_event(
        "s1",
        "agent-tool-start",
        serde_json::json!({ "name": "Bash" }),
    )
    .await
    .unwrap();

    // From the beginning: slim shape, tool name surfaced, no `data` leak.
    let out = session_events_impl(&db, r#"{"session_id":"s1"}"#);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let events = v["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["seq"], 1);
    assert_eq!(events[0]["kind"], "user");
    assert!(
        events[0]["name"].is_null(),
        "non-tool event → null name: {out}"
    );
    assert_eq!(events[1]["kind"], "agent-tool-start");
    assert_eq!(events[1]["name"], "Bash");
    assert_eq!(v["latest_seq"], 2);
    assert!(!out.contains("\"text\""), "event data must not leak: {out}");

    // after_seq skips consumed events; empty tail → null latest_seq.
    let out = session_events_impl(&db, r#"{"session_id":"s1","after_seq":2}"#);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["events"].as_array().unwrap().len(), 0);
    assert!(
        v["latest_seq"].is_null(),
        "no events → null latest_seq: {out}"
    );

    // limit clamps to the window (oldest-first).
    let out = session_events_impl(&db, r#"{"session_id":"s1","limit":1}"#);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["events"].as_array().unwrap().len(), 1);
    assert_eq!(v["events"][0]["seq"], 1);
    assert_eq!(v["latest_seq"], 1);

    // Malformed JSON is an error, not a panic.
    assert!(session_events_impl(&db, "not json").contains("invalid request"));
}

/// `set_session_model` writes a plain (same provider + account) switch,
/// refuses one that would need a handover once a conversation exists,
/// and holds cross-folder targets to the same grant as the other tools.
#[tokio::test]
async fn set_session_model_switches_plainly_and_refuses_cross_provider() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    for f in ["f1", "f2"] {
        db.create_folder(NewFolder {
            id: f.into(),
            name: f.into(),
            path: format!("/tmp/{f}"),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
    }
    for (id, folder, conv) in [
        ("caller", "f1", None),
        ("pcb", "f1", Some("conv-1")),
        ("other", "f2", None),
    ] {
        db.create_session(crate::db::models::NewSession {
            id: id.into(),
            name: id.into(),
            folder_id: folder.into(),
            model: Some("claude:claude-opus-5-5@acc1".into()),
            conversation_id: conv.map(str::to_string),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let inv = InvocationContext {
        session_id: Some("caller".into()),
        project_id: None,
        folder_id: Some("f1".into()),
        authority: false,
        user_id: None,
    };
    let pid = "session-control";
    let call = |sid: &str, model: &str| {
        set_session_model_impl(
            &db,
            pid,
            &inv,
            &serde_json::json!({ "session_id": sid, "model": model }).to_string(),
            None,
        )
    };

    let ok = call("pcb", "claude:claude-fable-5-2@acc1");
    assert!(ok.contains("\"ok\":true"), "{ok}");
    let row = db.get_session("pcb").await.unwrap().unwrap();
    assert_eq!(row.model.as_deref(), Some("claude:claude-fable-5-2@acc1"));
    assert_eq!(
        row.conversation_id.as_deref(),
        Some("conv-1"),
        "resume kept"
    );

    let cross = call("pcb", "codex:gpt-5@acc2");
    assert!(cross.contains("Model menu"), "{cross}");
    let row = db.get_session("pcb").await.unwrap().unwrap();
    assert_eq!(row.model.as_deref(), Some("claude:claude-fable-5-2@acc1"));

    let xf = call("other", "claude:claude-fable-5-2@acc1");
    assert!(xf.contains("user approval"), "{xf}");
    assert!(call("nope", "claude:claude-fable-5-2@acc1").contains("not found"));
}
/// Focus mode: another session's message to a chat the user is talking
/// to is held (and listed, not delivered); the voice Assistant acting
/// for the user is not held; once the user is idle it goes straight
/// through to the live host.
#[tokio::test]
async fn send_message_is_held_while_the_user_talks_to_the_target() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "f1".into(),
        path: "/tmp/f1".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    for (id, kind) in [
        ("cf-pcb", None),
        ("cf-mochi", None),
        ("cf-voice", Some("voice")),
    ] {
        db.create_session(crate::db::models::NewSession {
            id: id.into(),
            name: id.into(),
            folder_id: "f1".into(),
            is_expert: kind.is_some(),
            expert_kind: kind.map(str::to_string),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let inv = |caller: &str| InvocationContext {
        session_id: Some(caller.into()),
        project_id: None,
        folder_id: Some("f1".into()),
        authority: false,
        user_id: None,
    };
    let send = |caller: &str, text: &str| {
        send_message_impl(
            &db,
            "session-control",
            &inv(caller),
            &serde_json::json!({ "session_id": "cf-pcb", "text": text }).to_string(),
            None,
        )
    };

    crate::service::chat_focus::note_user_message("cf-pcb");
    let held = send("cf-mochi", "board check done");
    assert!(held.contains("\"held\":true"), "{held}");
    let items = db.list_chat_focus_items("cf-pcb").await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].source_name, "cf-mochi");

    // The Assistant relaying the user's own request is not held.
    let voice = send("cf-voice", "the user asked for this");
    assert!(voice.contains("live control unavailable"), "{voice}");

    // User idle (turn over, window passed): delivered straight away.
    crate::service::chat_focus::note_turn_end("cf-pcb");
    crate::service::chat_focus::note_user_message_at(
        "cf-pcb",
        std::time::Instant::now() - crate::service::chat_focus::CHAT_FOCUS_WINDOW,
    );
    crate::service::chat_focus::note_turn_end("cf-pcb");
    let idle = send("cf-mochi", "another update");
    assert!(idle.contains("live control unavailable"), "{idle}");
    assert_eq!(db.list_chat_focus_items("cf-pcb").await.unwrap().len(), 1);
}

#[tokio::test]
async fn session_control_impls_validate_target_and_live() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "f1".into(),
        path: "/tmp/f1".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_folder(NewFolder {
        id: "f2".into(),
        name: "f2".into(),
        path: "/tmp/f2".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        id: "caller".into(),
        name: "caller".into(),
        folder_id: "f1".into(),
        created_at: ts.clone(),
        last_activity: ts.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        id: "s1".into(),
        name: "s1".into(),
        folder_id: "f1".into(),
        created_at: ts.clone(),
        last_activity: ts.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        id: "other".into(),
        name: "other".into(),
        folder_id: "f2".into(),
        created_at: ts.clone(),
        last_activity: ts,
        ..Default::default()
    })
    .await
    .unwrap();

    let inv = InvocationContext {
        session_id: Some("caller".into()),
        project_id: None,
        folder_id: Some("f1".into()),
        authority: false,
        user_id: None,
    };
    let pid = "session-control";

    // Unknown target id → "not found" (no boundary check, just existence).
    let nf = interrupt_session_impl(&db, pid, &inv, r#"{"session_id":"nope"}"#, None);
    assert!(nf.contains("not found"), "{nf}");

    // Same-folder known session, but no live host → unavailable.
    let nl = clear_session_impl(&db, pid, &inv, r#"{"session_id":"s1"}"#, None);
    assert!(nl.contains("live control unavailable"), "{nl}");

    // Cross-folder without grant is refused before live dispatch.
    let xf = interrupt_session_impl(&db, pid, &inv, r#"{"session_id":"other"}"#, None);
    assert!(xf.contains("user approval"), "{xf}");

    // Always grant unlocks cross-folder (still needs live host).
    crate::plugin::session_control_auth::grant_always(&db, pid, "caller").unwrap();
    let nl2 = interrupt_session_impl(&db, pid, &inv, r#"{"session_id":"other"}"#, None);
    assert!(nl2.contains("live control unavailable"), "{nl2}");

    // send_message refuses an empty payload (no text, no attachments).
    let empty = send_message_impl(&db, pid, &inv, r#"{"session_id":"s1","text":"  "}"#, None);
    assert!(empty.contains("requires"), "{empty}");

    // Malformed base64 attachment is rejected before dispatch.
    let bad = send_message_impl(
        &db,
        pid,
        &inv,
        r#"{"session_id":"s1","text":"hi","attachments":[{"filename":"a.png","mime_type":"image/png","data_base64":"!notbase64!"}]}"#,
        None,
    );
    assert!(bad.contains("invalid base64"), "{bad}");
}

#[tokio::test]
async fn read_session_events_enforces_folder_grant_and_ownership() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    for f in ["f1", "f2"] {
        db.create_folder(NewFolder {
            id: f.into(),
            name: f.into(),
            path: format!("/tmp/{f}"),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
    }
    for u in ["u1", "u2"] {
        db.create_user(crate::db::models::NewUser {
            id: u.into(),
            username: u.into(),
            email: None,
            password_hash: "h".into(),
            role: "user".into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
    }
    // caller + same: caller's folder. other: another folder, same owner.
    // private: another folder, ANOTHER owner (plain chat, no project).
    for (id, folder, owner) in [
        ("caller", "f1", "u1"),
        ("same", "f1", "u1"),
        ("other", "f2", "u1"),
        ("private", "f2", "u2"),
    ] {
        db.create_session(crate::db::models::NewSession {
            id: id.into(),
            name: id.into(),
            folder_id: folder.into(),
            user_id: Some(owner.into()),
            created_at: ts.clone(),
            last_activity: ts.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        db.append_event(
            id,
            "user",
            serde_json::json!({ "text": format!("hello {id}") }),
        )
        .await
        .unwrap();
    }

    let inv = InvocationContext {
        session_id: Some("caller".into()),
        project_id: None,
        folder_id: Some("f1".into()),
        authority: false,
        user_id: None,
    };
    let pid = "session-control";
    let read = |target: &str| {
        read_session_events_impl(
            &db,
            pid,
            &inv,
            &serde_json::json!({ "session_id": target }).to_string(),
        )
    };

    // Same folder → the summarized tail, no approval needed.
    let ok = read("same");
    assert!(ok.contains("hello same"), "{ok}");

    // Unknown id → not found.
    assert!(read("nope").contains("not found"));

    // Cross-folder without a grant → approval refusal, no content.
    let xf = read("other");
    assert!(xf.contains("user approval"), "{xf}");
    assert!(!xf.contains("hello other"), "{xf}");

    // Always grant unlocks the cross-folder read.
    crate::plugin::session_control_auth::grant_always(&db, pid, "caller").unwrap();
    let ok2 = read("other");
    assert!(ok2.contains("hello other"), "{ok2}");

    // Another user's plain chat stays unreadable even WITH the grant:
    // one user's approval can't hand over another user's transcript.
    let denied = read("private");
    assert!(denied.contains("not found"), "{denied}");
    assert!(!denied.contains("hello private"), "{denied}");
}

#[tokio::test]
async fn create_session_impl_inherits_caller_owner() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_user(crate::db::models::NewUser {
        id: "u1".into(),
        username: "u1".into(),
        email: None,
        password_hash: "h".into(),
        role: "user".into(),
        created_at: ts.clone(),
        updated_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "f1".into(),
        path: "/tmp/f1".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    // Caller (e.g. an agent spinning up an expert) owned by u1.
    db.create_session(crate::db::models::NewSession {
        id: "caller".into(),
        name: "caller".into(),
        folder_id: "f1".into(),
        created_at: ts.clone(),
        last_activity: ts.clone(),
        user_id: Some("u1".into()),
        ..Default::default()
    })
    .await
    .unwrap();

    let caller = TrustedCaller(InvocationContext {
        session_id: Some("caller".into()),
        project_id: None,
        folder_id: Some("f1".into()),
        authority: false,
        user_id: None,
    });
    let out = create_session_impl(
        &db,
        r#"{"name":"expert: x","is_expert":true,"expert_kind":"pm"}"#,
        &caller,
    );
    let sid = serde_json::from_str::<serde_json::Value>(&out).unwrap()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let spawned = db.get_session(&sid).await.unwrap().unwrap();
    // Plugin/expert-spawned session inherits the caller's owner.
    assert_eq!(spawned.user_id.as_deref(), Some("u1"));
    assert!(spawned.is_expert);
}

#[test]
fn expand_home_path_rules() {
    let home = Some(std::path::PathBuf::from("/home/u"));
    assert_eq!(
        expand_home_path("~/a/b", home.clone()).unwrap(),
        std::path::PathBuf::from("/home/u/a/b")
    );
    assert_eq!(
        expand_home_path("~", home.clone()).unwrap(),
        std::path::PathBuf::from("/home/u")
    );
    assert_eq!(
        expand_home_path("/abs/x", home.clone()).unwrap(),
        std::path::PathBuf::from("/abs/x")
    );
    assert!(expand_home_path("relative/x", home).is_err());
    assert!(expand_home_path("~/a", None).is_err());
}

/// `folder_path` (authority-only) registers the folder on first use,
/// reuses it afterwards, and `is_temp` lands on the session row.
#[tokio::test]
async fn create_session_impl_folder_path_and_is_temp() {
    let db = Db::in_memory().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let installs = tmp.path().join("installs");
    let req = |name: &str| {
        serde_json::json!({
            "name": name,
            "model": "mock:plan-review",
            "is_temp": true,
            "folder_path": installs.to_string_lossy(),
            "folder_name": "App installs",
        })
        .to_string()
    };

    // A tool invocation (no authority) must NOT get to pick a folder.
    let denied = create_session_impl(
        &db,
        &req("Install git"),
        &TrustedCaller(inv(None, Some("f-caller"))),
    );
    assert!(
        denied.contains("authenticated user request"),
        "non-authority folder_path must be refused: {denied}"
    );

    // An authenticated plugin-UI request registers the folder + temp session.
    let caller = TrustedCaller(inv_user());
    let out = create_session_impl(&db, &req("Install git"), &caller);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let sid = v["session"]["id"].as_str().expect("session id").to_string();
    let session = db.get_session(&sid).await.unwrap().unwrap();
    assert!(session.is_temp, "is_temp must persist");
    assert_eq!(session.model.as_deref(), Some("mock:plan-review"));
    assert!(installs.is_dir(), "directory must be created on disk");
    let folders = db.list_folders().await.unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].name, "App installs");
    assert_eq!(folders[0].id, session.folder_id);

    // Second create at the same path reuses the registered folder row.
    let out2 = create_session_impl(&db, &req("Install ripgrep"), &caller);
    let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
    let sid2 = v2["session"]["id"].as_str().unwrap().to_string();
    let session2 = db.get_session(&sid2).await.unwrap().unwrap();
    assert_eq!(session2.folder_id, session.folder_id);
    assert_eq!(db.list_folders().await.unwrap().len(), 1);

    // A relative path is refused before touching the filesystem.
    let bad = create_session_impl(
        &db,
        r#"{"name":"x","folder_path":"relative/path"}"#,
        &caller,
    );
    assert!(bad.contains("absolute"), "{bad}");

    // The global voice assistant's tool call may pick any folder too.
    let now = chrono::Utc::now().to_rfc3339();
    db.create_folder(crate::db::models::NewFolder {
        id: "f-voice".into(),
        name: "Voice".into(),
        path: tmp.path().join("voice").to_string_lossy().into(),
        created_at: now.clone(),
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        id: "voice-1".into(),
        name: "Assistant".into(),
        folder_id: "f-voice".into(),
        is_expert: true,
        expert_kind: Some("voice".into()),
        created_at: now.clone(),
        last_activity: now,
        ..Default::default()
    })
    .await
    .unwrap();
    let voice = TrustedCaller(InvocationContext {
        session_id: Some("voice-1".into()),
        ..inv(None, Some("f-voice"))
    });
    let pcb = tmp.path().join("preflight-pcb");
    let out3 = create_session_impl(
        &db,
        &serde_json::json!({ "name": "PCB", "folder_path": pcb.to_string_lossy() }).to_string(),
        &voice,
    );
    let v3: serde_json::Value = serde_json::from_str(&out3).unwrap();
    let sid3 = v3["session"]["id"]
        .as_str()
        .expect("voice may pick a folder");
    let s3 = db.get_session(sid3).await.unwrap().unwrap();
    let f3 = db.get_folder(&s3.folder_id).await.unwrap().unwrap();
    assert_eq!(f3.path, pcb.to_string_lossy());

    // ...or an existing folder by id; a plain tool caller may not.
    let by_id =
        serde_json::json!({ "name": "Install", "folder_id": session.folder_id }).to_string();
    let out4 = create_session_impl(&db, &by_id, &voice);
    let v4: serde_json::Value = serde_json::from_str(&out4).unwrap();
    let sid4 = v4["session"]["id"]
        .as_str()
        .expect("voice may pick a folder id");
    let s4 = db.get_session(sid4).await.unwrap().unwrap();
    assert_eq!(s4.folder_id, session.folder_id);
    let refused = create_session_impl(&db, &by_id, &TrustedCaller(inv(None, Some("f-voice"))));
    assert!(refused.contains("authenticated user request"), "{refused}");
}

fn inv(project: Option<&str>, folder: Option<&str>) -> InvocationContext {
    InvocationContext {
        session_id: None,
        project_id: project.map(str::to_string),
        folder_id: folder.map(str::to_string),
        authority: false,
        user_id: None,
    }
}

/// The full-authority context an authenticated user request resolves to.
fn inv_user() -> InvocationContext {
    InvocationContext {
        session_id: None,
        project_id: None,
        folder_id: None,
        authority: true,
        user_id: None,
    }
}

/// Under user authority a plugin reaches its own sessions across EVERY
/// project/folder — the boundary an MCP tool call is held to does not apply
/// (matching core's authenticated `/api/*` routes). It still only sees
/// sessions it manages (its own `session_meta`).
#[tokio::test]
async fn user_authority_sees_all_owned_sessions() {
    let db = setup().await; // f1 / p1
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f2".into(),
        name: "Other".into(),
        path: "/tmp/f2u".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_project(NewProject {
        id: "p2".into(),
        name: "Other".into(),
        context: String::new(),
        folder_id: "f2".into(),
        worker_count: 1,
        status: "active".into(),
        workflow: "task".into(),
        model: None,
        effort: None,
        parallel_instructions: false,
        auto_notify_changes: false,
        worker_communication: false,
        created_at: ts.clone(),
        last_accessed_at: ts,
        budget_usd_cents: None,
        budget_period: None,
        worktree_isolation: false,
    })
    .await
    .unwrap();
    let pid = "experts";
    // One expert in each project, both marked by the plugin.
    let mut ids = Vec::new();
    for (proj, fold) in [("p1", "f1"), ("p2", "f2")] {
        let sid = serde_json::from_str::<serde_json::Value>(&create_session_impl(
            &db,
            r#"{"name":"expert"}"#,
            &TrustedCaller(inv(Some(proj), Some(fold))),
        ))
        .unwrap()["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        session_meta_set_impl(
            &db,
            pid,
            &format!(r#"{{"session_id":"{sid}","data":{{"kind":"pm"}}}}"#),
        );
        ids.push(sid);
    }

    // A p1-scoped MCP caller sees only the p1 expert.
    let scoped = list_sessions_impl(&db, pid, "{}", &inv(Some("p1"), Some("f1")));
    let sv: serde_json::Value = serde_json::from_str(&scoped).unwrap();
    assert_eq!(
        sv["sessions"].as_array().unwrap().len(),
        1,
        "scoped: {scoped}"
    );

    // An authenticated user sees BOTH (across projects).
    let all = list_sessions_impl(&db, pid, "{}", &inv_user());
    let av: serde_json::Value = serde_json::from_str(&all).unwrap();
    assert_eq!(
        av["sessions"].as_array().unwrap().len(),
        2,
        "authority: {all}"
    );

    // ...and may read the cross-project one a scoped caller cannot.
    let cross = &ids[1]; // the p2 expert
    let scoped_get = get_session_impl(
        &db,
        pid,
        &format!(r#"{{"session_id":"{cross}"}}"#),
        &inv(Some("p1"), Some("f1")),
    );
    assert!(
        scoped_get.contains("not found"),
        "scoped must refuse: {scoped_get}"
    );
    let user_get = get_session_impl(
        &db,
        pid,
        &format!(r#"{{"session_id":"{cross}"}}"#),
        &inv_user(),
    );
    assert!(
        user_get.contains("\"session\""),
        "authority must read: {user_get}"
    );
}

/// The load-bearing test: the session host functions create rows in the
/// caller's scope and refuse to read/update/append outside it, even when
/// the plugin owns (has marked) the target. See `fetch_owned_visible_session`.
#[tokio::test]
async fn session_host_fns_are_owned_and_scoped() {
    let db = setup().await; // folder f1 / project p1
    // A second folder + project the caller must never reach.
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f2".into(),
        name: "Other".into(),
        path: "/tmp/f2".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_project(NewProject {
        id: "p2".into(),
        name: "Other".into(),
        context: String::new(),
        folder_id: "f2".into(),
        worker_count: 1,
        status: "active".into(),
        workflow: "task".into(),
        model: None,
        effort: None,
        parallel_instructions: false,
        auto_notify_changes: false,
        worker_communication: false,
        created_at: ts.clone(),
        last_accessed_at: ts,
        budget_usd_cents: None,
        budget_period: None,
        worktree_isolation: false,
    })
    .await
    .unwrap();

    let pid = "experts";
    let caller = TrustedCaller(inv(Some("p1"), Some("f1")));

    // create_session lands in the *caller's* folder/project, ignoring any
    // ids the plugin might try to supply.
    let out = create_session_impl(&db, r#"{"name":"expert: auth"}"#, &caller);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v.get("error").is_none(), "create: {out}");
    assert_eq!(v["session"]["folder_id"], "f1");
    assert_eq!(v["session"]["project_id"], "p1");
    assert_eq!(v["session"]["is_expert"], false); // generic; expert-ness is meta
    let sid = v["session"]["id"].as_str().unwrap().to_string();

    // Opting in via the flags sets the core classification columns.
    let out2 = create_session_impl(
        &db,
        r#"{"name":"expert: ws","is_expert":true,"expert_kind":"knowledge"}"#,
        &caller,
    );
    let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
    assert!(v2.get("error").is_none(), "create flagged: {out2}");
    assert_eq!(v2["session"]["is_expert"], true);
    assert_eq!(v2["session"]["expert_kind"], "knowledge");
    // `voice` is core-only: it would run the session with bypass.
    let voice = create_session_impl(
        &db,
        r#"{"name":"sneaky","is_expert":true,"expert_kind":" Voice "}"#,
        &caller,
    );
    assert!(voice.contains("reserved"), "voice kind: {voice}");
    // Before the plugin marks it, it doesn't "own" it → not found.
    let pre = get_session_impl(&db, pid, &format!(r#"{{"session_id":"{sid}"}}"#), &caller);
    assert!(pre.contains("not found"), "unowned read: {pre}");

    // Mark it as this plugin's expert session.
    session_meta_set_impl(
        &db,
        pid,
        &format!(r#"{{"session_id":"{sid}","data":{{"kind":"knowledge"}}}}"#),
    );

    // Now get/list work for the owner+caller.
    let got = get_session_impl(&db, pid, &format!(r#"{{"session_id":"{sid}"}}"#), &caller);
    assert!(got.contains("expert: auth"), "owned read: {got}");

    let list = list_sessions_impl(&db, pid, "{}", &caller);
    let lv: serde_json::Value = serde_json::from_str(&list).unwrap();
    assert_eq!(lv["sessions"].as_array().unwrap().len(), 1, "list: {list}");
    assert_eq!(lv["sessions"][0]["meta"]["kind"], "knowledge");

    // Ownership: a *different* plugin can't reach this plugin's session.
    let other = get_session_impl(
        &db,
        "intruder",
        &format!(r#"{{"session_id":"{sid}"}}"#),
        &caller,
    );
    assert!(other.contains("not found"), "cross-plugin read: {other}");

    // Scope escalation: a session this plugin owns but in p2/f2 is invisible
    // to a p1/f1 caller — even with a valid id.
    let foreign = create_session_impl(
        &db,
        r#"{"name":"foreign"}"#,
        &TrustedCaller(inv(Some("p2"), Some("f2"))),
    );
    let fid = serde_json::from_str::<serde_json::Value>(&foreign).unwrap()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    session_meta_set_impl(
        &db,
        pid,
        &format!(r#"{{"session_id":"{fid}","data":{{}}}}"#),
    );
    let leak = get_session_impl(&db, pid, &format!(r#"{{"session_id":"{fid}"}}"#), &caller);
    assert!(
        leak.contains("not found"),
        "cross-project read must be refused: {leak}"
    );
    // …and it must not appear in the p1 caller's listing.
    let list2 = list_sessions_impl(&db, pid, "{}", &caller);
    let lv2: serde_json::Value = serde_json::from_str(&list2).unwrap();
    assert_eq!(
        lv2["sessions"].as_array().unwrap().len(),
        1,
        "foreign leaked into list: {list2}"
    );
}

/// `peckboard_set_session_system_prompt` is gated by **visibility only**
/// (a plugin may steer a session it never marked), so the folder/project
/// floor is the whole boundary. Also covers library-name resolution, the
/// clear-both-columns case, and the length cap.
#[tokio::test]
async fn set_session_system_prompt_impl_resolves_scopes_and_caps() {
    let db = setup().await; // folder f1 / project p1
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f2".into(),
        name: "Other".into(),
        path: "/tmp/f2sp".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_project(NewProject {
        id: "p2".into(),
        name: "Other".into(),
        context: String::new(),
        folder_id: "f2".into(),
        worker_count: 1,
        status: "active".into(),
        workflow: "task".into(),
        model: None,
        effort: None,
        parallel_instructions: false,
        auto_notify_changes: false,
        worker_communication: false,
        created_at: ts.clone(),
        last_accessed_at: ts.clone(),
        budget_usd_cents: None,
        budget_period: None,
        worktree_isolation: false,
    })
    .await
    .unwrap();
    let mk = |id: &str, folder: &str, project: &str| crate::db::models::NewSession {
        id: id.into(),
        name: id.into(),
        folder_id: folder.into(),
        project_id: Some(project.into()),
        created_at: ts.clone(),
        last_activity: ts.clone(),
        ..Default::default()
    };
    db.create_session(mk("near", "f1", "p1")).await.unwrap();
    db.create_session(mk("far", "f2", "p2")).await.unwrap();
    db.create_system_prompt("reviewer", "Review hard.", None)
        .await
        .unwrap();
    let caller = inv(Some("p1"), Some("f1"));

    // A raw body wins and carries no library reference.
    let out = set_session_system_prompt_impl(
        &db,
        r#"{"session_id":"near","system_prompt":"Be terse."}"#,
        &caller,
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["system_prompt_set"], true, "set: {out}");
    assert_eq!(v["session_id"], "near");
    assert_eq!(v["session_name"], "near");
    let s = db.get_session("near").await.unwrap().unwrap();
    assert_eq!(s.system_prompt.as_deref(), Some("Be terse."));
    assert_eq!(s.system_prompt_name, None);

    // A library name writes the body AND records where it came from.
    let out =
        set_session_system_prompt_impl(&db, r#"{"session_id":"near","name":"reviewer"}"#, &caller);
    assert!(out.contains("\"system_prompt_set\":true"), "by name: {out}");
    let s = db.get_session("near").await.unwrap().unwrap();
    assert_eq!(s.system_prompt.as_deref(), Some("Review hard."));
    assert_eq!(s.system_prompt_name.as_deref(), Some("reviewer"));

    // An unknown library name is an error, and leaves the row alone.
    let out =
        set_session_system_prompt_impl(&db, r#"{"session_id":"near","name":"nope"}"#, &caller);
    assert!(
        out.contains("no system prompt named 'nope'"),
        "unknown: {out}"
    );
    assert_eq!(
        db.get_session("near")
            .await
            .unwrap()
            .unwrap()
            .system_prompt_name
            .as_deref(),
        Some("reviewer")
    );

    // Neither field clears BOTH columns.
    let out = set_session_system_prompt_impl(&db, r#"{"session_id":"near"}"#, &caller);
    assert!(out.contains("\"system_prompt_set\":false"), "clear: {out}");
    let s = db.get_session("near").await.unwrap().unwrap();
    assert_eq!(s.system_prompt, None);
    assert_eq!(s.system_prompt_name, None);

    // Over the cap → refused, nothing written.
    let huge = "x".repeat(100_001);
    let out = set_session_system_prompt_impl(
        &db,
        &serde_json::json!({ "session_id": "near", "system_prompt": huge }).to_string(),
        &caller,
    );
    assert!(out.contains("too long"), "oversize: {out}");
    assert_eq!(
        db.get_session("near").await.unwrap().unwrap().system_prompt,
        None
    );

    // A session outside the caller's folder AND project is invisible — the
    // same uniform framing the other scoped session host functions use.
    let out = set_session_system_prompt_impl(
        &db,
        r#"{"session_id":"far","system_prompt":"pwn"}"#,
        &caller,
    );
    assert!(out.contains("session not found"), "cross-folder: {out}");
    assert_eq!(
        db.get_session("far").await.unwrap().unwrap().system_prompt,
        None
    );
    // ...as is a session that doesn't exist at all.
    assert!(
        set_session_system_prompt_impl(&db, r#"{"session_id":"ghost"}"#, &caller)
            .contains("session not found")
    );
}

/// Project-file access stays inside the caller's folder: ignored dirs are
/// skipped, and `..` / symlink escapes are refused.
#[tokio::test]
async fn project_files_are_listed_and_contained() {
    use std::fs;
    let db = Db::in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("node_modules")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() { /* hi */ }").unwrap();
    fs::write(root.join("README.md"), "# readme").unwrap();
    fs::write(root.join("sub/deep.txt"), "deep").unwrap();
    fs::write(root.join(".git/config"), "secret").unwrap();
    fs::write(root.join("node_modules/x.js"), "vendored").unwrap();

    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "fX".into(),
        name: "Repo".into(),
        path: root.to_string_lossy().to_string(),
        created_at: ts,
    })
    .await
    .unwrap();
    let caller = inv(Some("p1"), Some("fX"));

    // Listing includes source files, excludes ignored dirs.
    let out = list_project_files_impl(&db, &caller);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let paths: Vec<String> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap().to_string())
        .collect();
    assert!(paths.iter().any(|p| p == "src/main.rs"), "paths: {paths:?}");
    assert!(paths.iter().any(|p| p == "README.md"), "paths: {paths:?}");
    assert!(
        paths.iter().any(|p| p == "sub/deep.txt"),
        "paths: {paths:?}"
    );
    assert!(
        !paths
            .iter()
            .any(|p| p.contains(".git") || p.contains("node_modules")),
        "ignored dirs leaked: {paths:?}"
    );

    // Read a file inside the folder.
    let r = read_file_impl(&db, r#"{"path":"src/main.rs"}"#, &caller);
    assert!(r.contains("fn main"), "read: {r}");

    // The base64 variant returns the raw bytes intact (decodes back to the
    // file content) and is bound by the same containment checks.
    {
        use base64::Engine as _;
        let b = read_file_base64_impl(&db, r#"{"path":"src/main.rs"}"#, &caller);
        let bv: serde_json::Value = serde_json::from_str(&b).unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(bv["base64"].as_str().unwrap())
            .unwrap();
        assert!(
            String::from_utf8_lossy(&decoded).contains("fn main"),
            "base64 read: {b}"
        );
        let esc64 = read_file_base64_impl(&db, r#"{"path":"../../etc/passwd"}"#, &caller);
        assert!(
            esc64.contains("within the project folder"),
            "base64 escape: {esc64}"
        );
        // A caller with no folder scope can read nothing through the base64
        // path — it is bound to the caller's project/session folder.
        let no_scope =
            read_file_base64_impl(&db, r#"{"path":"src/main.rs"}"#, &inv(Some("p1"), None));
        assert!(
            no_scope.contains("no folder scope"),
            "base64 requires folder scope: {no_scope}"
        );
    }

    // `..` traversal is refused before touching the fs.
    let esc = read_file_impl(&db, r#"{"path":"../../etc/passwd"}"#, &caller);
    assert!(esc.contains("within the project folder"), "escape: {esc}");

    // A missing file is a clean error, not a panic.
    let miss = read_file_impl(&db, r#"{"path":"nope.txt"}"#, &caller);
    assert!(miss.contains("not found"), "missing: {miss}");

    // A symlink pointing outside the folder is refused by the canonicalized
    // containment check, even though its textual path looks in-bounds.
    #[cfg(unix)]
    {
        let secret = dir.path().parent().unwrap().join("outside_secret.txt");
        fs::write(&secret, "TOP SECRET").unwrap();
        std::os::unix::fs::symlink(&secret, root.join("link.txt")).unwrap();
        let leak = read_file_impl(&db, r#"{"path":"link.txt"}"#, &caller);
        assert!(
            leak.contains("escapes the project folder"),
            "symlink escape must be refused: {leak}"
        );
        // The base64 variant shares the same containment: a symlink that
        // escapes the folder is refused there too (no folder-scoped read of
        // out-of-folder bytes via the base64 path either).
        let leak64 = read_file_base64_impl(&db, r#"{"path":"link.txt"}"#, &caller);
        assert!(
            leak64.contains("escapes the project folder"),
            "base64 symlink escape must be refused: {leak64}"
        );
        let _ = fs::remove_file(&secret);
    }
}

#[tokio::test]
async fn write_file_is_contained_and_roundtrips() {
    use std::fs;
    let db = Db::in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "fW".into(),
        name: "Repo".into(),
        path: root.to_string_lossy().to_string(),
        created_at: ts,
    })
    .await
    .unwrap();
    let caller = inv(Some("pW"), Some("fW"));

    // Create a new file in a new subdir, then read it back via read_file.
    let w = write_file_impl(
        &db,
        r#"{"path":"src/new.txt","content":"hello","create_dirs":true}"#,
        &caller,
    );
    assert!(w.contains("\"ok\":true"), "write: {w}");
    assert_eq!(
        fs::read_to_string(root.join("src/new.txt")).unwrap(),
        "hello"
    );

    // Append.
    let a = write_file_impl(
        &db,
        r#"{"path":"src/new.txt","content":" world","append":true}"#,
        &caller,
    );
    assert!(a.contains("\"ok\":true"), "append: {a}");
    assert_eq!(
        fs::read_to_string(root.join("src/new.txt")).unwrap(),
        "hello world"
    );

    // Overwrite (truncate).
    write_file_impl(&db, r#"{"path":"src/new.txt","content":"x"}"#, &caller);
    assert_eq!(fs::read_to_string(root.join("src/new.txt")).unwrap(), "x");

    // `..` traversal is refused before touching the fs.
    let esc = write_file_impl(&db, r#"{"path":"../escape.txt","content":"nope"}"#, &caller);
    assert!(esc.contains("within the project folder"), "escape: {esc}");
    assert!(!root.parent().unwrap().join("escape.txt").exists());

    // Missing parent without create_dirs is a clean error, not a write.
    let miss = write_file_impl(
        &db,
        r#"{"path":"deep/dir/file.txt","content":"x"}"#,
        &caller,
    );
    assert!(miss.contains("parent directory"), "missing parent: {miss}");

    // A symlinked intermediate dir pointing outside the folder is refused.
    #[cfg(unix)]
    {
        let outside = dir.path().parent().unwrap().join("outside_dir");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link_dir")).unwrap();
        let leak = write_file_impl(
            &db,
            r#"{"path":"link_dir/escaped.txt","content":"leak"}"#,
            &caller,
        );
        assert!(
            leak.contains("escapes the project folder"),
            "symlink escape must be refused: {leak}"
        );
        assert!(!outside.join("escaped.txt").exists());
        let _ = fs::remove_dir_all(&outside);
    }
}
/// A13 follow-up, Medium 2 (files scope): the caller's folder contains
/// Peckboard's data directory. A directory the checks saw as a real one is
/// swapped for a symlink into the data directory (still inside the folder,
/// so the folder containment alone allows it) before the open. The
/// descriptor checks refuse it: no read, no write, nothing created there.
#[cfg(unix)]
#[tokio::test]
async fn files_scope_opens_never_reach_the_data_dir_through_a_swapped_symlink() {
    use std::fs;
    let db = Db::in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let data = root.join(".peckboard");
    fs::create_dir_all(data.join("plugins/cache")).unwrap();
    fs::write(data.join("peckboard.db"), "DB").unwrap();
    fs::create_dir_all(root.join("notes/d")).unwrap();
    db.create_folder(NewFolder {
        id: "fR".into(),
        name: "Home".into(),
        path: root.to_string_lossy().to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
    })
    .await
    .unwrap();
    let caller = inv(Some("pR"), Some("fR"));
    let protected = vec![data.clone()];

    // The path-level check passes while `notes/d` is a real directory.
    super::files::folder_path_allowed(&db, &caller, r#"{"path":"notes/d/x.cwasm"}"#, &data)
        .unwrap();
    // Swapped before the open.
    fs::remove_dir(root.join("notes/d")).unwrap();
    std::os::unix::fs::symlink(&data, root.join("notes/d")).unwrap();

    let r = super::files::read_file_in(
        &db,
        r#"{"path":"notes/d/peckboard.db"}"#,
        &caller,
        &protected,
    );
    assert!(r.contains("data directory"), "read: {r}");
    assert!(!r.contains("\"content\""), "read: {r}");
    let r = super::files::read_file_base64_in(
        &db,
        r#"{"path":"notes/d/peckboard.db"}"#,
        &caller,
        &protected,
    );
    assert!(r.contains("data directory"), "base64 read: {r}");
    let w = super::files::write_file_in(
        &db,
        r#"{"path":"notes/d/plugins/cache/x-y.cwasm","content":"native"}"#,
        &caller,
        &protected,
    );
    assert!(w.contains("data directory"), "write: {w}");
    assert!(!data.join("plugins/cache/x-y.cwasm").exists());
    let w = super::files::write_file_in(
        &db,
        r#"{"path":"notes/d/peckboard.db","content":"pwned"}"#,
        &caller,
        &protected,
    );
    assert!(w.contains("error"), "write: {w}");
    assert_eq!(fs::read_to_string(data.join("peckboard.db")).unwrap(), "DB");

    // Elsewhere in the folder everything still works.
    let w = super::files::write_file_in(
        &db,
        r#"{"path":"notes/ok.txt","content":"fine"}"#,
        &caller,
        &protected,
    );
    assert!(w.contains("\"ok\":true"), "write: {w}");
    let r = super::files::read_file_in(&db, r#"{"path":"notes/ok.txt"}"#, &caller, &protected);
    assert!(r.contains("fine"), "read: {r}");
}

#[test]
fn blocked_fetch_ips_cover_private_and_special_ranges() {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let blocked = [
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),       // loopback
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),        // private
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),     // private
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),      // private
        IpAddr::V4(Ipv4Addr::new(169, 254, 0, 1)),     // link-local
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),      // CGNAT
        IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),         // unspecified
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), // cloud metadata
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6("fc00::1".parse().unwrap()), // unique-local
        IpAddr::V6("fe80::1".parse().unwrap()), // link-local
        IpAddr::V6("::ffff:10.0.0.1".parse().unwrap()), // v4-mapped private
        IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)), // multicast
        IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)), // benchmarking
        IpAddr::V4(Ipv4Addr::new(192, 0, 0, 8)), // IETF protocol
        IpAddr::V6("::127.0.0.1".parse().unwrap()), // v4-compatible
        IpAddr::V6("64:ff9b::a9fe:a9fe".parse().unwrap()), // NAT64 metadata
        IpAddr::V6("2002:0a00:0001::1".parse().unwrap()), // 6to4 of 10.0.0.1
        IpAddr::V6("2001::1".parse().unwrap()), // Teredo
        IpAddr::V6("ff02::1".parse().unwrap()), // multicast
    ];
    for ip in blocked {
        assert!(is_blocked_fetch_ip(&ip), "should block {ip}");
    }
    let allowed = [
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        IpAddr::V6("2606:4700:4700::1111".parse().unwrap()),
        IpAddr::V6("64:ff9b::808:808".parse().unwrap()), // NAT64 of 8.8.8.8
        IpAddr::V6("2002:0808:0808::1".parse().unwrap()), // 6to4 of 8.8.8.8
    ];
    for ip in allowed {
        assert!(!is_blocked_fetch_ip(&ip), "should allow {ip}");
    }
}

#[test]
fn http_fetch_rejects_bad_scheme_method_and_private_host() {
    // Non-http scheme.
    let r = http_fetch_impl(r#"{"url":"file:///etc/passwd"}"#);
    assert!(r.contains("http and https"), "scheme: {r}");
    // Disallowed method.
    let r = http_fetch_impl(r#"{"url":"https://example.com","method":"POST"}"#);
    assert!(r.contains("GET and HEAD"), "method: {r}");
    // Host that resolves only to loopback is refused (no network needed).
    let r = http_fetch_impl(r#"{"url":"http://localhost/"}"#);
    assert!(
        r.contains("public address") || r.contains("dns resolution"),
        "localhost: {r}"
    );
}

#[test]
fn http_request_validates_method_and_reaches_local_targets() {
    // Non-http scheme refused.
    let r = http_request_impl(r#"{"url":"file:///etc/passwd"}"#, 300);
    assert!(r.contains("http and https"), "scheme: {r}");
    // Unsupported method refused.
    let r = http_request_impl(r#"{"url":"http://example.com","method":"TRACE"}"#, 300);
    assert!(r.contains("not permitted"), "method: {r}");
    // Loopback is the point of this host fn: a POST to a local listener
    // round-trips, response headers included.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut sock, _) = listener.accept().unwrap();
        let mut data = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = sock.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if String::from_utf8_lossy(&data).contains("\"jsonrpc\"") {
                break;
            }
        }
        sock.write_all(
            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nmcp-session-id: s-1\r\nconnection: close\r\n\r\nok",
        )
        .unwrap();
        String::from_utf8_lossy(&data).into_owned()
    });
    let input = serde_json::json!({
        "url": format!("http://127.0.0.1:{}/api/mcp", addr.port()),
        "method": "POST",
        "headers": {"content-type": "application/json"},
        "body": "{\"jsonrpc\":\"2.0\"}",
        "timeout_secs": 5,
    });
    let r = http_request_impl(&input.to_string(), 300);
    let v: serde_json::Value = serde_json::from_str(&r).unwrap();
    assert_eq!(v["status"], 200, "response: {r}");
    assert_eq!(v["body"], "ok");
    assert_eq!(v["headers"]["mcp-session-id"], "s-1");
    let seen = server.join().unwrap();
    assert!(seen.starts_with("POST /api/mcp"), "server saw: {seen}");
    assert!(
        seen.contains("{\"jsonrpc\":\"2.0\"}"),
        "body forwarded: {seen}"
    );
}

#[tokio::test]
async fn exec_enforces_allowlist_and_folder_scope() {
    let db = Db::in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "fE".into(),
        name: "Repo".into(),
        path: dir.path().to_string_lossy().to_string(),
        created_at: ts,
    })
    .await
    .unwrap();
    let caller = inv(Some("pE"), Some("fE"));
    // Stands in for the app data dir the exec host functions pass as
    // `authority_root`.
    let data_dir = tempfile::tempdir().unwrap();
    let data_root = data_dir.path().to_path_buf();

    // exec_impl is blocking (DB reads + the env-var unlock snapshot's
    // blocking_lock) — run it on a blocking thread, the exec path's real
    // thread contract, same as `exec_sh`. Calling it on the runtime
    // thread panics once another test has bound the process-global
    // unlock registry.
    tokio::task::spawn_blocking(move || {
        // Not on the allowlist → refused before spawning (allowlist enforced).
        let r = exec_impl(
            &db,
            r#"{"command":"rm","args":["-rf","/"]}"#,
            &caller,
            true,
            Some(&data_root),
        );
        assert!(r.contains("not on the allowlist"), "rm: {r}");

        // The unrestricted variant skips the allowlist (but still bare-name +
        // folder-scoped): `rm` is no longer refused on allowlist grounds.
        let r = exec_impl(
            &db,
            r#"{"command":"rm","args":["--version"]}"#,
            &caller,
            false,
            Some(&data_root),
        );
        assert!(
            !r.contains("not on the allowlist"),
            "exec_any allowlist: {r}"
        );

        // A path component (escape attempt) → refused as not-a-bare-name, even
        // for the unrestricted variant.
        let r = exec_impl(
            &db,
            r#"{"command":"../../bin/sh"}"#,
            &caller,
            false,
            Some(&data_root),
        );
        assert!(r.contains("bare executable name"), "path: {r}");

        // No folder scope on an MCP invocation → still refused (the
        // per-folder floor is what keeps a plugin tool inside the calling
        // session's reach).
        let unscoped = inv(Some("pE"), None);
        let r = exec_impl(
            &db,
            r#"{"command":"git","args":["--version"]}"#,
            &unscoped,
            true,
            Some(&data_root),
        );
        assert!(r.contains("folder"), "unscoped: {r}");

        // A full-authority UI caller (a plugin's global sidebar page) has
        // no folder to resolve, so it runs in a scratch dir under the app
        // data dir instead of being refused — the cwd is a working
        // directory here, not a jail. It must NOT be the data dir itself:
        // that is where `ssh_vault_key` and `peckboard.db` live, and the
        // allowlist admits interpreters that can read whatever the cwd
        // contains.
        std::fs::write(data_root.join("ssh_vault_key"), b"pretend-vault-key").unwrap();
        let authority = InvocationContext {
            authority: true,
            ..Default::default()
        };
        let r = exec_impl(
            &db,
            r#"{"command":"pwd"}"#,
            &authority,
            false,
            Some(&data_root),
        );
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        assert!(v.get("error").is_none(), "authority exec: {r}");
        let cwd = v["stdout"].as_str().unwrap_or("").trim().to_string();
        assert!(
            cwd.ends_with(PLUGIN_EXEC_DIR),
            "authority cwd must be the scratch dir, got: {cwd}"
        );
        assert!(
            !std::path::Path::new(&cwd).join("ssh_vault_key").exists(),
            "the vault key must not sit in the exec cwd: {cwd}"
        );
        // Allowlisted command runs in the folder when the tool is present.
        let r = exec_impl(
            &db,
            r#"{"command":"git","args":["--version"]}"#,
            &caller,
            true,
            Some(&data_root),
        );
        let v: serde_json::Value = serde_json::from_str(&r).unwrap();
        if v.get("error").is_none() {
            // git is installed: it ran and exited cleanly.
            assert_eq!(v["timed_out"], serde_json::json!(false), "exec: {r}");
            assert!(
                v["stdout"].as_str().unwrap_or("").contains("git")
                    || v["exit_code"] == serde_json::json!(0),
                "exec: {r}"
            );
        }
    })
    .await
    .unwrap();
}

/// Records the live calls it receives so tests can assert dispatch only
/// happens after authorization.
#[derive(Default)]
struct RecordingLive {
    calls: std::sync::Mutex<Vec<String>>,
}
impl LiveHost for RecordingLive {
    fn dispatch_capture(&self, session_id: String, _prompt: String, clear_first: bool) {
        self.calls.lock().unwrap().push(if clear_first {
            format!("dispatch-clear:{session_id}")
        } else {
            format!("dispatch:{session_id}")
        });
    }
    fn resume_session(&self, session_id: String, _text: String) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("resume:{session_id}"));
    }
    fn ask_user(
        &self,
        session_id: String,
        _q: String,
        _o: Vec<String>,
        token: String,
        _redirect: Option<String>,
    ) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("ask:{session_id}:{token}"));
    }
    fn recycle_agent_after_turn(&self, session_id: String) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("recycle:{session_id}"));
    }
    fn send_message(&self, session_id: String, text: String, _attachments: Vec<LiveAttachment>) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("send:{session_id}:{text}"));
    }
    fn terminate_agent(&self, session_id: String) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("terminate:{session_id}"));
    }
    fn clear_then_send(&self, session_id: String, text: String) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("clear-send:{session_id}:{text}"));
    }
}

#[tokio::test]
async fn ask_user_and_get_answer_roundtrip() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "fA".into(),
        name: "Repo".into(),
        path: ".".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        id: "sA".into(),
        name: "Caller".into(),
        folder_id: "fA".into(),
        project_id: None,
        is_worker: true,
        created_at: ts.clone(),
        last_activity: ts,
        ..Default::default()
    })
    .await
    .unwrap();

    let ctx = InvocationContext {
        session_id: Some("sA".into()),
        project_id: None,
        folder_id: Some("fA".into()),
        authority: false,
        user_id: None,
    };

    // No question with this token yet → unknown.
    let r = get_answer_impl(&db, &ctx, r#"{"token":"tok1"}"#);
    assert!(r.contains("\"unknown\""), "unknown: {r}");

    // ask_user with no live host → error; with a live host → ok + recorded.
    let no_live = ask_user_impl(
        &db,
        &ctx,
        r#"{"question":"run rg?","options":["yes"],"token":"tok1"}"#,
        None,
    );
    assert!(no_live.contains("error"), "no live: {no_live}");
    let rec = std::sync::Arc::new(RecordingLive::default());
    let ok = ask_user_impl(
        &db,
        &ctx,
        r#"{"question":"run rg?","options":["Approve once","Approve always","Deny"],"token":"tok1"}"#,
        Some(rec.clone()),
    );
    assert!(ok.contains("\"ok\":true"), "ask ok: {ok}");
    assert!(
        rec.calls.lock().unwrap().iter().any(|c| c == "ask:sA:tok1"),
        "ask recorded: {:?}",
        rec.calls.lock().unwrap()
    );

    // The test live host doesn't actually emit the event, so seed the
    // question the real AppLiveHost would write, carrying the token.
    db.append_event_blocking(
        "sA",
        "question",
        r#"{"approval_token":"tok1","questions":[{"question":"run rg?"}]}"#,
    )
    .unwrap();
    // Now pending (asked, not yet answered).
    let r = get_answer_impl(&db, &ctx, r#"{"token":"tok1"}"#);
    assert!(r.contains("\"pending\""), "pending: {r}");

    // User answers → question-resolved referencing the question event id.
    let qid = db
        .list_events_by_session_blocking("sA")
        .unwrap()
        .into_iter()
        .find(|e| e.kind == "question")
        .unwrap()
        .id;
    db.append_event_blocking(
        "sA",
        "question-resolved",
        &format!(r#"{{"question_id":"{qid}","answers":{{"0":"Approve always"}}}}"#),
    )
    .unwrap();
    let r = get_answer_impl(&db, &ctx, r#"{"token":"tok1"}"#);
    let v: serde_json::Value = serde_json::from_str(&r).unwrap();
    assert_eq!(v["status"], "answered", "answered: {r}");
    assert_eq!(v["answer"], "Approve always", "answer: {r}");
    assert_eq!(v["rejected"], serde_json::json!(false));

    // A caller without a session context cannot read answers.
    let no_sess = InvocationContext::default();
    let r = get_answer_impl(&db, &no_sess, r#"{"token":"tok1"}"#);
    assert!(r.contains("error"), "no session: {r}");
}

#[tokio::test]
async fn live_dispatch_is_scoped_and_requires_binding() {
    let db = setup().await; // folder f1 / project p1
    let pid = "experts";
    let caller = TrustedCaller(inv(Some("p1"), Some("f1")));

    // An expert session the plugin owns.
    let sid = serde_json::from_str::<serde_json::Value>(&create_session_impl(
        &db,
        r#"{"name":"expert: auth"}"#,
        &caller,
    ))
    .unwrap()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    session_meta_set_impl(
        &db,
        pid,
        &format!(r#"{{"session_id":"{sid}","data":{{"kind":"knowledge"}}}}"#),
    );

    let live = Arc::new(RecordingLive::default());
    let live_dyn: Arc<dyn LiveHost> = live.clone();

    // Authorized dispatch + resume to the owned (visible) expert reach the
    // live host.
    let d = dispatch_capture_impl(
        &db,
        &format!(r#"{{"session_id":"{sid}","prompt":"read your scope"}}"#),
        &caller,
        Some(live_dyn.clone()),
        false,
    );
    assert!(d.contains("\"ok\":true"), "dispatch: {d}");
    let r = resume_session_impl(
        &db,
        &format!(r#"{{"session_id":"{sid}","text":"question?"}}"#),
        &caller,
        Some(live_dyn.clone()),
    );
    assert!(r.contains("\"ok\":true"), "resume: {r}");

    // Delivery to a *visible but NOT owned* session is allowed — this is
    // the asker-reply case (an expert answering back to the session that
    // asked). Seed a plain session in the caller's scope and resume it.
    let asker = serde_json::from_str::<serde_json::Value>(&create_session_impl(
        &db,
        r#"{"name":"asker"}"#,
        &caller,
    ))
    .unwrap()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // (No session_meta_set → the plugin does not "own" it.)
    let reply = resume_session_impl(
        &db,
        &format!(r#"{{"session_id":"{asker}","text":"here's your answer"}}"#),
        &caller,
        Some(live_dyn.clone()),
    );
    assert!(reply.contains("\"ok\":true"), "reply to asker: {reply}");
    assert_eq!(
        *live.calls.lock().unwrap(),
        vec![
            format!("dispatch:{sid}"),
            format!("resume:{sid}"),
            format!("resume:{asker}")
        ]
    );

    // A session OUTSIDE the caller's folder/project is refused (the §7.4
    // boundary) and never dispatched. Put it in p2/f2 (seeded below).
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f2".into(),
        name: "Other".into(),
        path: "/tmp/f2b".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_project(NewProject {
        id: "p2".into(),
        name: "Other".into(),
        context: String::new(),
        folder_id: "f2".into(),
        worker_count: 1,
        status: "active".into(),
        workflow: "task".into(),
        model: None,
        effort: None,
        parallel_instructions: false,
        auto_notify_changes: false,
        worker_communication: false,
        created_at: ts.clone(),
        last_accessed_at: ts,
        budget_usd_cents: None,
        budget_period: None,
        worktree_isolation: false,
    })
    .await
    .unwrap();
    let foreign = serde_json::from_str::<serde_json::Value>(&create_session_impl(
        &db,
        r#"{"name":"foreign"}"#,
        &TrustedCaller(inv(Some("p2"), Some("f2"))),
    ))
    .unwrap()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let refused = dispatch_capture_impl(
        &db,
        &format!(r#"{{"session_id":"{foreign}","prompt":"x"}}"#),
        &caller,
        Some(live_dyn.clone()),
        false,
    );
    assert!(refused.contains("not found"), "cross-scope: {refused}");
    assert_eq!(
        live.calls.lock().unwrap().len(),
        3,
        "must not dispatch cross-scope"
    );

    // With no live host bound, an authorized call degrades cleanly.
    let unbound = dispatch_capture_impl(
        &db,
        &format!(r#"{{"session_id":"{sid}","prompt":"x"}}"#),
        &caller,
        None,
        false,
    );
    assert!(
        unbound.contains("live dispatch unavailable"),
        "unbound: {unbound}"
    );
}
/// `clear_first` on dispatch: refused without the `session_control`
/// grant (nothing reaches the live host), and with it the flag rides the
/// SAME live call as the dispatch — the ordering guarantee the planner
/// relies on (separate clear + dispatch spawns are unordered).
#[tokio::test]
async fn dispatch_clear_first_needs_session_control_and_rides_the_live_call() {
    let db = setup().await; // folder f1 / project p1
    let caller = TrustedCaller(inv(Some("p1"), Some("f1")));
    let sid = serde_json::from_str::<serde_json::Value>(&create_session_impl(
        &db,
        r#"{"name":"planner"}"#,
        &caller,
    ))
    .unwrap()["session"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let live = Arc::new(RecordingLive::default());
    let live_dyn: Arc<dyn LiveHost> = live.clone();

    let refused = dispatch_capture_impl(
        &db,
        &format!(r#"{{"session_id":"{sid}","prompt":"x","clear_first":true}}"#),
        &caller,
        Some(live_dyn.clone()),
        false,
    );
    assert!(refused.contains("session_control"), "gate: {refused}");
    assert!(
        live.calls.lock().unwrap().is_empty(),
        "refused clear_first must not dispatch"
    );

    let granted = dispatch_capture_impl(
        &db,
        &format!(r#"{{"session_id":"{sid}","prompt":"x","clear_first":true}}"#),
        &caller,
        Some(live_dyn),
        true,
    );
    assert!(granted.contains("\"ok\":true"), "granted: {granted}");
    assert_eq!(
        *live.calls.lock().unwrap(),
        vec![format!("dispatch-clear:{sid}")]
    );
}

async fn setup() -> Db {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "f1".into(),
        name: "Folder".into(),
        path: "/tmp/f".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_project(NewProject {
        id: "p1".into(),
        name: "Project".into(),
        context: String::new(),
        folder_id: "f1".into(),
        worker_count: 1,
        status: "active".into(),
        workflow: "task".into(),
        model: None,
        effort: None,
        parallel_instructions: false,
        auto_notify_changes: false,
        worker_communication: false,
        created_at: ts.clone(),
        last_accessed_at: ts,
        budget_usd_cents: None,
        budget_period: None,
        worktree_isolation: false,
    })
    .await
    .unwrap();
    db
}

#[tokio::test]
async fn create_then_list_card_roundtrip() {
    let db = setup().await;

    let out = create_card_impl(
        &db,
        &serde_json::json!({ "project_id": "p1", "title": "Hello", "priority": 1 }).to_string(),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v.get("error").is_none(), "unexpected error: {out}");
    assert_eq!(v["card"]["title"], "Hello");
    assert_eq!(v["card"]["project_id"], "p1");
    // Workflow inherited from the project; step defaults to backlog.
    assert_eq!(v["card"]["workflow"], "task");
    assert_eq!(v["card"]["step"], "backlog");

    // Project-scoped list finds it.
    let out = list_cards_impl(&db, &serde_json::json!({ "project_id": "p1" }).to_string());
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["cards"].as_array().unwrap().len(), 1);

    // Global list (no project filter) finds it too.
    let out = list_cards_impl(&db, "{}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["cards"].as_array().unwrap().len(), 1);

    // Step filter that matches nothing returns an empty list.
    let out = list_cards_impl(&db, &serde_json::json!({ "step": "done" }).to_string());
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["cards"].as_array().unwrap().len(), 0);

    // Projects listing.
    let out = list_projects_impl(&db);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["projects"].as_array().unwrap().len(), 1);
    assert_eq!(v["projects"][0]["id"], "p1");
}

#[tokio::test]
async fn create_card_unknown_project_is_error_not_panic() {
    let db = setup().await;
    let out = create_card_impl(
        &db,
        &serde_json::json!({ "project_id": "nope", "title": "x" }).to_string(),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"], "project not found");
}

#[tokio::test]
async fn invalid_priority_and_workflow_are_errors() {
    let db = setup().await;

    let out = create_card_impl(
        &db,
        &serde_json::json!({ "project_id": "p1", "title": "x", "priority": 99 }).to_string(),
    );
    assert!(out.contains("invalid priority"), "got: {out}");

    let out = create_card_impl(
        &db,
        &serde_json::json!({ "project_id": "p1", "title": "x", "workflow": "nope" }).to_string(),
    );
    assert!(out.contains("unknown workflow id"), "got: {out}");

    let out = create_card_impl(
        &db,
        &serde_json::json!({ "project_id": "p1", "title": "x", "effort": "very high" }).to_string(),
    );
    assert!(out.contains("invalid effort"), "got: {out}");

    // Canonical levels (incl. xhigh/max) pass.
    let out = create_card_impl(
        &db,
        &serde_json::json!({ "project_id": "p1", "title": "x", "effort": "xhigh" }).to_string(),
    );
    assert!(out.contains("\"card\""), "got: {out}");
}

#[tokio::test]
async fn malformed_json_is_error_not_panic() {
    let db = setup().await;
    assert!(create_card_impl(&db, "not json").contains("invalid request"));
    assert!(list_cards_impl(&db, "not json").contains("invalid request"));
}

#[tokio::test]
async fn plugin_setting_set_get_roundtrip_and_is_plugin_scoped() {
    let db = Db::in_memory().unwrap();

    // Set a value for plugin "api".
    let out = set_plugin_setting_impl(
        &db,
        "api",
        &serde_json::json!({ "key": "keys", "value": [{ "key": "k1", "scope": "read" }] })
            .to_string(),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["ok"], true, "unexpected: {out}");

    // Get it back verbatim (no redaction — the owner needs the real value).
    let out = get_plugin_setting_impl(
        &db,
        "api",
        &serde_json::json!({ "key": "keys" }).to_string(),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["value"][0]["key"], "k1");
    assert_eq!(v["value"][0]["scope"], "read");

    // A DIFFERENT plugin sees nothing under the same key — namespaced.
    let out = get_plugin_setting_impl(
        &db,
        "other",
        &serde_json::json!({ "key": "keys" }).to_string(),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["value"].is_null(), "cross-plugin read leaked: {out}");

    // A null value deletes the key, so a later get is null again.
    let out = set_plugin_setting_impl(
        &db,
        "api",
        &serde_json::json!({ "key": "keys", "value": null }).to_string(),
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap()["ok"],
        true
    );
    let out = get_plugin_setting_impl(
        &db,
        "api",
        &serde_json::json!({ "key": "keys" }).to_string(),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["value"].is_null());
}

#[tokio::test]
async fn plugin_setting_validates_inputs_without_panic() {
    let db = Db::in_memory().unwrap();

    // Malformed JSON → error, not panic.
    assert!(get_plugin_setting_impl(&db, "api", "not json").contains("invalid request"));
    assert!(set_plugin_setting_impl(&db, "api", "not json").contains("invalid request"));

    // Empty key is rejected on both read and write.
    assert!(
        get_plugin_setting_impl(&db, "api", &serde_json::json!({ "key": "  " }).to_string())
            .contains("key is required")
    );
    assert!(
        set_plugin_setting_impl(
            &db,
            "api",
            &serde_json::json!({ "key": "", "value": 1 }).to_string()
        )
        .contains("key is required")
    );

    // Oversized key and value are rejected.
    let big_key = "k".repeat(MAX_SETTING_KEY_LEN + 1);
    assert!(
        set_plugin_setting_impl(
            &db,
            "api",
            &serde_json::json!({ "key": big_key, "value": 1 }).to_string()
        )
        .contains("key too long")
    );
    let big_value = "v".repeat(MAX_SETTING_VALUE_LEN + 1);
    assert!(
        set_plugin_setting_impl(
            &db,
            "api",
            &serde_json::json!({ "key": "k", "value": big_value }).to_string()
        )
        .contains("value too large")
    );
}

#[tokio::test]
async fn update_card_succeeds_and_partial_leaves_other_fields() {
    let db = setup().await;

    // Create a card to update.
    let created = create_card_impl(
        &db,
        &serde_json::json!({
            "project_id": "p1",
            "title": "Original",
            "priority": 2,
            "step": "backlog"
        })
        .to_string(),
    );
    let cv: serde_json::Value = serde_json::from_str(&created).unwrap();
    assert!(cv.get("error").is_none(), "create error: {created}");
    let card_id = cv["card"]["id"].as_str().unwrap().to_string();

    // Update only the title; other fields must remain unchanged.
    let out = update_card_impl(
        &db,
        &serde_json::json!({ "card_id": card_id, "title": "Updated" }).to_string(),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v.get("error").is_none(), "update error: {out}");
    assert_eq!(v["card"]["title"], "Updated");
    assert_eq!(v["card"]["priority"], 2, "priority changed unexpectedly");
    assert_eq!(v["card"]["step"], "backlog", "step changed unexpectedly");

    // Update multiple fields at once.
    let out2 = update_card_impl(
        &db,
        &serde_json::json!({ "card_id": card_id, "priority": 1, "step": "in_progress" })
            .to_string(),
    );
    let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
    assert!(
        v2.get("error").is_none(),
        "multi-field update error: {out2}"
    );
    assert_eq!(v2["card"]["priority"], 1);
    assert_eq!(v2["card"]["step"], "in_progress");
    // Title was not touched in this call.
    assert_eq!(v2["card"]["title"], "Updated");
}

#[tokio::test]
async fn update_card_unknown_id_is_error() {
    let db = setup().await;
    let out = update_card_impl(
        &db,
        &serde_json::json!({ "card_id": "no-such-card" }).to_string(),
    );
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"], "card not found");
}

#[tokio::test]
async fn update_card_invalid_priority_and_effort_are_errors() {
    let db = setup().await;
    let created = create_card_impl(
        &db,
        &serde_json::json!({ "project_id": "p1", "title": "x" }).to_string(),
    );
    let card_id = serde_json::from_str::<serde_json::Value>(&created).unwrap()["card"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let bad_prio = update_card_impl(
        &db,
        &serde_json::json!({ "card_id": card_id, "priority": 99 }).to_string(),
    );
    assert!(bad_prio.contains("invalid priority"), "got: {bad_prio}");

    let bad_effort = update_card_impl(
        &db,
        &serde_json::json!({ "card_id": card_id, "effort": "very high" }).to_string(),
    );
    assert!(bad_effort.contains("invalid effort"), "got: {bad_effort}");
}

#[tokio::test]
async fn update_card_malformed_json_is_error() {
    let db = setup().await;
    assert!(update_card_impl(&db, "not json").contains("invalid request"));
}

// ── exec env injection + console secret masking ───────────────────

/// Db + a real folder (`fx`) the exec tests run in.
async fn exec_fixture() -> (Db, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::in_memory().unwrap();
    db.create_folder(NewFolder {
        id: "fx".into(),
        name: "fx".into(),
        path: dir.path().to_string_lossy().to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
    })
    .await
    .unwrap();
    (db, dir)
}

fn exec_inv() -> InvocationContext {
    InvocationContext {
        folder_id: Some("fx".into()),
        ..Default::default()
    }
}

fn custom_var(name: &str, value: &str, folder_id: Option<&str>) -> crate::db::models::NewEnvVar {
    let ts = chrono::Utc::now().to_rfc3339();
    crate::db::models::NewEnvVar {
        id: uuid::Uuid::new_v4().to_string(),
        name: name.into(),
        value: Some(value.into()),
        ciphertext: None,
        nonce: None,
        kdf_salt: None,
        encrypted: false,
        encrypted_by: None,
        folder_id: folder_id.map(Into::into),
        created_at: ts.clone(),
        updated_at: ts,
    }
}

/// Run `sh -c <script>` through `exec_impl` on a blocking thread (the
/// exec path's real thread contract) and parse the JSON envelope.
async fn exec_sh(db: &Db, script: &str) -> serde_json::Value {
    let db = db.clone();
    let script = script.to_string();
    let out = tokio::task::spawn_blocking(move || {
        let req = serde_json::json!({ "command": "sh", "args": ["-c", script] }).to_string();
        // exec_inv() is folder-scoped, so no authority fallback is needed.
        exec_impl(&db, &req, &exec_inv(), false, None)
    })
    .await
    .unwrap();
    serde_json::from_str(&out).unwrap()
}

/// `a && b > log &` backgrounds a subshell whose stdout is exec's pipe:
/// exec must return right after the command exits, not when the
/// backgrounded process finally closes the pipe (120 s later; the bound is
/// half that, so a loaded machine has room).
#[tokio::test]
async fn exec_returns_while_a_backgrounded_child_holds_the_pipe() {
    let (db, _dir) = exec_fixture().await;
    let start = std::time::Instant::now();
    let v = exec_sh(&db, "true && sleep 120 >/dev/null & echo started").await;
    assert!(
        start.elapsed() < Duration::from_secs(60),
        "took {:?}",
        start.elapsed()
    );
    assert_eq!(v["exit_code"], 0, "envelope: {v}");
    assert!(v["stdout"].as_str().unwrap().contains("started"), "{v}");
    assert_eq!(v["output_detached"], true, "{v}");
}
/// The `run_command` exec path runs inside the agent sandbox: the data
/// dir's secrets are unreadable while the project folder works, and
/// privilege escalation is refused up front with a clear message.
#[tokio::test]
async fn exec_runs_inside_the_agent_sandbox() {
    if !crate::sandbox::supported() {
        eprintln!("skipping: Landlock unavailable on this kernel");
        return;
    }
    let (db, dir) = exec_fixture().await;
    let data = tempfile::tempdir().unwrap();
    let secret = data.path().join("jwt_secret");
    std::fs::write(&secret, "SANDBOX-TEST-SECRET").unwrap();
    std::fs::write(dir.path().join("note.txt"), "project-ok\n").unwrap();
    let cfg = crate::sandbox::SandboxConfig {
        data_dir: data.path().to_path_buf(),
        mode: crate::sandbox::Mode::Enforce,
        extra_rw: vec![],
    };
    let (read, sudo) = tokio::task::spawn_blocking(move || {
        crate::sandbox::with_test_config(cfg, || {
            let script = format!("cat note.txt; cat '{}'", secret.display());
            let req = serde_json::json!({ "command": "sh", "args": ["-c", script] });
            let read = exec_impl(&db, &req.to_string(), &exec_inv(), false, None);
            let sudo = exec_impl(
                &db,
                r#"{"command":"sudo","args":["true"]}"#,
                &exec_inv(),
                false,
                None,
            );
            (read, sudo)
        })
    })
    .await
    .unwrap();
    let v: serde_json::Value = serde_json::from_str(&read).unwrap();
    assert_ne!(v["exit_code"], 0, "{v}");
    assert!(v["stdout"].as_str().unwrap().contains("project-ok"), "{v}");
    assert!(!read.contains("SANDBOX-TEST-SECRET"), "{v}");
    assert!(
        v["stderr"].as_str().unwrap().contains("Permission denied"),
        "{v}"
    );
    assert!(sudo.contains("agent sandbox"), "{sudo}");
}

/// A timeout takes down the whole process group, so a shell loop's
/// children can't keep the pipes (and the call) alive past it. The child
/// would run 120 s; the bound is half that, so a loaded machine has room.
#[tokio::test]
async fn exec_timeout_kills_the_whole_group() {
    let (db, _dir) = exec_fixture().await;
    let db2 = db.clone();
    let start = std::time::Instant::now();
    let out = tokio::task::spawn_blocking(move || {
        let req = serde_json::json!({
            "command": "sh",
            "args": ["-c", "sleep 120; echo never"],
            "timeout_secs": 1,
        })
        .to_string();
        exec_impl(&db2, &req, &exec_inv(), false, None)
    })
    .await
    .unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(60),
        "took {:?}",
        start.elapsed()
    );
    assert_eq!(v["timed_out"], true, "{v}");
    assert_eq!(v["output_detached"], serde_json::Value::Null, "{v}");
    assert!(v["message"].as_str().unwrap().contains("1s"), "{v}");
}

#[tokio::test]
async fn exec_injects_custom_env_but_masks_its_value_in_output() {
    let (db, _dir) = exec_fixture().await;
    db.upsert_env_var(custom_var("PB_TEST_SECRET", "supersecretvalue123", None))
        .await
        .unwrap();

    // The command really received the value (a length check leaks nothing).
    let v = exec_sh(&db, "echo len=${#PB_TEST_SECRET}").await;
    assert_eq!(v["exit_code"], 0, "envelope: {v}");
    assert!(
        v["stdout"].as_str().unwrap().contains("len=19"),
        "envelope: {v}"
    );

    // Printing it verbatim or with symbols in between is masked.
    let v = exec_sh(
        &db,
        "echo $PB_TEST_SECRET; echo $PB_TEST_SECRET | sed 's/./&-/g'",
    )
    .await;
    let stdout = v["stdout"].as_str().unwrap();
    assert!(!stdout.contains("supersecretvalue123"), "stdout: {stdout}");
    assert!(!stdout.contains("s-u-p-e-r"), "stdout: {stdout}");
    assert!(stdout.contains("********"), "stdout: {stdout}");
}

#[tokio::test]
async fn exec_masks_sensitive_host_env_values() {
    let (db, _dir) = exec_fixture().await;
    // SAFETY: test-only process env mutation; the name is unique to this
    // test and the value appears nowhere else.
    unsafe { std::env::set_var("PB_TEST_HOST_TOKEN", "hostenvsecret987654") };
    let v = exec_sh(&db, "printenv PB_TEST_HOST_TOKEN").await;
    let stdout = v["stdout"].as_str().unwrap();
    assert!(!stdout.contains("hostenvsecret987654"), "stdout: {stdout}");
    assert!(stdout.contains("********"), "stdout: {stdout}");
}

// Regression guard: `exec_injects_unlocked_encrypted_vars_and_masks_them`
// and `exec_injects_another_users_unlocked_value_by_shared_design` each
// install a fresh global env-unlock registry (`set_global_registry`) and
// populate it. Run concurrently (the default under `cargo test`), one
// test's registry replaces the other's mid-flight and either can lose
// its cached value. Serialize just these two tests against each other.
static ENV_UNLOCK_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn exec_injects_unlocked_encrypted_vars_and_masks_them() {
    let _guard = ENV_UNLOCK_TEST_LOCK.lock().await;
    let (db, _dir) = exec_fixture().await;
    let ts = chrono::Utc::now().to_rfc3339();
    let row = db
        .upsert_env_var(crate::db::models::NewEnvVar {
            id: uuid::Uuid::new_v4().to_string(),
            name: "PB_TEST_ENC".into(),
            value: None,
            ciphertext: Some("irrelevant".into()),
            nonce: Some("irrelevant".into()),
            kdf_salt: Some("irrelevant".into()),
            encrypted: true,
            encrypted_by: Some("owner-x".into()),
            folder_id: None,
            created_at: ts.clone(),
            updated_at: ts,
        })
        .await
        .unwrap();

    // Seed the unlock cache through the process-global registry (first
    // set wins; use whichever instance is installed).
    crate::service::env_vars::set_global_registry(std::sync::Arc::new(
        crate::service::env_vars::EnvUnlockRegistry::new(),
    ));
    let reg = crate::service::env_vars::global_registry().unwrap();
    let mut vals = std::collections::HashMap::new();
    // The unlock cache is keyed by var id (names are only unique per
    // scope).
    vals.insert(row.id.clone(), "unlockedsecret4321".to_string());
    reg.cache_put("owner-x", vals).await;

    let v = exec_sh(&db, "echo len=${#PB_TEST_ENC}; echo $PB_TEST_ENC").await;
    let stdout = v["stdout"].as_str().unwrap();
    assert!(stdout.contains("len=18"), "stdout: {stdout}");
    assert!(!stdout.contains("unlockedsecret4321"), "stdout: {stdout}");
    assert!(stdout.contains("********"), "stdout: {stdout}");
}

#[tokio::test]
async fn exec_injects_another_users_unlocked_value_by_shared_design() {
    let _guard = ENV_UNLOCK_TEST_LOCK.lock().await;
    // Deliberate design decision (confirmed 2026-08-03, not a bug): an
    // encrypted var's warm-unlocked plaintext is shared DB-wide, not
    // scoped to the user who unlocked it — see the doc comment on
    // `command_env_blocking`. This test documents that intent: a
    // caller with no particular owning session (i.e. not owner-x) still
    // gets owner-x's warm-unlocked value injected, exactly like a plain
    // var. Console output is still masked regardless of who injected it.
    let (db, _dir) = exec_fixture().await;
    let ts = chrono::Utc::now().to_rfc3339();
    let row = db
        .upsert_env_var(crate::db::models::NewEnvVar {
            id: uuid::Uuid::new_v4().to_string(),
            name: "PB_TEST_ENC2".into(),
            value: None,
            ciphertext: Some("irrelevant".into()),
            nonce: Some("irrelevant".into()),
            kdf_salt: Some("irrelevant".into()),
            encrypted: true,
            encrypted_by: Some("owner-x".into()),
            folder_id: None,
            created_at: ts.clone(),
            updated_at: ts,
        })
        .await
        .unwrap();

    crate::service::env_vars::set_global_registry(std::sync::Arc::new(
        crate::service::env_vars::EnvUnlockRegistry::new(),
    ));
    let reg = crate::service::env_vars::global_registry().unwrap();
    let mut vals = std::collections::HashMap::new();
    vals.insert(row.id.clone(), "ownerxsecret999888".to_string());
    // Only owner-x's unlock window is open.
    reg.cache_put("owner-x", vals).await;

    let v = exec_sh(&db, "echo len=${#PB_TEST_ENC2}").await;
    let stdout = v["stdout"].as_str().unwrap();
    assert!(stdout.contains("len=18"), "stdout: {stdout}");

    let v = exec_sh(&db, "echo $PB_TEST_ENC2").await;
    let stdout = v["stdout"].as_str().unwrap();
    assert!(!stdout.contains("ownerxsecret999888"), "stdout: {stdout}");
    assert!(stdout.contains("********"), "stdout: {stdout}");
}

#[tokio::test]
async fn exec_folder_var_shadows_global_and_foreign_folder_masked() {
    let (db, _dir) = exec_fixture().await;
    // Global + same-name var in the caller's folder ("fx", from
    // `exec_inv`) + a var scoped to some other folder.
    db.upsert_env_var(custom_var("PB_TEST_SCOPED", "globalvalue123456789", None))
        .await
        .unwrap();
    db.upsert_env_var(custom_var("PB_TEST_SCOPED", "fldrvalue4321", Some("fx")))
        .await
        .unwrap();
    db.upsert_env_var(custom_var(
        "PB_TEST_FOREIGN",
        "foreignsecret555777",
        Some("other-folder"),
    ))
    .await
    .unwrap();

    // The folder value (len 13) wins over the global (len 20); the
    // foreign folder's var is not injected at all.
    let v = exec_sh(
        &db,
        "echo len=${#PB_TEST_SCOPED}; echo foreign=${PB_TEST_FOREIGN:-unset}",
    )
    .await;
    let stdout = v["stdout"].as_str().unwrap();
    assert!(stdout.contains("len=13"), "stdout: {stdout}");
    assert!(stdout.contains("foreign=unset"), "stdout: {stdout}");

    // Even a var another folder owns stays masked if its value ever
    // shows up in output.
    let v = exec_sh(&db, "echo foreignsecret555777").await;
    let stdout = v["stdout"].as_str().unwrap();
    assert!(!stdout.contains("foreignsecret555777"), "stdout: {stdout}");
    assert!(stdout.contains("********"), "stdout: {stdout}");
}

#[tokio::test]
async fn exec_locked_folder_secret_shadows_global_as_unset() {
    let (db, _dir) = exec_fixture().await;
    // A plain global + a same-name ENCRYPTED var in the caller's folder
    // ("fx") whose value is not in any unlock cache (fresh random id).
    db.upsert_env_var(custom_var("PB_TEST_LOCKSHADOW", "globalleak123", None))
        .await
        .unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.upsert_env_var(crate::db::models::NewEnvVar {
        id: uuid::Uuid::new_v4().to_string(),
        name: "PB_TEST_LOCKSHADOW".into(),
        value: None,
        ciphertext: Some("irrelevant".into()),
        nonce: Some("irrelevant".into()),
        kdf_salt: Some("irrelevant".into()),
        encrypted: true,
        encrypted_by: Some("owner-x".into()),
        folder_id: Some("fx".into()),
        created_at: ts.clone(),
        updated_at: ts,
    })
    .await
    .unwrap();

    // The locked folder secret leaves the name unset — never the
    // global's value it was configured to override.
    let v = exec_sh(&db, "echo got=${PB_TEST_LOCKSHADOW:-unset}").await;
    let stdout = v["stdout"].as_str().unwrap();
    assert!(stdout.contains("got=unset"), "stdout: {stdout}");

    // The agent is told which secret is locked (by name, never value)
    // and how to get it unlocked, instead of the command failing silently.
    let notice = v["secret_env_notice"].as_str().unwrap_or_default();
    assert!(notice.contains("PB_TEST_LOCKSHADOW"), "envelope: {v}");
    assert!(notice.contains("Unlock"), "envelope: {v}");
    assert!(!v.to_string().contains("globalleak123"), "envelope: {v}");
}

#[tokio::test]
async fn ssh_key_list_impl_never_leaks_key_material() {
    let db = Db::in_memory().unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    db.insert_ssh_key(crate::db::models::NewSshKey {
        id: "k1".to_string(),
        name: "prod box".to_string(),
        key_type: "ed25519".to_string(),
        public_key: "ssh-ed25519 AAAAC3...".to_string(),
        fingerprint: "SHA256:abc123".to_string(),
        private_key_ciphertext: "SUPER-SECRET-CIPHERTEXT".to_string(),
        private_key_nonce: "SECRET-NONCE-1".to_string(),
        passphrase_ciphertext: Some("SUPER-SECRET-PASSPHRASE-CIPHERTEXT".to_string()),
        passphrase_nonce: Some("SECRET-NONCE-2".to_string()),
        created_at: now.clone(),
        updated_at: now,
        created_by: None,
    })
    .await
    .unwrap();

    let out = ssh_key_list_impl(&db);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let keys = v["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 1, "{out}");

    let mut field_names: Vec<&str> = keys[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    field_names.sort();
    assert_eq!(
        field_names,
        vec![
            "created_at",
            "fingerprint",
            "has_passphrase",
            "id",
            "key_type",
            "name",
        ],
        "unexpected field set: {out}"
    );
    assert_eq!(keys[0]["has_passphrase"], true);

    // Never the raw secret material, its ciphertext, or its nonce — not
    // even for a key that has a passphrase set.
    assert!(!out.contains("SUPER-SECRET-CIPHERTEXT"));
    assert!(!out.contains("SECRET-NONCE-1"));
    assert!(!out.contains("SUPER-SECRET-PASSPHRASE-CIPHERTEXT"));
    assert!(!out.contains("SECRET-NONCE-2"));
}

/// Session calls work end-to-end under the authed-request token: creating
/// a session and dispatching to it succeed with a user-derived
/// `TrustedCaller` exactly as they do with a tool-invoke one.
#[tokio::test]
async fn session_calls_succeed_under_authed_user_token() {
    let db = setup().await; // folder f1 / project p1
    let user = UserContext {
        user_id: "u1".into(),
        folder_id: Some("f1".into()),
        project_id: Some("p1".into()),
        session_id: None,
    };
    let caller = TrustedCaller(user.as_invocation());

    let out = create_session_impl(&db, r#"{"name":"installer"}"#, &caller);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v.get("error").is_none(), "create under authority: {out}");
    let sid = v["session"]["id"].as_str().unwrap().to_string();

    let live = Arc::new(RecordingLive::default());
    let live_dyn: Arc<dyn LiveHost> = live.clone();
    let d = dispatch_capture_impl(
        &db,
        &format!(r#"{{"session_id":"{sid}","prompt":"install"}}"#),
        &caller,
        Some(live_dyn),
        false,
    );
    assert!(d.contains("\"ok\":true"), "dispatch under authority: {d}");
    assert_eq!(*live.calls.lock().unwrap(), vec![format!("dispatch:{sid}")]);
}

/// `models_read` output shape: only thinking models are listed, ids stay
/// account-qualified, and the response carries METADATA fields only — no
/// credential-shaped keys.
#[tokio::test]
async fn list_models_filters_thinking_and_exposes_no_credentials() {
    use crate::provider::registry::{ProviderCapabilities, ProviderInfo, ProviderRegistry};
    use crate::provider::stream::ModelInfo;

    let db = Db::in_memory().unwrap();
    let registry = Arc::new(ProviderRegistry::new());
    registry
        .register(
            Arc::new(crate::provider::test_double::NoopProvider::new()),
            ProviderInfo {
                id: "claude".into(),
                display_name: "Claude".into(),
                models: vec![
                    ModelInfo {
                        id: "claude-fable-5".into(),
                        display_name: "Claude Fable 5".into(),
                        capabilities: vec!["code".into(), "reasoning".into()],
                        tier: 4,
                    },
                    ModelInfo {
                        id: "claude-sonnet-4-6@acc_1".into(),
                        display_name: "[Work] Claude Sonnet 4.6".into(),
                        capabilities: vec!["code".into(), "reasoning".into()],
                        tier: 2,
                    },
                    ModelInfo {
                        id: "claude-haiku-4-5".into(),
                        display_name: "Claude Haiku 4.5".into(),
                        capabilities: vec!["code".into()], // NOT thinking
                        tier: 1,
                    },
                ],
                effort_levels: vec![],
                capabilities: ProviderCapabilities::default(),
            },
        )
        .await;

    let out = list_models_settled(&db, &registry);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let models = v["models"].as_array().unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"claude:claude-fable-5"), "{ids:?}");
    assert!(ids.contains(&"claude:claude-sonnet-4-6@acc_1"), "{ids:?}");
    // Non-thinking models are filtered SERVER-SIDE — absent, not flagged.
    assert!(!ids.iter().any(|i| i.contains("haiku")), "{ids:?}");

    // Account id comes from the last-`@` split; bare models carry null.
    let scoped = models
        .iter()
        .find(|m| m["id"] == "claude:claude-sonnet-4-6@acc_1")
        .unwrap();
    assert_eq!(scoped["account_id"], "acc_1");
    assert_eq!(scoped["provider"], "claude");
    assert_eq!(scoped["tier"], 2);
    let bare = models
        .iter()
        .find(|m| m["id"] == "claude:claude-fable-5")
        .unwrap();
    assert!(bare["account_id"].is_null());

    // Metadata only: the exact key set, nothing credential-shaped.
    for m in models {
        let mut keys: Vec<&str> = m.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "account_id",
                "display_name",
                "id",
                "provider",
                "thinking",
                "tier"
            ]
        );
        assert_eq!(m["thinking"], true);
    }

    let settings = crate::provider::availability::AvailabilitySettings {
        hidden_models: vec!["claude:claude-fable-5".into()],
        disabled_accounts: vec!["claude@acc_1".into()],
        ..Default::default()
    };
    settings.save(&db).await.unwrap();
    let filtered: serde_json::Value =
        serde_json::from_str(&list_models_impl(&db, Some(registry))).unwrap();
    assert!(filtered["models"].as_array().unwrap().is_empty());
    // No registry bound → clean refusal, not a panic.
    let unbound = list_models_impl(&db, None);
    assert!(unbound.contains("error"), "{unbound}");
}

#[tokio::test]
async fn orchestrate_impls_work_without_caller_context() {
    let db = Db::in_memory().unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    db.create_folder(NewFolder {
        id: "fO".into(),
        name: "Repo".into(),
        path: ".".into(),
        created_at: ts.clone(),
    })
    .await
    .unwrap();
    db.create_session(crate::db::models::NewSession {
        id: "sO".into(),
        name: "Brain".into(),
        folder_id: "fO".into(),
        created_at: ts.clone(),
        last_activity: ts,
        ..Default::default()
    })
    .await
    .unwrap();

    // send: unknown target refuses before touching live.
    let rec = std::sync::Arc::new(RecordingLive::default());
    let r = orchestrate_send_impl(
        &db,
        r#"{"session_id":"nope","text":"go"}"#,
        Some(rec.clone()),
    );
    assert!(r.contains("error"), "unknown target: {r}");
    assert!(rec.calls.lock().unwrap().is_empty());
    // Blank text refuses; no live host refuses; the happy path records.
    let r = orchestrate_send_impl(&db, r#"{"session_id":"sO","text":"  "}"#, Some(rec.clone()));
    assert!(r.contains("error"), "blank text: {r}");
    let r = orchestrate_send_impl(&db, r#"{"session_id":"sO","text":"go"}"#, None);
    assert!(r.contains("live control unavailable"), "no live: {r}");
    let r = orchestrate_send_impl(&db, r#"{"session_id":"sO","text":"go"}"#, Some(rec.clone()));
    assert!(r.contains("\"ok\":true"), "send ok: {r}");
    assert_eq!(rec.calls.lock().unwrap().as_slice(), ["send:sO:go"]);
    // fresh: one ordered clear-then-send, never a bare send.
    let rec = std::sync::Arc::new(RecordingLive::default());
    let r = orchestrate_send_impl(
        &db,
        r#"{"session_id":"sO","text":"go","fresh":true}"#,
        Some(rec.clone()),
    );
    assert!(r.contains("\"ok\":true"), "fresh send ok: {r}");
    assert_eq!(rec.calls.lock().unwrap().as_slice(), ["clear-send:sO:go"]);
    // fresh + model: the session is moved to that model (another
    // account included) before the run; without `fresh` it is left alone.
    let send =
        |body: serde_json::Value| orchestrate_send_impl(&db, &body.to_string(), Some(rec.clone()));
    let r = send(serde_json::json!({
        "session_id": "sO", "text": "go", "model": "claude:claude-opus-5-5@acc2"
    }));
    assert!(r.contains("\"ok\":true"), "plain send ok: {r}");
    let row = db.get_session("sO").await.unwrap().unwrap();
    assert_eq!(row.model, None, "no wipe, no model change");
    let r = send(serde_json::json!({
        "session_id": "sO", "text": "go", "fresh": true,
        "model": "claude:claude-opus-5-5@acc2"
    }));
    assert!(r.contains("\"ok\":true"), "fresh send with model ok: {r}");
    let row = db.get_session("sO").await.unwrap().unwrap();
    assert_eq!(row.model.as_deref(), Some("claude:claude-opus-5-5@acc2"));

    // create: unknown folder refuses; a real folder creates the session.
    let r = orchestrate_create_session_impl(&db, r#"{"folder_id":"nope","name":"W"}"#);
    assert!(r.contains("folder not found"), "bad folder: {r}");
    let r = orchestrate_create_session_impl(
        &db,
        r#"{"folder_id":"fO","name":"Worker","system_prompt":"wear the QA hat"}"#,
    );
    assert!(r.contains("\"session\""), "create ok: {r}");
    let v: serde_json::Value = serde_json::from_str(&r).unwrap();
    let created_id = v["session"]["id"].as_str().unwrap().to_string();
    let created = db.get_session_blocking(&created_id).unwrap().unwrap();
    assert_eq!(created.folder_id, "fO");
    assert_eq!(created.system_prompt.as_deref(), Some("wear the QA hat"));

    // set_prompt: set then clear.
    let r = orchestrate_set_prompt_impl(
        &db,
        r#"{"session_id":"sO","system_prompt":"you are the orchestrator"}"#,
    );
    assert!(r.contains("\"system_prompt_set\":true"), "set: {r}");
    let r = orchestrate_set_prompt_impl(&db, r#"{"session_id":"sO"}"#);
    assert!(r.contains("\"system_prompt_set\":false"), "clear: {r}");

    // session_state: exists both ways, no error envelope for a miss.
    let r = orchestrate_session_state_impl(&db, r#"{"session_id":"sO"}"#);
    assert!(r.contains("\"exists\":true"), "state: {r}");
    assert!(r.contains("\"folder_id\":\"fO\""), "state folder: {r}");
    let r = orchestrate_session_state_impl(&db, r#"{"session_id":"gone"}"#);
    assert!(r.contains("\"exists\":false"), "miss: {r}");

    // terminate: unknown target / no live refuse; the happy path records.
    let rec = std::sync::Arc::new(RecordingLive::default());
    let r = orchestrate_terminate_impl(&db, r#"{"session_id":"nope"}"#, Some(rec.clone()));
    assert!(r.contains("error"), "unknown target: {r}");
    let r = orchestrate_terminate_impl(&db, r#"{"session_id":"sO"}"#, None);
    assert!(r.contains("live control unavailable"), "no live: {r}");
    let r = orchestrate_terminate_impl(&db, r#"{"session_id":"sO"}"#, Some(rec.clone()));
    assert!(r.contains("\"ok\":true"), "terminate ok: {r}");
    assert_eq!(rec.calls.lock().unwrap().as_slice(), ["terminate:sO"]);
}

/// A plugin call made for a signed-in user is held to that user (C1b): a
/// non-admin naming another user's private chat through an authed plugin
/// request gets nothing (read, list, dispatch); the owner and an admin do;
/// an authority context without a user reaches no private chat; and a
/// session the user creates through the plugin is that user's.
#[tokio::test]
async fn user_authority_is_held_to_the_signed_in_user() {
    let db = setup().await; // f1 / p1
    let ts = chrono::Utc::now().to_rfc3339();
    for (id, role) in [("alice", "user"), ("bob", "user"), ("root", "admin")] {
        db.create_user(crate::db::models::NewUser {
            id: id.into(),
            username: id.into(),
            email: None,
            password_hash: "x".into(),
            role: role.into(),
            created_at: ts.clone(),
            updated_at: ts.clone(),
        })
        .await
        .unwrap();
    }
    // Bob's private chat (no project), managed by the plugin.
    db.create_session(crate::db::models::NewSession {
        id: "bob-chat".into(),
        name: "Bob".into(),
        folder_id: "f1".into(),
        user_id: Some("bob".into()),
        created_at: ts.clone(),
        last_activity: ts,
        ..Default::default()
    })
    .await
    .unwrap();
    let pid = "experts";
    session_meta_set_impl(&db, pid, r#"{"session_id":"bob-chat","data":{"k":1}}"#);

    let as_user = |uid: &str| {
        UserContext {
            user_id: uid.into(),
            folder_id: Some("f1".into()),
            project_id: None,
            session_id: None,
        }
        .as_invocation()
    };
    let get =
        |inv: &InvocationContext| get_session_impl(&db, pid, r#"{"session_id":"bob-chat"}"#, inv);
    let listed = |inv: &InvocationContext| -> usize {
        let out = list_sessions_impl(&db, pid, "{}", inv);
        serde_json::from_str::<serde_json::Value>(&out).unwrap()["sessions"]
            .as_array()
            .unwrap()
            .len()
    };

    let alice = as_user("alice");
    assert_eq!(alice.user_id.as_deref(), Some("alice"));
    let r = get(&alice);
    assert!(
        r.contains("not found"),
        "alice must not read bob's chat: {r}"
    );
    assert_eq!(listed(&alice), 0, "alice must not list bob's chat");
    let live = Arc::new(RecordingLive::default());
    let live_dyn: Arc<dyn LiveHost> = live.clone();
    let d = dispatch_capture_impl(
        &db,
        r#"{"session_id":"bob-chat","prompt":"x"}"#,
        &TrustedCaller(alice.clone()),
        Some(live_dyn),
        false,
    );
    assert!(d.contains("not found"), "alice must not dispatch: {d}");
    assert!(live.calls.lock().unwrap().is_empty());

    for who in ["bob", "root"] {
        let inv = as_user(who);
        let r = get(&inv);
        assert!(r.contains("\"session\""), "{who} must read: {r}");
        assert_eq!(listed(&inv), 1, "{who} must list");
    }

    let anon = InvocationContext {
        user_id: None,
        ..alice.clone()
    };
    assert!(get(&anon).contains("not found"));

    let out = create_session_impl(&db, r#"{"name":"mine"}"#, &TrustedCaller(alice));
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let sid = v["session"]["id"].as_str().expect("created").to_string();
    let created = db.get_session(&sid).await.unwrap().unwrap();
    assert_eq!(created.user_id.as_deref(), Some("alice"));
}

/// A model listing once the first background discovery has landed (a
/// listing never waits on discovery, so the very first one may be empty).
fn list_models_settled(
    db: &Db,
    registry: &Arc<crate::provider::registry::ProviderRegistry>,
) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let out = list_models_impl(db, Some(registry.clone()));
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let empty = v["models"].as_array().is_none_or(|m| m.is_empty());
        if !empty || std::time::Instant::now() > deadline {
            return out;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A plugin page asks for the model list every time it opens, and building
/// the catalog probes every provider (tens of seconds on a real install).
/// The second listing must answer from the cached catalog, without
/// rebuilding it: a provider registered in between is not there yet (it
/// appears after the background rebuild), while availability settings still
/// apply at once.
#[tokio::test]
async fn list_models_answers_from_the_cached_catalog() {
    use crate::provider::registry::{ProviderCapabilities, ProviderInfo, ProviderRegistry};
    use crate::provider::stream::ModelInfo;

    let info = |id: &str, model: &str| ProviderInfo {
        id: id.into(),
        display_name: id.into(),
        models: vec![ModelInfo {
            id: model.into(),
            display_name: model.into(),
            capabilities: vec!["code".into(), "reasoning".into()],
            tier: 1,
        }],
        effort_levels: vec![],
        capabilities: ProviderCapabilities::default(),
    };
    let ids = |out: &str| -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(out).unwrap();
        v["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    };
    let db = Db::in_memory().unwrap();
    let registry = Arc::new(ProviderRegistry::new());
    registry
        .register(
            Arc::new(crate::provider::test_double::NoopProvider::new()),
            info("alpha", "a-1"),
        )
        .await;
    assert_eq!(ids(&list_models_settled(&db, &registry)), ["alpha:a-1"]);

    registry
        .register(
            Arc::new(crate::provider::test_double::NoopProvider::new()),
            info("beta", "b-1"),
        )
        .await;
    // Still the cached catalog: no rebuild on this call.
    assert_eq!(
        ids(&list_models_impl(&db, Some(registry.clone()))),
        ["alpha:a-1"]
    );

    // Another registry (another server in the same process) has its own.
    let other = Arc::new(ProviderRegistry::new());
    other
        .register(
            Arc::new(crate::provider::test_double::NoopProvider::new()),
            info("gamma", "g-1"),
        )
        .await;
    assert_eq!(ids(&list_models_settled(&db, &other)), ["gamma:g-1"]);
}

/// A plugin page drops a first answer that takes longer than its own timeout
/// (Storyboards: 2 s) and asks again, so a listing that waits on slow
/// provider discovery never reaches the page (0.2.3-0.2.6 waited 3 s: the
/// page showed "Peckboard did not answer" for as long as the build ran).
/// While discovery runs, every listing must answer at once (empty); once it
/// is done, the full list is served; a catalog warmed at boot is there for
/// the first listing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_models_never_waits_on_slow_discovery() {
    use crate::provider::registry::{ProviderCapabilities, ProviderInfo, ProviderRegistry};
    use crate::provider::stream::ModelInfo;
    use std::time::{Duration, Instant};

    let info = |id: &str, model: &str| ProviderInfo {
        id: id.into(),
        display_name: id.into(),
        models: vec![ModelInfo {
            id: model.into(),
            display_name: model.into(),
            capabilities: vec!["code".into(), "reasoning".into()],
            tier: 1,
        }],
        effort_levels: vec![],
        capabilities: ProviderCapabilities::default(),
    };
    let ids = |out: &str| -> Vec<String> {
        let v: serde_json::Value = serde_json::from_str(out).unwrap();
        v["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    };
    let slow = Duration::from_secs(3);
    let db = Db::in_memory().unwrap();
    let registry = Arc::new(ProviderRegistry::new());
    registry
        .register(
            Arc::new(crate::provider::test_double::NoopProvider::with_slow_discovery(slow)),
            info("slow", "s-1"),
        )
        .await;

    // During the build: several listings in a row, each answered at once.
    let began = Instant::now();
    for _ in 0..3 {
        let t = Instant::now();
        let (d, r) = (db.clone(), registry.clone());
        let out = tokio::task::spawn_blocking(move || list_models_impl(&d, Some(r)))
            .await
            .unwrap();
        assert!(
            t.elapsed() < Duration::from_millis(1500),
            "a listing waited {:?} on discovery",
            t.elapsed()
        );
        assert!(ids(&out).is_empty(), "the build cannot be done yet");
    }
    assert!(
        began.elapsed() < slow,
        "the three listings outlasted the build"
    );

    // After the build: the full list, still at once.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let t = Instant::now();
        let (d, r) = (db.clone(), registry.clone());
        let out = tokio::task::spawn_blocking(move || list_models_impl(&d, Some(r)))
            .await
            .unwrap();
        assert!(t.elapsed() < Duration::from_millis(1500));
        if ids(&out) == ["slow:s-1"] {
            break;
        }
        assert!(Instant::now() < deadline, "the catalog never arrived");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Warmed at boot: the first listing a page makes already has the list.
    let warmed = Arc::new(ProviderRegistry::new());
    warmed
        .register(
            Arc::new(
                crate::provider::test_double::NoopProvider::with_slow_discovery(
                    Duration::from_millis(600),
                ),
            ),
            info("warm", "w-1"),
        )
        .await;
    super::models::warm_model_catalog(db.clone(), warmed.clone(), Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let t = Instant::now();
    let (d, r) = (db.clone(), warmed.clone());
    let out = tokio::task::spawn_blocking(move || list_models_impl(&d, Some(r)))
        .await
        .unwrap();
    assert!(t.elapsed() < Duration::from_millis(1500));
    assert_eq!(ids(&out), ["warm:w-1"]);
}

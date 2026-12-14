//! A13: regression tests for the runtime findings of branch review 1
//! (`design/plugin-runtime/experiments/branch-review-1-runtime-sdk.md`).
//! Hook delivery follows the grant (High 2), the audit cannot be flooded
//! or outrun (Medium 1), the data directory is never reachable (Medium 3),
//! audit detail holds no request contents (Low 2) and undeclared settings
//! stay unreadable (Low 3).

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use peckboard_plugin_runtime::broker::HttpBroker;
use peckboard_plugin_runtime::guard::{DENIALS_PER_WINDOW, Guard, HOOK_DELIVERY_IMPORT};
use peckboard_plugin_runtime::manifest::{Capability, Grant, Import, Manifest};
use peckboard_plugin_runtime::{
    AuditSink, CallError, CallInfo, CancelToken, FullAudit, GuardLimits, MemoryAudit, Outcome,
};
use serde_json::json;

fn guard_with(
    m: Manifest,
    grant: Grant,
    audit: Arc<dyn AuditSink>,
    protected: &[PathBuf],
) -> (Guard, Arc<MockHost>) {
    let api = MockHost::new();
    let guard = Guard::new(
        Arc::from("echo-fixture"),
        Arc::new(m),
        Arc::new(grant),
        api.clone(),
        audit,
        resolver(),
        HttpBroker::new(8, 1 << 20),
        GuardLimits::default(),
        protected,
    );
    (guard, api)
}

fn call_info() -> Arc<CallInfo> {
    Arc::new(CallInfo {
        plugin_id: Arc::from("echo-fixture"),
        call_id: 7,
        hook: "mcp.tool.invoke".into(),
        context: None,
        deadline: Instant::now() + Duration::from_secs(30),
    })
}

// ── High 2: hook payloads follow the grant ──────────────────────────────

#[tokio::test]
async fn a_hook_whose_capability_is_not_granted_is_not_delivered() {
    let l = load_fixture_granted(
        |m| m.hooks.push("session.message.before".into()),
        |g| {
            g.capabilities.remove(&Capability::SessionsRead);
        },
    )
    .await;
    for _ in 0..3 {
        let r = l
            .plugin
            .call(
                "session.message.before",
                &json!({"op": "echo", "text": "private"}).to_string(),
                Default::default(),
            )
            .await;
        assert_eq!(
            r,
            Err(CallError::NotGranted {
                hook: "session.message.before".into(),
                capability: "sessions-read".into(),
            })
        );
    }
    // The plugin never ran: no instance was created.
    assert_eq!(l.plugin.instances_created(), 0);
    // Audited once per load and hook, not per event.
    let refusals: Vec<_> = l
        .audit
        .denials()
        .into_iter()
        .filter(|e| e.import == HOOK_DELIVERY_IMPORT)
        .collect();
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(refusals[0].capability.as_deref(), Some("sessions-read"));
    // Other hooks still work.
    call(&l.plugin, json!({"op": "echo"})).await.unwrap();
}

#[tokio::test]
async fn unticking_a_hooks_only_capability_stops_its_hook() {
    // A component that imports nothing: `questions` is hooks-only.
    let mut m = bare_manifest("hooks-only");
    m.hooks.push("question.pending".into());
    m.capabilities.insert(Capability::Questions);
    m.hooks_only.insert(Capability::Questions);
    let mut grant = Grant::full(&m);
    grant.capabilities.remove(&Capability::Questions);
    // The grant API accepts a grant that drops it.
    grant.check_within(&m).unwrap();
    let l = load_with(&default_host(), wat("memory.wat"), Some(m), Some(grant))
        .await
        .expect("a grant without the hooks-only capability loads");
    let r = l
        .plugin
        .call("question.pending", "{}", Default::default())
        .await;
    assert!(
        matches!(&r, Err(CallError::NotGranted { capability, .. }) if capability == "questions"),
        "{r:?}"
    );
    assert_eq!(l.plugin.instances_created(), 0);
}

// ── Medium 1: audit flooding and fail-closed allowed records ────────────

#[tokio::test]
async fn repeated_denials_collapse_into_one_record_with_a_count() {
    let audit = Arc::new(MemoryAudit::new());
    let (guard, _api) = guard_with(
        fixture_manifest(),
        Grant::full(&fixture_manifest()),
        audit.clone(),
        &[],
    );
    let call = call_info();
    let cancel = CancelToken::new();
    for _ in 0..1000 {
        let r = guard
            .call(
                &call,
                &cancel,
                Import::SetPluginSetting,
                json!({"key": "nope", "value": "x"}).to_string(),
            )
            .await;
        assert!(r.unwrap_err().starts_with("denied: "));
    }
    assert_eq!(audit.denials().len(), 1, "one record for 1000 denials");
    guard.flush_audit_now();
    let d = audit.denials();
    assert_eq!(d.len(), 2, "{d:?}");
    assert!(
        d[1].detail.contains("repeated 999 more times"),
        "{}",
        d[1].detail
    );
}

#[tokio::test]
async fn distinct_denials_are_rate_limited_per_window() {
    let audit = Arc::new(MemoryAudit::new());
    let (guard, _api) = guard_with(
        fixture_manifest(),
        Grant::full(&fixture_manifest()),
        audit.clone(),
        &[],
    );
    let call = call_info();
    let cancel = CancelToken::new();
    for i in 0..500 {
        let _ = guard
            .call(
                &call,
                &cancel,
                Import::SetPluginSetting,
                json!({"key": format!("nope-{i}"), "value": "x"}).to_string(),
            )
            .await;
    }
    assert_eq!(audit.denials().len(), DENIALS_PER_WINDOW);
    guard.flush_audit_now();
    let d = audit.denials();
    let last = d.last().unwrap();
    assert!(
        last.detail.contains("480 further denials suppressed"),
        "{}",
        last.detail
    );
    assert_eq!(d.len(), DENIALS_PER_WINDOW + 1);
}
/// A13 follow-up, Medium 3: a denial reason quoting a 4 MiB
/// plugin-controlled string is recorded (and used as the limiter key) at
/// most 512 bytes long; the plugin still gets its own text.
#[tokio::test]
async fn a_huge_denial_reason_is_capped_at_512_bytes() {
    let audit = Arc::new(MemoryAudit::new());
    let (guard, _api) = guard_with(
        fixture_manifest(),
        Grant::full(&fixture_manifest()),
        audit.clone(),
        &[],
    );
    let call = call_info();
    let cancel = CancelToken::new();
    let key = "k".repeat(4 * 1024 * 1024 - 64);
    let r = guard
        .call(
            &call,
            &cancel,
            Import::SetPluginSetting,
            json!({"key": key, "value": "x"}).to_string(),
        )
        .await;
    assert!(r.unwrap_err().len() > 4 * 1024 * 1024 - 64);
    let d = audit.denials();
    assert_eq!(d.len(), 1);
    assert!(
        d[0].detail.len() <= peckboard_plugin_runtime::MAX_DETAIL_BYTES,
        "{} bytes",
        d[0].detail.len()
    );
    assert!(d[0].detail.contains("[truncated, "), "{}", d[0].detail);
    // The same huge reason again is a repeat of the capped key.
    let _ = guard
        .call(
            &call,
            &cancel,
            Import::SetPluginSetting,
            json!({"key": "k".repeat(4 * 1024 * 1024 - 64), "value": "x"}).to_string(),
        )
        .await;
    guard.flush_audit_now();
    let d = audit.denials();
    assert_eq!(d.len(), 2, "{d:?}");
    assert!(
        d.iter()
            .all(|e| e.detail.len() <= peckboard_plugin_runtime::MAX_DETAIL_BYTES)
    );
}

/// A13 follow-up, Low 4: denials beyond the per-window distinct limit are
/// all counted, and the window's summary names how many distinct imports
/// they came from (a flood of one import cannot hide probes of others).
#[tokio::test]
async fn suppressed_denials_name_their_distinct_imports() {
    let audit = Arc::new(MemoryAudit::new());
    let (guard, _api) = guard_with(
        fixture_manifest(),
        Grant::full(&fixture_manifest()),
        audit.clone(),
        &[],
    );
    let call = call_info();
    let cancel = CancelToken::new();
    for i in 0..DENIALS_PER_WINDOW {
        let _ = guard
            .call(
                &call,
                &cancel,
                Import::SetPluginSetting,
                json!({"key": format!("flood-{i}"), "value": "x"}).to_string(),
            )
            .await;
    }
    for i in 0..3 {
        let r = guard
            .call(
                &call,
                &cancel,
                Import::GetPluginSetting,
                json!({"key": format!("probe-{i}")}).to_string(),
            )
            .await;
        assert!(r.unwrap_err().starts_with("denied: "));
    }
    for p in ["relative/a", "relative/b"] {
        let r = guard
            .call(
                &call,
                &cancel,
                Import::ReadPath,
                json!({"path": p}).to_string(),
            )
            .await;
        assert!(r.unwrap_err().starts_with("denied: "));
    }
    assert_eq!(audit.denials().len(), DENIALS_PER_WINDOW);
    guard.flush_audit_now();
    let last = audit.denials().pop().unwrap();
    assert_eq!(last.import, "denials");
    assert!(
        last.detail.contains("5 further denials suppressed"),
        "{}",
        last.detail
    );
    assert!(
        last.detail.contains("from 2 distinct imports"),
        "{}",
        last.detail
    );
    assert!(
        last.detail.contains(&Import::GetPluginSetting.to_string())
            && last.detail.contains(&Import::ReadPath.to_string()),
        "{}",
        last.detail
    );
}

#[tokio::test]
async fn an_allowed_operation_whose_record_cannot_be_queued_does_not_run() {
    let audit = Arc::new(FullAudit::default());
    let (guard, api) = guard_with(
        fixture_manifest(),
        Grant::full(&fixture_manifest()),
        audit.clone(),
        &[],
    );
    let call = call_info();
    let cancel = CancelToken::new();
    let dir = tempfile::tempdir().unwrap();
    for (import, input) in [
        (
            Import::ReadPath,
            json!({"path": dir.path().join("f").to_string_lossy()}),
        ),
        (Import::SshProbe, json!({"host": "box.lan"})),
        (
            Import::HttpRequest,
            json!({"url": "https://api.example.com/x"}),
        ),
        (Import::Exec, json!({"command": "git", "args": ["status"]})),
        (
            Import::SendMessage,
            json!({"session_id": "s1", "text": "hi"}),
        ),
    ] {
        // The fixture grants the Unix root `/`: on Windows no grant covers
        // the temporary directory, so the path case is refused earlier.
        if cfg!(windows) && import == Import::ReadPath {
            continue;
        }
        let r = guard.call(&call, &cancel, import, input.to_string()).await;
        let e = r.expect_err("ran without an audit record");
        assert!(
            e.contains("audit record could not be queued"),
            "{import}: {e}"
        );
        assert_eq!(api.calls_to(import), 0, "{import} ran unaudited");
    }
    // Calls that need no record still run.
    guard
        .call(&call, &cancel, Import::ListProjects, "{}".into())
        .await
        .unwrap();
}

// ── Medium 3: the data directory is never reachable ─────────────────────

#[tokio::test]
async fn granted_paths_and_working_directories_never_reach_the_data_directory() {
    // The fixture grants the Unix root `/`; on Windows no grant covers the
    // temporary directory, so there is nothing for the protection to clip
    // (`paths::tests` covers the protected-directory check itself).
    if cfg!(windows) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("plugins/cache")).unwrap();
    std::fs::create_dir_all(dir.path().join("work")).unwrap();
    let audit = Arc::new(MemoryAudit::new());
    // The fixture's grant covers `/` read-write.
    let (guard, api) = guard_with(
        fixture_manifest(),
        Grant::full(&fixture_manifest()),
        audit.clone(),
        std::slice::from_ref(&data),
    );
    let call = call_info();
    let cancel = CancelToken::new();
    for (import, path) in [
        (Import::WritePath, data.join("plugins/cache/x-y.cwasm")),
        (Import::ReadPath, data.join("peckboard.db")),
        (Import::ListPath, data.clone()),
    ] {
        let r = guard
            .call(
                &call,
                &cancel,
                import,
                json!({"path": path.to_string_lossy(), "content": "x"}).to_string(),
            )
            .await;
        let e = r.expect_err("reached the data directory");
        assert!(e.contains("data directory"), "{e}");
        assert_eq!(api.calls_to(import), 0);
    }
    let r = guard
        .call(
            &call,
            &cancel,
            Import::Exec,
            json!({"command": "git", "cwd": data.join("plugins").to_string_lossy()}).to_string(),
        )
        .await;
    assert!(r.unwrap_err().contains("data directory"));
    // Outside it the same grant works.
    guard
        .call(
            &call,
            &cancel,
            Import::ReadPath,
            json!({"path": dir.path().join("work/a").to_string_lossy()}).to_string(),
        )
        .await
        .unwrap();
}

// ── Low 2: audit detail holds no request contents ───────────────────────

#[tokio::test]
async fn audit_detail_has_no_query_string_or_message_text() {
    let audit = Arc::new(MemoryAudit::new());
    let (guard, _api) = guard_with(
        fixture_manifest(),
        Grant::full(&fixture_manifest()),
        audit.clone(),
        &[],
    );
    let call = call_info();
    let cancel = CancelToken::new();
    guard
        .call(
            &call,
            &cancel,
            Import::HttpRequest,
            json!({"url": "https://api.example.com/v1/x?key=SECRET#frag", "method": "post"})
                .to_string(),
        )
        .await
        .unwrap();
    let input = json!({"session_id": "s-1", "text": "the password is hunter2"}).to_string();
    guard
        .call(&call, &cancel, Import::SendMessage, input.clone())
        .await
        .unwrap();
    let allowed: Vec<_> = audit
        .events()
        .into_iter()
        .filter(|e| e.outcome == Outcome::Allowed)
        .collect();
    assert_eq!(allowed[0].detail, "POST https://api.example.com:443/v1/x");
    assert_eq!(
        allowed[1].detail,
        format!("session s-1, input of {} bytes", input.len())
    );
    for e in &allowed {
        assert!(!e.detail.contains("SECRET") && !e.detail.contains("hunter2"));
    }
}

// ── Low 3: only declared settings are readable ──────────────────────────

#[tokio::test]
async fn an_undeclared_setting_cannot_be_read() {
    let audit = Arc::new(MemoryAudit::new());
    let (guard, api) = guard_with(
        fixture_manifest(),
        Grant::full(&fixture_manifest()),
        audit.clone(),
        &[],
    );
    let call = call_info();
    let cancel = CancelToken::new();
    let e = guard
        .call(
            &call,
            &cancel,
            Import::GetPluginSetting,
            json!({"key": "old_token"}).to_string(),
        )
        .await
        .unwrap_err();
    assert!(e.contains("setting 'old_token' is not declared"), "{e}");
    assert_eq!(api.calls_to(Import::GetPluginSetting), 0);
    guard
        .call(
            &call,
            &cancel,
            Import::GetPluginSetting,
            json!({"key": "label"}).to_string(),
        )
        .await
        .unwrap();
}

//! Load-time checks: manifest, grant, imports, exports, compile cache.

mod common;

use common::*;
use peckboard_plugin_runtime::manifest::{Capability, ImportViolation, Manifest};
use peckboard_plugin_runtime::{LoadError, PluginHost};

#[tokio::test]
async fn fixture_loads_from_its_own_manifest_section() {
    let l = load_with(&default_host(), fixture_bytes(), None, None)
        .await
        .unwrap();
    assert_eq!(l.plugin.id(), "echo-fixture");
    assert_eq!(l.plugin.pool_size(), 4);
    l.plugin.warm().await.unwrap();
    assert_eq!(l.plugin.live_instances(), 1);
    let names: Vec<&str> = l
        .plugin
        .effective_imports()
        .iter()
        .map(|i| i.name.as_str())
        .collect();
    assert!(names.contains(&"peckboard:plugin/store@1.0.0"));
    assert!(names.iter().all(|n| !n.starts_with("wasi:sockets")));
}

#[tokio::test]
async fn import_beyond_requested_capabilities_is_refused() {
    let mut m = fixture_manifest();
    m.capabilities.remove(&Capability::Cards);
    let err = load_with(&default_host(), fixture_bytes(), Some(m), None)
        .await
        .err()
        .expect("refused");
    let LoadError::Imports(v) = &err else {
        panic!("{err}")
    };
    assert!(v.iter().all(|x| matches!(
        x,
        ImportViolation::NotRequested {
            capability: Capability::Cards,
            ..
        }
    )));
    assert_eq!(v.len(), 3, "list-cards, create-card, update-card: {err}");
}

#[tokio::test]
async fn hook_subscription_without_its_capability_is_refused() {
    let mut m = fixture_manifest();
    m.hooks.push("card.step.after".into());
    m.capabilities.remove(&Capability::Cards);
    let err = load_with(&default_host(), fixture_bytes(), Some(m), None)
        .await
        .err()
        .expect("refused");
    assert!(
        matches!(err, LoadError::Manifest(_)) && err.to_string().contains("card.step.after"),
        "{err}"
    );
}

#[tokio::test]
async fn forbidden_wasi_imports_do_not_load() {
    for (file, name) in [
        ("sockets.wat", "wasi:sockets/tcp-create-socket@0.2.6"),
        ("http.wat", "wasi:http/outgoing-handler@0.2.6"),
        // What a QuickJS build imports when `console` is not shimmed.
        ("jco-console.wat", "jco:node/console@0.1.0"),
    ] {
        let err = load_with(&default_host(), wat(file), Some(bare_manifest("neg")), None)
            .await
            .err()
            .expect("refused");
        assert_eq!(
            err,
            LoadError::Imports(vec![ImportViolation::NotLinkable(name.into())])
        );
    }
}

#[tokio::test]
async fn unknown_contract_function_is_refused() {
    let err = load_with(
        &default_host(),
        wat("unknown-function.wat"),
        Some(bare_manifest("neg")),
        None,
    )
    .await
    .err()
    .expect("refused");
    assert!(err.to_string().contains("store-nuke"), "{err}");
}

#[tokio::test]
async fn missing_exports_are_refused() {
    let err = load_with(
        &default_host(),
        wat("no-exports.wat"),
        Some(bare_manifest("neg")),
        None,
    )
    .await
    .err()
    .expect("refused");
    assert!(matches!(err, LoadError::Exports(_)), "{err}");
}

#[tokio::test]
async fn shared_memory_is_refused() {
    let err = load_with(
        &default_host(),
        wat("shared-memory.wat"),
        Some(bare_manifest("neg")),
        None,
    )
    .await
    .err()
    .expect("refused");
    assert!(matches!(err, LoadError::Compile(_)), "{err}");
}

#[tokio::test]
async fn grant_beyond_request_is_refused() {
    let m = fixture_manifest();
    let mut g = peckboard_plugin_runtime::manifest::Grant::full(&m);
    g.exec_programs.push("python3".into());
    let err = load_with(&default_host(), fixture_bytes(), Some(m), Some(g))
        .await
        .err()
        .expect("refused");
    assert!(matches!(err, LoadError::Grant(_)), "{err}");
}

#[tokio::test]
async fn component_without_manifest_section_is_refused() {
    let err = load_with(&default_host(), wat("memory.wat"), None, None)
        .await
        .err();
    // `load_with` falls back to the fixture manifest only for the grant; the
    // component itself has no section.
    assert!(matches!(err, Some(LoadError::Section(_))), "{err:?}");
}

#[tokio::test]
async fn compiled_code_cache_is_written_and_reused() {
    let dir = tempfile::tempdir().unwrap();
    let host = PluginHost::builder()
        .cache_dir(dir.path())
        .resolver(resolver())
        .build();
    // A manifest variant with its own memory budget gets its own engine, so
    // this test does not share in-memory compiled code with other tests.
    let mut m: Manifest = fixture_manifest();
    m.memory_mib = 96;
    peckboard_plugin_runtime::clear_memory_cache();
    let l = load_with(&host, fixture_bytes(), Some(m.clone()), None)
        .await
        .unwrap();
    let file = dir.path().join(format!(
        "{}-{}.cwasm",
        l.plugin.sha256(),
        l.plugin.engine_id()
    ));
    assert!(file.is_file(), "{} missing", file.display());
    assert!(file.is_file(), "{} missing", file.display());
    // A rewrite goes through a new temporary file renamed over the entry, so
    // it changes the file's identity; a cache hit only refreshes the
    // modification time (the age prune keeps what is used).
    let identity = file_identity(&file);

    peckboard_plugin_runtime::clear_memory_cache();
    let l2 = load_with(&host, fixture_bytes(), Some(m.clone()), None)
        .await
        .unwrap();
    assert_eq!(
        file_identity(&file),
        identity,
        "cache file was rewritten instead of reused"
    );
    assert_eq!(
        call(&l2.plugin, serde_json::json!({"op": "counter"}))
            .await
            .unwrap(),
        "1"
    );

    // A corrupt cache file is ignored and replaced.
    std::fs::write(&file, b"not a cwasm").unwrap();
    peckboard_plugin_runtime::clear_memory_cache();
    let l3 = load_with(&host, fixture_bytes(), Some(m), None)
        .await
        .unwrap();
    assert_eq!(
        call(&l3.plugin, serde_json::json!({"op": "counter"}))
            .await
            .unwrap(),
        "1"
    );
    assert!(std::fs::metadata(&file).unwrap().len() > 1000);
}

/// What changes when a file is replaced rather than touched: the inode on
/// Unix, the creation time elsewhere.
fn file_identity(p: &std::path::Path) -> String {
    let md = std::fs::metadata(p).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}", md.dev(), md.ino())
    }
    #[cfg(not(unix))]
    {
        format!("{:?}", md.created().ok())
    }
}

/// Shared with the tool's `tests/cli.rs`
/// (`check_agrees_with_the_runtime_on_the_edge_cases`): load refuses what
/// `peck-plugin check` refuses (at load, not on the first call), with the
/// same message, and accepts what it accepts.
#[tokio::test]
async fn check_and_load_agree_on_the_edge_cases() {
    let cases: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/wat/edge-cases.json"
        ))
        .unwrap(),
    )
    .unwrap();
    for case in cases.as_array().unwrap() {
        let name = case["wat"].as_str().unwrap();
        let r = load_with(
            &default_host(),
            wat(name),
            Some(bare_manifest("edge")),
            None,
        )
        .await;
        match (case["accepted"].as_bool().unwrap(), r) {
            (true, Ok(l)) => {
                let out = call(&l.plugin, serde_json::json!({})).await;
                assert_eq!(out, Ok(String::new()), "{name}");
            }
            (false, Err(e)) => {
                let problem = case["problem"].as_str().unwrap();
                assert!(e.to_string().contains(problem), "{name}: {e}");
            }
            (accepted, Ok(_)) => panic!("{name}: loaded, expected accepted={accepted}"),
            (accepted, Err(e)) => panic!("{name}: {e}, expected accepted={accepted}"),
        }
    }
}

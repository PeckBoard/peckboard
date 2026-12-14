//! `peck-plugin` end to end, on the runtime crate's committed fixtures.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

// The test runs the tool's own binary; the SDK rule against spawning
// processes is about code that ships, not this harness.
#[allow(clippy::disallowed_methods)]
fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_peck-plugin"))
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../peckboard-plugin-runtime/fixtures")
}

fn run(cmd: &mut Command) -> (bool, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = cmd.output().expect("run peck-plugin");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    (status.success(), text)
}

#[test]
fn committed_fixtures_pass_check() {
    for f in [
        "echo.wasm",
        "sdk-rust.wasm",
        "sdk-ts.wasm",
        "sdk-ts-quickjs.wasm",
    ] {
        let (ok, out) = run(bin().arg("check").arg(fixtures().join(f)));
        assert!(ok, "{f}: {out}");
        assert!(out.starts_with("ok: "), "{out}");
    }
}

#[test]
fn inspect_json_lists_imports_and_manifest() {
    let (ok, out) = run(bin()
        .args(["inspect", "--json"])
        .arg(fixtures().join("sdk-rust.wasm")));
    assert!(ok, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["manifest"]["id"], "sdk-rust-fixture");
    let names: Vec<&str> = v["imports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"peckboard:plugin/store@1.0.0"), "{names:?}");
    assert_eq!(
        v["exports"],
        serde_json::json!(["setup", "handle", "shutdown"])
    );
    assert_eq!(v["problems"], serde_json::json!([]));
}

#[test]
fn pack_refuses_imports_beyond_the_manifest_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("manifest.json");
    // The Rust SDK fixture imports store and http; this manifest requests only store.
    std::fs::write(
        &manifest,
        r#"{"id":"narrow","name":"Narrow","version":"0.1.0","capabilities":["store"],"hooks":["mcp.tool.invoke"]}"#,
    )
    .unwrap();
    let out_file = dir.path().join("out.wasm");
    let (ok, out) = run(bin()
        .arg("pack")
        .arg(fixtures().join("sdk-rust.wasm"))
        .arg(&manifest)
        .arg("-o")
        .arg(&out_file));
    assert!(!ok, "{out}");
    assert!(out.contains("needs capability 'http'"), "{out}");
    assert!(!out_file.exists());

    // With both capabilities it packs, and the result checks clean.
    std::fs::write(
        &manifest,
        r#"{"id":"narrow","name":"Narrow","version":"0.1.0","capabilities":["store","http"],"network":{"hosts":["api.example.com"]},"hooks":["mcp.tool.invoke"]}"#,
    )
    .unwrap();
    let (ok, out) = run(bin()
        .arg("pack")
        .arg(fixtures().join("sdk-rust.wasm"))
        .arg(&manifest)
        .arg("-o")
        .arg(&out_file));
    assert!(ok, "{out}");
    let (ok, out) = run(bin().arg("check").arg(&out_file));
    assert!(ok && out.contains("ok: narrow 0.1.0"), "{out}");
}

#[test]
fn check_reports_missing_manifest_and_forbidden_imports() {
    let dir = tempfile::tempdir().unwrap();
    let bare = dir.path().join("bare.wasm");
    std::fs::write(&bare, wat::parse_str("(component)").unwrap()).unwrap();
    let (ok, out) = run(bin().arg("check").arg(&bare));
    assert!(!ok);
    assert!(
        out.contains("no 'peckboard-manifest' custom section"),
        "{out}"
    );

    // `wasi:sockets`, and the import a QuickJS build gets for an unshimmed
    // `console`.
    for (source, name) in [
        ("sockets.wat", "wasi:sockets/tcp-create-socket@0.2.6"),
        ("jco-console.wat", "jco:node/console@0.1.0"),
    ] {
        let component = wat::parse_file(fixtures().join("wat").join(source)).unwrap();
        let packed = peckboard_plugin_manifest::write_manifest(
            &component,
            &peckboard_plugin_manifest::Manifest::from_json(
                br#"{"id":"s","name":"s","version":"0.1.0","hooks":["mcp.tool.invoke"]}"#,
            )
            .unwrap(),
        )
        .unwrap();
        let file = dir.path().join(format!("{source}.wasm"));
        std::fs::write(&file, packed).unwrap();
        let (ok, out) = run(bin().arg("check").arg(&file));
        assert!(!ok, "{source}: {out}");
        assert!(
            out.contains(&format!("import '{name}' is not linkable")),
            "{out}"
        );
    }
}

#[test]
fn check_repo_refuses_a_local_sdk_dependency() {
    // The SDK fixtures depend on the SDK by path (they live in its repository).
    let (ok, out) = run(bin()
        .arg("check")
        .arg(fixtures().join("sdk-rust.wasm"))
        .arg("--repo")
        .arg(fixtures().join("sdk-rust")));
    assert!(!ok);
    assert!(out.contains("local path dependency"), "{out}");
}

#[test]
fn wit_narrows_the_contract() {
    let dir = tempfile::tempdir().unwrap();
    let (ok, out) = run(bin()
        .arg("wit")
        .arg(fixtures().join("sdk-ts/manifest.json"))
        .arg("-o")
        .arg(dir.path()));
    assert!(ok, "{out}");
    let wit = std::fs::read_to_string(dir.path().join("plugin.wit")).unwrap();
    assert!(wit.contains("import store;") && wit.contains("import http;"));
    assert!(!wit.contains("import cards;"));
    assert!(wit.contains("import wasi:random/random@0.2.12;"), "{wit}");
    let deps = std::fs::read_to_string(dir.path().join("deps/wasi-random/package.wit")).unwrap();
    assert!(deps.starts_with("package wasi:random@0.2.12;"));
    let table: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("imports.json")).unwrap()).unwrap();
    assert!(
        table
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["legacy"] == "http_request" && e["js"] == "httpRequest")
    );
}

#[test]
fn check_lists_the_effective_contract_functions() {
    let (ok, out) = run(bin().arg("check").arg(fixtures().join("sdk-rust.wasm")));
    assert!(ok, "{out}");
    let line = out
        .lines()
        .find_map(|l| l.strip_prefix("imports: "))
        .unwrap_or_else(|| panic!("no imports line: {out}"));
    let functions: Vec<&str> = line.split(", ").collect();
    assert!(functions.contains(&"store#store-put"), "{line}");
    assert!(functions.contains(&"http#http-request"), "{line}");
    assert!(functions.iter().all(|f| f.contains('#')), "{line}");
    assert!(!line.contains("wasi:"), "{line}");

    // A component with no contract imports says so.
    let (ok, out) = run(bin().arg("check").arg(fixtures().join("echo.wasm")));
    assert!(ok, "{out}");
    assert!(out.lines().any(|l| l.starts_with("imports: ")), "{out}");
}

fn write_manifest_file(dir: &Path, json: &str) -> PathBuf {
    let path = dir.join("manifest.json");
    std::fs::write(&path, json).unwrap();
    path
}

const HOOKS_ONLY_CARDS: &str = r#"{"id":"h","name":"h","version":"0.1.0","capabilities":["cards","store"],"hooks_only":["cards"],"hooks":["card.step.after"]}"#;

#[test]
fn wit_functions_narrows_to_the_named_functions() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = write_manifest_file(dir.path(), HOOKS_ONLY_CARDS);
    let out_dir = dir.path().join("wit");
    let (ok, out) = run(bin()
        .arg("wit")
        .arg(&manifest)
        .arg("-o")
        .arg(&out_dir)
        .args(["--functions", "peckboard_store_get,store#store-put,log"]));
    assert!(ok, "{out}");
    let wit = std::fs::read_to_string(out_dir.join("plugin.wit")).unwrap();
    assert!(
        wit.contains("store-get") && wit.contains("store-put"),
        "{wit}"
    );
    assert!(!wit.contains("store-list"), "{wit}");
    assert!(wit.contains("import log;") && !wit.contains("import scope;"));
    let table: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out_dir.join("imports.json")).unwrap()).unwrap();
    let legacy: Vec<&str> = table
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["legacy"].as_str().unwrap())
        .collect();
    assert_eq!(legacy, ["store_put", "store_get", "log"]);

    // Without --functions: every allowed function, none of the hooks_only
    // capability.
    let (ok, out) = run(bin().arg("wit").arg(&manifest).arg("-o").arg(&out_dir));
    assert!(ok, "{out}");
    let wit = std::fs::read_to_string(out_dir.join("plugin.wit")).unwrap();
    assert!(
        wit.contains("store-list") && !wit.contains("import cards;"),
        "{wit}"
    );
}

#[test]
fn wit_functions_refuses_unknown_unrequested_and_hooks_only() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = write_manifest_file(dir.path(), HOOKS_ONLY_CARDS);
    for (names, expected) in [
        ("store_nuke", "'store_nuke' is not a host function"),
        (
            "http_request",
            "'http_request' (http#http-request) needs capability 'http', which the manifest does not request",
        ),
        (
            "store_get,cards#create-card",
            "'cards#create-card' (cards#create-card) belongs to capability 'cards', which the manifest marks hooks_only",
        ),
    ] {
        let out_dir = dir.path().join("wit");
        let (ok, out) = run(bin()
            .arg("wit")
            .arg(&manifest)
            .arg("-o")
            .arg(&out_dir)
            .args(["--functions", names]));
        assert!(!ok, "{names}: {out}");
        assert!(out.contains(expected), "{names}: {out}");
        assert!(!out_dir.join("plugin.wit").exists(), "{names}");
    }
}

#[test]
fn imports_prints_every_function_with_its_status() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = write_manifest_file(dir.path(), HOOKS_ONLY_CARDS);
    let (ok, out) = run(bin().arg("imports").arg(&manifest));
    assert!(ok, "{out}");
    let table: serde_json::Value = serde_json::from_str(&out).unwrap();
    let status = |legacy: &str| {
        table
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["legacy"] == legacy)
            .map(|e| (e["capability"].clone(), e["status"].clone()))
            .unwrap()
    };
    assert_eq!(status("store_put").1, "allowed");
    assert_eq!(status("create_card"), ("cards".into(), "hooks-only".into()));
    assert_eq!(
        status("http_request"),
        ("http".into(), "not-requested".into())
    );
    assert_eq!(status("log"), (serde_json::Value::Null, "allowed".into()));
}

#[test]
fn check_refuses_a_hooks_only_function() {
    let dir = tempfile::tempdir().unwrap();
    let component = wat::parse_str(
        r#"(component
  (import "peckboard:plugin/cards@1.0.0" (instance
    (export "create-card" (func (param "input" string) (result (result string (error string)))))
  ))
)"#,
    )
    .unwrap();
    let manifest =
        peckboard_plugin_manifest::Manifest::from_json(HOOKS_ONLY_CARDS.as_bytes()).unwrap();
    let file = dir.path().join("hooks-only.wasm");
    std::fs::write(
        &file,
        peckboard_plugin_manifest::write_manifest(&component, &manifest).unwrap(),
    )
    .unwrap();
    let (ok, out) = run(bin().arg("check").arg(&file));
    assert!(!ok, "{out}");
    assert!(
        out.contains("import 'peckboard:plugin/cards@1.0.0#create-card' belongs to capability 'cards', which the manifest marks hooks_only"),
        "{out}"
    );
    let (_, out) = run(bin().arg("inspect").arg(&file));
    assert!(out.contains("hooks_only: cards"), "{out}");
}

/// Shared with the runtime's `tests/load.rs`
/// (`check_and_load_agree_on_the_edge_cases`): `check` and the runtime's
/// load accept and refuse the same components, with the same message.
#[test]
fn check_agrees_with_the_runtime_on_the_edge_cases() {
    let wat_dir = fixtures().join("wat");
    let cases: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(wat_dir.join("edge-cases.json")).unwrap())
            .unwrap();
    let manifest = peckboard_plugin_manifest::Manifest::from_json(
        br#"{"id":"edge","name":"edge","version":"0.1.0","hooks":["mcp.tool.invoke"]}"#,
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    for case in cases.as_array().unwrap() {
        let name = case["wat"].as_str().unwrap();
        let component = wat::parse_file(wat_dir.join(name)).unwrap();
        let file = dir.path().join(format!("{name}.wasm"));
        std::fs::write(
            &file,
            peckboard_plugin_manifest::write_manifest(&component, &manifest).unwrap(),
        )
        .unwrap();
        let (ok, out) = run(bin().arg("check").arg(&file));
        assert_eq!(ok, case["accepted"].as_bool().unwrap(), "{name}: {out}");
        if let Some(problem) = case["problem"].as_str() {
            assert!(out.contains(problem), "{name}: {out}");
        }
    }
}

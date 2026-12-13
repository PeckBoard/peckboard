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

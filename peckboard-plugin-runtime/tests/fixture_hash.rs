//! The committed `fixtures/echo.wasm` must match its sources. Rebuild with
//! `fixtures/build-echo.sh`, which also rewrites `fixtures/SOURCE-HASH`.

use sha2::{Digest, Sha256};

const SOURCES: &[&str] = &[
    "fixtures/echo/Cargo.lock",
    "fixtures/echo/Cargo.toml",
    "fixtures/echo/manifest.json",
    "fixtures/echo/src/lib.rs",
    "../peckboard-plugin-sdk/wit/plugin.wit",
];

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn source_hash() -> String {
    let root = env!("CARGO_MANIFEST_DIR");
    let mut h = Sha256::new();
    for rel in SOURCES {
        let text = std::fs::read_to_string(format!("{root}/{rel}"))
            .unwrap_or_else(|e| panic!("{rel}: {e}"));
        // Line endings normalized so a Windows checkout hashes the same.
        let text = text.replace("\r\n", "\n");
        h.update(rel.as_bytes());
        h.update([0]);
        h.update(text.as_bytes());
        h.update([0]);
    }
    hex(&h.finalize())
}

#[test]
fn committed_component_matches_sources() {
    let root = env!("CARGO_MANIFEST_DIR");
    let wasm = std::fs::read(format!("{root}/fixtures/echo.wasm")).expect("fixtures/echo.wasm");
    let component = hex(&Sha256::digest(&wasm));
    let expected = format!(
        "# Written by fixtures/build-echo.sh; checked by tests/fixture_hash.rs.\nsource {}\ncomponent {component}\n",
        source_hash()
    );
    let path = format!("{root}/fixtures/SOURCE-HASH");
    if std::env::var_os("PECK_UPDATE_FIXTURE_HASH").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let committed = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert_eq!(
        committed, expected,
        "fixtures/echo.wasm or its sources changed: run fixtures/build-echo.sh"
    );
}

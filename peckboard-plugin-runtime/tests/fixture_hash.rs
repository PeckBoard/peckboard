//! Each committed fixture component must match its sources:
//! `fixtures/echo.wasm` (rebuild with `fixtures/build-echo.sh`, which
//! rewrites `fixtures/SOURCE-HASH`) and the SDK fixtures
//! `fixtures/sdk-rust.wasm`, `fixtures/sdk-ts.wasm` (StarlingMonkey) and
//! `fixtures/sdk-ts-quickjs.wasm` (QuickJS) (rebuild with
//! `fixtures/build-sdk-fixtures.sh`, which rewrites
//! `fixtures/SDK-SOURCE-HASH`).

use sha2::{Digest, Sha256};

struct Fixture {
    component: &'static str,
    sources: &'static [&'static str],
}

const ECHO: &[Fixture] = &[Fixture {
    component: "fixtures/echo.wasm",
    sources: &[
        "fixtures/echo/Cargo.lock",
        "fixtures/echo/Cargo.toml",
        "fixtures/echo/manifest.json",
        "fixtures/echo/src/lib.rs",
        "../peckboard-plugin-sdk/wit/plugin.wit",
    ],
}];

const SDK: &[Fixture] = &[
    Fixture {
        component: "fixtures/sdk-rust.wasm",
        sources: &[
            "fixtures/sdk-rust/Cargo.lock",
            "fixtures/sdk-rust/Cargo.toml",
            "fixtures/sdk-rust/manifest.json",
            "fixtures/sdk-rust/src/lib.rs",
            "../peckboard-plugin-sdk/rust/Cargo.toml",
            "../peckboard-plugin-sdk/rust/src/lib.rs",
            "../peckboard-plugin-sdk/rust/src/host.rs",
            "../peckboard-plugin-sdk/rust/src/verdict.rs",
            "../peckboard-plugin-sdk/wit/plugin.wit",
        ],
    },
    Fixture {
        component: "fixtures/sdk-ts.wasm",
        sources: TS_SOURCES,
    },
    Fixture {
        component: "fixtures/sdk-ts-quickjs.wasm",
        sources: TS_SOURCES,
    },
];

/// Both TypeScript fixtures are built from the same sources, one per
/// backend of `peck-plugin-build`.
const TS_SOURCES: &[&str] = &[
    "fixtures/sdk-ts/package.json",
    "fixtures/sdk-ts/manifest.json",
    "fixtures/sdk-ts/src/index.ts",
    "../peckboard-plugin-sdk/ts/package.json",
    "../peckboard-plugin-sdk/ts/package-lock.json",
    "../peckboard-plugin-sdk/ts/src/globals.js",
    "../peckboard-plugin-sdk/ts/src/index.js",
    "../peckboard-plugin-sdk/ts/src/console.js",
    "../peckboard-plugin-sdk/ts/src/url.js",
    "../peckboard-plugin-sdk/ts/src/url-search-params.js",
    "../peckboard-plugin-sdk/ts/bin/build.mjs",
    "../peckboard-plugin-sdk/ts/bin/backends.mjs",
    "../peckboard-plugin-sdk/ts/bin/entry.mjs",
    "../peckboard-plugin-sdk/ts/bin/rolldown.config.mjs",
    "../peckboard-plugin-sdk/ts/bin/rolldown.quickjs.config.mjs",
    "../peckboard-plugin-sdk/tool/src/wit.rs",
    "../peckboard-plugin-sdk/wit/plugin.wit",
];

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn source_hash(sources: &[&str]) -> String {
    let root = env!("CARGO_MANIFEST_DIR");
    let mut h = Sha256::new();
    for rel in sources {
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

fn expected(script: &str, fixtures: &[Fixture]) -> String {
    let root = env!("CARGO_MANIFEST_DIR");
    let mut out = format!("# Written by fixtures/{script}; checked by tests/fixture_hash.rs.\n");
    let many = fixtures.len() > 1;
    for f in fixtures {
        let wasm = std::fs::read(format!("{root}/{}", f.component))
            .unwrap_or_else(|e| panic!("{}: {e}", f.component));
        let name = f.component.trim_start_matches("fixtures/");
        let (source, component) = if many {
            (format!("source {name}"), format!("component {name}"))
        } else {
            ("source".to_string(), "component".to_string())
        };
        out.push_str(&format!("{source} {}\n", source_hash(f.sources)));
        out.push_str(&format!("{component} {}\n", hex(&Sha256::digest(&wasm))));
    }
    out
}

fn check(hash_file: &str, script: &str, update_var: &str, fixtures: &[Fixture]) {
    let root = env!("CARGO_MANIFEST_DIR");
    let expected = expected(script, fixtures);
    let path = format!("{root}/fixtures/{hash_file}");
    if std::env::var_os(update_var).is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let committed = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert_eq!(
        committed, expected,
        "a fixture component or its sources changed: run fixtures/{script}"
    );
}

#[test]
fn committed_component_matches_sources() {
    check(
        "SOURCE-HASH",
        "build-echo.sh",
        "PECK_UPDATE_FIXTURE_HASH",
        ECHO,
    );
}

#[test]
fn committed_sdk_components_match_sources() {
    check(
        "SDK-SOURCE-HASH",
        "build-sdk-fixtures.sh",
        "PECK_UPDATE_SDK_FIXTURE_HASH",
        SDK,
    );
}

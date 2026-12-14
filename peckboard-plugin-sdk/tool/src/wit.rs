//! `peck-plugin wit`: the contract world narrowed to a manifest's requested
//! capabilities, or to named functions of them (`--functions`). Guest
//! toolchains that import every function of every interface in their world
//! (the JavaScript ones do) build against this world, so the component
//! imports only what the manifest may call (and, with `--functions`, only
//! what the plugin's code names). Functions of a `hooks_only` capability
//! are never in the world.
//!
//! The world also imports `wasi:random/random` (always linkable, no
//! capability): the TypeScript SDK's QuickJS build reads per-instance
//! randomness from it (`crypto`, `Math.random`), because a build-time
//! snapshot would otherwise replay the same values in every instance.

use peckboard_plugin_manifest::imports::{PACKAGE, PACKAGE_VERSION, interfaces};
use peckboard_plugin_manifest::{Import, Manifest};
use serde::Serialize;

/// Whether a manifest lets a plugin import a contract function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// No capability needed, or the capability is requested.
    Allowed,
    /// The capability is not requested.
    NotRequested,
    /// The capability is requested but marked `hooks_only`.
    HooksOnly,
}

/// Whether `m` lets a plugin import `i`.
pub fn status(m: &Manifest, i: Import) -> Status {
    match i.capability() {
        None => Status::Allowed,
        Some(c) if !m.requests(c) => Status::NotRequested,
        Some(c) if m.is_hooks_only(c) => Status::HooksOnly,
        Some(_) => Status::Allowed,
    }
}

/// The imports a manifest may use: functions with no capability, or whose
/// capability it requests and does not mark `hooks_only`.
pub fn allowed_imports(m: &Manifest) -> Vec<Import> {
    Import::ALL
        .iter()
        .copied()
        .filter(|i| status(m, *i) == Status::Allowed)
        .collect()
}

/// A contract function by name: `interface#function` (`store#store-put`) or
/// the legacy host-function name (`store_put`, `peckboard_store_put`).
pub fn find_function(name: &str) -> Option<Import> {
    if let Some((iface, func)) = name.split_once('#') {
        return Import::find(iface, func);
    }
    let legacy = name.strip_prefix("peckboard_").unwrap_or(name);
    Import::ALL
        .iter()
        .copied()
        .find(|i| i.legacy_name() == legacy)
}

/// The functions named in `names` (comma-separated, see [`find_function`];
/// blanks ignored), in contract order without duplicates. Every name must
/// be a contract function the manifest allows; all problems are reported
/// together.
pub fn named_imports(m: &Manifest, names: &str) -> Result<Vec<Import>, String> {
    let mut out = Vec::new();
    let mut problems = Vec::new();
    for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        let Some(i) = find_function(name) else {
            problems.push(format!(
                "'{name}' is not a host function of {PACKAGE}@{PACKAGE_VERSION}"
            ));
            continue;
        };
        let cap = i.capability().map(|c| c.as_str()).unwrap_or("");
        match status(m, i) {
            Status::Allowed => out.push(i),
            Status::NotRequested => problems.push(format!(
                "host function '{name}' ({i}) needs capability '{cap}', which the manifest does not request"
            )),
            Status::HooksOnly => problems.push(format!(
                "host function '{name}' ({i}) belongs to capability '{cap}', which the manifest marks hooks_only (hook payloads only, no host functions)"
            )),
        }
    }
    if !problems.is_empty() {
        return Err(problems.join("\n"));
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The WASI random interface the narrowed world imports. Its version
/// matches the WASI release the TypeScript engines are built against
/// (componentize-qjs and ComponentizeJS both import `@0.2.12`), so the
/// component keeps one import of it.
pub const WASI_RANDOM_IMPORT: &str = "wasi:random/random@0.2.12";

/// `deps/wasi-random/package.wit` written next to the narrowed world: the
/// WASI 0.2.12 random package, as published.
pub const WASI_RANDOM_PACKAGE: &str = "package wasi:random@0.2.12;

interface insecure-seed {
  insecure-seed: func() -> tuple<u64, u64>;
}

interface insecure {
  get-insecure-random-bytes: func(len: u64) -> list<u8>;
  get-insecure-random-u64: func() -> u64;
}

interface random {
  get-random-bytes: func(len: u64) -> list<u8>;
  get-random-u64: func() -> u64;
}
";

/// Path of [`WASI_RANDOM_PACKAGE`] relative to the output directory.
pub const WASI_RANDOM_PACKAGE_PATH: &str = "deps/wasi-random/package.wit";

/// WIT text of package `peckboard:plugin@1.0.0` with world `plugin`
/// importing only `allowed` (interfaces keep only the allowed functions)
/// plus [`WASI_RANDOM_IMPORT`] (resolved from [`WASI_RANDOM_PACKAGE`]).
pub fn narrowed_wit(allowed: &[Import]) -> String {
    let mut out = String::new();
    out.push_str("// Generated by `peck-plugin wit`: the peckboard:plugin contract narrowed\n");
    out.push_str("// to the functions this plugin may import. Do not edit.\n");
    out.push_str(&format!("package {PACKAGE}@{PACKAGE_VERSION};\n"));
    let mut used = Vec::new();
    for iface in interfaces() {
        let funcs: Vec<&Import> = allowed.iter().filter(|i| i.interface() == iface).collect();
        if funcs.is_empty() {
            continue;
        }
        used.push(iface);
        out.push_str(&format!("\ninterface {iface} {{\n"));
        for f in funcs {
            out.push_str(&format!(
                "  {}: func(input: string) -> result<string, string>;\n",
                f.function()
            ));
        }
        out.push_str("}\n");
    }
    out.push_str("\nworld plugin {\n");
    for iface in used {
        out.push_str(&format!("  import {iface};\n"));
    }
    out.push_str(&format!("  import {WASI_RANDOM_IMPORT};\n"));
    out.push_str("\n  export setup: func() -> result<_, string>;\n");
    out.push_str(
        "  export handle: func(hook: string, payload: string) -> result<string, string>;\n",
    );
    out.push_str("  export shutdown: func();\n}\n");
    out
}

/// One entry of `imports.json`, read by the TypeScript SDK's build script.
#[derive(Debug, Serialize)]
pub struct ImportEntry {
    /// Module specifier, e.g. `peckboard:plugin/store@1.0.0`.
    pub module: String,
    /// WIT interface, e.g. `store`.
    pub interface: &'static str,
    /// WIT function, e.g. `store-put`.
    pub function: &'static str,
    /// JavaScript binding name, e.g. `storePut`.
    pub js: String,
    /// Today's host-function name, e.g. `store_put` (`peckboard_` prefix
    /// accepted by `hostCall`).
    pub legacy: &'static str,
    /// Capability, or `null` when always allowed.
    pub capability: Option<&'static str>,
}

/// kebab-case → lowerCamelCase.
pub fn camel(kebab: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in kebab.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}
/// The `imports.json` table for `allowed`.
pub fn import_table(allowed: &[Import]) -> Vec<ImportEntry> {
    allowed.iter().map(|i| import_entry(*i)).collect()
}

fn import_entry(i: Import) -> ImportEntry {
    ImportEntry {
        module: i.instance_name(),
        interface: i.interface(),
        function: i.function(),
        js: camel(i.function()),
        legacy: i.legacy_name(),
        capability: i.capability().map(|c| c.as_str()),
    }
}

/// One entry of `peck-plugin imports`: a contract function and whether the
/// manifest lets the plugin import it.
#[derive(Debug, Serialize)]
pub struct FunctionEntry {
    #[serde(flatten)]
    pub entry: ImportEntry,
    /// `allowed`, `not-requested` or `hooks-only`.
    pub status: Status,
}

/// Every contract function with its [`Status`] under `m`, in contract order.
pub fn function_table(m: &Manifest) -> Vec<FunctionEntry> {
    Import::ALL
        .iter()
        .map(|i| FunctionEntry {
            entry: import_entry(*i),
            status: status(m, *i),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use peckboard_plugin_manifest::Capability;

    fn manifest(caps: &[&str]) -> Manifest {
        Manifest::from_json(
            serde_json::json!({
                "id": "t", "name": "t", "version": "0.1.0",
                "capabilities": caps, "hooks": ["mcp.tool.invoke"]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn narrows_interfaces_and_functions() {
        let m = manifest(&["files-read", "store"]);
        let allowed = allowed_imports(&m);
        let wit = narrowed_wit(&allowed);
        assert!(wit.contains("interface files {\n  list-project-files"));
        assert!(wit.contains("read-file-base64"));
        assert!(!wit.contains("write-file"), "{wit}");
        assert!(wit.contains("import store;"));
        assert!(wit.contains("import scope;"));
        assert!(wit.contains("import log;"));
        assert!(!wit.contains("import http;"));
        assert!(
            allowed
                .iter()
                .all(|i| i.capability().is_none_or(|c| c != Capability::FilesWrite))
        );
    }

    #[test]
    fn world_imports_linkable_wasi_random() {
        let wit = narrowed_wit(&allowed_imports(&manifest(&[])));
        assert!(
            wit.contains(&format!("  import {WASI_RANDOM_IMPORT};\n")),
            "{wit}"
        );
        assert_eq!(
            peckboard_plugin_manifest::imports::classify_import(WASI_RANDOM_IMPORT),
            Some(peckboard_plugin_manifest::ImportKind::Wasi(
                "wasi:random/random"
            ))
        );
        // The deps package declares the imported interface at that version.
        let (path, version) = WASI_RANDOM_IMPORT.split_once('@').unwrap();
        let (package, iface) = path.split_once('/').unwrap();
        assert!(WASI_RANDOM_PACKAGE.starts_with(&format!("package {package}@{version};")));
        assert!(WASI_RANDOM_PACKAGE.contains(&format!("interface {iface} {{")));
    }

    #[test]
    fn full_manifest_gives_the_whole_contract() {
        let mut m = manifest(&[]);
        m.capabilities = Capability::ALL.iter().copied().collect();
        assert_eq!(allowed_imports(&m).len(), Import::ALL.len());
    }

    #[test]
    fn camel_case() {
        assert_eq!(camel("store-put-if-absent"), "storePutIfAbsent");
        assert_eq!(camel("log"), "log");
        let t = import_table(&[Import::StorePut]);
        assert_eq!(t[0].module, "peckboard:plugin/store@1.0.0");
        assert_eq!(t[0].legacy, "store_put");
    }

    fn hooks_only_cards() -> Manifest {
        Manifest::from_json(
            serde_json::json!({
                "id": "t", "name": "t", "version": "0.1.0",
                "capabilities": ["cards", "store"], "hooks_only": ["cards"],
                "hooks": ["card.step.after"]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    }

    #[test]
    fn named_functions_narrow_per_function() {
        let m = manifest(&["store", "files-read"]);
        let named =
            named_imports(&m, "peckboard_store_put, store#store-get,log,store_put,").unwrap();
        assert_eq!(named, [Import::StorePut, Import::StoreGet, Import::Log]);
        let wit = narrowed_wit(&named);
        assert!(
            wit.contains("interface store {\n  store-put: func"),
            "{wit}"
        );
        assert!(wit.contains("store-get"));
        assert!(!wit.contains("store-list"), "{wit}");
        assert!(!wit.contains("import files;"), "{wit}");
        assert!(!wit.contains("import scope;"), "{wit}");
        assert!(wit.contains("import log;"));
        assert_eq!(named_imports(&m, "").unwrap(), []);
    }

    #[test]
    fn named_functions_refuse_unknown_unrequested_and_hooks_only() {
        let m = hooks_only_cards();
        let e = named_imports(&m, "store_nuke").unwrap_err();
        assert!(e.contains("'store_nuke' is not a host function"), "{e}");
        let e = named_imports(&m, "store#nope").unwrap_err();
        assert!(e.contains("'store#nope' is not a host function"), "{e}");
        let e = named_imports(&m, "http_request").unwrap_err();
        assert!(
            e.contains("'http_request' (http#http-request) needs capability 'http', which the manifest does not request"),
            "{e}"
        );
        let e = named_imports(&m, "store_get,create_card").unwrap_err();
        assert!(
            e.contains("'create_card' (cards#create-card) belongs to capability 'cards', which the manifest marks hooks_only"),
            "{e}"
        );
        assert!(!e.contains("store_get"), "{e}");
    }

    #[test]
    fn hooks_only_capabilities_are_left_out_of_the_world() {
        let m = hooks_only_cards();
        let allowed = allowed_imports(&m);
        assert!(allowed.contains(&Import::StorePut));
        assert!(!allowed.iter().any(|i| i.interface() == "cards"));
        assert!(!narrowed_wit(&allowed).contains("import cards;"));
        let table = function_table(&m);
        assert_eq!(table.len(), Import::ALL.len());
        let status_of = |legacy: &str| {
            table
                .iter()
                .find(|e| e.entry.legacy == legacy)
                .unwrap()
                .status
        };
        assert_eq!(status_of("create_card"), Status::HooksOnly);
        assert_eq!(status_of("http_request"), Status::NotRequested);
        assert_eq!(status_of("store_get"), Status::Allowed);
        assert_eq!(status_of("log"), Status::Allowed);
        let json = serde_json::to_value(&table[0]).unwrap();
        assert_eq!(json["legacy"], "store_put");
        assert_eq!(json["status"], "allowed");
    }
}

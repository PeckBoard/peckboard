//! `cargo run --manifest-path peckboard-plugin-runtime/Cargo.toml --example load -- <component> [--imports]`
//!
//! Instantiate a component against a stub host with every capability its
//! manifest requests granted, call `setup`, print `loaded` and exit 0; or
//! print the error and exit 1. `--imports` also prints the component's
//! effective imports to stderr.

use std::process::ExitCode;
use std::sync::Arc;

use peckboard_plugin_runtime::manifest::Grant;
use peckboard_plugin_runtime::manifest::section::read_manifest;
use peckboard_plugin_runtime::{LoadSpec, LogAudit, PluginHost, StubHost};

async fn run(path: &str, show_imports: bool) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let manifest = read_manifest(&bytes).map_err(|e| e.to_string())?;
    let grant = Grant::full(&manifest);
    let host = PluginHost::new();
    let plugin = host
        .load(LoadSpec {
            bytes,
            manifest: None,
            grant,
            api: Arc::new(StubHost),
            audit: Arc::new(LogAudit),
        })
        .await
        .map_err(|e| e.to_string())?;
    if show_imports {
        for imp in plugin.effective_imports() {
            if imp.functions.is_empty() {
                eprintln!("{}", imp.name);
            } else {
                eprintln!("{}: {}", imp.name, imp.functions.join(", "));
            }
        }
    }
    plugin.warm().await.map_err(|e| e.to_string())?;
    plugin.unload().await;
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let show_imports = args.iter().any(|a| a == "--imports");
    let Some(path) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("usage: load <component.wasm> [--imports]");
        return ExitCode::FAILURE;
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run(path, show_imports)) {
        Ok(()) => {
            println!("loaded");
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("{e}");
            ExitCode::FAILURE
        }
    }
}

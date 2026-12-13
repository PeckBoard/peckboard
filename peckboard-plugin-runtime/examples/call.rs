//! `cargo run --manifest-path peckboard-plugin-runtime/Cargo.toml --example call -- <component> <hook> <payload-json>...`
//!
//! Like the `load` example (stub host, every requested capability granted),
//! then deliver each payload to `hook` in turn on the same plugin and print
//! one line per call: `ok <result>` or `err <error>`. Exits 1 if any call
//! failed. For smoke-testing a component by hand.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use peckboard_plugin_runtime::manifest::Grant;
use peckboard_plugin_runtime::manifest::section::read_manifest;
use peckboard_plugin_runtime::{CallOptions, LoadSpec, LogAudit, PluginHost, StubHost};

async fn run(path: &str, hook: &str, payloads: &[String]) -> Result<bool, String> {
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
    let mut all_ok = true;
    for payload in payloads {
        let opts = CallOptions {
            timeout: Some(Duration::from_secs(30)),
            context: None,
        };
        match plugin.call(hook, payload, opts).await {
            Ok(out) => println!("ok {out}"),
            Err(e) => {
                all_ok = false;
                println!("err {e}");
            }
        }
    }
    plugin.unload().await;
    Ok(all_ok)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: call <component.wasm> <hook> <payload-json>...");
        return ExitCode::FAILURE;
    }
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
    match rt.block_on(run(&args[0], &args[1], &args[2..])) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            println!("{e}");
            ExitCode::FAILURE
        }
    }
}

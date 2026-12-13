//! `cargo run --example embed -- <component.wasm> <manifest.json> <out.wasm>`
//!
//! Validate a manifest and write it into the component's
//! `peckboard-manifest` custom section (replacing any existing one). The
//! `peck-plugin pack` tool supersedes this; it exists so fixtures can be
//! built before the tool.

use std::process::ExitCode;

use peckboard_plugin_manifest::{Manifest, write_manifest};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [component, manifest, out] = args.as_slice() else {
        eprintln!("usage: embed <component.wasm> <manifest.json> <out.wasm>");
        return ExitCode::from(2);
    };
    let run = || -> Result<(), String> {
        let bytes = std::fs::read(component).map_err(|e| format!("{component}: {e}"))?;
        let json = std::fs::read(manifest).map_err(|e| format!("{manifest}: {e}"))?;
        let m = Manifest::from_json(&json).map_err(|e| e.to_string())?;
        let packed = write_manifest(&bytes, &m).map_err(|e| e.to_string())?;
        std::fs::write(out, packed).map_err(|e| format!("{out}: {e}"))
    };
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

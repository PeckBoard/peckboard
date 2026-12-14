//! `peck-plugin`: pack, inspect and statically check Peckboard plugin
//! components. Nothing here runs plugin code; instantiation is checked with
//! the runtime crate's `load` example.

mod check;
mod component;
mod repo;
mod wit;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use peckboard_plugin_manifest::imports::contract_functions;
use peckboard_plugin_manifest::{Manifest, write_manifest};
use sha2::{Digest, Sha256};

#[derive(Parser)]
#[command(
    name = "peck-plugin",
    version,
    about = "Pack, inspect and check Peckboard plugin components"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Write a manifest into a component's `peckboard-manifest` section and
    /// check the result; nothing is written when a check fails.
    Pack {
        /// The component built by the guest toolchain.
        component: PathBuf,
        /// The plugin's `manifest.json`.
        manifest: PathBuf,
        /// Output file.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Print a packed component's manifest, imports, exports, size and SHA-256.
    Inspect {
        file: PathBuf,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Check a packed component statically; exit 1 on any problem.
    Check {
        file: PathBuf,
        /// Also check the plugin repository: no local `path` / `file:`
        /// dependency on the SDK in `Cargo.toml`, `.cargo/config.toml` or
        /// `package.json`.
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Write the contract WIT narrowed to a manifest's capabilities
    /// (`<out>/plugin.wit`, plus the `wasi:random` package it imports under
    /// `<out>/deps/`) and the matching import table (`<out>/imports.json`),
    /// for guest toolchains that import every function in their world.
    /// Functions of `hooks_only` capabilities are left out.
    Wit {
        /// The plugin's `manifest.json`.
        manifest: PathBuf,
        /// Output directory.
        #[arg(short, long)]
        out: PathBuf,
        /// Import only these functions: comma-separated legacy names
        /// (`store_put`, `peckboard_` prefix accepted) or
        /// `interface#function` names. Each must be allowed by the manifest.
        #[arg(long)]
        functions: Option<String>,
    },
    /// Print every contract function as JSON (`module`, `interface`,
    /// `function`, `js`, `legacy`, `capability`) with its `status` under a
    /// manifest: `allowed`, `not-requested` or `hooks-only`.
    Imports {
        /// The plugin's `manifest.json`.
        manifest: PathBuf,
    },
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn print_problems(file: &Path, problems: &[String]) {
    eprintln!("{}: {} problem(s)", file.display(), problems.len());
    for p in problems {
        eprintln!("  - {p}");
    }
}

fn pack(component: &Path, manifest: &Path, out: &Path) -> Result<bool, String> {
    let bytes = read(component)?;
    let json = read(manifest)?;
    let m = Manifest::from_json(&json).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let packed = write_manifest(&bytes, &m).map_err(|e| e.to_string())?;
    let report = check::check_component(&packed);
    if !report.ok() {
        print_problems(component, &report.problems);
        return Ok(false);
    }
    std::fs::write(out, &packed).map_err(|e| format!("{}: {e}", out.display()))?;
    println!(
        "packed {} {} -> {} ({} bytes, sha256 {})",
        m.id,
        m.version,
        out.display(),
        packed.len(),
        sha256_hex(&packed)
    );
    Ok(true)
}

fn inspect(file: &Path, as_json: bool) -> Result<bool, String> {
    let bytes = read(file)?;
    let report = check::check_component(&bytes);
    let imports: Vec<serde_json::Value> = report
        .analysis
        .iter()
        .flat_map(|a| &a.imports)
        .map(|i| serde_json::json!({ "name": i.name, "functions": i.functions }))
        .collect();
    let exports: Vec<&str> = report
        .analysis
        .iter()
        .flat_map(|a| &a.exports)
        .map(|e| e.name.as_str())
        .collect();
    if as_json {
        let v = serde_json::json!({
            "file": file.display().to_string(),
            "size": bytes.len(),
            "sha256": sha256_hex(&bytes),
            "manifest": report.manifest,
            "imports": imports,
            "exports": exports,
            "problems": report.problems,
        });
        println!("{}", serde_json::to_string_pretty(&v).expect("json"));
    } else {
        println!("file:    {}", file.display());
        println!("size:    {} bytes", bytes.len());
        println!("sha256:  {}", sha256_hex(&bytes));
        if let Some(m) = &report.manifest {
            println!("plugin:  {} {} ({})", m.id, m.version, m.name);
            let caps: Vec<&str> = m.capabilities.iter().map(|c| c.as_str()).collect();
            println!("capabilities: {}", caps.join(", "));
            if !m.hooks_only.is_empty() {
                let caps: Vec<&str> = m.hooks_only.iter().map(|c| c.as_str()).collect();
                println!("hooks_only: {}", caps.join(", "));
            }
            println!("hooks:   {}", m.hooks.join(", "));
            println!(
                "limits:  concurrency {}, memory {} MiB, deadline {} s",
                m.concurrency, m.memory_mib, m.deadline_secs
            );
            println!("manifest:");
            println!(
                "{}",
                serde_json::to_string_pretty(m).expect("manifest serializes")
            );
        }
        println!("imports:");
        for i in &imports {
            let funcs: Vec<&str> = i["functions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f.as_str())
                .collect();
            if funcs.is_empty() {
                println!("  {}", i["name"].as_str().unwrap_or(""));
            } else {
                println!(
                    "  {}: {}",
                    i["name"].as_str().unwrap_or(""),
                    funcs.join(", ")
                );
            }
        }
        println!("exports: {}", exports.join(", "));
        if !report.ok() {
            print_problems(file, &report.problems);
        }
    }
    Ok(report.ok())
}

fn check(file: &Path, repo_dir: Option<&Path>) -> Result<bool, String> {
    let bytes = read(file)?;
    let report = check::check_component(&bytes);
    let mut problems = report.problems;
    if let Some(dir) = repo_dir {
        problems.extend(repo::check_repo(dir));
    }
    if problems.is_empty() {
        let m = report.manifest.as_ref().expect("ok report has a manifest");
        println!("ok: {} {} ({})", m.id, m.version, file.display());
        let functions = report
            .analysis
            .as_ref()
            .map(|a| contract_functions(&a.imports))
            .unwrap_or_default();
        let names: Vec<String> = functions.iter().map(|i| i.to_string()).collect();
        println!(
            "imports: {}",
            if names.is_empty() {
                "none".to_string()
            } else {
                names.join(", ")
            }
        );
        Ok(true)
    } else {
        print_problems(file, &problems);
        Ok(false)
    }
}

fn read_manifest_file(manifest: &Path) -> Result<Manifest, String> {
    let json = read(manifest)?;
    Manifest::from_json(&json).map_err(|e| format!("{}: {e}", manifest.display()))
}

fn wit_cmd(manifest: &Path, out: &Path, functions: Option<&str>) -> Result<bool, String> {
    let m = read_manifest_file(manifest)?;
    let allowed = match functions {
        Some(names) => wit::named_imports(&m, names)
            .map_err(|e| format!("{}: {}", manifest.display(), e.replace('\n', "\n  ")))?,
        None => wit::allowed_imports(&m),
    };
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let wit_path = out.join("plugin.wit");
    std::fs::write(&wit_path, wit::narrowed_wit(&allowed))
        .map_err(|e| format!("{}: {e}", wit_path.display()))?;
    let deps_path = out.join(wit::WASI_RANDOM_PACKAGE_PATH);
    if let Some(dir) = deps_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&deps_path, wit::WASI_RANDOM_PACKAGE)
        .map_err(|e| format!("{}: {e}", deps_path.display()))?;
    let table_path = out.join("imports.json");
    let table = serde_json::to_string_pretty(&wit::import_table(&allowed)).expect("json");
    std::fs::write(&table_path, table + "\n")
        .map_err(|e| format!("{}: {e}", table_path.display()))?;
    Ok(true)
}

fn imports_cmd(manifest: &Path) -> Result<bool, String> {
    let m = read_manifest_file(manifest)?;
    let table = serde_json::to_string_pretty(&wit::function_table(&m)).expect("json");
    println!("{table}");
    Ok(true)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.cmd {
        Cmd::Pack {
            component,
            manifest,
            out,
        } => pack(component, manifest, out),
        Cmd::Inspect { file, json } => inspect(file, *json),
        Cmd::Check { file, repo } => check(file, repo.as_deref()),
        Cmd::Wit {
            manifest,
            out,
            functions,
        } => wit_cmd(manifest, out, functions.as_deref()),
        Cmd::Imports { manifest } => imports_cmd(manifest),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("peck-plugin: {e}");
            ExitCode::FAILURE
        }
    }
}

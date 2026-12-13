//! `peck-plugin check --repo <dir>`: a plugin repository must consume the
//! SDK from a published tag, never through a local `path` / `file:`
//! dependency (a local override is for builds only and is never committed).

use std::path::{Path, PathBuf};

/// Crate and npm package names of the SDK.
pub const SDK_NAMES: &[&str] = &["peckboard-plugin-sdk", "peckboard-plugin-manifest"];

const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    "dist",
    ".tooling",
    ".scratch",
];

/// Every problem in the repository's `Cargo.toml`, `.cargo/config*.toml`
/// and `package.json` files.
pub fn check_repo(dir: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    if !dir.is_dir() {
        return vec![format!("{}: not a directory", dir.display())];
    }
    let mut files = Vec::new();
    collect(dir, &mut files);
    files.sort();
    for path in files {
        let rel = slash_path(path.strip_prefix(dir).unwrap_or(&path));
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                problems.push(format!("{rel}: {e}"));
                continue;
            }
        };
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let found = if name == "package.json" {
            check_package_json(&text)
        } else {
            check_cargo_toml(&text)
        };
        match found {
            Ok(list) => problems.extend(list.into_iter().map(|p| format!("{rel}: {p}"))),
            Err(e) => problems.push(format!("{rel}: {e}")),
        }
    }
    problems
}

/// `rel` with `/` between its components on every platform, so a message
/// reads the same in the CI logs of every OS.
fn slash_path(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}
fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            if name == ".cargo" {
                for cfg in ["config.toml", "config"] {
                    let p = path.join(cfg);
                    if p.is_file() {
                        out.push(p);
                    }
                }
            } else if !SKIP_DIRS.contains(&name.as_str()) && !name.starts_with('.') {
                collect(&path, out);
            }
        } else if ft.is_file() && (name == "Cargo.toml" || name == "package.json") {
            out.push(path);
        }
    }
}

fn is_sdk(key: &str, spec: &toml::Value) -> bool {
    let package = spec.get("package").and_then(|p| p.as_str());
    SDK_NAMES.contains(&package.unwrap_or(key))
}

fn local_dep(spec: &toml::Value) -> bool {
    spec.get("path").is_some()
}

/// Problems in one `Cargo.toml` or `.cargo/config.toml`.
pub fn check_cargo_toml(text: &str) -> Result<Vec<String>, String> {
    let doc: toml::Table = text.parse().map_err(|e| format!("not valid TOML: {e}"))?;
    let mut out = Vec::new();
    let mut tables: Vec<(String, &toml::Table)> = Vec::new();
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = doc.get(key).and_then(|v| v.as_table()) {
            tables.push((key.to_string(), t));
        }
    }
    if let Some(t) = doc
        .get("workspace")
        .and_then(|w| w.get("dependencies"))
        .and_then(|v| v.as_table())
    {
        tables.push(("workspace.dependencies".into(), t));
    }
    if let Some(targets) = doc.get("target").and_then(|v| v.as_table()) {
        for (cfg, body) in targets {
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = body.get(key).and_then(|v| v.as_table()) {
                    tables.push((format!("target.{cfg}.{key}"), t));
                }
            }
        }
    }
    if let Some(patches) = doc.get("patch").and_then(|v| v.as_table()) {
        for (source, body) in patches {
            if let Some(t) = body.as_table() {
                tables.push((format!("patch.{source}"), t));
            }
        }
    }
    for (section, table) in tables {
        for (key, spec) in table {
            if is_sdk(key, spec) && local_dep(spec) {
                out.push(format!(
                    "[{section}] '{key}' is a local path dependency; use the SDK git tag"
                ));
            }
        }
    }
    Ok(out)
}

/// Problems in one `package.json`.
pub fn check_package_json(text: &str) -> Result<Vec<String>, String> {
    let doc: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let mut out = Vec::new();
    for section in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
        "overrides",
    ] {
        let Some(deps) = doc.get(section).and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, spec) in deps {
            let Some(spec) = spec.as_str() else { continue };
            let sdk = SDK_NAMES.contains(&name.as_str())
                || spec.contains("peckboard-plugin-sdk") && !spec.starts_with("https://");
            let local = spec.starts_with("file:")
                || spec.starts_with("link:")
                || spec.starts_with("portal:")
                || spec.starts_with('.')
                || spec.starts_with('/')
                || spec.starts_with('\\')
                || spec.starts_with('~')
                || is_drive_path(spec);
            if sdk && local {
                out.push(format!(
                    "{section}.{name} = '{spec}' is a local dependency; use the SDK release tarball URL"
                ));
            }
        }
    }
    Ok(out)
}

/// `C:\x` or `C:/x`: npm treats a Windows absolute path as a local folder.
fn is_drive_path(spec: &str) -> bool {
    let b = spec.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_path_dependency_is_refused() {
        let bad = r#"
            [package]
            name = "p"
            [dependencies]
            peckboard-plugin-sdk = { path = "../../peckboard-plugin-sdk/rust" }
            [target.'cfg(unix)'.dev-dependencies]
            sdk = { package = "peckboard-plugin-sdk", path = "x" }
            [patch."https://github.com/PeckBoard/peckboard"]
            peckboard-plugin-sdk = { path = "/abs" }
        "#;
        let p = check_cargo_toml(bad).unwrap();
        assert_eq!(p.len(), 3, "{p:?}");
        let good = r#"
            [dependencies]
            peckboard-plugin-sdk = { git = "https://github.com/PeckBoard/peckboard", tag = "plugin-sdk-v1.0.0-rc.1" }
            serde = { path = "vendor/serde" }
        "#;
        assert!(check_cargo_toml(good).unwrap().is_empty());
    }

    #[test]
    fn npm_file_dependency_is_refused() {
        let bad = r#"{"dependencies": {"peckboard-plugin-sdk": "file:../sdk/ts"},
                      "devDependencies": {"sdk": "file:/x/peckboard-plugin-sdk/ts"},
                      "optionalDependencies": {"peckboard-plugin-sdk": "C:\\sdk\\ts"},
                      "overrides": {"peckboard-plugin-sdk": "\\\\server\\sdk"}}"#;
        assert_eq!(check_package_json(bad).unwrap().len(), 4);
        assert!(is_drive_path("d:/sdk") && !is_drive_path("1.0.0") && !is_drive_path("c:"));
        let good = r#"{"dependencies": {"peckboard-plugin-sdk":
            "https://github.com/PeckBoard/peckboard/releases/download/plugin-sdk-v1.0.0-rc.1/peckboard-plugin-sdk.tgz",
            "other": "file:../other"}}"#;
        assert!(check_package_json(good).unwrap().is_empty());
    }

    #[test]
    fn walks_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[dependencies]\npeckboard-plugin-sdk = { path = \"../sdk\" }\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/x")).unwrap();
        std::fs::write(
            dir.path().join("node_modules/x/package.json"),
            r#"{"dependencies": {"peckboard-plugin-sdk": "file:../y"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".cargo")).unwrap();
        std::fs::write(
            dir.path().join(".cargo").join("config.toml"),
            "[patch.\"https://github.com/PeckBoard/peckboard\"]\npeckboard-plugin-sdk = { path = \"/x\" }\n",
        )
        .unwrap();
        let nested = dir.path().join("plugin").join("ui");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(
            nested.join("package.json"),
            r#"{"dependencies": {"peckboard-plugin-sdk": "file:../../sdk"}}"#,
        )
        .unwrap();
        let p = check_repo(dir.path());
        assert_eq!(p.len(), 3, "{p:?}");
        // `/` on every platform, whatever the host's separator.
        assert!(p[0].starts_with(".cargo/config.toml: "), "{p:?}");
        assert!(p[1].starts_with("Cargo.toml: "), "{p:?}");
        assert!(p[2].starts_with("plugin/ui/package.json: "), "{p:?}");
    }

    #[test]
    fn relative_paths_print_with_forward_slashes() {
        let joined = Path::new("a").join("b").join("Cargo.toml");
        assert_eq!(slash_path(&joined), "a/b/Cargo.toml");
        let collected: PathBuf = [".cargo", "config.toml"].iter().collect();
        assert_eq!(slash_path(&collected), ".cargo/config.toml");
        assert_eq!(slash_path(Path::new("Cargo.toml")), "Cargo.toml");
        // A Windows path written with `\` is split into components there.
        #[cfg(windows)]
        assert_eq!(
            slash_path(Path::new(r"a\b\package.json")),
            "a/b/package.json"
        );
    }
}

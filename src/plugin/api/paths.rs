//! Granted paths (`read-path`, `write-path`, `list-path`).
//!
//! The capability guard has already resolved the request's `path` (every
//! symlink, `~` expanded, `..` refused) and checked it against the granted
//! prefixes; the input it hands on carries that resolved path. Here the
//! operation uses that path, re-resolved **inside the granted prefix** with
//! [`fs_jail`] (relative to the prefix, canonicalized, re-checked for
//! containment; writes canonicalize the parent and refuse a symlink or
//! non-file as the target), so a symlink planted between the guard's check
//! and the operation cannot redirect it outside the grant.
//!
//! Requests and replies:
//!
//! - `read-path` `{path, encoding?: "utf8"|"base64"}` →
//!   `{path, content | base64, size, truncated}` (1 MiB cap).
//! - `write-path` `{path, content? | content_base64?, append?, create_dirs?}`
//!   → `{ok, path, bytes_written, appended}` (8 MiB cap).
//! - `list-path` `{path, recursive?}` → `{path, entries: [{name, kind,
//!   size}], truncated}`; recursive listings give paths relative to `path`
//!   and list files only. Symlinks are listed as such and never followed.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use peckboard_plugin_runtime::paths::PathGrant;
use serde::Deserialize;

use super::error_json;
use crate::service::fs_jail;

const MAX_WRITE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Read,
    Write,
}

/// The granted prefix that covers `path` for `need` (the longest one) and
/// `path` relative to it.
fn locate(grants: &[PathGrant], path: &Path, need: Need) -> Result<(PathBuf, PathBuf), String> {
    let g = grants
        .iter()
        .filter(|g| match need {
            Need::Read => g.mode.can_read(),
            Need::Write => g.mode.can_write(),
        })
        .filter(|g| path.starts_with(&g.prefix))
        .max_by_key(|g| g.prefix.components().count())
        .ok_or_else(|| format!("path '{}' is outside the granted prefixes", path.display()))?;
    let root = std::fs::canonicalize(&g.prefix)
        .map_err(|e| format!("granted prefix '{}' unavailable: {e}", g.prefix.display()))?;
    let rel = path
        .strip_prefix(&g.prefix)
        .map_err(|_| "path is outside its granted prefix".to_string())?
        .to_path_buf();
    Ok((root, rel))
}

#[derive(Deserialize)]
struct ReadRequest {
    path: String,
    #[serde(default)]
    encoding: Option<String>,
}

/// `read-path`.
pub(crate) fn read_path_impl(grants: &[PathGrant], input: &str) -> String {
    let req: ReadRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let base64 = match req.encoding.as_deref() {
        None | Some("utf8") | Some("utf-8") => false,
        Some("base64") => true,
        Some(other) => return error_json(format!("unknown encoding '{other}'")),
    };
    let (root, rel) = match locate(grants, Path::new(&req.path), Need::Read) {
        Ok(v) => v,
        Err(e) => return error_json(e),
    };
    let file = match fs_jail::resolve_read(&root, &rel) {
        Ok(p) => p,
        Err(e) => return error_json(e),
    };
    let bytes = match std::fs::read(&file) {
        Ok(b) => b,
        Err(e) => return error_json(format!("read failed: {e}")),
    };
    let size = bytes.len();
    let truncated = size > fs_jail::MAX_READ_BYTES;
    let slice = &bytes[..size.min(fs_jail::MAX_READ_BYTES)];
    let mut v = serde_json::json!({
        "path": file.to_string_lossy(),
        "size": size,
        "truncated": truncated,
    });
    if base64 {
        v["base64"] = serde_json::json!(base64::engine::general_purpose::STANDARD.encode(slice));
    } else {
        v["content"] = serde_json::json!(String::from_utf8_lossy(slice));
    }
    v.to_string()
}

#[derive(Deserialize)]
struct WriteRequest {
    path: String,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    content_base64: Option<String>,
    #[serde(default)]
    append: bool,
    #[serde(default)]
    create_dirs: bool,
}

/// `write-path`.
pub(crate) fn write_path_impl(grants: &[PathGrant], input: &str) -> String {
    let req: WriteRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let bytes = match (req.content, req.content_base64) {
        (Some(c), None) => c.into_bytes(),
        (None, Some(b)) => match base64::engine::general_purpose::STANDARD.decode(b.as_bytes()) {
            Ok(b) => b,
            Err(e) => return error_json(format!("content_base64 is not valid base64: {e}")),
        },
        _ => return error_json("exactly one of content and content_base64 is required"),
    };
    if bytes.len() > MAX_WRITE_BYTES {
        return error_json(format!(
            "content exceeds the {MAX_WRITE_BYTES}-byte write limit"
        ));
    }
    let (root, rel) = match locate(grants, Path::new(&req.path), Need::Write) {
        Ok(v) => v,
        Err(e) => return error_json(e),
    };
    let file = match fs_jail::resolve_write(&root, &rel, req.create_dirs) {
        Ok(p) => p,
        Err(e) => return error_json(e),
    };
    let mut open = std::fs::OpenOptions::new();
    open.create(true)
        .write(true)
        .append(req.append)
        .truncate(!req.append);
    // A symlink swapped in at the final component after the check is not
    // followed.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NOFOLLOW);
    let mut f = match open.open(&file) {
        Ok(f) => f,
        Err(e) => return error_json(format!("could not open file for writing: {e}")),
    };
    if let Err(e) = std::io::Write::write_all(&mut f, &bytes) {
        return error_json(format!("write failed: {e}"));
    }
    serde_json::json!({
        "ok": true,
        "path": file.to_string_lossy(),
        "bytes_written": bytes.len(),
        "appended": req.append,
    })
    .to_string()
}

#[derive(Deserialize)]
struct ListRequest {
    path: String,
    #[serde(default)]
    recursive: bool,
}

/// `list-path`.
pub(crate) fn list_path_impl(grants: &[PathGrant], input: &str) -> String {
    let req: ListRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let (root, rel) = match locate(grants, Path::new(&req.path), Need::Read) {
        Ok(v) => v,
        Err(e) => return error_json(e),
    };
    if let Err(e) = fs_jail::check_relative(&rel) {
        return error_json(e);
    }
    let dir = match std::fs::canonicalize(root.join(&rel)) {
        Ok(d) if d.starts_with(&root) => d,
        Ok(_) => return error_json("path escapes its granted prefix"),
        Err(e) => return error_json(format!("directory not found: {e}")),
    };
    if !dir.is_dir() {
        return error_json("not a directory");
    }
    if req.recursive {
        let (files, truncated) = fs_jail::walk_files(&dir, &|_| true);
        let entries: Vec<serde_json::Value> = files
            .into_iter()
            .map(|f| serde_json::json!({ "name": f.path, "kind": "file", "size": f.size }))
            .collect();
        return serde_json::json!({
            "path": dir.to_string_lossy(), "entries": entries, "truncated": truncated,
        })
        .to_string();
    }
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) => return error_json(format!("list failed: {e}")),
    };
    let mut entries = Vec::new();
    let mut truncated = false;
    for e in rd.flatten() {
        if entries.len() >= fs_jail::MAX_FILES {
            truncated = true;
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        let kind = if ft.is_symlink() {
            "symlink"
        } else if ft.is_dir() {
            "dir"
        } else if ft.is_file() {
            "file"
        } else {
            "other"
        };
        let size = if ft.is_file() {
            e.metadata().map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        entries.push(serde_json::json!({
            "name": e.file_name().to_string_lossy(), "kind": kind, "size": size,
        }));
    }
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    serde_json::json!({
        "path": dir.to_string_lossy(), "entries": entries, "truncated": truncated,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use peckboard_plugin_runtime::manifest::{PathMode, PathRequest};
    use peckboard_plugin_runtime::paths::resolve_grants;
    use serde_json::{Value, json};

    fn grants(prefix: &Path, mode: PathMode) -> Vec<PathGrant> {
        resolve_grants(&[PathRequest {
            prefix: prefix.to_string_lossy().into_owned(),
            mode,
        }])
    }

    fn parse(s: String) -> Value {
        serde_json::from_str(&s).unwrap()
    }

    #[test]
    fn read_write_list_inside_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let g = grants(&root, PathMode::ReadWrite);
        let f = root.join("sub/a.txt");
        let w = parse(write_path_impl(
            &g,
            &json!({ "path": f, "content": "hello", "create_dirs": true }).to_string(),
        ));
        assert_eq!(w["ok"], true, "{w}");
        let r = parse(read_path_impl(&g, &json!({ "path": f }).to_string()));
        assert_eq!(r["content"], "hello", "{r}");
        let r = parse(read_path_impl(
            &g,
            &json!({ "path": f, "encoding": "base64" }).to_string(),
        ));
        assert_eq!(r["base64"], "aGVsbG8=");
        let l = parse(list_path_impl(&g, &json!({ "path": root }).to_string()));
        assert_eq!(l["entries"][0]["name"], "sub", "{l}");
        assert_eq!(l["entries"][0]["kind"], "dir");
        let l = parse(list_path_impl(
            &g,
            &json!({ "path": root, "recursive": true }).to_string(),
        ));
        assert_eq!(l["entries"][0]["name"], "sub/a.txt", "{l}");
    }

    #[test]
    fn mode_and_prefix_are_enforced_again_here() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let ro = root.join("ro");
        let outside = root.join("outside");
        std::fs::create_dir_all(&ro).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), "s").unwrap();
        let g = grants(&ro, PathMode::Read);
        let w = parse(write_path_impl(
            &g,
            &json!({ "path": ro.join("x"), "content": "x" }).to_string(),
        ));
        assert!(w["error"].is_string(), "{w}");
        let r = parse(read_path_impl(
            &g,
            &json!({ "path": outside.join("secret") }).to_string(),
        ));
        assert!(r["error"].is_string(), "{r}");
        #[cfg(unix)]
        {
            // A symlink planted after the guard resolved the path.
            std::os::unix::fs::symlink(outside.join("secret"), ro.join("late")).unwrap();
            let r = parse(read_path_impl(
                &g,
                &json!({ "path": ro.join("late") }).to_string(),
            ));
            assert!(r["error"].as_str().unwrap().contains("escapes"), "{r}");
            let rw = grants(&ro, PathMode::ReadWrite);
            let w = parse(write_path_impl(
                &rw,
                &json!({ "path": ro.join("late"), "content": "x" }).to_string(),
            ));
            assert!(w["error"].is_string(), "{w}");
            assert_eq!(
                std::fs::read_to_string(outside.join("secret")).unwrap(),
                "s"
            );
        }
    }
}

//! Files in the caller's folder (`list_project_files`, `read_file`,
//! `read_file_base64`, `write_file`).

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::context::InvocationContext;
use super::error_json;
use crate::db::Db;
use crate::service::fs_jail;

// ── Project file access (gated, scoped to the caller's folder) ────────
//
// A plugin may read only the caller's *folder* directory — the same boundary
// core uses as a session's working dir — resolved from the trusted context,
// never a plugin-supplied id. Containment (relative-only paths, canonicalized
// re-check, lstat walks, depth/size caps) lives in
// [`crate::service::fs_jail`], shared with core's own folder-scoped routes so
// a plugin's view and the app's view of a folder can't drift apart.

#[derive(Deserialize)]
struct ReadFileRequest {
    path: String,
}

/// Resolve the caller's folder root to a real (canonicalized) directory from
/// the trusted context. Canonicalizing here lets the `read_file` containment
/// check compare real paths and defeats symlink escapes.
pub(in crate::plugin) fn caller_folder_root(
    db: &Db,
    inv: &InvocationContext,
) -> Result<PathBuf, String> {
    let Some(folder_id) = inv.folder_id.as_deref() else {
        return Err("caller has no folder scope".to_string());
    };
    let folder = match db.get_folder_blocking(folder_id) {
        Ok(Some(f)) => f,
        Ok(None) => return Err("caller folder not found".to_string()),
        Err(e) => return Err(e.to_string()),
    };
    std::fs::canonicalize(&folder.path).map_err(|e| format!("folder path unavailable: {e}"))
}

/// `peckboard_list_project_files` — list files (relative path + byte size)
/// under the caller's folder, for size-balanced scope partitioning. Paths are
/// relative to the folder root; `truncated` is `true` if the file cap was hit.
pub(crate) fn list_project_files_impl(db: &Db, inv: &InvocationContext) -> String {
    let root = match caller_folder_root(db, inv) {
        Ok(r) => r,
        Err(e) => return error_json(e),
    };
    let (walked, truncated) = fs_jail::walk_files(&root, &|_| true);
    let files: Vec<serde_json::Value> = walked
        .into_iter()
        .map(|f| serde_json::json!({ "path": f.path, "size": f.size }))
        .collect();
    serde_json::json!({ "files": files, "truncated": truncated }).to_string()
}

/// Open `canon` (inside `root`, as [`fs_jail`] resolved it) beneath `root`
/// with the descriptor checks of [`super::paths::open_beneath`] (no
/// symlink swapped in after the check leaves the folder or reaches a
/// `protected` directory) and read it up to [`fs_jail::MAX_READ_BYTES`].
/// Returns the bytes read and the file's size.
fn read_capped(root: &Path, canon: &Path, protected: &[PathBuf]) -> Result<(Vec<u8>, u64), String> {
    let f = super::paths::open_beneath(root, canon, false, false, protected)
        .map_err(|e| format!("read failed: {e}"))?;
    let size = match f.metadata() {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => return Err("not a file".into()),
        Err(e) => return Err(format!("read failed: {e}")),
    };
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(&f, fs_jail::MAX_READ_BYTES as u64 + 1),
        &mut bytes,
    )
    .map_err(|e| format!("read failed: {e}"))?;
    Ok((bytes, size))
}

/// `peckboard_read_file` — read one UTF-8 text file under the caller's folder.
/// The path must be relative and stay within the folder; content is capped at
/// [`fs_jail::MAX_READ_BYTES`] (`truncated` flags a clipped read).
pub(crate) fn read_file_impl(db: &Db, input: &str, inv: &InvocationContext) -> String {
    read_file_in(db, input, inv, &[])
}

/// [`read_file_impl`] for a plugin: the opened file may not lie in a
/// `protected` directory (checked on the descriptor).
pub(in crate::plugin) fn read_file_in(
    db: &Db,
    input: &str,
    inv: &InvocationContext,
    protected: &[PathBuf],
) -> String {
    let req: ReadFileRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let root = match caller_folder_root(db, inv) {
        Ok(r) => r,
        Err(e) => return error_json(e),
    };
    let canon = match fs_jail::resolve_read(&root, Path::new(&req.path)) {
        Ok(p) => p,
        Err(e) => return error_json(e),
    };
    let (bytes, size) = match read_capped(&root, &canon, protected) {
        Ok(v) => v,
        Err(e) => return error_json(e),
    };
    let truncated = bytes.len() > fs_jail::MAX_READ_BYTES;
    let slice = &bytes[..bytes.len().min(fs_jail::MAX_READ_BYTES)];
    // Lossy so a clip at a multi-byte boundary (or a stray non-UTF-8 byte in an
    // otherwise-text file) still returns usable content rather than erroring.
    let content = String::from_utf8_lossy(slice).into_owned();
    serde_json::json!({
        "content": content,
        "truncated": truncated,
        "size": size,
    })
    .to_string()
}

/// `peckboard_read_file_base64` — read one file under the caller's folder and
/// return its **raw bytes** base64-encoded, so binary content (images, etc.)
/// survives intact rather than being mangled by a lossy UTF-8 decode. Same
/// containment (relative, in-folder, symlink-escape-checked, opened beneath
/// the folder) and the same [`fs_jail::MAX_READ_BYTES`] cap (`truncated`
/// flags a clipped read). Only plugins call it (through
/// [`read_file_base64_in`]); this form without protected directories is
/// for tests.
#[cfg(test)]
pub(crate) fn read_file_base64_impl(db: &Db, input: &str, inv: &InvocationContext) -> String {
    read_file_base64_in(db, input, inv, &[])
}

/// `peckboard_read_file_base64` for a plugin: the opened file may not lie
/// in a `protected` directory (checked on the descriptor; see
/// [`read_file_in`]).
pub(in crate::plugin) fn read_file_base64_in(
    db: &Db,
    input: &str,
    inv: &InvocationContext,
    protected: &[PathBuf],
) -> String {
    use base64::Engine as _;
    let req: ReadFileRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    let root = match caller_folder_root(db, inv) {
        Ok(r) => r,
        Err(e) => return error_json(e),
    };
    let canon = match fs_jail::resolve_read(&root, Path::new(&req.path)) {
        Ok(p) => p,
        Err(e) => return error_json(e),
    };
    let (bytes, size) = match read_capped(&root, &canon, protected) {
        Ok(v) => v,
        Err(e) => return error_json(e),
    };
    let truncated = bytes.len() > fs_jail::MAX_READ_BYTES;
    let slice = &bytes[..bytes.len().min(fs_jail::MAX_READ_BYTES)];
    let base64 = base64::engine::general_purpose::STANDARD.encode(slice);
    serde_json::json!({
        "base64": base64,
        "truncated": truncated,
        "size": size,
    })
    .to_string()
}

/// Max bytes a single `peckboard_write_file` may write.
const PLUGIN_FS_MAX_WRITE_BYTES: usize = 8 * 1024 * 1024; // 8 MiB

#[derive(Deserialize)]
struct WriteFileRequest {
    path: String,
    content: String,
    #[serde(default)]
    append: bool,
    #[serde(default)]
    create_dirs: bool,
}

/// `peckboard_write_file` — write (or append to) one UTF-8 text file under the
/// caller's folder. The path must be relative and stay within the folder; the
/// **parent directory** is canonicalized and re-checked for containment so a
/// symlinked intermediate can't redirect the write outside the folder, and
/// the file is then opened beneath the folder root with `O_NOFOLLOW` on the
/// final component ([`super::paths::open_beneath`]). With `create_dirs`,
/// missing in-folder parent directories are created first.
pub(crate) fn write_file_impl(db: &Db, input: &str, inv: &InvocationContext) -> String {
    write_file_in(db, input, inv, &[])
}

/// [`write_file_impl`] for a plugin: the file may not be created or
/// written in a `protected` directory (checked on the descriptors), and a
/// file with more than one hard link is not written through.
pub(in crate::plugin) fn write_file_in(
    db: &Db,
    input: &str,
    inv: &InvocationContext,
    protected: &[PathBuf],
) -> String {
    let req: WriteFileRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid request: {e}")),
    };
    if req.content.len() > PLUGIN_FS_MAX_WRITE_BYTES {
        return error_json(format!(
            "content exceeds the {PLUGIN_FS_MAX_WRITE_BYTES}-byte write limit"
        ));
    }
    let root = match caller_folder_root(db, inv) {
        Ok(r) => r,
        Err(e) => return error_json(e),
    };
    let final_path = match fs_jail::resolve_write(&root, Path::new(&req.path), req.create_dirs) {
        Ok(p) => p,
        Err(e) => return error_json(e),
    };

    let mut file = match super::paths::open_beneath(&root, &final_path, true, req.append, protected)
    {
        Ok(f) => f,
        Err(e) => return error_json(format!("could not open file for writing: {e}")),
    };
    match file.metadata() {
        Ok(m) if !m.is_file() => return error_json("target is not a regular file"),
        // A hard link would carry a plugin's write to the same file
        // elsewhere (the data directory included).
        #[cfg(unix)]
        Ok(m) if !protected.is_empty() && std::os::unix::fs::MetadataExt::nlink(&m) > 1 => {
            return error_json("target has more than one hard link; not writing through it");
        }
        Ok(_) => {}
        Err(e) => return error_json(format!("could not open file for writing: {e}")),
    }
    if !req.append
        && let Err(e) = file.set_len(0)
    {
        return error_json(format!("write failed: {e}"));
    }
    if let Err(e) = std::io::Write::write_all(&mut file, req.content.as_bytes()) {
        return error_json(format!("write failed: {e}"));
    }

    serde_json::json!({
        "ok": true,
        "path": req.path,
        "bytes_written": req.content.len(),
        "appended": req.append,
    })
    .to_string()
}

// ── Peckboard's data directory is never reachable ─────────────────────
//
// A caller's folder, a granted path prefix or a program write root may
// contain the data directory (the database, the plugin grants and the
// compiled-code cache live there). The runtime's guard refuses granted
// paths inside it; these checks are the host side of the same rule, for
// the granted paths and for the files scope (the caller's folder), whose
// paths the guard never sees resolved.

/// The data directory resolved for the protection checks
/// ([`peckboard_plugin_runtime::paths::resolve_protected`]). It is absolute
/// and canonical (boot and `PluginManager::new` make it so); should it
/// still not resolve, the given path is kept (logged), never dropped.
pub(in crate::plugin) fn protected_dirs(data_dir: &Path) -> Vec<PathBuf> {
    peckboard_plugin_runtime::paths::resolve_protected(&[data_dir.to_path_buf()]).unwrap_or_else(
        |e| {
            tracing::error!("plugin data-directory protection: {e}");
            vec![data_dir.to_path_buf()]
        },
    )
}

/// Refuse `path` (resolved symlink-safely) when it is inside `data_dir`.
pub(in crate::plugin) fn refuse_data_dir(data_dir: &Path, path: &Path) -> Result<(), String> {
    let protected = protected_dirs(data_dir);
    match peckboard_plugin_runtime::paths::resolve(path) {
        Ok(resolved) => peckboard_plugin_runtime::paths::refuse_protected(&resolved, &protected),
        // Unresolvable paths are refused by the operation itself.
        Err(_) => Ok(()),
    }
}

/// The `path` of a host-call input, if any.
fn input_path(input: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(input)
        .ok()?
        .get("path")?
        .as_str()
        .map(String::from)
}

/// Refuse a granted-path operation (`read-path`, `write-path`,
/// `list-path`) whose path is inside the data directory.
pub(in crate::plugin) fn granted_path_allowed(data_dir: &Path, input: &str) -> Result<(), String> {
    match input_path(input) {
        Some(p) => refuse_data_dir(data_dir, Path::new(&p)),
        None => Ok(()),
    }
}

/// Refuse a files-scope operation (`read-file`, `read-file-base64`,
/// `write-file`) whose path in the caller's folder is inside the data
/// directory.
pub(in crate::plugin) fn folder_path_allowed(
    db: &Db,
    inv: &InvocationContext,
    input: &str,
    data_dir: &Path,
) -> Result<(), String> {
    let Some(rel) = input_path(input) else {
        return Ok(());
    };
    let root = caller_folder_root(db, inv)?;
    refuse_data_dir(data_dir, &root.join(rel))
}

/// `list-project-files` without the entries inside the data directory
/// (when the caller's folder contains it).
pub(in crate::plugin) fn list_without_data_dir(
    db: &Db,
    inv: &InvocationContext,
    out: String,
    data_dir: &Path,
) -> String {
    let Ok(root) = caller_folder_root(db, inv) else {
        return out;
    };
    let protected = protected_dirs(data_dir);
    if !protected.iter().any(|d| d.starts_with(&root)) {
        return out;
    }
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return out;
    };
    if let Some(files) = v.get_mut("files").and_then(|f| f.as_array_mut()) {
        files.retain(|f| {
            let rel = f.get("path").and_then(|p| p.as_str()).unwrap_or_default();
            !protected.iter().any(|d| root.join(rel).starts_with(d))
        });
    }
    v.to_string()
}

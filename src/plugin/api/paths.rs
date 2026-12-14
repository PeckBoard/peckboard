//! Granted paths (`read-path`, `write-path`, `list-path`).
//!
//! The capability guard has already resolved the request's `path` (every
//! symlink, `~` expanded, `..` refused) and checked it against the granted
//! prefixes; the input it hands on carries that resolved path. Here the
//! operation uses that path, re-resolved **inside the granted prefix** with
//! [`fs_jail`] (relative to the prefix, canonicalized, re-checked for
//! containment; writes canonicalize the parent and refuse a symlink or
//! non-file as the target), and then **opened beneath the prefix** with
//! `openat2(RESOLVE_BENEATH)` on Linux ([`open_beneath`]): a directory or
//! final component swapped for a symlink between the check and the open
//! (for example by a program the plugin runs in the same prefix) cannot
//! redirect it outside the grant. The opened file must be a regular file
//! (a FIFO or device swapped in is refused without blocking: the open is
//! non-blocking), reads stop at the cap instead of loading the whole file,
//! and a write refuses a file with more than one hard link.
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

/// Open `file` (a path inside `root`, as [`fs_jail`] resolved it) without
/// leaving `root`. On Linux the open is `openat2(RESOLVE_BENEATH |
/// RESOLVE_NO_MAGICLINKS)` relative to a descriptor of `root`, so a
/// directory or final component swapped for a symlink after the check
/// cannot point it outside; on other systems (or kernels without
/// `openat2`, before 5.6) the canonical path is opened. Always
/// `O_NOFOLLOW | O_NONBLOCK`: a symlink at the final component is refused
/// and a FIFO swapped in does not block the thread. A write opens without
/// truncating; the caller checks the file first.
#[cfg(unix)]
fn open_beneath(
    root: &Path,
    file: &Path,
    write: bool,
    append: bool,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let mut flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    if write {
        flags |= libc::O_WRONLY | libc::O_CREAT;
        if append {
            flags |= libc::O_APPEND;
        }
    } else {
        flags |= libc::O_RDONLY;
    }
    let to_c = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::other("path contains a NUL byte"))
    };
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        /// `struct open_how` (`linux/openat2.h`).
        #[repr(C)]
        struct OpenHow {
            flags: u64,
            mode: u64,
            resolve: u64,
        }
        const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
        const RESOLVE_BENEATH: u64 = 0x08;
        let rel = file
            .strip_prefix(root)
            .map_err(|_| std::io::Error::other("path escapes its granted prefix"))?;
        let rel = to_c(rel)?;
        let dir = std::fs::File::open(root)?;
        let how = OpenHow {
            flags: flags as u64,
            mode: if write { 0o666 } else { 0 },
            resolve: RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS,
        };
        // SAFETY: valid directory fd, NUL-terminated path and a fully
        // initialised `open_how` of the size passed.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                dir.as_raw_fd(),
                rel.as_ptr(),
                &how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            )
        };
        if fd >= 0 {
            // SAFETY: a fresh fd the syscall returned, owned from here on.
            return Ok(std::fs::File::from(unsafe {
                OwnedFd::from_raw_fd(fd as i32)
            }));
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOSYS) {
            return Err(err);
        }
    }
    let path = to_c(file)?;
    // SAFETY: NUL-terminated path; the mode is read only with O_CREAT.
    let fd = unsafe { libc::open(path.as_ptr(), flags, 0o666 as libc::c_uint) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a fresh fd from open(2).
    Ok(std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

#[cfg(not(unix))]
fn open_beneath(
    _root: &Path,
    file: &Path,
    write: bool,
    append: bool,
) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    if write {
        o.write(true).create(true).append(append);
    } else {
        o.read(true);
    }
    o.open(file)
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
    let f = match open_beneath(&root, &file, false, false) {
        Ok(f) => f,
        Err(e) => return error_json(format!("read failed: {e}")),
    };
    let size = match f.metadata() {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => return error_json("not a file"),
        Err(e) => return error_json(format!("read failed: {e}")),
    };
    // Only up to the cap is read: a huge file must not fill the server's
    // memory.
    let mut bytes = Vec::new();
    if let Err(e) = std::io::Read::read_to_end(
        &mut std::io::Read::take(&f, fs_jail::MAX_READ_BYTES as u64),
        &mut bytes,
    ) {
        return error_json(format!("read failed: {e}"));
    }
    let truncated = size > fs_jail::MAX_READ_BYTES as u64;
    let slice = &bytes[..];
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
    let mut f = match open_beneath(&root, &file, true, req.append) {
        Ok(f) => f,
        Err(e) => return error_json(format!("could not open file for writing: {e}")),
    };
    match f.metadata() {
        Ok(m) if !m.is_file() => return error_json("target is not a regular file"),
        // A hard link would carry the write to the same file elsewhere.
        #[cfg(unix)]
        Ok(m) if std::os::unix::fs::MetadataExt::nlink(&m) > 1 => {
            return error_json("target has more than one hard link; not writing through it");
        }
        Ok(_) => {}
        Err(e) => return error_json(format!("could not open file for writing: {e}")),
    }
    if !req.append
        && let Err(e) = f.set_len(0)
    {
        return error_json(format!("write failed: {e}"));
    }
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

    /// Sandbox review: a file far larger than the cap is read only up to
    /// the cap (it used to be read whole into the server's memory).
    #[test]
    fn a_huge_file_is_read_only_up_to_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let big = root.join("big");
        // Sparse: 1 TiB of zeros without using the disk. Reading it whole
        // cannot fit in memory and would take minutes even where it did, so
        // a generous bound (room for a loaded machine) still tells a capped
        // read from a whole one.
        const SIZE: u64 = 1 << 40;
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(SIZE).unwrap();
        drop(f);
        let g = grants(&root, PathMode::Read);
        let started = std::time::Instant::now();
        let r = parse(read_path_impl(
            &g,
            &json!({ "path": big, "encoding": "base64" }).to_string(),
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(60));
        assert_eq!(r["size"], SIZE, "{r}");
        assert_eq!(r["truncated"], true);
        let b64 = r["base64"].as_str().unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap();
        assert_eq!(decoded.len(), fs_jail::MAX_READ_BYTES);
    }

    /// Sandbox review: the open itself stays beneath the prefix (a
    /// directory swapped for a symlink after the check), never blocks on a
    /// FIFO, and a write does not go through a hard link.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_open_stays_beneath_the_prefix_and_never_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("granted");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), "s").unwrap();

        // What `fs_jail` resolved was `root/sub/secret`; `sub` became a
        // symlink to `outside` before the open.
        std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
        let raced = root.join("sub/secret");
        let e = open_beneath(&root, &raced, false, false).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::EXDEV), "{e}");
        assert!(open_beneath(&root, &raced, true, false).is_err());
        assert_eq!(
            std::fs::read_to_string(outside.join("secret")).unwrap(),
            "s"
        );

        // A FIFO: the read open returns at once (and is not a file); the
        // write open fails at once without a reader.
        let fifo = root.join("fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let f = open_beneath(&root, &fifo, false, false).unwrap();
        assert!(!f.metadata().unwrap().is_file());
        drop(f);
        assert_eq!(
            open_beneath(&root, &fifo, true, false)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ENXIO)
        );

        // A hard link to a file outside the prefix is not written through.
        std::fs::hard_link(outside.join("secret"), root.join("linked")).unwrap();
        let g = grants(&root, PathMode::ReadWrite);
        let w = parse(write_path_impl(
            &g,
            &json!({ "path": root.join("linked"), "content": "pwned" }).to_string(),
        ));
        assert!(
            w["error"].as_str().unwrap_or("").contains("hard link"),
            "{w}"
        );
        assert_eq!(
            std::fs::read_to_string(outside.join("secret")).unwrap(),
            "s"
        );
        // A plain write and append still work.
        let f = root.join("plain");
        for (content, append) in [("one", false), ("two", true), ("3", false)] {
            let w = parse(write_path_impl(
                &g,
                &json!({ "path": f, "content": content, "append": append }).to_string(),
            ));
            assert_eq!(w["ok"], true, "{w}");
        }
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "3");
    }
}

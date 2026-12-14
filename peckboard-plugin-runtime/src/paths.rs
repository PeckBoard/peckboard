//! Symlink-safe resolution of plugin paths against granted prefixes.

use std::io;
use std::path::{Component, Path, PathBuf};

use peckboard_plugin_manifest::{PathMode, PathRequest};

/// A granted prefix, resolved.
#[derive(Clone, Debug)]
pub struct PathGrant {
    /// Resolved (symlink-free) prefix.
    pub prefix: PathBuf,
    /// Access mode.
    pub mode: PathMode,
}

/// The access a path import needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// `read-path`, `list-path`.
    Read,
    /// `write-path`.
    Write,
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Expand a leading `~` to the home directory.
pub fn expand_home(p: &str) -> Option<PathBuf> {
    if p == "~" {
        return home_dir();
    }
    match p.strip_prefix("~/") {
        Some(rest) => home_dir().map(|h| h.join(rest)),
        None => Some(PathBuf::from(p)),
    }
}

/// Resolve every symlink in `path`: the deepest existing ancestor is
/// canonicalized and the components that do not exist yet are appended.
/// Relative paths and `..` components are refused.
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path must be absolute",
        ));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "'..' is not allowed",
        ));
    }
    let mut existing = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match std::fs::canonicalize(&existing) {
            Ok(mut base) => {
                for part in rest.iter().rev() {
                    base.push(part);
                }
                return Ok(base);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // A dangling symlink is "not found" too; refuse it rather
                // than treating it as a missing directory.
                if std::fs::symlink_metadata(&existing).is_ok() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "path contains a dangling symlink",
                    ));
                }
                let name = existing
                    .file_name()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no existing ancestor"))?
                    .to_os_string();
                rest.push(name);
                if !existing.pop() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "no existing ancestor",
                    ));
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// Resolve granted prefixes (unresolvable ones are dropped).
pub fn resolve_grants(paths: &[PathRequest]) -> Vec<PathGrant> {
    paths
        .iter()
        .filter_map(|p| {
            let expanded = expand_home(&p.prefix)?;
            let prefix = resolve(&expanded).ok()?;
            Some(PathGrant {
                prefix,
                mode: p.mode,
            })
        })
        .collect()
}
/// Resolve protected directories ([`crate::PluginHostBuilder::protected_dir`]).
/// A directory that does not exist yet is resolved through its deepest
/// existing ancestor, so it is protected once it is created. A relative
/// directory, or one that cannot be resolved (a dangling symlink, no
/// existing ancestor, an I/O error), is an error: a protected directory is
/// never dropped silently, because the checks compare resolved absolute
/// paths and a dropped entry would protect nothing.
pub fn resolve_protected(dirs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    dirs.iter()
        .map(|d| {
            if !d.is_absolute() {
                return Err(format!(
                    "protected directory '{}' is not an absolute path",
                    d.display()
                ));
            }
            resolve(d).map_err(|e| {
                format!(
                    "protected directory '{}' cannot be resolved: {e}",
                    d.display()
                )
            })
        })
        .collect()
}
/// Refuse a resolved path inside (or equal to) a protected directory
/// (Peckboard's data directory). A granted prefix that contains the data
/// directory is clipped by this check; one inside it reaches nothing.
pub fn refuse_protected(resolved: &Path, protected: &[PathBuf]) -> Result<(), String> {
    match protected.iter().find(|p| resolved.starts_with(p)) {
        Some(p) => Err(format!(
            "path '{}' is inside Peckboard's data directory ({}), which no plugin grant reaches",
            resolved.display(),
            p.display()
        )),
        None => Ok(()),
    }
}

/// Whether a granted prefix contains (or lies inside) a protected
/// directory: the consent screen says such a grant is clipped.
pub fn overlaps_protected(prefix: &str, protected: &[PathBuf]) -> bool {
    let Some(expanded) = expand_home(prefix) else {
        return false;
    };
    let resolved = resolve(&expanded).unwrap_or(expanded);
    protected
        .iter()
        .any(|p| p.starts_with(&resolved) || resolved.starts_with(p))
}

/// Resolve `path` and check it lies under a grant allowing `access`.
/// Returns the resolved path the host operation must use.
pub fn check(path: &str, grants: &[PathGrant], access: Access) -> Result<PathBuf, String> {
    let expanded = expand_home(path).ok_or_else(|| "no home directory".to_string())?;
    let resolved = resolve(&expanded).map_err(|e| format!("path '{path}': {e}"))?;
    let ok = grants.iter().any(|g| {
        resolved.starts_with(&g.prefix)
            && match access {
                Access::Read => g.mode.can_read(),
                Access::Write => g.mode.can_write(),
            }
    });
    if ok {
        Ok(resolved)
    } else {
        Err(format!(
            "path '{path}' (resolved '{}') is outside the granted {} prefixes",
            resolved.display(),
            match access {
                Access::Read => "read",
                Access::Write => "write",
            }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_and_symlink_escape() {
        let dir = tempfile::tempdir().unwrap();
        let allowed = dir.path().join("allowed");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(allowed.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "s").unwrap();
        let grants = resolve_grants(&[PathRequest {
            prefix: allowed.to_string_lossy().into_owned(),
            mode: PathMode::Read,
        }]);
        assert_eq!(grants.len(), 1);

        let inside = allowed.join("sub/new-file.txt");
        check(&inside.to_string_lossy(), &grants, Access::Read).unwrap();
        assert!(check(&inside.to_string_lossy(), &grants, Access::Write).is_err());
        let out = outside.join("secret.txt");
        assert!(check(&out.to_string_lossy(), &grants, Access::Read).is_err());
        let dotdot = format!("{}/../outside/secret.txt", allowed.display());
        assert!(check(&dotdot, &grants, Access::Read).is_err());
        let sibling = format!("{}-evil/x", allowed.display());
        assert!(check(&sibling, &grants, Access::Read).is_err());
        assert!(check("relative/x", &grants, Access::Read).is_err());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, allowed.join("link")).unwrap();
            let via_link = allowed.join("link/secret.txt");
            let err = check(&via_link.to_string_lossy(), &grants, Access::Read).unwrap_err();
            assert!(err.contains("outside the granted"), "{err}");
            std::os::unix::fs::symlink(dir.path().join("nowhere"), allowed.join("dangling"))
                .unwrap();
            let dangling = allowed.join("dangling/x");
            assert!(check(&dangling.to_string_lossy(), &grants, Access::Read).is_err());
        }
    }
    #[test]
    fn the_data_directory_is_never_reachable() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let data = home.join(".peckboard");
        std::fs::create_dir_all(data.join("plugins/cache")).unwrap();
        std::fs::create_dir_all(home.join("notes")).unwrap();
        // The grant covers the whole home, read-write.
        let grants = resolve_grants(&[PathRequest {
            prefix: home.to_string_lossy().into_owned(),
            mode: PathMode::ReadWrite,
        }]);
        let protected = resolve_protected(std::slice::from_ref(&data)).unwrap();
        let ok = check(
            &home.join("notes/a.txt").to_string_lossy(),
            &grants,
            Access::Write,
        )
        .unwrap();
        refuse_protected(&ok, &protected).unwrap();
        for inside in [
            data.clone(),
            data.join("peckboard.db"),
            data.join("plugins/cache/x-y.cwasm"),
            data.join("new/dir/file"),
        ] {
            let r = check(&inside.to_string_lossy(), &grants, Access::Write).unwrap();
            let err = refuse_protected(&r, &protected).unwrap_err();
            assert!(err.contains("data directory"), "{err}");
        }
        #[cfg(unix)]
        {
            // Through a symlink in the granted area: still refused.
            std::os::unix::fs::symlink(&data, home.join("notes/link")).unwrap();
            let via = home.join("notes/link/plugins/cache/x.cwasm");
            let r = check(&via.to_string_lossy(), &grants, Access::Write).unwrap();
            assert!(refuse_protected(&r, &protected).is_err());
        }
        assert!(overlaps_protected(&home.to_string_lossy(), &protected));
        assert!(overlaps_protected(
            &data.join("plugins").to_string_lossy(),
            &protected
        ));
        assert!(!overlaps_protected(
            &home.join("notes").to_string_lossy(),
            &protected
        ));
    }

    /// A13 follow-up, Medium 1: a relative protected directory (a relative
    /// `--data-dir`) used to be dropped, leaving nothing protected. Now it
    /// is an error, and so is one that cannot be resolved.
    #[test]
    fn a_relative_or_unresolvable_protected_dir_is_an_error() {
        let err = resolve_protected(&[PathBuf::from("pb-data")]).unwrap_err();
        assert!(err.contains("not an absolute path"), "{err}");
        // A Unix-style absolute path (on Windows it is not absolute at all).
        #[cfg(unix)]
        {
            let err = resolve_protected(&[PathBuf::from("/srv/../etc")]).unwrap_err();
            assert!(err.contains("cannot be resolved"), "{err}");
        }
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let dangling = dir.path().join("dangling");
            std::os::unix::fs::symlink(dir.path().join("nowhere"), &dangling).unwrap();
            assert!(resolve_protected(&[dangling.join("data")]).is_err());
        }
        // A missing but absolute directory is fine (protected once created).
        let dir = tempfile::tempdir().unwrap();
        let later = dir.path().join("later/data");
        let p = resolve_protected(std::slice::from_ref(&later)).unwrap();
        assert_eq!(p.len(), 1);
        assert!(p[0].is_absolute() && p[0].ends_with("later/data"));
    }
}

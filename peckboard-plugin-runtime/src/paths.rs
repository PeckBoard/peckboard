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
}

//! Projects and folders (`list_projects`, `list_folders`, folder resolution).

use super::error_json;
use crate::db::Db;

/// `peckboard_list_projects` — list every project (read).
pub(crate) fn list_projects_impl(db: &Db) -> String {
    match db.list_projects_blocking() {
        Ok(projects) => serde_json::json!({ "projects": projects }).to_string(),
        Err(e) => error_json(e),
    }
}

/// Folder metadata for pickers (id, name, path). Ungated like
/// `list_projects_impl` — folder rows carry no secrets and every loaded
/// plugin is already trusted to run in-process.
pub(crate) fn list_folders_impl(db: &Db) -> String {
    match db.list_folders_blocking() {
        Ok(folders) => {
            let folders: Vec<serde_json::Value> = folders
                .into_iter()
                .map(|f| serde_json::json!({ "id": f.id, "name": f.name, "path": f.path }))
                .collect();
            serde_json::json!({ "folders": folders }).to_string()
        }
        Err(e) => error_json(e),
    }
}

/// Expand a leading `~` / `~/` in a plugin-supplied folder path. Pure (the
/// caller resolves `home` from HOME/USERPROFILE) so it is testable without
/// touching the process environment. Anything not `~`-prefixed must already
/// be absolute — a relative path would silently resolve against the server
/// process cwd.
pub(in crate::plugin) fn expand_home_path(
    path: &str,
    home: Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    if path == "~" || path.starts_with("~/") {
        let Some(home) = home else {
            return Err("folder_path starts with '~' but no home directory is resolvable".into());
        };
        let rest = path.trim_start_matches('~').trim_start_matches('/');
        return Ok(if rest.is_empty() {
            home
        } else {
            home.join(rest)
        });
    }
    let p = std::path::PathBuf::from(path);
    if !p.is_absolute() {
        return Err(format!(
            "folder_path must be absolute or start with '~/': {path}"
        ));
    }
    Ok(p)
}

fn resolve_home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
}

/// Find-or-register the folder row for `folder_path`: the server-side twin
/// of the core UI's install-folder flow (`startInstallSession`). Applies the
/// same unsafe-path refusal as `POST /api/folders`, creates the directory
/// when `create_dir` (else a missing directory is an error), and reuses any
/// folder already registered at the exact expanded path.
pub(crate) fn folder_id_for_path(
    db: &Db,
    raw: &str,
    name: Option<&str>,
    create_dir: bool,
) -> Result<String, String> {
    let path = expand_home_path(raw, resolve_home())?;
    // An in-memory DB (tests) has no data dir; the system-path refusals
    // still apply via a placeholder no real path can live under.
    let data_dir = db
        .data_dir()
        .unwrap_or_else(|| std::path::Path::new("/nonexistent-peckboard-data-dir"));
    crate::routes::folders::reject_unsafe_path(&path, data_dir)?;
    if create_dir {
        std::fs::create_dir_all(&path).map_err(|e| {
            format!(
                "failed to create the folder directory {}: {e}",
                path.display()
            )
        })?;
    } else if !path.is_dir() {
        return Err(format!(
            "path does not exist: {}. Set create_if_missing: true to create it.",
            path.display()
        ));
    }
    let path_str = path.to_string_lossy().to_string();
    if let Some(existing) = db
        .find_folder_by_path_blocking(&path_str)
        .map_err(|e| e.to_string())?
    {
        return Ok(existing.id);
    }
    let fallback = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Sessions")
        .to_string();
    let name = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or(fallback);
    let folder = db
        .create_folder_blocking(crate::db::models::NewFolder {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            path: path_str,
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .map_err(|e| e.to_string())?;
    Ok(folder.id)
}

//! Provider host calls shared by the native and WASM hooks.

use serde_json::{Value, json};

macro_rules! host_calls {
    ($($name:ident => $host_name:ident),+ $(,)?) => {
        #[cfg(target_arch = "wasm32")]
        mod ffi {
            use extism_pdk::*;

            #[host_fn]
            extern "ExtismHost" {
                $(pub fn $host_name(input: String) -> String;)+
            }
        }

        $(
            #[allow(dead_code)]
            pub fn $name(input: &Value) -> Result<Value, String> {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    peck_plugin_native_host::call_json(stringify!($host_name), input)
                }
                #[cfg(target_arch = "wasm32")]
                {
                    let output = unsafe { ffi::$host_name(input.to_string()) }
                        .map_err(|error| error.to_string())?;
                    let output: Value = serde_json::from_str(&output)
                        .map_err(|error| format!("host returned invalid JSON: {error}"))?;
                    if let Some(error) = output["error"].as_str() {
                        return Err(error.to_owned());
                    }
                    Ok(output)
                }
            }
        )+
    };
}

host_calls! {
    emit => peckboard_emit_provider_event,
    should_stop => peckboard_provider_should_stop,
    spawn => peckboard_provider_spawn,
    read_line => peckboard_provider_read_line,
    write_stdin => peckboard_provider_write_stdin,
    kill => peckboard_provider_kill,
    mcp_config => peckboard_provider_get_mcp_config,
    setting => peckboard_get_plugin_setting,
    store_get => peckboard_store_get,
    store_put => peckboard_store_put,
    register_provider => peckboard_register_provider,
}
// Permission prompts are available only through the native Antigravity host.
pub fn permission_call(method: &str, input: &Value) -> Result<Value, String> {
    #[cfg(not(target_arch = "wasm32"))]
    return peck_plugin_native_host::call_json(method, input);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (method, input);
        Err("interactive approval unavailable".to_owned())
    }
}
pub fn cli_path() -> String {
    setting(&json!({"key": "cli_path"}))
        .ok()
        .and_then(|reply| reply["value"].as_str().map(str::trim).map(str::to_owned))
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| "agy".into())
}

pub fn cli_executable(cli: &str) -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::path::Path;

        let configured = Path::new(cli);
        let candidate = if configured.components().count() > 1 || configured.is_absolute() {
            Some(configured.to_owned())
        } else if cli == "agy" || (cfg!(windows) && cli == "agy.exe") {
            let base_var = if cfg!(windows) {
                "LOCALAPPDATA"
            } else {
                "HOME"
            };
            installed_executable(
                cfg!(windows),
                std::env::var_os("PATH").as_deref(),
                std::env::var_os(base_var).as_deref(),
            )
        } else {
            None
        };
        if let Some(path) = candidate {
            // The probe enters a temporary cwd and a turn enters the project cwd.
            let absolute = std::path::absolute(&path).unwrap_or(path);
            return absolute.to_str().unwrap_or(cli).to_owned();
        }
    }
    cli.to_owned()
}

#[cfg(not(target_arch = "wasm32"))]
fn installed_executable(
    windows: bool,
    path: Option<&std::ffi::OsStr>,
    base: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    let (name, relative_install) = if windows {
        ("agy.exe", "agy/bin/agy.exe")
    } else {
        ("agy", ".local/bin/agy")
    };
    let is_executable = |candidate: &std::path::PathBuf| {
        let Ok(metadata) = candidate.metadata() else {
            return false;
        };
        #[cfg(unix)]
        if !windows {
            use std::os::unix::fs::PermissionsExt;
            return metadata.is_file() && metadata.permissions().mode() & 0o111 != 0;
        }
        metadata.is_file()
    };
    path.into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(name))
        .find(is_executable)
        .or_else(|| {
            let candidate = std::path::Path::new(base?).join(relative_install);
            is_executable(&candidate).then_some(candidate)
        })
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::installed_executable;

    #[test]
    fn windows_prefers_path_then_falls_back_to_the_local_app_data_install() {
        let root = tempfile::tempdir().unwrap();
        let app_data = root.path().join("Local AppData");
        let install = app_data.join("agy/bin/agy.exe");
        std::fs::create_dir_all(install.parent().unwrap()).unwrap();
        std::fs::write(&install, []).unwrap();

        let path_dir = root.path().join("path bin");
        std::fs::create_dir(&path_dir).unwrap();
        let path = std::env::join_paths([&path_dir]).unwrap();
        let resolve = || installed_executable(true, Some(&path), Some(app_data.as_os_str()));
        assert_eq!(resolve(), Some(install));

        let path_exe = path_dir.join("agy.exe");
        std::fs::write(&path_exe, []).unwrap();
        assert_eq!(resolve(), Some(path_exe));
    }
}

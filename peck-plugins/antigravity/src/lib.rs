//! First-party provider for Google's Antigravity ACP server.

mod events;
mod host;
mod models;
#[cfg(not(target_arch = "wasm32"))]
mod probe;
mod protocol;
mod turn;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

use serde_json::{Value, json};

const ID: &str = "antigravity";
const DISPLAY_NAME: &str = "Google Antigravity";
const DEFAULT_MODEL: &str = "auto";

/// Maximum UTF-8 bytes of serialized, escaped details shown for an ACP approval.
pub const PERMISSION_DETAILS_LIMIT: usize = 8_192;

pub fn registration() -> Value {
    json!({
        "id": ID,
        "display_name": DISPLAY_NAME,
        "models": [models::default_model()],
        "effort_levels": [
            {"id": "low", "label": "Low"},
            {"id": "medium", "label": "Medium"},
            {"id": "high", "label": "High"},
            {"id": "extra", "label": "Extra"},
            {"id": "max", "label": "Max"}
        ],
        "capabilities": {
            "supports_thinking": true,
            "supports_images_in": true,
            "supports_resume": true,
            "interrupt_kind": "hard_kill"
        }
    })
}

pub fn manifest_json() -> String {
    json!({
        "description": env!("CARGO_PKG_DESCRIPTION"),
        "version": env!("CARGO_PKG_VERSION"),
        "repository": env!("CARGO_PKG_REPOSITORY"),
        "hooks": ["provider.register", "provider.send", "provider.models"],
        "permissions": ["register_provider", "data_store"],
        "settings": [{
            "key": "cli_path",
            "title": "CLI Path",
            "description": "Path to the agy binary. Leave blank to find agy on PATH.",
            "type": "string",
            "placeholder": "agy",
            "default": "agy"
        }]
    })
    .to_string()
}

pub fn send_turn(payload: &Value) -> Result<(), String> {
    turn::run(payload)
}

/// The native host supplies the sandboxed command for the ACP discovery child.
#[cfg(not(target_arch = "wasm32"))]
pub fn refresh_models(
    command: impl FnOnce(&str, &std::path::Path) -> std::process::Command,
) -> Option<Value> {
    let models = models::catalog(|cli| probe::session(cli, command));
    Some(Value::Array(models))
}

/// Standalone model hooks run in fresh processes. Ask the package host for
/// the raw ACP session so catalog settings and the stored fallback stay fresh.
#[cfg(all(not(target_arch = "wasm32"), feature = "provider-executable"))]
pub fn refresh_packaged_models(
    command: impl FnOnce(&str, &std::path::Path) -> std::process::Command,
) -> Option<Value> {
    let models = models::catalog(|cli| {
        let executable = host::cli_executable(cli);
        let key = json!({"executable": executable});
        if let Ok(mut cached) = peck_plugin_native_host::call_json(
            "peckboard_provider_antigravity_probe_cache_get",
            &key,
        ) && let Some(session) = cached.get_mut("session")
        {
            return session.is_object().then(|| session.take());
        }

        let session = probe::session(&executable, command);
        let _ = peck_plugin_native_host::call_json(
            "peckboard_provider_antigravity_probe_cache_put",
            &json!({"executable": executable, "session": session}),
        );
        session
    });
    Some(Value::Array(models))
}
#[cfg(target_arch = "wasm32")]
mod entry {
    use super::*;
    use extism_pdk::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct HookCall {
        hook: String,
        #[serde(default)]
        payload: Value,
    }

    #[plugin_fn]
    pub fn manifest() -> FnResult<String> {
        Ok(manifest_json())
    }

    #[plugin_fn]
    pub fn init(_config: String) -> FnResult<String> {
        Ok(json!({"ok": true}).to_string())
    }

    #[plugin_fn]
    pub fn shutdown() -> FnResult<String> {
        Ok(json!({"ok": true}).to_string())
    }

    #[plugin_fn]
    pub fn handle(input: String) -> FnResult<String> {
        let call: HookCall = serde_json::from_str(&input)?;
        let result = match call.hook.as_str() {
            "provider.register" => host::register_provider(&registration()),
            "provider.models" => Ok(json!({"models": models::catalog(|_| None)})),
            "provider.send" => send_turn(&call.payload).map(|()| json!({"ok": true})),
            _ => return Ok(json!({"verdict": "skip"}).to_string()),
        };
        Ok(match result {
            Ok(payload) => json!({"verdict": "allow", "payload": payload}),
            Err(reason) => json!({"verdict": "cancel", "reason": reason}),
        }
        .to_string())
    }
}

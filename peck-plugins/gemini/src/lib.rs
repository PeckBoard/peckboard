//! Peckboard Gemini CLI provider plugin (WASM / native crate hooks).

#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code, unused_imports))]

mod argv;
mod catalog_cache;
mod discovery;
mod event;
mod host;
mod manifest;
mod mcp;
mod models;
mod parser;
mod send;
mod settings;

use serde::Deserialize;

#[cfg(target_arch = "wasm32")]
mod entry {
    use super::*;
    use extism_pdk::*;

    #[plugin_fn]
    pub fn manifest() -> FnResult<String> {
        Ok(crate::manifest::manifest_json())
    }

    #[plugin_fn]
    pub fn init(_config: String) -> FnResult<String> {
        Ok(serde_json::json!({ "ok": true }).to_string())
    }

    #[plugin_fn]
    pub fn shutdown() -> FnResult<String> {
        Ok(serde_json::json!({ "ok": true }).to_string())
    }

    #[plugin_fn]
    pub fn handle(input: String) -> FnResult<String> {
        let call: HookCall = serde_json::from_str(&input)?;
        Ok(dispatch_hook(&call.hook, call.payload))
    }
}

#[derive(Debug, Deserialize)]
struct HookCall {
    hook: String,
    #[serde(default)]
    payload: serde_json::Value,
}

fn dispatch_hook(hook: &str, payload: serde_json::Value) -> String {
    match hook {
        "provider.register" => handle_register(),
        "provider.send" => handle_send(payload),
        "provider.models" => handle_models(),
        "provider.interrupt" => skip(),
        _ => skip(),
    }
}

pub fn registration() -> serde_json::Value {
    serde_json::json!({
        "id": models::PROVIDER_ID,
        "display_name": models::DISPLAY_NAME,
        "models": models::seed_models(),
        "effort_levels": [],
        "capabilities": {
            "supports_thinking": false,
            "supports_images_in": false,
            "supports_usage": true,
            "supports_resume": true,
            "interrupt_kind": "hard_kill",
            "supports_mid_stream_injection": false,
            "answer_transport": "new_turn",
        },
    })
}

fn handle_register() -> String {
    match host::call_host(host::HostFn::RegisterProvider, &registration()) {
        Ok(_) => allow(serde_json::json!({ "ok": true })),
        Err(error) => cancel(&error),
    }
}

fn handle_send(payload: serde_json::Value) -> String {
    match send::run(&payload) {
        Ok(()) => allow(serde_json::json!({ "ok": true })),
        Err(error) => cancel(&error),
    }
}

fn discover_models(cli: &str) -> Option<Vec<serde_json::Value>> {
    discovery::probe_cli_models(cli)
}

fn model_catalog() -> Vec<serde_json::Value> {
    let seed = models::seed_models()
        .as_array()
        .cloned()
        .unwrap_or_default();
    let discovery_on = settings::bool("discover_models", true);
    let base = if discovery_on {
        let discovered = discover_models(&settings::cli_path("gemini"));
        catalog_cache::resolve_base(discovered, seed).0
    } else {
        seed
    };
    settings::merge_catalog(
        base,
        settings::str_list("additional_models"),
        models::model_json,
    )
}

fn handle_models() -> String {
    allow(serde_json::json!({ "models": model_catalog() }))
}

fn allow(value: serde_json::Value) -> String {
    serde_json::json!({ "verdict": "allow", "payload": value }).to_string()
}

fn cancel(reason: &str) -> String {
    serde_json::json!({ "verdict": "cancel", "reason": reason }).to_string()
}

fn skip() -> String {
    serde_json::json!({ "verdict": "skip" }).to_string()
}

pub fn send_turn(payload: &serde_json::Value) -> Result<(), String> {
    send::run(payload)
}

pub fn refresh_models() -> Option<serde_json::Value> {
    Some(serde_json::Value::Array(model_catalog()))
}

pub fn manifest_json() -> String {
    manifest::manifest_json()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_declares_resume_usage_and_hard_interrupt() {
        let registration = registration();
        assert_eq!(registration["id"], "gemini");
        assert_eq!(registration["capabilities"]["supports_resume"], true);
        assert_eq!(registration["capabilities"]["supports_usage"], true);
        assert_eq!(registration["capabilities"]["interrupt_kind"], "hard_kill");
        assert_eq!(
            registration["capabilities"]["supports_mid_stream_injection"],
            false
        );
    }

    #[test]
    fn unknown_hooks_are_tolerated() {
        let result: serde_json::Value =
            serde_json::from_str(&dispatch_hook("provider.future", serde_json::Value::Null))
                .unwrap();
        assert_eq!(result["verdict"], "skip");
    }
}

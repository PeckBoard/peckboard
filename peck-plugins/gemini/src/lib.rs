//! Peckboard Gemini CLI provider: a native crate bundled into Peckboard and
//! built as the `peckboard-provider-gemini` executable.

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
}

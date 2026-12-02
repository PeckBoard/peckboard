//! Plugin manifest: identity, hooks, permissions, and settings.

pub fn manifest_json() -> String {
    serde_json::json!({
        "description": env!("CARGO_PKG_DESCRIPTION"),
        "version": env!("CARGO_PKG_VERSION"),
        "repository": env!("CARGO_PKG_REPOSITORY"),
        "hooks": [
            "provider.register",
            "provider.send",
            "provider.models",
            "provider.interrupt",
        ],
        "permissions": [
            "register_provider",
            "data_store",
        ],
        "settings": [
            {
                "key": "cli_path",
                "title": "CLI Path",
                "description": "Path to the gemini binary. Leave as gemini to resolve it on PATH, or give an absolute path.",
                "type": "string",
                "default": "gemini",
                "placeholder": "gemini"
            },
            {
                "key": "discover_models",
                "title": "Auto-Discover Models",
                "description": "Ask Gemini CLI which models are available for the current login. Failed probes use the last successful catalog, then stable built-in aliases.",
                "type": "boolean",
                "default": true
            },
            {
                "key": "additional_models",
                "title": "Additional Models",
                "description": "Extra Gemini CLI model IDs to add to the picker.",
                "type": "string_list",
                "item_placeholder": "gemini-3.1-pro-preview"
            }
        ],
    })
    .to_string()
}

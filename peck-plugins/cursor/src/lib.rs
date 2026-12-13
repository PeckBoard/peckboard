//! Peckboard Cursor CLI provider: a native crate bundled into Peckboard and
//! built as the `peckboard-provider-cursor` executable.

// Shared provider scaffolding (host-fn table, settings and event helpers) is
// kept uniform across provider crates; not every crate uses every item.
#![allow(dead_code)]

mod argv;
mod catalog_cache;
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
        // cursor-agent's argv carries no effort flag, so advertising levels
        // would render a dead menu in the UI.
        "effort_levels": [],
        "capabilities": {
            "supports_thinking": true,
            // Images go through cursor-agent's `--image` flag, which is
            // hidden from `--help`. Other attachments get a transcript notice.
            "supports_images_in": true,
            "supports_usage": true,
            "supports_resume": true,
            "interrupt_kind": "hard_kill",
            "supports_mid_stream_injection": false,
            "answer_transport": "new_turn",
        },
    })
}

fn handle_models() -> String {
    let cli = settings::cli_path("cursor-agent");
    let extra = settings::str_list("additional_models");
    let discovery_on = settings::bool("discover_models", true);
    let mut discovered = Vec::new();
    if discovery_on
        && let Some(out) = settings::probe(&cli, &["models"])
        && let Some(ids) = parser::parse_cli_models(&out)
    {
        discovered = ids;
    }
    // Discovery supersedes the static seed (the live `cursor-agent models`
    // list is the truth); probe failure prefers last-good, then the seed.
    let seed = models::seed_models()
        .as_array()
        .cloned()
        .unwrap_or_default();
    let base = if discovery_on {
        let discovered_models = if discovered.is_empty() {
            None
        } else {
            Some(discovered.iter().map(|id| models::model_json(id)).collect())
        };
        catalog_cache::resolve_base(discovered_models, seed).0
    } else {
        seed
    };
    let models = settings::merge_catalog(
        serde_json::Value::Array(base),
        extra,
        &settings::accounts(),
        |id| models::model_json(id),
    );
    allow(serde_json::json!({ "models": models }))
}

fn allow(value: serde_json::Value) -> String {
    serde_json::json!({ "verdict": "allow", "payload": value }).to_string()
}

pub fn send_turn(payload: &serde_json::Value) -> Result<(), String> {
    send::run(payload)
}

pub fn refresh_models() -> Option<serde_json::Value> {
    let out = handle_models();
    let v: serde_json::Value = serde_json::from_str(&out).ok()?;
    if v.get("verdict").and_then(|x| x.as_str()) != Some("allow") {
        return None;
    }
    v.get("payload")?.get("models").cloned()
}

/// Cursor's provider-specific default base-prompt text (`ask_user` instead of
/// the built-in question tool). The host shows it ahead of the shared
/// working-style rules, and the send path omits it when the user overrides the
/// base prompt (`base_prompt_overridden` in the send payload).
pub fn base_prompt() -> &'static str {
    argv::ASK_USER_PROMPT
}

pub fn manifest_json() -> String {
    manifest::manifest_json()
}

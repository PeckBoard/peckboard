//! Peckboard Kimi Code CLI provider: a native crate bundled into Peckboard
//! and built as the `peckboard-provider-kimi` executable.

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
        "effort_levels": [
            { "id": "low", "label": "Low" },
            { "id": "medium", "label": "Medium" },
            { "id": "high", "label": "High" },
            { "id": "xhigh", "label": "Extra high" },
            { "id": "max", "label": "Max" },
        ],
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

fn handle_models() -> String {
    let cli = settings::resolve_kimi_fallback(settings::cli_path("kimi"));
    let extra = settings::str_list("additional_models");
    // Seed first (the config-default pseudo-model stays a working
    // selection), then the discovered aliases with their CLI-reported
    // display names and capabilities. Probe failure prefers last-good
    // discovered aliases before giving up on extras.
    let mut base: Vec<serde_json::Value> = models::seed_models()
        .as_array()
        .cloned()
        .unwrap_or_default();
    let discovery_on = settings::bool("discover_models", true);
    let mut discovered_models: Option<Vec<serde_json::Value>> = None;
    if discovery_on
        && let Some(out) = settings::probe(&cli, &["provider", "list", "--json"])
        && let Some(discovered) = parser::parse_cli_models(&out)
    {
        discovered_models = Some(
            discovered
                .into_iter()
                .map(|m| models::cli_model_json(&m.id, m.display_name.as_deref(), &m.capabilities))
                .collect(),
        );
    }
    if discovery_on {
        let (extras, _source) = catalog_cache::resolve_base(discovered_models, Vec::new());
        for m in extras {
            let id = m.get("id").and_then(|v| v.as_str());
            if base
                .iter()
                .any(|b| b.get("id").and_then(|v| v.as_str()) == id)
            {
                continue;
            }
            base.push(m);
        }
    }
    let models = settings::merge_catalog(
        serde_json::Value::Array(base),
        Vec::new(),
        extra,
        &settings::accounts(),
        |id| models::cli_model_json(id, None, &["code".to_string()]),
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

pub fn manifest_json() -> String {
    manifest::manifest_json()
}

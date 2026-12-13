//! Peckboard Grok CLI provider: a native crate bundled into Peckboard and
//! built as the `peckboard-provider-grok` executable.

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
            "supports_thinking": true,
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
    let cli = settings::cli_path("grok");
    let extra = settings::str_list("additional_models");
    let discovery_on = settings::bool("discover_models", true);
    let mut discovered = Vec::new();
    if discovery_on && let Some(out) = settings::probe(&cli, &["models"]) {
        // Unauthenticated `grok models` only lists the free default and is
        // not an auth-scoped catalog — treat it as a failed probe so we
        // don't replace / cache the seed with a truncated list.
        let unauth = out
            .to_ascii_lowercase()
            .contains("you are not authenticated");
        if !unauth && let Some(cat) = parser::parse_cli_models(&out) {
            discovered = cat.models;
        }
    }
    // Live discovery is auth-scoped and REPLACES the static seed as the
    // base, then seed ids missing from that list are merged back in so
    // newly pinned flagships stay selectable when the CLI is behind.
    // Failed / skipped discovery prefers last-good (also topped up), then
    // the compile-time seed.
    let seed = models::seed_models()
        .as_array()
        .cloned()
        .unwrap_or_default();
    let base = if discovery_on {
        let discovered_models = if discovered.is_empty() {
            None
        } else {
            Some(
                discovered
                    .iter()
                    .enumerate()
                    .map(|(i, id)| models::model_json(id, i as i64))
                    .collect(),
            )
        };
        let (base, _source) = catalog_cache::resolve_base(discovered_models, seed);
        // Top up live and last-good catalogs with any seed ids they lack so
        // newly pinned flagships stay selectable when the CLI is behind.
        models::merge_always_offered(base)
    } else {
        seed
    };
    let models = settings::merge_catalog(
        serde_json::Value::Array(base),
        Vec::new(),
        extra,
        &settings::accounts(),
        |id| models::model_json(id, 99),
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

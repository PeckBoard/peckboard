//! Peckboard mock AI provider: a native crate bundled into Peckboard and
//! built as the `peckboard-provider-mock` executable.
//!
//! Registers the mock catalog, then drives one turn per `send_turn` call
//! through the scripted scenarios in `send` (a sync port of
//! `src/provider/mock/mod.rs::run_scenario`). `refresh_models` returns `None`
//! so core serves the registered catalog; interrupts use the cooperative
//! stop flag.

mod host;
mod manifest;
mod models;
mod send;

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
        "pricing": {
            "echo": { "input_usd_per_mtok": 0.1, "output_usd_per_mtok": 0.5 },
            "happy-path": { "input_usd_per_mtok": 1.0, "output_usd_per_mtok": 5.0 },
        },
        "capabilities": {
            "supports_thinking": true,
            "supports_images_in": true,
            "supports_usage": true,
            "supports_resume": true,
            "interrupt_kind": "hard_kill",
            "supports_mid_stream_injection": false,
            "answer_transport": "stdin",
        },
    })
}

pub fn send_turn(payload: &serde_json::Value) -> Result<(), String> {
    send::run_scenario(payload)
}

pub fn refresh_models() -> Option<serde_json::Value> {
    None
}

pub fn manifest_json() -> String {
    manifest::manifest_json()
}

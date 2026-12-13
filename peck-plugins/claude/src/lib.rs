//! Peckboard Claude CLI provider: a native crate bundled into Peckboard and
//! built as the `peckboard-provider-claude` executable.

// Shared provider scaffolding (host-fn table, settings and event helpers) is
// kept uniform across provider crates; not every crate uses every item.
#![allow(dead_code)]

mod argv;
mod background;
mod catalog_cache;
mod discovery;
mod event;
mod host;
mod manifest;
mod models;
mod parser;
mod sandbox;
mod send;
mod settings;
mod todo;
mod usage;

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
        // Published Anthropic rates (USD per Mtok); backs core's
        // `model_price` so cheapest-model auto-pick (pre-hatcher) works.
        "pricing": models::pricing(),
        "supports_mid_stream_injection": true,
        "capabilities": {
            "supports_thinking": true,
            "supports_images_in": true,
            "supports_usage": true,
            "supports_resume": true,
            "interrupt_kind": "soft",
            "supports_mid_stream_injection": true,
            // Mid-turn user messages (ask_user answers included) must go
            // through `queue_injection` → `take_message`, where the send
            // loop wraps them in a stream-json user envelope. `stdin`
            // would make core write RAW text into the CLI's stream-json
            // stdin — unparseable, message lost.
            "answer_transport": "new_turn",
        },
    })
}

/// Kill-switch for CLI model discovery. Set `PECKBOARD_CLAUDE_MODEL_DISCOVERY`
/// to `0`/`false`/`off` to always serve the static seed — the e2e harness
/// uses this to keep model labels deterministic on machines that have a real
/// `claude` binary installed.
fn env_discovery_enabled() -> bool {
    !matches!(
        std::env::var("PECKBOARD_CLAUDE_MODEL_DISCOVERY").as_deref(),
        Ok("0") | Ok("false") | Ok("off")
    )
}

fn handle_models() -> String {
    let cli = settings::cli_path("claude");
    let extra = settings::str_list("additional_models");
    // The CLI-probed catalog (host credentials) replaces the static seed,
    // topped up with the pinned ids the CLI only covers as family aliases;
    // any probe failure prefers the last-good cache, then the seed alone.
    let seed = models::seed_models()
        .as_array()
        .cloned()
        .unwrap_or_default();
    let discovery_on = settings::bool("discover_models", true) && env_discovery_enabled();
    let mut base = if discovery_on {
        let discovered = discovery::probe_cli_models(&cli).map(discovery::merge_always_offered);
        let had_live = discovered.as_ref().is_some_and(|m| !m.is_empty());
        let (mut base, _source) = catalog_cache::resolve_base(discovered, seed);
        // Last-good may predate a newly pinned seed id — top up again so
        // pins stay selectable even when serving a cached catalog.
        if !had_live {
            base = discovery::merge_always_offered(base);
        }
        base
    } else {
        seed
    };
    discovery::push_bedrock_env_models(&mut base);
    let models = settings::merge_catalog(
        serde_json::Value::Array(base),
        Vec::new(),
        extra,
        &settings::accounts(),
        |id| id.to_string(),
    );
    allow(serde_json::json!({ "models": models }))
}

fn allow(value: serde_json::Value) -> String {
    serde_json::json!({ "verdict": "allow", "payload": value }).to_string()
}

pub fn send_turn(payload: &serde_json::Value) -> Result<(), String> {
    send::run(payload)
}

/// Claude's provider-specific default base-prompt text (`ask_user` usage,
/// directory rules). The host prepends it to the shared working-style rules
/// to show the full default, and omits both when the user overrides the
/// base prompt (`base_prompt_overridden` in the send payload).
pub fn base_prompt() -> &'static str {
    argv::PECKBOARD_SYSTEM_PROMPT
}
/// The CLI's in-band stop frame: it settles the CURRENT turn with a real
/// `result` (usage included) instead of dying mid-stream. The native host
/// writes this to the child's stdin on interrupt and only hard-kills if
/// the CLI ignores it past the grace window.
pub fn interrupt_frame() -> String {
    concat!(
        r#"{"type":"control_request","request_id":"pb-interrupt-host","request":{"subtype":"interrupt"}}"#,
        "\n"
    )
    .to_string()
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

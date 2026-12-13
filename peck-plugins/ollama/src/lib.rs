//! Peckboard Ollama provider: a native crate bundled into Peckboard and built
//! as the `peckboard-provider-ollama` executable.

// Shared provider scaffolding (host-fn table, settings and event helpers) is
// kept uniform across provider crates; not every crate uses every item.
#![allow(dead_code)]

mod catalog_cache;
mod event;
mod host;
mod manifest;
mod models;
mod send;
mod settings;

use serde_json::{Value, json};

use crate::host::HostFn;

pub fn registration() -> serde_json::Value {
    serde_json::json!({
        "id": models::PROVIDER_ID,
        "display_name": models::DISPLAY_NAME,
        "models": models::seed_models(),
        "pricing": models::seed_pricing(),
        "capabilities": {
            "supports_thinking": true,
            "supports_images_in": true,
            "supports_usage": true,
            "supports_resume": true,
            "interrupt_kind": "cooperative",
            "supports_mid_stream_injection": false,
            "answer_transport": "new_turn",
        },
    })
}

fn handle_models() -> String {
    let extra = settings::str_list("additional_models");
    let discovery_on = settings::bool("discover_models", true);
    let mut discovered = Vec::new();
    if discovery_on {
        let mut targets: Vec<(Option<String>, String)> = vec![(None, settings::base_url())];
        for (name, url) in settings::servers() {
            targets.push((Some(name), url));
        }
        for (alias, url) in targets {
            if let Some(ids) = fetch_server_models(&url) {
                for id in ids {
                    discovered.push(match &alias {
                        Some(name) => format!("{id}@{name}"),
                        None => id,
                    });
                }
            }
        }
    }
    // Live server tags are the truth; on a dead daemon prefer the last-good
    // discovered list before the compile-time suggestions.
    let discovered_ids: Vec<String> = if discovery_on {
        let discovered_models = if discovered.is_empty() {
            None
        } else {
            Some(
                discovered
                    .iter()
                    .map(|id| {
                        json!({
                            "id": id,
                            "display_name": format!("{id} (Ollama)"),
                            "capabilities": ["code"],
                            "tier": 0,
                        })
                    })
                    .collect(),
            )
        };
        catalog_cache::resolve_base(discovered_models, Vec::new())
            .0
            .iter()
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
            .collect()
    } else {
        Vec::new()
    };
    let models = settings::merge_catalog(models::seed_models(), discovered_ids, extra, &[], |id| {
        format!("{id} (Ollama)")
    });
    allow(serde_json::json!({ "models": models }))
}

fn fetch_server_models(base: &str) -> Option<Vec<String>> {
    let resp = host::call_host(
        HostFn::HttpRequest,
        &json!({
            "url": format!("{base}/v1/models"),
            "method": "GET",
            "headers": settings::http_headers(),
            "timeout_secs": 15,
        }),
    )
    .ok()?;
    let status = resp.get("status").and_then(|v| v.as_u64()).unwrap_or(0);
    if !(200..300).contains(&status) {
        return None;
    }
    let body = resp.get("body").and_then(|v| v.as_str())?;
    let parsed: Value = serde_json::from_str(body).ok()?;
    let data = parsed.get("data")?.as_array()?;
    Some(
        data.iter()
            .filter_map(|m| {
                m.get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .collect(),
    )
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

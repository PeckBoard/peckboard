//! Authenticated Gemini CLI model discovery through ACP.
//!
//! Gemini CLI's `models list` command deliberately falls back to a static
//! catalog when credential refresh fails. That makes it useful for humans but
//! not authoritative for an account-scoped picker. ACP `session/new` first
//! validates the configured login, then returns `models.availableModels`.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{models, settings};

const INITIALIZE_REQUEST_ID: &str = "peckboard-model-discovery-init";
const SESSION_REQUEST_ID: &str = "peckboard-model-discovery-session";
const MODEL_DISCOVERY_TIMEOUT_MS: u64 = 20_000;
const DISCOVERY_MCP_SENTINEL: &str = "__peckboard_model_discovery__";

const DISCOVERY_ARGS: &[&str] = &[
    "--acp",
    "--extensions",
    "none",
    "--allowed-mcp-server-names",
    DISCOVERY_MCP_SENTINEL,
];

pub fn probe_cli_models(cli: &str) -> Option<Vec<Value>> {
    let workspace = discovery_workspace()?;
    let cwd = workspace.to_str()?;
    let stdin = discovery_requests(cwd);
    let stdout = settings::probe_stdout(
        cli,
        DISCOVERY_ARGS,
        Some(&stdin),
        Some(cwd),
        MODEL_DISCOVERY_TIMEOUT_MS,
    )?;

    stdout
        .lines()
        .find_map(|line| parse_session_models(line, SESSION_REQUEST_ID))
}

#[cfg(not(target_arch = "wasm32"))]
fn discovery_workspace() -> Option<PathBuf> {
    let root = std::env::temp_dir();
    let isolated = root.join("peckboard-gemini-model-discovery");
    if std::fs::create_dir_all(&isolated).is_ok() {
        Some(isolated)
    } else {
        Some(root)
    }
}

#[cfg(target_arch = "wasm32")]
fn discovery_workspace() -> Option<PathBuf> {
    // `std::env::temp_dir()` panics on wasm32-unknown-unknown. First-party
    // providers run natively; a WASM-loaded copy must fail closed into the
    // existing last-good/seed fallback instead of trapping the plugin.
    None
}

fn discovery_requests(cwd: &str) -> String {
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": INITIALIZE_REQUEST_ID,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
        },
    });
    let session = json!({
        "jsonrpc": "2.0",
        "id": SESSION_REQUEST_ID,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": [],
        },
    });
    format!("{initialize}\n{session}\n")
}

pub fn parse_session_models(line: &str, request_id: &str) -> Option<Vec<Value>> {
    let frame: Value = serde_json::from_str(line.trim()).ok()?;
    if frame.get("id")?.as_str()? != request_id || frame.get("error").is_some() {
        return None;
    }

    let result = frame.get("result")?;
    let session_id = result.get("sessionId")?.as_str()?.trim();
    if session_id.is_empty() {
        return None;
    }

    let entries = result.get("models")?.get("availableModels")?.as_array()?;
    let mut models = Vec::new();
    let mut seen = Vec::<String>::new();
    for entry in entries {
        let Some(model) = cli_model(entry, models.len() as i64) else {
            continue;
        };
        let Some(id) = model.get("id").and_then(Value::as_str) else {
            continue;
        };
        if seen.iter().any(|known| known == id) {
            continue;
        }
        seen.push(id.to_string());
        models.push(model);
    }

    (!models.is_empty()).then_some(models)
}

fn cli_model(entry: &Value, tier: i64) -> Option<Value> {
    let id = entry
        .get("modelId")
        .or_else(|| entry.get("value"))
        .or_else(|| entry.get("id"))
        .and_then(Value::as_str)?
        .trim();
    if id.is_empty() {
        return None;
    }

    let name = entry
        .get("name")
        .or_else(|| entry.get("title"))
        .or_else(|| entry.get("displayName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(id);

    Some(models::model_json_with_name(id, name, tier))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_uses_one_shot_acp_session_without_a_prompt() {
        assert_eq!(
            DISCOVERY_ARGS,
            [
                "--acp",
                "--extensions",
                "none",
                "--allowed-mcp-server-names",
                "__peckboard_model_discovery__",
            ]
        );

        let frames: Vec<Value> = discovery_requests("/tmp/peckboard-gemini-model-discovery")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["method"], "initialize");
        assert_eq!(frames[1]["method"], "session/new");
        assert_eq!(
            frames[1]["params"]["cwd"],
            "/tmp/peckboard-gemini-model-discovery"
        );
        assert_eq!(frames[1]["params"]["mcpServers"], json!([]));
        assert!(
            frames
                .iter()
                .all(|frame| frame["method"] != "session/prompt")
        );
    }

    #[test]
    fn parses_authenticated_session_catalog() {
        let models = parse_session_models(
            r#"{"jsonrpc":"2.0","id":"peckboard-model-discovery-session","result":{"sessionId":"s1","models":{"availableModels":[{"modelId":"auto","name":"Auto","description":"Choose automatically"},{"modelId":"gemini-3.1-pro-preview","name":"Gemini 3.1 Pro"}],"currentModelId":"auto"}}}"#,
            SESSION_REQUEST_ID,
        )
        .unwrap();

        assert_eq!(models[0]["id"], "auto");
        assert_eq!(models[0]["display_name"], "Auto");
        assert_eq!(models[1]["id"], "gemini-3.1-pro-preview");
        assert_eq!(models[1]["display_name"], "Gemini 3.1 Pro");
    }

    #[test]
    fn rejects_errors_other_responses_and_empty_catalogs() {
        assert!(
            parse_session_models(
                r#"{"jsonrpc":"2.0","id":"peckboard-model-discovery-session","result":{"models":{"availableModels":[{"modelId":"auto"}]}}}"#,
                SESSION_REQUEST_ID,
            )
            .is_none()
        );
        assert!(
            parse_session_models(
                r#"{"jsonrpc":"2.0","id":"peckboard-model-discovery-session","error":{"code":-32000,"message":"Authentication required"}}"#,
                SESSION_REQUEST_ID,
            )
            .is_none()
        );
        assert!(
            parse_session_models(
                r#"{"jsonrpc":"2.0","id":"different","result":{"models":{"availableModels":[{"modelId":"auto"}]}}}"#,
                SESSION_REQUEST_ID,
            )
            .is_none()
        );
        assert!(
            parse_session_models(
                r#"{"jsonrpc":"2.0","id":"peckboard-model-discovery-session","result":{"models":{"availableModels":[]}}}"#,
                SESSION_REQUEST_ID,
            )
            .is_none()
        );
    }
}

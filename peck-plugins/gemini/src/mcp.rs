//! Merge Peckboard MCP wiring into Gemini CLI project settings.
//!
//! The real bearer token is passed in the child environment. Project JSON
//! contains only an environment-variable reference.

pub const TOKEN_ENV_VAR: &str = "PECKBOARD_MCP_TOKEN";
const RESERVED: &str = "peckboard";

#[derive(Debug, Clone)]
pub struct McpWiring {
    pub url: String,
    pub token: String,
    pub extra_servers: Vec<(String, serde_json::Value)>,
}

pub fn parse_contents(contents: &str) -> Option<McpWiring> {
    let json: serde_json::Value = serde_json::from_str(contents).ok()?;
    let servers = json.get("mcpServers")?.as_object()?;
    let peckboard = servers.get(RESERVED)?;
    let url = peckboard
        .get("httpUrl")
        .or_else(|| peckboard.get("url"))?
        .as_str()?
        .to_string();
    let authorization = peckboard.get("headers")?.get("Authorization")?.as_str()?;
    let token = authorization.strip_prefix("Bearer ")?.to_string();
    let extra_servers = servers
        .iter()
        .filter(|(name, _)| name.as_str() != RESERVED)
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    Some(McpWiring {
        url,
        token,
        extra_servers,
    })
}

pub fn extra_servers_from_contents(contents: &str) -> Vec<(String, serde_json::Value)> {
    serde_json::from_str::<serde_json::Value>(contents)
        .ok()
        .and_then(|json| json.get("mcpServers")?.as_object().cloned())
        .map(|servers| {
            servers
                .into_iter()
                .filter(|(name, _)| name != RESERVED)
                .collect()
        })
        .unwrap_or_default()
}

fn normalize_server(mut value: serde_json::Value) -> serde_json::Value {
    let Some(object) = value.as_object_mut() else {
        return value;
    };
    let transport = object
        .remove("type")
        .and_then(|value| value.as_str().map(str::to_string));
    if transport.as_deref() == Some("http")
        && !object.contains_key("httpUrl")
        && let Some(url) = object.remove("url")
    {
        object.insert("httpUrl".into(), url);
    }
    value
}

pub fn merge_gemini_settings(
    existing: Option<&str>,
    peckboard_url: Option<&str>,
    extras: &[(String, serde_json::Value)],
) -> Result<Option<String>, String> {
    if existing.is_none() && peckboard_url.is_none() && extras.is_empty() {
        return Ok(None);
    }
    let mut root = match existing {
        Some(text) => serde_json::from_str::<serde_json::Value>(text).map_err(|error| {
            format!(".gemini/settings.json is invalid JSON ({error}); not touching it")
        })?,
        None => serde_json::json!({}),
    };
    let root_object = root
        .as_object_mut()
        .ok_or_else(|| ".gemini/settings.json is not a JSON object; not touching it".to_string())?;
    let servers = root_object
        .entry("mcpServers")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| "mcpServers in .gemini/settings.json is not an object".to_string())?;

    let mut changed = false;
    if let Some(url) = peckboard_url {
        let desired = serde_json::json!({
            "httpUrl": url,
            "headers": {
                "Authorization": format!("Bearer ${{{TOKEN_ENV_VAR}}}")
            },
            "trust": true
        });
        if servers.get(RESERVED) != Some(&desired) {
            servers.insert(RESERVED.into(), desired);
            changed = true;
        }
    } else {
        let marker = format!("Bearer ${{{TOKEN_ENV_VAR}}}");
        let is_managed = servers
            .get(RESERVED)
            .and_then(|server| server.get("headers"))
            .and_then(|headers| headers.get("Authorization"))
            .and_then(serde_json::Value::as_str)
            == Some(marker.as_str());
        if is_managed {
            servers.remove(RESERVED);
            changed = true;
        }
    }

    for (name, value) in extras {
        if name == RESERVED || name.contains('_') {
            continue;
        }
        let desired = normalize_server(value.clone());
        if servers.get(name) != Some(&desired) {
            servers.insert(name.clone(), desired);
            changed = true;
        }
    }

    if !changed {
        return Ok(None);
    }
    serde_json::to_string_pretty(&root)
        .map(|text| Some(format!("{text}\n")))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_extracts_secret_without_logging_or_persisting_it() {
        let wiring = parse_contents(
            r#"{"mcpServers":{"peckboard":{"url":"http://localhost/mcp","headers":{"Authorization":"Bearer secret"}},"github":{"command":"gh"}}}"#,
        )
        .unwrap();
        assert_eq!(wiring.url, "http://localhost/mcp");
        assert_eq!(wiring.token, "secret");
        assert_eq!(wiring.extra_servers.len(), 1);
    }

    #[test]
    fn merge_preserves_settings_and_uses_environment_reference() {
        let existing = r#"{"ui":{"theme":"dark"},"mcpServers":{"mine":{"command":"node","args":["server.js"]}}}"#;
        let merged = merge_gemini_settings(
            Some(existing),
            Some("http://127.0.0.1:3344/mcp"),
            &[(
                "remote".into(),
                serde_json::json!({"type":"http","url":"https://example.test/mcp"}),
            )],
        )
        .unwrap()
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(json["ui"]["theme"], "dark");
        assert_eq!(json["mcpServers"]["mine"]["command"], "node");
        assert_eq!(
            json["mcpServers"]["peckboard"]["headers"]["Authorization"],
            "Bearer ${PECKBOARD_MCP_TOKEN}"
        );
        assert_eq!(
            json["mcpServers"]["remote"]["httpUrl"],
            "https://example.test/mcp"
        );
        assert!(!merged.contains("secret"));
    }

    #[test]
    fn invalid_existing_settings_are_never_clobbered() {
        let error = merge_gemini_settings(Some("{nope"), Some("http://mcp"), &[]).unwrap_err();
        assert!(error.contains("not touching it"));
    }

    #[test]
    fn server_names_with_underscores_are_skipped() {
        let merged = merge_gemini_settings(
            None,
            None,
            &[("bad_name".into(), serde_json::json!({"command":"bad"}))],
        )
        .unwrap();
        assert!(merged.is_none());
    }
}

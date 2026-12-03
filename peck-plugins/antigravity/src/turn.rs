use std::time::Duration;

use serde_json::{Value, json};

use crate::protocol::{Client, Failure, SETUP_TIMEOUT, initialization};
use crate::{DEFAULT_MODEL, ID, host, models};

pub fn run(payload: &Value) -> Result<(), String> {
    let session_id = payload["session_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or("provider.send payload missing session_id")?;
    let config = &payload["spawn_config"];
    let cwd = config["working_dir"]
        .as_str()
        .filter(|path| !path.is_empty())
        .ok_or("spawn_config.working_dir is empty")?;
    let cli = host::cli_path();
    let transport = json!({"session_id": session_id});
    let spawn = host::spawn(&json!({
        "session_id": session_id,
        "command": host::cli_executable(&cli),
        "args": ["acp", "--process-per-session"],
        "cwd": cwd,
        "env": config["env"].as_object().cloned().unwrap_or_default()
    }));
    let bypass_permissions =
        cfg!(not(target_arch = "wasm32")) && config["permission_mode"] == "bypass";
    let mut client = Client::new(session_id, bypass_permissions);
    let result = match spawn {
        Ok(_) => {
            let result = run_session(&mut client, session_id, &cli, cwd, payload);
            let _ = host::kill(&transport);
            result
        }
        Err(error) => {
            let stopped = host::should_stop(&transport).is_ok_and(|reply| reply["stop"] == true);
            Err(if stopped {
                Failure::interrupted()
            } else {
                Failure::new("spawn_failed", error)
            })
        }
    };
    match result {
        Ok(stop_reason) => client.emit(json!({
            "kind": "completed",
            "conversation_id": client.acp_id,
            "result_meta": {"stopReason": stop_reason}
        })),
        Err(failure) => client.emit(json!({
            "kind": "crashed",
            "reason": failure.reason,
            "error_kind": failure.kind,
            "exit_code": failure.exit_code,
            "stderr": failure.stderr
        })),
    }
}

fn run_session(
    client: &mut Client<'_>,
    session_id: &str,
    cli: &str,
    cwd: &str,
    payload: &Value,
) -> Result<String, Failure> {
    let initialize = client.call("initialize", initialization(), Some(SETUP_TIMEOUT))?;
    if initialize["protocolVersion"] != 1 {
        return Err(Failure::new(
            "unknown",
            "Antigravity returned an unsupported ACP version",
        ));
    }
    let capabilities = &initialize["agentCapabilities"];
    let session_capabilities = &capabilities["sessionCapabilities"];
    let previous = payload["conversation_id"]
        .as_str()
        .filter(|id| !id.is_empty());
    let init_method = match previous {
        None => "session/new",
        Some(_) if session_capabilities["resume"].is_object() => "session/resume",
        Some(_) if capabilities["loadSession"] == true => "session/load",
        Some(_) => {
            return Err(Failure::new(
                "resume_failed",
                "Antigravity cannot resume this ACP session",
            ));
        }
    };
    let system = payload["system_prompt"].as_str().unwrap_or_default();
    let structured_system = session_capabilities["systemPrompt"].is_object();
    let mut params = json!({"cwd": cwd, "mcpServers": mcp_servers(session_id, capabilities)?});
    if let Some(id) = previous {
        params["sessionId"] = json!(id);
    }
    if structured_system && !system.trim().is_empty() {
        params["systemPrompt"] =
            json!({"mode": "append", "content": [{"type": "text", "text": system}]});
    }
    // History emitted by session/load is already persisted in Peckboard.
    let setup = client.call(init_method, params, Some(SETUP_TIMEOUT))?;
    let acp_id = previous
        .or_else(|| setup["sessionId"].as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Failure::new("unknown", "Antigravity returned no ACP session ID"))?
        .to_owned();
    client.acp_id = Some(acp_id.clone());
    let result = prompt(
        client,
        &acp_id,
        cli,
        setup,
        capabilities,
        payload,
        structured_system,
    );
    if session_capabilities["close"].is_object() {
        let _ = client.call(
            "session/close",
            json!({"sessionId": acp_id}),
            Some(Duration::from_secs(2)),
        );
    }
    result
}

fn prompt(
    client: &mut Client<'_>,
    acp_id: &str,
    cli: &str,
    setup: Value,
    capabilities: &Value,
    payload: &Value,
    structured_system: bool,
) -> Result<String, Failure> {
    models::remember(cli, &setup);
    let config = &payload["spawn_config"];
    let requested_model = config["model"]
        .as_str()
        .and_then(|model| model.strip_prefix("antigravity:"))
        .filter(|model| !model.is_empty())
        .unwrap_or(DEFAULT_MODEL);

    let selected = match models::model_selection(&setup, acp_id, requested_model)? {
        Some((method, params)) => client.call(method, params, Some(SETUP_TIMEOUT))?,
        None => Value::Null,
    };
    let config_state = if selected["configOptions"].is_array() {
        &selected
    } else {
        &setup
    };
    if let Some(effort) = config["effort"].as_str()
        && let Some(params) = models::effort_selection(config_state, acp_id, effort)
    {
        client.call("session/set_config_option", params, Some(SETUP_TIMEOUT))?;
    }

    let model = if requested_model == DEFAULT_MODEL {
        models::current_model(&setup).unwrap_or(DEFAULT_MODEL)
    } else {
        requested_model
    };
    client.emit(json!({
        "kind": "started", "model": format!("{ID}:{model}"), "conversation_id": acp_id
    }))?;

    let prompt = prompt_content(client, capabilities, payload, structured_system)?;
    let timeout = config["timeout_ms"].as_u64().map(Duration::from_millis);
    let result = client.call(
        "session/prompt",
        json!({"sessionId": acp_id, "prompt": prompt}),
        timeout,
    )?;
    match result["stopReason"].as_str() {
        Some("cancelled") => Err(Failure::interrupted()),
        Some(reason) => Ok(reason.to_owned()),
        None => Err(Failure::new(
            "unknown",
            "Antigravity prompt response has no stop reason",
        )),
    }
}

fn prompt_content(
    client: &Client<'_>,
    capabilities: &Value,
    payload: &Value,
    structured_system: bool,
) -> Result<Vec<Value>, Failure> {
    let message = &payload["message"];
    let mut prompt = Vec::new();
    if let Some(system) = payload["system_prompt"].as_str()
        && !structured_system
        && !system.trim().is_empty()
    {
        prompt.push(
            json!({"type": "text", "text": format!("[Peckboard session instructions]\n{system}")}),
        );
    }
    if let Some(text) = message["text"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
    {
        prompt.push(json!({"type": "text", "text": text}));
    }
    let mut dropped = 0;
    for attachment in message["attachments"].as_array().into_iter().flatten() {
        let mime = attachment["mime_type"].as_str();
        let data = attachment["data_base64"]
            .as_str()
            .filter(|data| !data.is_empty());
        if let (Some(mime), Some(data)) = (mime, data)
            && mime.starts_with("image/")
            && capabilities["promptCapabilities"]["image"] == true
        {
            prompt.push(json!({"type": "image", "mimeType": mime, "data": data}));
        } else {
            dropped += 1;
        }
    }
    if prompt.is_empty()
        || (dropped > 0
            && message["text"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty()
            && !prompt.iter().any(|part| part["type"] == "image"))
    {
        return Err(Failure::new(
            "unknown",
            "Antigravity requires a message or a supported image attachment",
        ));
    }
    if dropped > 0 {
        client.emit(json!({
            "kind": "system", "subtype": "attachment_unsupported",
            "text": format!("Antigravity skipped {dropped} unsupported attachment(s).")
        }))?;
    }
    Ok(prompt)
}

fn mcp_servers(session_id: &str, capabilities: &Value) -> Result<Vec<Value>, String> {
    if capabilities["mcpCapabilities"]["http"] != true {
        return Ok(vec![]);
    }
    let config = host::mcp_config(&json!({"session_id": session_id}))?;
    let Some(contents) = config["contents"].as_str() else {
        return Ok(vec![]);
    };
    let config: Value = serde_json::from_str(contents)
        .map_err(|error| format!("Invalid Peckboard MCP configuration: {error}"))?;
    let server = &config["mcpServers"]["peckboard"];
    let Some(url) = server["url"].as_str().filter(|_| server["type"] == "http") else {
        return Ok(vec![]);
    };
    let headers: Vec<_> = server["headers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some(json!({"name": name, "value": value.as_str()?})))
        .collect();
    Ok(vec![
        json!({"type": "http", "name": "peckboard", "url": url, "headers": headers}),
    ])
}

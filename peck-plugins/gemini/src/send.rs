//! One headless Gemini CLI turn.

use serde_json::{Value, json};

use crate::argv;
use crate::event::{CrashKind, ProviderEvent};
use crate::host::{self, HostFn};
use crate::mcp;
use crate::parser;

const SPAWN_HINT: &str =
    "Install Gemini CLI, or point the provider's CLI Path setting at the gemini binary.";
const EMPTY_EXIT_REASON: &str = "Gemini CLI exited without a terminal result event";

pub fn run(payload: &Value) -> Result<(), String> {
    let session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .ok_or("provider.send payload missing session_id")?;
    let config = payload
        .get("spawn_config")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let message = payload.get("message").cloned().unwrap_or_else(|| json!({}));
    let prompt = message
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let initial_conversation_id = payload
        .get("conversation_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let system_prompt = payload
        .get("system_prompt")
        .and_then(Value::as_str)
        .unwrap_or("");
    let working_dir = config
        .get("working_dir")
        .and_then(Value::as_str)
        .unwrap_or("");
    if working_dir.is_empty() {
        return Err("spawn_config.working_dir is empty".into());
    }
    let model = config
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(argv::DEFAULT_MODEL);

    let mut environment = map_env(config.get("env"));
    environment.insert("GEMINI_CLI_TRUST_WORKSPACE".into(), "true".into());
    let environment_remove = string_list(config.get("env_remove"));

    let mcp_config = host::call_host(
        HostFn::ProviderGetMcpConfig,
        &json!({ "session_id": session_id }),
    )
    .map_err(|_| "Could not load Peckboard tools for Gemini CLI.".to_string())?;
    let mcp_contents = mcp_config.get("contents").and_then(Value::as_str);
    let wiring = mcp_contents.and_then(mcp::parse_contents);
    if mcp_contents.is_none() && mcp_config.get("path").and_then(Value::as_str).is_some() {
        return Err("Could not read the MCP configuration for Gemini CLI.".into());
    }
    if let Some(contents) = mcp_contents {
        let parsed: Value = serde_json::from_str(contents)
            .map_err(|_| "The MCP configuration for Gemini CLI is invalid JSON.")?;
        let servers = parsed
            .get("mcpServers")
            .and_then(Value::as_object)
            .ok_or("The MCP configuration for Gemini CLI has no server object.")?;
        if servers.contains_key("peckboard") && wiring.is_none() {
            return Err("The Peckboard MCP connection for Gemini CLI is incomplete.".into());
        }
    }
    let extras = wiring
        .as_ref()
        .map(|wiring| wiring.extra_servers.clone())
        .or_else(|| mcp_contents.map(mcp::extra_servers_from_contents))
        .unwrap_or_default();
    if let Some(wiring) = &wiring {
        environment.insert(mcp::TOKEN_ENV_VAR.into(), wiring.token.clone());
    }

    let existing_settings = read_workspace_file(session_id, ".gemini/settings.json")?;
    if let Some(contents) = mcp::merge_gemini_settings(
        existing_settings.as_deref(),
        wiring.as_ref().map(|wiring| wiring.url.as_str()),
        &extras,
    )? {
        write_workspace_file(session_id, ".gemini/settings.json", &contents)?;
    }

    emit(
        session_id,
        &ProviderEvent::Started {
            model: model.to_string(),
            conversation_id: initial_conversation_id.clone(),
            metadata: json!({ "provider": "gemini" }),
        },
    )?;

    let attachment_count = message
        .get("attachments")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if attachment_count > 0 {
        emit(
            session_id,
            &ProviderEvent::System {
                text: attachments_dropped_note(attachment_count),
                subtype: "warning".into(),
                detail: json!({ "attachments": attachment_count }),
            },
        )?;
    }

    let args = argv::build_cli_args(
        model,
        &prompt,
        initial_conversation_id.as_deref(),
        system_prompt,
    );
    host::call_host(
        HostFn::ProviderSpawn,
        &json!({
            "session_id": session_id,
            "command": crate::settings::cli_path("gemini"),
            "args": args,
            "env": environment,
            "env_remove": environment_remove,
            "cwd": working_dir,
        }),
    )
    .map_err(|error| format!("{error}. {SPAWN_HINT}"))?;

    let mut conversation_id = initial_conversation_id;
    let mut stream_error: Option<String> = None;
    let mut saw_success = false;
    let mut interrupted = false;

    loop {
        if should_stop(session_id) {
            interrupted = true;
            let _ = kill(session_id);
        }
        let line = read_line(session_id, 200)?;
        if line
            .get("timeout")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || line
                .get("stopped")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            continue;
        }
        if line.get("eof").and_then(Value::as_bool).unwrap_or(false) {
            let exit_code = line
                .get("exit_code")
                .and_then(Value::as_i64)
                .map(|code| code as i32);
            let signal = line
                .get("signal")
                .and_then(Value::as_i64)
                .map(|signal| signal as i32);
            let stderr = line.get("stderr").and_then(Value::as_str);
            let event = terminal_event(
                conversation_id,
                saw_success,
                interrupted,
                stream_error,
                exit_code,
                signal,
                stderr,
            );
            emit(session_id, &event)?;
            return Ok(());
        }

        let Some(raw) = line.get("line").and_then(Value::as_str) else {
            continue;
        };
        let Ok(json_line) = serde_json::from_str::<Value>(raw.trim()) else {
            continue;
        };
        if let Some(error) = parser::error_reason(&json_line) {
            stream_error = Some(error);
        }
        if parser::is_success_result(&json_line) {
            saw_success = true;
        }
        for event in parser::parse_stream_json(&json_line, &mut conversation_id) {
            emit(session_id, &event)?;
        }
    }
}

fn terminal_event(
    conversation_id: Option<String>,
    saw_success: bool,
    interrupted: bool,
    stream_error: Option<String>,
    exit_code: Option<i32>,
    signal: Option<i32>,
    stderr: Option<&str>,
) -> ProviderEvent {
    let sanitized_stderr = stderr.and_then(sanitize_stderr);
    if interrupted {
        return ProviderEvent::Crashed {
            reason: "interrupted".into(),
            error_kind: CrashKind::Interrupted,
            exit_code,
            stderr: sanitized_stderr,
        };
    }
    if let Some(error) = stream_error {
        let (reason, error_kind) = classify_failure(&error);
        return ProviderEvent::Crashed {
            reason,
            error_kind,
            exit_code,
            stderr: sanitized_stderr,
        };
    }
    if saw_success {
        return ProviderEvent::Completed {
            conversation_id,
            result_meta: Value::Null,
        };
    }
    if let Some(signal) = signal {
        return ProviderEvent::Crashed {
            reason: killed_by_signal_reason(signal),
            error_kind: CrashKind::ExitedMidTurn,
            exit_code,
            stderr: sanitized_stderr,
        };
    }

    let (reason, error_kind) = classify_failure(stderr.unwrap_or(""));
    ProviderEvent::Crashed {
        reason,
        error_kind,
        exit_code,
        stderr: sanitized_stderr,
    }
}

fn classify_failure(message: &str) -> (String, CrashKind) {
    let trimmed = message.trim();
    let lower = trimmed.to_ascii_lowercase();
    let safe_message = sanitize_stderr(trimmed).unwrap_or_default();
    if [
        "not authenticated",
        "authentication required",
        "login required",
        "please run /auth",
        "select an auth method",
        "set an auth method",
        "credentials missing",
        "oauth credentials",
        "gemini_api_key",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return (
            "Gemini CLI is not signed in. Open Settings → Providers → Gemini, complete sign-in, then retry."
                .into(),
            CrashKind::AuthExpired,
        );
    }
    if lower.contains("resource_exhausted")
        || lower.contains("quota exceeded")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
    {
        return (
            if safe_message.is_empty() {
                "Gemini CLI rate limit reached; retry later.".into()
            } else {
                safe_message.clone()
            },
            CrashKind::RateLimit,
        );
    }
    if lower.contains("session")
        && [
            "not found",
            "failed to resume",
            "cannot resume",
            "could not resume",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return (
            "Gemini CLI could not resume this session. Clear the Peckboard session or start a new one."
                .into(),
            CrashKind::ResumeFailed,
        );
    }
    if (lower.contains("unknown argument") || lower.contains("unknown option"))
        && (lower.contains("output-format") || lower.contains("resume") || lower.contains("yolo"))
    {
        return (
            "Gemini CLI is too old for Peckboard's streaming provider. Update it with npm install -g @google/gemini-cli@latest, then retry."
                .into(),
            CrashKind::Unknown,
        );
    }
    if safe_message.is_empty() {
        (EMPTY_EXIT_REASON.into(), CrashKind::NoOutput)
    } else {
        (safe_message, CrashKind::Unknown)
    }
}

fn sanitize_stderr(stderr: &str) -> Option<String> {
    let mut lines = Vec::new();
    for line in stderr.lines() {
        let lower = line.to_ascii_lowercase();
        if [
            "authorization:",
            "bearer ",
            "api_key",
            "api-key",
            "access_token",
            "refresh_token",
            "token=",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
        {
            lines.push("[redacted authentication detail]");
        } else if !line.trim().is_empty() {
            lines.push(line.trim());
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn killed_by_signal_reason(signal: i32) -> String {
    let name = match signal {
        6 => " (SIGABRT)",
        9 => " (SIGKILL)",
        11 => " (SIGSEGV)",
        15 => " (SIGTERM)",
        _ => "",
    };
    format!(
        "Gemini CLI was killed by signal {signal}{name} before finishing. Send the message again to retry."
    )
}

fn attachments_dropped_note(count: usize) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!(
        "{count} attachment{plural} could not be sent directly to Gemini CLI. Save the file in the working directory and reference its path."
    )
}

fn emit(session_id: &str, event: &ProviderEvent) -> Result<(), String> {
    let event = serde_json::to_value(event).map_err(|error| error.to_string())?;
    host::call_host(
        HostFn::EmitProviderEvent,
        &json!({ "session_id": session_id, "event": event }),
    )
    .map(|_| ())
}

fn read_workspace_file(session_id: &str, path: &str) -> Result<Option<String>, String> {
    let response = host::call_host(
        HostFn::ProviderReadFile,
        &json!({ "session_id": session_id, "path": path }),
    )
    .map_err(|_| format!("Could not read {path}; no settings were changed."))?;
    match response.get("exists").and_then(Value::as_bool) {
        Some(false) => Ok(None),
        Some(true) => response
            .get("contents")
            .and_then(Value::as_str)
            .map(|contents| Some(contents.to_string()))
            .ok_or_else(|| format!("Could not read the contents of {path}.")),
        None => Err(format!("Could not check whether {path} exists.")),
    }
}

fn write_workspace_file(session_id: &str, path: &str, contents: &str) -> Result<(), String> {
    host::call_host(
        HostFn::ProviderWriteFile,
        &json!({ "session_id": session_id, "path": path, "contents": contents }),
    )
    .map(|_| ())
    .map_err(|_| format!("Could not write {path}; Gemini CLI was not started."))
}

fn read_line(session_id: &str, timeout_ms: u64) -> Result<Value, String> {
    host::call_host(
        HostFn::ProviderReadLine,
        &json!({ "session_id": session_id, "timeout_ms": timeout_ms }),
    )
}

fn kill(session_id: &str) -> Result<(), String> {
    host::call_host(HostFn::ProviderKill, &json!({ "session_id": session_id })).map(|_| ())
}

fn should_stop(session_id: &str) -> bool {
    host::call_host(
        HostFn::ProviderShouldStop,
        &json!({ "session_id": session_id }),
    )
    .ok()
    .and_then(|response| response.get("stop").and_then(Value::as_bool))
    .unwrap_or(false)
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn map_env(value: Option<&Value>) -> std::collections::HashMap<String, String> {
    let mut environment = std::collections::HashMap::new();
    if let Some(object) = value.and_then(Value::as_object) {
        for (key, value) in object {
            if let Some(value) = value.as_str() {
                environment.insert(key.clone(), value.to_string());
            }
        }
    }
    environment
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn configuration_failure_never_spawns_a_degraded_turn() {
        use std::sync::{Arc, Mutex};

        for failure in ["mcp", "read", "invalid", "write"] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorded = calls.clone();
            let host = Arc::new(move |name: &str, _: &str| {
                recorded.lock().unwrap().push(name.to_string());
                let response = match name {
                    "peckboard_provider_get_mcp_config" if failure == "mcp" => {
                        json!({ "error": "cannot read config" })
                    }
                    "peckboard_provider_get_mcp_config" => json!({
                        "contents": json!({ "mcpServers": { "peckboard": {
                            "url": "http://localhost/mcp",
                            "headers": { "Authorization": "Bearer test-token" }
                        }}}).to_string()
                    }),
                    "peckboard_provider_read_file" if failure == "read" => {
                        json!({ "error": "file is not UTF-8" })
                    }
                    "peckboard_provider_read_file" if failure == "invalid" => {
                        json!({ "exists": true, "contents": "{invalid" })
                    }
                    "peckboard_provider_read_file" => json!({ "exists": false }),
                    "peckboard_provider_write_file" => json!({ "error": "read-only file" }),
                    "peckboard_provider_spawn" => json!({ "error": "unexpected spawn" }),
                    _ => json!({}),
                };
                response.to_string()
            });
            let result = peck_plugin_native_host::with_host(host, || {
                run(&json!({
                    "session_id": "session",
                    "spawn_config": { "working_dir": "/workspace", "model": "auto" },
                    "message": { "text": "hello" }
                }))
            });
            assert!(result.is_err(), "{failure}");
            let calls = calls.lock().unwrap();
            assert!(
                !calls.iter().any(|name| name == "peckboard_provider_spawn"),
                "{failure}: {calls:?}"
            );
            if failure != "write" {
                assert!(
                    !calls
                        .iter()
                        .any(|name| name == "peckboard_provider_write_file"),
                    "{failure}: {calls:?}"
                );
            }
        }
    }
    #[test]
    fn auth_version_rate_limit_and_resume_failures_are_actionable() {
        let (reason, kind) = classify_failure("Error: authentication required");
        assert_eq!(kind, CrashKind::AuthExpired);
        assert!(reason.contains("Settings → Providers → Gemini"));

        let (reason, kind) = classify_failure("GEMINI_API_KEY=supersecret is missing");
        assert_eq!(kind, CrashKind::AuthExpired);
        assert!(!reason.contains("supersecret"));

        let (reason, kind) = classify_failure("Unknown option: --output-format");
        assert_eq!(kind, CrashKind::Unknown);
        assert!(reason.contains("npm install -g @google/gemini-cli@latest"));

        let (_, kind) = classify_failure("RESOURCE_EXHAUSTED: quota exceeded");
        assert_eq!(kind, CrashKind::RateLimit);

        let (reason, kind) = classify_failure("Session abc not found; failed to resume");
        assert_eq!(kind, CrashKind::ResumeFailed);
        assert!(reason.contains("Clear the Peckboard session"));
    }

    #[test]
    fn cancellation_wins_over_other_terminal_conditions() {
        let event = terminal_event(
            Some("session".into()),
            true,
            true,
            Some("ignored".into()),
            Some(130),
            Some(2),
            Some("Cancelling"),
        );
        assert!(matches!(
            event,
            ProviderEvent::Crashed {
                error_kind: CrashKind::Interrupted,
                ..
            }
        ));
    }

    #[test]
    fn successful_turn_preserves_resume_identity() {
        let event = terminal_event(
            Some("gemini-session".into()),
            true,
            false,
            None,
            Some(0),
            None,
            None,
        );
        assert!(matches!(
            event,
            ProviderEvent::Completed {
                conversation_id: Some(id),
                ..
            } if id == "gemini-session"
        ));
    }

    #[test]
    fn exit_zero_without_result_is_not_false_success() {
        let event = terminal_event(None, false, false, None, Some(0), None, None);
        assert!(matches!(
            event,
            ProviderEvent::Crashed {
                error_kind: CrashKind::NoOutput,
                ..
            }
        ));
    }

    #[test]
    fn authentication_material_is_redacted() {
        let stderr =
            sanitize_stderr("request failed\nAuthorization: Bearer secret\nGEMINI_API_KEY=secret")
                .unwrap();
        assert!(stderr.contains("request failed"));
        assert!(!stderr.contains("secret"));
        assert_eq!(
            stderr.matches("[redacted authentication detail]").count(),
            2
        );
    }

    #[test]
    fn attachment_warning_pluralizes() {
        assert!(attachments_dropped_note(1).contains("1 attachment could"));
        assert!(attachments_dropped_note(2).contains("2 attachments could"));
    }
}

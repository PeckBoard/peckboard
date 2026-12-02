//! Gemini CLI stream-json parsing.

use serde_json::Value;

use crate::event::ProviderEvent;

pub fn parse_stream_json(json: &Value, conversation_id: &mut Option<String>) -> Vec<ProviderEvent> {
    let event_type = json.get("type").and_then(Value::as_str).unwrap_or("");
    match event_type {
        "init" => {
            if let Some(id) = json
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                *conversation_id = Some(id.to_string());
            }
            Vec::new()
        }
        "message" => {
            if json.get("role").and_then(Value::as_str) != Some("assistant") {
                return Vec::new();
            }
            json.get("content")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(|text| {
                    vec![ProviderEvent::Text {
                        text: text.to_string(),
                    }]
                })
                .unwrap_or_default()
        }
        "tool_use" => {
            let tool_use_id = json
                .get("tool_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .unwrap_or("gemini-tool")
                .to_string();
            let name = json
                .get("tool_name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(normalize_tool_name)
                .unwrap_or_else(|| "tool".to_string());
            let input = json.get("parameters").cloned().unwrap_or(Value::Null);
            vec![ProviderEvent::ToolStart {
                tool_use_id,
                name,
                input,
            }]
        }
        "tool_result" => {
            let tool_use_id = json
                .get("tool_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .unwrap_or("gemini-tool")
                .to_string();
            let status = json.get("status").and_then(Value::as_str).unwrap_or("");
            let output = json.get("output").and_then(value_as_text);
            let explicit_error = json.get("error").and_then(error_text);
            let (output, error) = if status == "error" {
                (
                    None,
                    explicit_error
                        .or(output)
                        .or_else(|| Some("Gemini tool call failed".into())),
                )
            } else {
                (output, explicit_error)
            };
            vec![ProviderEvent::ToolEnd {
                tool_use_id,
                output,
                error,
                images: Vec::new(),
            }]
        }
        "error" => {
            if json.get("severity").and_then(Value::as_str) == Some("warning") {
                let text = json
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("Gemini CLI warning")
                    .to_string();
                vec![ProviderEvent::System {
                    text,
                    subtype: "warning".into(),
                    detail: json.clone(),
                }]
            } else {
                Vec::new()
            }
        }
        "result" => usage_events(json.get("stats")),
        _ => Vec::new(),
    }
}

pub fn is_success_result(json: &Value) -> bool {
    json.get("type").and_then(Value::as_str) == Some("result")
        && json.get("status").and_then(Value::as_str) == Some("success")
}

pub fn error_reason(json: &Value) -> Option<String> {
    match json.get("type").and_then(Value::as_str) {
        Some("error") if json.get("severity").and_then(Value::as_str) != Some("warning") => json
            .get("message")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .map(str::to_string)
            .or_else(|| Some("Gemini CLI reported an error".into())),
        Some("result") if json.get("status").and_then(Value::as_str) == Some("error") => json
            .get("error")
            .and_then(error_text)
            .or_else(|| Some("Gemini CLI turn failed".into())),
        _ => None,
    }
}

fn usage_events(stats: Option<&Value>) -> Vec<ProviderEvent> {
    let Some(stats) = stats else {
        return Vec::new();
    };
    let models = stats.get("models").and_then(Value::as_object);
    if let Some(models) = models.filter(|models| !models.is_empty()) {
        return models
            .iter()
            .map(|(model, usage)| usage_event(usage, Some(model.clone())))
            .collect();
    }
    vec![usage_event(stats, None)]
}

fn usage_event(usage: &Value, model: Option<String>) -> ProviderEvent {
    let input_tokens = integer(usage, "input_tokens");
    let output_tokens = integer(usage, "output_tokens");
    ProviderEvent::Usage {
        input_tokens,
        output_tokens,
        cache_read_tokens: integer(usage, "cached"),
        cache_creation_tokens: 0,
        total_tokens: integer(usage, "total_tokens"),
        context_tokens: input_tokens,
        model,
        turn_seq: None,
    }
}

fn integer(value: &Value, key: &str) -> i64 {
    value
        .get(key)
        .and_then(|value| value.as_i64().or_else(|| value.as_u64().map(|n| n as i64)))
        .unwrap_or(0)
}

fn value_as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn error_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Object(object) => object
            .get("message")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .or_else(|| Some(value.to_string())),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn normalize_tool_name(name: &str) -> String {
    let Some(rest) = name.strip_prefix("mcp_") else {
        return name.to_string();
    };
    let Some((server, tool)) = rest.split_once('_') else {
        return name.to_string();
    };
    format!("mcp__{server}__{tool}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fixture_translates_session_text_tools_warning_usage_and_unknown_events() {
        let mut conversation_id = None;
        let mut events = Vec::new();
        for line in include_str!("fixtures/turn.jsonl").lines() {
            let json: Value = serde_json::from_str(line).unwrap();
            events.extend(parse_stream_json(&json, &mut conversation_id));
        }
        assert_eq!(conversation_id.as_deref(), Some("gemini-session-1"));
        assert!(matches!(&events[0], ProviderEvent::Text { text } if text == "Checking"));
        assert!(matches!(
            &events[1],
            ProviderEvent::ToolStart { tool_use_id, name, input }
                if tool_use_id == "tool-1"
                && name == "mcp__peckboard__read_file"
                && input == &json!({"path":"README.md"})
        ));
        assert!(matches!(
            &events[2],
            ProviderEvent::ToolEnd { tool_use_id, output, error, .. }
                if tool_use_id == "tool-1"
                && output.as_deref() == Some("contents")
                && error.is_none()
        ));
        assert!(
            matches!(&events[3], ProviderEvent::System { subtype, .. } if subtype == "warning")
        );
        assert!(matches!(
            &events[4],
            ProviderEvent::Usage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 2,
                total_tokens: 15,
                context_tokens: 10,
                model: Some(model),
                ..
            } if model == "gemini-3.1-pro-preview"
        ));
        assert_eq!(events.len(), 5);
    }

    #[test]
    fn tool_failures_use_structured_error_message() {
        let mut conversation_id = None;
        let events = parse_stream_json(
            &json!({
                "type":"tool_result",
                "tool_id":"t",
                "status":"error",
                "error":{"type":"Error","message":"denied"}
            }),
            &mut conversation_id,
        );
        assert!(matches!(
            &events[0],
            ProviderEvent::ToolEnd { output: None, error: Some(error), .. } if error == "denied"
        ));
    }

    #[test]
    fn fatal_errors_are_reported_but_warnings_are_not_fatal() {
        assert_eq!(
            error_reason(&json!({"type":"error","severity":"error","message":"bad"})),
            Some("bad".into())
        );
        assert_eq!(
            error_reason(&json!({"type":"error","severity":"warning","message":"retry"})),
            None
        );
        assert_eq!(
            error_reason(&json!({
                "type":"result",
                "status":"error",
                "error":{"type":"Auth","message":"login required"}
            })),
            Some("login required".into())
        );
    }

    #[test]
    fn success_requires_terminal_success_result() {
        assert!(is_success_result(
            &json!({"type":"result","status":"success"})
        ));
        assert!(!is_success_result(
            &json!({"type":"result","status":"error"})
        ));
        assert!(!is_success_result(
            &json!({"type":"message","content":"done"})
        ));
    }
}

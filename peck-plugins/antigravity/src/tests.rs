use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::{models, send_turn};

#[derive(Default)]
struct Mock {
    frames: VecDeque<Value>,
    writes: Vec<Value>,
    events: Vec<Value>,
    spawned: Option<Value>,
    cached: Value,
    previous: bool,
    omit_reject: bool,
    cancel: bool,
    killed: bool,
}

impl Mock {
    fn run<R>(mock: Self, f: impl FnOnce() -> R) -> (R, Self) {
        let state = Arc::new(Mutex::new(mock));
        let host = {
            let state = state.clone();
            Arc::new(move |name: &str, raw: &str| {
                let input: Value = serde_json::from_str(raw).unwrap();
                state.lock().unwrap().host(name, &input).to_string()
            })
        };
        let output = peck_plugin_native_host::with_host(host, f);
        let state = Arc::try_unwrap(state).ok().unwrap().into_inner().unwrap();
        (output, state)
    }

    fn host(&mut self, name: &str, input: &Value) -> Value {
        match name {
            "peckboard_get_plugin_setting" => json!({"value": "/installed/agy"}),
            "peckboard_provider_spawn" => {
                self.spawned = Some(input.clone());
                json!({"ok": true})
            }
            "peckboard_provider_should_stop" => json!({"stop": false}),
            "peckboard_provider_get_mcp_config" => json!({
                "contents": json!({"mcpServers":{"peckboard":{"type":"http","url":"http://localhost/mcp",
                    "headers":{"Authorization":"Bearer test"}}}}).to_string()
            }),
            "peckboard_provider_read_line" => {
                let frame = self.frames.pop_front().expect("unexpected read");
                json!({"line": frame.to_string()})
            }
            "peckboard_provider_write_stdin" => {
                let line = input["text"].as_str().unwrap();
                assert!(line.ends_with('\n'));
                let frame: Value = serde_json::from_str(line).unwrap();
                self.write(&frame);
                self.writes.push(frame);
                json!({"ok": true})
            }
            "peckboard_emit_provider_event" => {
                self.events.push(input["event"].clone());
                json!({"ok": true})
            }
            "peckboard_provider_kill" => {
                self.killed = true;
                json!({"ok": true})
            }
            "peckboard_store_get" => json!({"value": self.cached}),
            "peckboard_store_put" => {
                self.cached = input["data"].clone();
                json!({"ok": true})
            }
            _ => panic!("unexpected host call {name}"),
        }
    }

    fn write(&mut self, frame: &Value) {
        let result = match frame["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": self.previous,
                    "mcpCapabilities": {"http": true},
                    "promptCapabilities": {"image": true},
                    "sessionCapabilities": {"close": {}}
                }
            }),
            Some("session/new") => catalog(),
            Some("session/load") => {
                assert_eq!(frame["params"]["sessionId"], "agy-session");
                self.frames.push_back(update(json!({
                    "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "historic"}
                })));
                catalog()
            }
            Some("session/set_config_option") => {
                json!({"configOptions": catalog()["configOptions"]})
            }
            Some("session/prompt") => {
                if self.cancel {
                    return;
                }
                let mut options = vec![
                    json!({"kind": "allow_always", "optionId": "always"}),
                    json!({"kind": "allow_once", "optionId": "one"}),
                ];
                if !self.omit_reject {
                    options.push(json!({"kind": "reject_once", "optionId": "deny"}));
                }
                self.frames.extend([
                    update(json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Think"}})),
                    update(json!({"sessionUpdate": "tool_call", "toolCallId": "call", "title": "Read settings", "rawInput": {"path": "settings.json"}})),
                    json!({"jsonrpc": "2.0", "id": "permission", "method": "session/request_permission", "params": {
                        "sessionId": "agy-session", "toolCall": {"toolCallId": "call"}, "options": options
                    }})
                ]);
                return;
            }
            Some("session/cancel") => {
                assert_eq!(frame["params"]["sessionId"], "agy-session");
                assert!(self.cancel);
                let id = &self
                    .writes
                    .iter()
                    .find(|frame| frame["method"] == "session/prompt")
                    .unwrap()["id"];
                self.frames.push_back(json!({
                    "jsonrpc": "2.0", "id": id, "result": {"stopReason": "cancelled"}
                }));
                return;
            }
            Some("session/close") => json!({}),
            None if frame["id"] == "permission" => {
                let id = &self
                    .writes
                    .iter()
                    .find(|frame| frame["method"] == "session/prompt")
                    .unwrap()["id"];
                let outcome = &frame["result"]["outcome"];
                if self.omit_reject {
                    assert_eq!(outcome["outcome"], "cancelled");
                } else {
                    assert_eq!(outcome["optionId"], "deny");
                }
                self.frames.extend([
                    update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "call", "status": "failed"})),
                    update(json!({"sessionUpdate": "tool_call", "toolCallId": "other", "title": "Format document"})),
                    update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "other", "status": "completed",
                        "content": [{"type": "diff", "path": "/workspace/settings.json", "oldText": "a\n", "newText": "b\n"}]})),
                    update(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Done"}})),
                    json!({"jsonrpc": "2.0", "id": id, "result": {"stopReason": "end_turn"}}),
                ]);
                return;
            }
            _ => panic!("unexpected ACP frame {frame}"),
        };
        self.frames
            .push_back(json!({"jsonrpc": "2.0", "id": frame["id"], "result": result}));
    }
}

fn update(update: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": "agy-session", "update": update
    }})
}

fn catalog() -> Value {
    json!({
        "sessionId": "agy-session",
        "configOptions": [
            {"type": "select", "category": "model", "id": "agy-model", "currentValue": "flash",
                "options": [
                    {"group": "gemini", "name": "Gemini", "options": [
                        {"value": "flash", "name": "Gemini Flash"},
                        {"value": "pro", "name": "Gemini Pro"}
                    ]}
                ]
            },
            {"type": "select", "category": "thought_level", "id": "thinking", "currentValue": "low",
                "options": [{"value": "high", "name": "High"}]
            }
        ]
    })
}

fn payload() -> Value {
    json!({
        "session_id": "pb-session",
        "spawn_config": {"working_dir": "/workspace", "model": "antigravity:pro", "effort": "high", "env": {"LANG": "C"}},
        "message": {"text": "Read the settings", "attachments": [{"mime_type": "image/png", "data_base64": "AQI="}]},
        "system_prompt": "Workspace instructions"
    })
}

#[test]
fn initializes_selects_the_advertised_model_and_streams_a_turn() {
    let (result, mock) = Mock::run(Mock::default(), || send_turn(&payload()));
    result.unwrap();
    assert_eq!(
        mock.spawned.unwrap()["args"],
        json!(["acp", "--process-per-session"])
    );
    assert!(mock.killed);
    assert_eq!(
        mock.writes[1]["params"]["mcpServers"][0]["headers"][0]["value"],
        "Bearer test"
    );
    assert_eq!(mock.writes[2]["params"]["configId"], "agy-model");
    assert_eq!(mock.writes[2]["params"]["value"], "pro");
    assert_eq!(mock.writes[3]["params"]["configId"], "thinking");
    assert_eq!(
        mock.writes[4]["params"]["prompt"][2],
        json!({"type": "image", "mimeType": "image/png", "data": "AQI="})
    );
    assert_eq!(mock.writes[5]["result"]["outcome"]["optionId"], "deny");
    assert_eq!(mock.events[3]["subtype"], "permission_denied");
    assert!(
        mock.events[3]["text"]
            .as_str()
            .unwrap()
            .contains("Read settings")
    );
    assert_eq!(
        mock.events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "started",
            "thinking",
            "tool_start",
            "system",
            "tool_end",
            "tool_start",
            "file_diff",
            "tool_end",
            "text",
            "completed"
        ]
    );
    assert_eq!(
        mock.events.last().unwrap()["conversation_id"],
        "agy-session"
    );
}

#[test]
fn loads_history_silently_and_cancels_permission_without_a_reject_option() {
    let mut turn = payload();
    turn["conversation_id"] = json!("agy-session");
    let (_, mock) = Mock::run(
        Mock {
            previous: true,
            omit_reject: true,
            ..Default::default()
        },
        || send_turn(&turn).unwrap(),
    );
    assert_eq!(mock.writes[1]["method"], "session/load");
    assert_eq!(mock.writes[5]["result"]["outcome"]["outcome"], "cancelled");
    assert!(mock.events.iter().all(|event| event["text"] != "historic"));
}

#[test]
fn prompt_timeout_sends_cancel_with_the_active_acp_session() {
    let mut turn = payload();
    turn["spawn_config"]["timeout_ms"] = json!(0);
    let (_, mock) = Mock::run(
        Mock {
            cancel: true,
            ..Default::default()
        },
        || send_turn(&turn).unwrap(),
    );
    assert_eq!(mock.writes[5]["method"], "session/cancel");
    assert_eq!(mock.events.last().unwrap()["error_kind"], "timeout");
    assert!(mock.killed);
}

#[test]
fn falls_back_to_models_learned_from_a_session_when_the_cli_is_unavailable() {
    let (_, mock) = Mock::run(Mock::default(), || send_turn(&payload()).unwrap());
    let (cached, _) = Mock::run(
        Mock {
            cached: mock.cached,
            ..Default::default()
        },
        || models::catalog(|_| None),
    );
    assert_eq!(cached[0]["id"], "auto");
    assert_eq!(cached[1]["id"], "flash");
    assert_eq!(cached[2]["id"], "pro");
}

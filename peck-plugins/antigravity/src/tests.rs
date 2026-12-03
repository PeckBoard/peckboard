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
    supports_resume: bool,
    permission_frame_read: bool,
    omit_reject: bool,
    cancel: bool,
    killed: bool,
    permission_statuses: VecDeque<&'static str>,
    permission_requests: Vec<Value>,
    permission_cancellations: Vec<Value>,
    permission_polls: usize,
    permission_interrupt: Option<&'static str>,
    permission_tool: Option<Value>,
    permission_after_tool_end: Option<&'static str>,
    ambiguous_allow: bool,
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
            "peckboard_provider_should_stop" => json!({
                "stop": match self.permission_interrupt {
                    Some("stop") => self.permission_frame_read,
                    Some("stop_after_status") => self.permission_polls > 0,
                    _ => false,
                }
            }),
            "peckboard_provider_get_mcp_config" => json!({
                "contents": json!({"mcpServers":{"peckboard":{"type":"http","url":"http://localhost/mcp",
                    "headers":{"Authorization":"Bearer test"}}}}).to_string()
            }),
            "peckboard_provider_read_line" => {
                if self.frames.is_empty() && self.permission_frame_read {
                    if self.permission_interrupt == Some("deadline") {
                        std::thread::sleep(std::time::Duration::from_millis(
                            input["timeout_ms"].as_u64().unwrap(),
                        ));
                    }
                    return json!({"timeout": true});
                }
                let frame = self.frames.pop_front().expect("unexpected read");
                self.permission_frame_read |= frame["method"] == "session/request_permission";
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
            "peckboard_provider_request_permission" => {
                if self.permission_statuses.is_empty() {
                    return json!({"error": "interactive approval unavailable"});
                }
                self.permission_requests.push(input.clone());
                json!({"request_id": "host-approval"})
            }
            "peckboard_provider_permission_status" => {
                assert_eq!(
                    input,
                    &json!({"session_id": "pb-session", "request_id": "host-approval"})
                );
                self.permission_polls += 1;
                json!({"status": self.permission_statuses.pop_front().expect("unexpected approval poll")})
            }
            "peckboard_provider_cancel_permission" => {
                self.permission_cancellations.push(input.clone());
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
                    "sessionCapabilities": if self.supports_resume {
                        json!({"close": {}, "resume": {}})
                    } else {
                        json!({"close": {}})
                    }
                }
            }),
            Some("session/new") => catalog(),
            Some("session/resume" | "session/load") => {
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
                if self.ambiguous_allow {
                    options.push(json!({"kind": "allow_always", "optionId": "one"}));
                }
                let tool_call = self
                    .permission_tool
                    .clone()
                    .unwrap_or_else(|| json!({"toolCallId": "call"}));
                self.frames.extend([
                    update(json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Think"}})),
                    update(json!({"sessionUpdate": "tool_call", "toolCallId": "call", "title": "Read settings", "rawInput": {"path": "settings.json"}})),
                ]);
                if let Some(status) = self.permission_after_tool_end {
                    self.frames.push_back(update(json!({
                        "sessionUpdate": "tool_call_update", "toolCallId": "call", "status": status
                    })));
                }
                self.frames.push_back(json!({
                    "jsonrpc": "2.0", "id": "permission", "method": "session/request_permission",
                    "params": {"sessionId": "agy-session", "toolCall": tool_call, "options": options}
                }));
                match self.permission_interrupt {
                    Some("rpc") => self.frames.push_back(json!({
                        "jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": "permission"}
                    })),
                    Some("end") => self.frames.push_back(json!({
                        "jsonrpc": "2.0", "id": frame["id"], "result": {"stopReason": "end_turn"}
                    })),
                    Some("changed_input" | "changed_recipient" | "cleared_input") => {
                        let raw_input = match self.permission_interrupt {
                            Some("changed_input") => send_message_tool("Different message")["rawInput"].clone(),
                            Some("changed_recipient") => {
                                let mut input = tool_call["rawInput"].clone();
                                input["session_id"] = json!("00000000-0000-4000-8000-000000000002");
                                input
                            }
                            _ => Value::Null,
                        };
                        self.frames.push_back(update(json!({
                            "sessionUpdate": "tool_call_update", "toolCallId": "call",
                            "rawInput": raw_input
                        })));
                    }
                    _ => {}
                }
                return;
            }
            Some("session/cancel") => {
                assert_eq!(frame["params"]["sessionId"], "agy-session");
                assert!(self.cancel || self.permission_interrupt == Some("deadline"));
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
                if matches!(self.permission_interrupt, Some("end" | "deadline")) {
                    return;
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
        mock.spawned.as_ref().unwrap()["args"],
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
    assert_eq!(permission_outcome(&mock), &json!({"outcome": "cancelled"}));
    assert_eq!(mock.events[3]["subtype"], "permission_rejected");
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

fn permission_outcome(mock: &Mock) -> &Value {
    &mock
        .writes
        .iter()
        .find(|frame| frame["id"] == "permission")
        .expect("ACP permission response")["result"]["outcome"]
}
#[test]
fn bypass_selects_only_allow_once_on_new_loaded_and_resumed_turns() {
    for method in ["session/new", "session/load", "session/resume"] {
        let previous = method != "session/new";
        let mut turn = payload();
        turn["spawn_config"]["permission_mode"] = json!("bypass");
        if previous {
            turn["conversation_id"] = json!("agy-session");
        }
        let (_, mock) = Mock::run(
            Mock {
                previous,
                supports_resume: method == "session/resume",
                permission_statuses: VecDeque::from(["deny"]),
                ..Default::default()
            },
            || send_turn(&turn).unwrap(),
        );
        assert_eq!(mock.writes[1]["method"], method);
        assert!(mock.permission_requests.is_empty());
        assert_eq!(mock.permission_polls, 0);
        assert_eq!(
            permission_outcome(&mock),
            &json!({"outcome": "selected", "optionId": "one"})
        );
        assert_eq!(mock.events.last().unwrap()["kind"], "completed");
    }
}

#[test]
fn bypass_cancels_invalid_or_withdrawn_requests() {
    let mut turn = payload();
    turn["spawn_config"]["permission_mode"] = json!("bypass");
    for mock in [
        Mock {
            ambiguous_allow: true,
            ..Default::default()
        },
        Mock {
            permission_after_tool_end: Some("completed"),
            ..Default::default()
        },
        Mock {
            permission_tool: Some(json!({"toolCallId": "unknown", "title": "Read settings"})),
            ..Default::default()
        },
        Mock {
            permission_interrupt: Some("rpc"),
            ..Default::default()
        },
        Mock {
            permission_interrupt: Some("changed_input"),
            ..Default::default()
        },
        Mock {
            permission_interrupt: Some("stop"),
            ..Default::default()
        },
    ] {
        let (_, mock) = Mock::run(mock, || send_turn(&turn).unwrap());
        assert_eq!(permission_outcome(&mock), &json!({"outcome": "cancelled"}));
        assert!(mock.permission_requests.is_empty());
        assert!(mock.permission_cancellations.is_empty());
    }
}
#[test]
fn permission_waits_for_an_explicit_once_decision_with_the_prior_input() {
    for (decision, option) in [("approve", "one"), ("deny", "deny")] {
        let (_, mock) = Mock::run(
            Mock {
                permission_statuses: VecDeque::from(["pending", decision]),
                ..Default::default()
            },
            || send_turn(&payload()).unwrap(),
        );
        assert_eq!(mock.permission_requests.len(), 1);
        let request = &mock.permission_requests[0];
        assert_eq!(request["session_id"], "pb-session");
        assert_eq!(request["title"], "Read settings");
        let details: Value = serde_json::from_str(request["details"].as_str().unwrap()).unwrap();
        assert_eq!(details["rawInput"]["path"], "settings.json");
        assert_eq!(mock.permission_polls, 2);
        assert_eq!(
            permission_outcome(&mock),
            &json!({"outcome": "selected", "optionId": option})
        );
        assert!(
            mock.events
                .iter()
                .all(|event| event["subtype"] != "permission_rejected")
        );
        assert_eq!(mock.events.last().unwrap()["kind"], "completed");
    }
}

fn send_message_tool(text: &str) -> Value {
    json!({
        "toolCallId": "call",
        "title": "Run mcp_peckboard_send_message",
        "kind": "other",
        "name": "mcp_peckboard_send_message",
        "rawInput": {
            "session_id": "00000000-0000-4000-8000-000000000001",
            "text": text,
            "toolSummary": "Synthetic approval check"
        }
    })
}

fn send_message_details(tool: &Value) -> Value {
    json!({
        "kind": tool["kind"],
        "name": tool["name"],
        "rawInput": tool["rawInput"]
    })
}

#[test]
fn permission_shows_the_complete_send_message_arguments() {
    for bytes in [19, 5_597] {
        let message = "x".repeat(bytes);
        let tool = send_message_tool(&message);
        let details = send_message_details(&tool);
        let (_, mock) = Mock::run(
            Mock {
                permission_statuses: VecDeque::from(["approve"]),
                permission_tool: Some(tool),
                ..Default::default()
            },
            || send_turn(&payload()).unwrap(),
        );
        assert_eq!(
            mock.permission_requests.len(),
            1,
            "input: {bytes} bytes, details: {} bytes, options: allow_always/allow_once/reject_once, ACP outcome: {}",
            details.to_string().len(),
            permission_outcome(&mock)
        );
        let display = mock.permission_requests[0]["details"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(display).unwrap(), details);
        assert_eq!(permission_outcome(&mock)["optionId"], "one");
    }
}

#[test]
fn permission_counts_escaped_utf8_bytes_at_the_host_limit() {
    use crate::PERMISSION_DETAILS_LIMIT;

    let prefix = format!("\"\\\n\u{202e}{}", "é".repeat(100));
    let escaped = |tool: &Value| {
        send_message_details(tool)
            .to_string()
            .replace('\u{202e}', "\\u202e")
    };
    let base_len = escaped(&send_message_tool(&prefix)).len();
    for bytes in [
        PERMISSION_DETAILS_LIMIT - 1,
        PERMISSION_DETAILS_LIMIT,
        PERMISSION_DETAILS_LIMIT + 1,
    ] {
        let tool = send_message_tool(&format!("{prefix}{}", "x".repeat(bytes - base_len)));
        let expected_display = escaped(&tool);
        assert_eq!(expected_display.len(), bytes);
        let (_, mock) = Mock::run(
            Mock {
                permission_statuses: VecDeque::from(["approve"]),
                permission_tool: Some(tool.clone()),
                ..Default::default()
            },
            || send_turn(&payload()).unwrap(),
        );
        if bytes <= PERMISSION_DETAILS_LIMIT {
            let display = mock.permission_requests[0]["details"].as_str().unwrap();
            assert_eq!(display, expected_display);
            assert_eq!(
                serde_json::from_str::<Value>(display).unwrap()["rawInput"],
                tool["rawInput"]
            );
            assert_eq!(permission_outcome(&mock)["optionId"], "one");
        } else {
            assert!(mock.permission_requests.is_empty());
            assert_eq!(permission_outcome(&mock), &json!({"outcome": "cancelled"}));
            assert!(mock.events.iter().any(|event| {
                event["subtype"] == "permission_rejected"
                    && event["text"]
                        .as_str()
                        .unwrap()
                        .contains("exceed the approval display limit")
            }));
        }
    }
}

#[test]
fn permission_cancels_the_host_request_when_the_request_or_turn_is_invalidated() {
    for interrupt in [
        "rpc",
        "end",
        "stop",
        "stop_after_status",
        "changed_input",
        "changed_recipient",
        "cleared_input",
    ] {
        let (_, mock) = Mock::run(
            Mock {
                permission_statuses: VecDeque::from(["approve"]),
                permission_interrupt: Some(interrupt),
                permission_tool: Some(send_message_tool("Original message")),
                ..Default::default()
            },
            || send_turn(&payload()).unwrap(),
        );
        assert_eq!(mock.permission_requests.len(), 1, "{interrupt}");
        assert_eq!(
            mock.permission_polls,
            usize::from(interrupt == "stop_after_status"),
            "{interrupt}"
        );
        assert_eq!(
            mock.permission_cancellations,
            [json!({"session_id": "pb-session", "request_id": "host-approval"})],
            "{interrupt}"
        );
        assert!(
            mock.writes
                .iter()
                .all(|frame| frame["result"]["outcome"]["optionId"] != "one")
        );
        if matches!(
            interrupt,
            "rpc" | "changed_input" | "changed_recipient" | "cleared_input"
        ) {
            assert_eq!(permission_outcome(&mock)["outcome"], "cancelled");
        }
    }
}

#[test]
fn permission_cancels_requests_for_already_ended_tools() {
    for (prior_status, inline_status) in [
        (Some("completed"), None),
        (Some("failed"), None),
        (None, Some("completed")),
        (None, Some("failed")),
    ] {
        let (_, mock) = Mock::run(
            Mock {
                permission_statuses: VecDeque::from(["approve"]),
                permission_after_tool_end: prior_status,
                permission_tool: Some(json!({
                    "toolCallId": "call", "title": "Read settings",
                    "rawInput": {"path": "settings.json"}, "status": inline_status
                })),
                ..Default::default()
            },
            || send_turn(&payload()).unwrap(),
        );
        if prior_status.is_some() {
            assert!(
                mock.events
                    .iter()
                    .any(|event| { event["kind"] == "tool_end" && event["tool_use_id"] == "call" })
            );
        }
        assert!(
            mock.permission_requests.is_empty(),
            "prior status {prior_status:?}, inline status {inline_status:?}"
        );
        assert_eq!(permission_outcome(&mock)["outcome"], "cancelled");
    }
}

#[test]
fn permission_shows_the_complete_path_when_only_locations_are_available() {
    let locations = json!([{"path": "/workspace/path with spaces.json", "line": 14}]);
    let (_, mock) = Mock::run(
        Mock {
            permission_statuses: VecDeque::from(["approve"]),
            permission_tool: Some(json!({
                "toolCallId": "path-only", "title": "Read settings", "locations": locations
            })),
            ..Default::default()
        },
        || send_turn(&payload()).unwrap(),
    );
    let details: Value =
        serde_json::from_str(mock.permission_requests[0]["details"].as_str().unwrap()).unwrap();
    assert_eq!(details["locations"], locations);
    assert_eq!(permission_outcome(&mock)["optionId"], "one");
}

#[test]
fn permission_accepts_an_explicit_empty_input_for_a_no_argument_tool() {
    let (_, mock) = Mock::run(
        Mock {
            permission_statuses: VecDeque::from(["approve"]),
            permission_tool: Some(json!({
                "toolCallId": "list-files", "title": "List files",
                "name": "mcp_peckboard_list_files", "rawInput": {}
            })),
            ..Default::default()
        },
        || send_turn(&payload()).unwrap(),
    );
    assert_eq!(mock.permission_requests.len(), 1);
    let details: Value =
        serde_json::from_str(mock.permission_requests[0]["details"].as_str().unwrap()).unwrap();
    assert_eq!(
        details,
        json!({"name": "mcp_peckboard_list_files", "rawInput": {}})
    );
    assert_eq!(permission_outcome(&mock)["optionId"], "one");
}

#[test]
fn permission_rejects_ambiguous_options_and_unshowable_context() {
    for mock in [
        Mock {
            ambiguous_allow: true,
            ..Default::default()
        },
        Mock {
            permission_tool: Some(
                json!({"toolCallId": "call", "rawInput": {"path": "x".repeat(100_000)}}),
            ),
            ..Default::default()
        },
        Mock {
            permission_tool: Some(json!({"toolCallId": "unknown", "title": "Read settings"})),
            ..Default::default()
        },
        Mock {
            permission_tool: Some(
                json!({"toolCallId": "call", "title": "List files", "rawInput": null}),
            ),
            ..Default::default()
        },
    ] {
        let (_, mock) = Mock::run(
            Mock {
                permission_statuses: VecDeque::from(["approve"]),
                ..mock
            },
            || send_turn(&payload()).unwrap(),
        );
        assert!(mock.permission_requests.is_empty());
        assert_eq!(permission_outcome(&mock), &json!({"outcome": "cancelled"}));
        assert!(
            mock.events
                .iter()
                .any(|event| event["subtype"] == "permission_rejected")
        );
    }
}

#[test]
fn pending_permission_is_cancelled_when_the_prompt_times_out() {
    let mut turn = payload();
    turn["spawn_config"]["timeout_ms"] = json!(200);
    let (_, mock) = Mock::run(
        Mock {
            permission_statuses: VecDeque::from(["approve"]),
            permission_interrupt: Some("deadline"),
            ..Default::default()
        },
        || send_turn(&turn).unwrap(),
    );
    assert_eq!(mock.permission_requests.len(), 1);
    assert_eq!(mock.permission_polls, 0);
    assert_eq!(mock.permission_cancellations.len(), 1);
    assert_eq!(permission_outcome(&mock)["outcome"], "cancelled");
    assert_eq!(mock.events.last().unwrap()["error_kind"], "timeout");
}

#[test]
fn permission_expiry_cancels_and_unavailable_status_rejects_automatically() {
    for status in ["expired", "unknown"] {
        let (_, mock) = Mock::run(
            Mock {
                permission_statuses: VecDeque::from([status]),
                ..Default::default()
            },
            || send_turn(&payload()).unwrap(),
        );
        assert_eq!(permission_outcome(&mock), &json!({"outcome": "cancelled"}));
        assert_eq!(
            mock.events
                .iter()
                .any(|event| event["subtype"] == "permission_rejected"),
            status == "unknown",
        );
    }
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

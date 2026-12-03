use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use similar::{DiffOp, TextDiff};

#[derive(Default)]
pub struct Events {
    active: HashMap<String, Value>,
    ended: HashSet<String>,
}

impl Events {
    pub fn tool(&self, id: &str) -> Option<&Value> {
        self.active.get(id)
    }

    pub fn tool_ended(&self, id: &str) -> bool {
        self.ended.contains(id)
    }
    pub fn update(&mut self, update: &Value) -> Vec<Value> {
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        match kind {
            "agent_message_chunk" | "agent_thought_chunk" => {
                let content = &update["content"];
                if content["type"] != "text" {
                    return vec![];
                }
                let event_kind = if kind == "agent_message_chunk" {
                    "text"
                } else {
                    "thinking"
                };
                content["text"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .map(|text| json!({"kind": event_kind, "text": text}))
                    .into_iter()
                    .collect()
            }
            "tool_call" | "tool_call_update" => self.tool_update(update),
            "plan" => update["entries"]
                .as_array()
                .map(|entries| {
                    let todos: Vec<_> = entries
                        .iter()
                        .filter_map(|entry| {
                            let status = match entry["status"].as_str() {
                                Some("completed") => "done",
                                Some("in_progress") => "in_progress",
                                _ => "pending",
                            };
                            Some(json!({"content": entry["content"].as_str()?, "status": status}))
                        })
                        .collect();
                    json!({"kind": "todo", "todos": todos})
                })
                .into_iter()
                .collect(),
            _ => vec![],
        }
    }

    fn tool_update(&mut self, update: &Value) -> Vec<Value> {
        let Some(id) = update["toolCallId"].as_str().filter(|id| !id.is_empty()) else {
            return vec![];
        };
        if self.tool_ended(id) {
            return vec![];
        }
        let mut events = Vec::new();
        let tool = self.active.entry(id.to_owned()).or_insert_with(|| {
            events.push(json!({
                "kind": "tool_start", "tool_use_id": id,
                "name": update["name"].as_str()
                    .or_else(|| update["title"].as_str())
                    .unwrap_or("Antigravity tool"),
                "input": update.get("rawInput").cloned().filter(|value| !value.is_null())
                    .unwrap_or_else(|| json!({"locations": update["locations"]}))
            }));
            json!({})
        });
        merge_tool(tool, update);
        if let Some(content) = update["content"].as_array() {
            events.extend(content.iter().filter_map(file_diff));
        }
        let error = match tool["status"].as_str() {
            Some("completed") => None,
            Some("failed") => Some("Antigravity reported a tool failure"),
            _ => return events,
        };
        let content = tool["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry["content"]["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let output = if !content.is_empty() {
            Some(content)
        } else if tool["rawOutput"].is_null() {
            None
        } else {
            Some(
                tool["rawOutput"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| tool["rawOutput"].to_string()),
            )
        };
        events.push(json!({
            "kind": "tool_end", "tool_use_id": id, "output": output, "error": error
        }));
        self.active.remove(id);
        self.ended.insert(id.to_owned());
        events
    }
}

fn merge_tool(tool: &mut Value, update: &Value) {
    if let Some(fields) = update.as_object() {
        for (key, value) in fields {
            if value.is_null() && key != "rawInput" {
                continue;
            }
            tool[key] = value.clone();
        }
    }
}

fn file_diff(entry: &Value) -> Option<Value> {
    if entry["type"] != "diff" {
        return None;
    }
    let path = entry["path"].as_str()?;
    let new = entry["newText"].as_str()?;
    let old = entry["oldText"].as_str();
    let patch = TextDiff::from_lines(old.unwrap_or_default(), new);
    let mut added = 0;
    let mut removed = 0;
    for op in patch.ops() {
        match *op {
            DiffOp::Insert { new_len, .. } => added += new_len,
            DiffOp::Delete { old_len, .. } => removed += old_len,
            DiffOp::Replace {
                old_len, new_len, ..
            } => {
                added += new_len;
                removed += old_len;
            }
            DiffOp::Equal { .. } => {}
        }
    }
    let diff = patch.unified_diff().header(path, path).to_string();
    Some(json!({
        "kind": "file_diff", "path": path, "diff": diff,
        "created": old.is_none(), "added": added, "removed": removed
    }))
}

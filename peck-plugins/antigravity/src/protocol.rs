use std::time::Duration;
#[cfg(not(any(target_arch = "wasm32", test)))]
use std::time::Instant;

use serde_json::{Value, json};

use crate::events::Events;
use crate::{PERMISSION_DETAILS_LIMIT, host};

pub const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_GRACE: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(200);
const PERMISSION_TITLE_LIMIT: usize = 160;
const PERMISSION_DETAIL_FIELDS: [&str; 6] =
    ["kind", "name", "rawInput", "locations", "content", "_meta"];

// WASM and native unit tests count completed idle polls as elapsed time.
struct Clock {
    #[cfg(not(any(target_arch = "wasm32", test)))]
    started: Instant,
    #[cfg(any(target_arch = "wasm32", test))]
    idle: Duration,
}

impl Clock {
    fn new() -> Self {
        Self {
            #[cfg(not(any(target_arch = "wasm32", test)))]
            started: Instant::now(),
            #[cfg(any(target_arch = "wasm32", test))]
            idle: Duration::ZERO,
        }
    }

    fn elapsed(&self) -> Duration {
        #[cfg(not(any(target_arch = "wasm32", test)))]
        return self.started.elapsed();
        #[cfg(any(target_arch = "wasm32", test))]
        return self.idle;
    }

    fn observe_poll(&mut self, timed_out: bool) {
        #[cfg(not(any(target_arch = "wasm32", test)))]
        let _ = timed_out;
        #[cfg(any(target_arch = "wasm32", test))]
        if timed_out {
            self.idle += POLL_INTERVAL;
        }
    }
}
pub fn initialization() -> Value {
    json!({
        "protocolVersion": 1,
        "clientInfo": {"name": "peckboard", "title": "Peckboard"},
        "clientCapabilities": {}
    })
}

pub fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

#[derive(Debug)]
pub struct Failure {
    pub kind: &'static str,
    pub reason: String,
    pub stderr: Option<String>,
    pub exit_code: Option<i64>,
}

impl Failure {
    pub fn new(kind: &'static str, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
            stderr: None,
            exit_code: None,
        }
    }

    pub fn interrupted() -> Self {
        Self::new("interrupted", "interrupted")
    }

    fn rpc(method: &str, error: &Value) -> Self {
        match error["code"].as_i64() {
            Some(-32000) => Self::new(
                "auth_expired",
                "Antigravity authentication required. Sign in on the host with agy acp --login.",
            ),
            Some(-32800) => Self::interrupted(),
            code => {
                let kind = if matches!(method, "session/resume" | "session/load") {
                    "resume_failed"
                } else {
                    "unknown"
                };
                let message = error["message"].as_str().unwrap_or("unknown error");
                let message: String = message.chars().take(500).collect();
                Self::new(
                    kind,
                    format!("Antigravity {method} failed ({code:?}): {message}"),
                )
            }
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::new("unknown", message)
    }
}

enum PermissionSource {
    Bypass,
    Host(String),
}
struct PendingPermission {
    acp_request_id: Value,
    source: PermissionSource,
    tool_call_id: String,
    context: Value,
    title: String,
    allow_once: String,
    reject_once: Option<String>,
}
pub struct Client<'a> {
    session_id: &'a str,
    bypass_permissions: bool,
    pub acp_id: Option<String>,
    next_id: u64,
    events: Events,
    permissions: Vec<PendingPermission>,
}

impl<'a> Client<'a> {
    pub fn new(session_id: &'a str, bypass_permissions: bool) -> Self {
        Self {
            session_id,
            bypass_permissions,
            acp_id: None,
            next_id: 0,
            events: Events::default(),
            permissions: Vec::new(),
        }
    }

    pub fn emit(&self, event: Value) -> Result<(), String> {
        host::emit(&json!({"session_id": self.session_id, "event": event})).map(|_| ())
    }

    fn write(&self, frame: &Value) -> Result<(), String> {
        host::write_stdin(&json!({
            "session_id": self.session_id,
            "text": format!("{frame}\n")
        }))
        .map(|_| ())
    }

    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, Failure> {
        let result = self.call_inner(method, params, timeout);
        self.cancel_permissions();
        result
    }

    fn call_inner(
        &mut self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, Failure> {
        let prompt = method == "session/prompt";
        let mut clock = Clock::new();
        let mut last_permission_poll = Duration::ZERO;
        let mut cancelling: Option<(Duration, Failure)> = None;
        if self.stop_requested()? {
            return Err(Failure::interrupted());
        }
        self.next_id += 1;
        let id = self.next_id;
        self.write(&request(id, method, params))?;
        loop {
            if self.stop_requested()? {
                return Err(Failure::interrupted());
            }
            let elapsed = clock.elapsed();
            if cancelling
                .as_ref()
                .is_some_and(|(until, _)| elapsed >= *until)
                && let Some((_, failure)) = cancelling.take()
            {
                return Err(failure);
            }
            if cancelling.is_none() && timeout.is_some_and(|timeout| elapsed >= timeout) {
                let failure = Failure::new("timeout", format!("Antigravity {method} timed out"));
                if !prompt || self.cancel_prompt().is_err() {
                    return Err(failure);
                }
                self.cancel_permissions();
                cancelling = Some((clock.elapsed().saturating_add(CANCEL_GRACE), failure));
            }
            let waiting_for_permission = !self.permissions.is_empty();
            if !waiting_for_permission {
                last_permission_poll = elapsed;
            }
            let line = host::read_line(&json!({
                "session_id": self.session_id, "timeout_ms": POLL_INTERVAL.as_millis()
            }))?;
            clock.observe_poll(line["timeout"] == true);
            if line["stopped"] == true {
                return Err(Failure::interrupted());
            }
            if line["eof"] == true {
                let mut failure = if let Some((_, failure)) = cancelling.take() {
                    failure
                } else if self.stop_requested()? {
                    Failure::interrupted()
                } else {
                    Failure::new("exited_mid_turn", format!("agy acp exited during {method}"))
                };
                failure.exit_code = line["exit_code"].as_i64();
                failure.stderr = line["stderr"].as_str().map(str::to_owned);
                return Err(failure);
            }
            let frame = line["line"]
                .as_str()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .filter(|frame| frame["jsonrpc"] == "2.0");
            if let Some(frame) = frame {
                if frame["method"].is_string() {
                    self.agent_frame(&frame, prompt && cancelling.is_none())?;
                } else if frame["id"].as_u64() == Some(id) {
                    if let Some((_, failure)) = cancelling.take() {
                        return Err(failure);
                    }
                    if !frame["error"].is_null() {
                        return Err(Failure::rpc(method, &frame["error"]));
                    }
                    return frame.get("result").cloned().ok_or_else(|| {
                        Failure::new(
                            "unknown",
                            format!("Antigravity {method} response has no result"),
                        )
                    });
                }
            }
            let elapsed = clock.elapsed();
            if waiting_for_permission
                && !self.permissions.is_empty()
                && (line["timeout"] == true
                    || elapsed.saturating_sub(last_permission_poll) >= POLL_INTERVAL)
            {
                self.poll_permissions(&clock, timeout)?;
                last_permission_poll = elapsed;
            }
        }
    }

    fn stop_requested(&self) -> Result<bool, String> {
        Ok(host::should_stop(&json!({"session_id": self.session_id}))?["stop"] == true)
    }

    fn cancel_prompt(&self) -> Result<(), String> {
        self.write(&json!({
            "jsonrpc": "2.0", "method": "session/cancel",
            "params": {"sessionId": self.acp_id}
        }))
    }

    fn agent_frame(&mut self, frame: &Value, in_prompt: bool) -> Result<(), String> {
        let params = &frame["params"];
        let same_session = self
            .acp_id
            .as_deref()
            .is_some_and(|id| params["sessionId"].as_str() == Some(id));
        let id = frame.get("id").filter(|id| id.is_string() || id.is_i64());
        match (frame["method"].as_str(), id) {
            (Some("session/update"), None) if in_prompt && same_session => {
                let update = &params["update"];
                if matches!(
                    update["sessionUpdate"].as_str(),
                    Some("tool_call" | "tool_call_update")
                ) {
                    self.cancel_changed_permissions(update)?;
                }
                for event in self.events.update(&params["update"]) {
                    self.emit(event)?;
                }
            }
            (Some("session/request_permission"), Some(id)) => {
                if let Some(index) = self.permission_index(id) {
                    self.cancel_permission_at(index)?;
                } else if in_prompt && same_session {
                    self.request_permission(id, params)?;
                } else {
                    self.write(&permission_response(id, None))?;
                }
            }
            (Some("$/cancel_request"), None) => {
                if let Some(index) = self.permission_index(&params["requestId"]) {
                    self.cancel_permission_at(index)?;
                }
            }
            (_, Some(id)) => {
                self.write(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "Method not supported"}
                }))?;
            }
            _ => {}
        }
        Ok(())
    }

    fn permission_index(&self, id: &Value) -> Option<usize> {
        self.permissions
            .iter()
            .position(|pending| &pending.acp_request_id == id)
    }
    // Approval is scoped to the input and target shown before the tool runs.
    fn cancel_changed_permissions(&mut self, update: &Value) -> Result<(), String> {
        let mut index = 0;
        while let Some(pending) = self.permissions.get(index) {
            let changed = update["toolCallId"] == pending.tool_call_id
                && (matches!(
                    update["status"].as_str(),
                    Some("in_progress" | "completed" | "failed")
                ) || tool_field(update, None, "title")
                    .is_some_and(|title| title != &pending.title)
                    || PERMISSION_DETAIL_FIELDS.iter().any(|&field| {
                        let value = if field == "rawInput" {
                            update.get(field)
                        } else {
                            tool_field(update, None, field)
                        };
                        value.is_some_and(|value| value != &pending.context[field])
                    }));
            if changed {
                self.cancel_permission_at(index)?;
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    fn request_permission(&mut self, id: &Value, params: &Value) -> Result<(), String> {
        let call = &params["toolCall"];
        let call_id = call["toolCallId"]
            .as_str()
            .filter(|id| !id.trim().is_empty());
        if let Some(index) = self
            .permissions
            .iter()
            .position(|pending| Some(pending.tool_call_id.as_str()) == call_id)
        {
            self.cancel_permission_at(index)?;
        }
        let previous = call_id.and_then(|id| self.events.tool(id));
        if matches!(
            tool_field(call, previous, "status").and_then(Value::as_str),
            Some("in_progress" | "completed" | "failed")
        ) || call_id.is_some_and(|id| self.events.tool_ended(id))
        {
            return self.write(&permission_response(id, None));
        }
        let title = tool_field(call, previous, "title")
            .and_then(Value::as_str)
            .filter(|title| {
                !title.trim().is_empty()
                    && title.len() <= PERMISSION_TITLE_LIMIT
                    && !title.chars().any(invisible_control)
            });
        let options = &params["options"];
        let registered = (|| {
            let (Some(tool_call_id), Some(title)) = (call_id, title) else {
                return Err("the tool identity could not be displayed");
            };
            let allow_once = once_option(options, "allow_once")
                .ok_or("Antigravity did not offer an unambiguous Approve once option")?;
            let context = permission_context(call, previous)
                .ok_or("the tool arguments could not be displayed in full")?;
            let details = display_permission_context(&context)
                .ok_or("the full tool details exceed the approval display limit")?;
            let source = if self.bypass_permissions {
                PermissionSource::Bypass
            } else {
                let unavailable = "interactive approval is unavailable";
                let reply = host::permission_call(
                    "peckboard_provider_request_permission",
                    &json!({"session_id": self.session_id, "title": title, "details": details}),
                )
                .map_err(|_| unavailable)?;
                let request_id = reply["request_id"]
                    .as_str()
                    .filter(|id| !id.trim().is_empty())
                    .ok_or(unavailable)?;
                PermissionSource::Host(request_id.to_owned())
            };
            self.permissions.push(PendingPermission {
                acp_request_id: id.clone(),
                source,
                tool_call_id: tool_call_id.to_owned(),
                context,
                title: title.to_owned(),
                allow_once: allow_once.to_owned(),
                reject_once: once_option(options, "reject_once").map(str::to_owned),
            });
            Ok(())
        })();
        if let Err(reason) = registered {
            self.write(&permission_response(id, None))?;
            self.emit_permission_rejected(title, reason)?;
        }
        Ok(())
    }

    fn poll_permissions(
        &mut self,
        clock: &Clock,
        timeout: Option<Duration>,
    ) -> Result<(), Failure> {
        let mut index = 0;
        while let Some(pending) = self.permissions.get(index) {
            if self.stop_requested()? {
                return Err(Failure::interrupted());
            }
            if timeout.is_some_and(|timeout| clock.elapsed() >= timeout) {
                break;
            }
            let reply;
            let status = match &pending.source {
                PermissionSource::Bypass => Some("approve"),
                PermissionSource::Host(request_id) => {
                    reply =
                        self.permission_call("peckboard_provider_permission_status", request_id);
                    reply
                        .as_ref()
                        .ok()
                        .and_then(|reply| reply["status"].as_str())
                }
            };
            if self.stop_requested()? {
                return Err(Failure::interrupted());
            }
            if timeout.is_some_and(|timeout| clock.elapsed() >= timeout) {
                break;
            }
            let option = match status {
                Some("pending") => {
                    index += 1;
                    continue;
                }
                Some("approve") => Some(pending.allow_once.as_str()),
                Some("deny") => pending.reject_once.as_deref(),
                _ => None,
            };
            let unavailable = !matches!(status, Some("approve" | "deny" | "expired"));
            if unavailable {
                self.cancel_permission(pending);
            }
            self.write(&permission_response(&pending.acp_request_id, option))?;
            let pending = self.permissions.remove(index);
            if unavailable {
                self.emit_permission_rejected(
                    Some(&pending.title),
                    "interactive approval is unavailable",
                )?;
            }
        }
        Ok(())
    }

    fn permission_call(&self, method: &str, request_id: &str) -> Result<Value, String> {
        host::permission_call(
            method,
            &json!({"session_id": self.session_id, "request_id": request_id}),
        )
    }

    fn cancel_permission(&self, pending: &PendingPermission) {
        if let PermissionSource::Host(request_id) = &pending.source {
            let _ = self.permission_call("peckboard_provider_cancel_permission", request_id);
        }
    }

    fn cancel_permission_at(&mut self, index: usize) -> Result<(), String> {
        let pending = self.permissions.remove(index);
        self.cancel_permission(&pending);
        self.write(&permission_response(&pending.acp_request_id, None))
    }

    fn cancel_permissions(&mut self) {
        for pending in std::mem::take(&mut self.permissions) {
            self.cancel_permission(&pending);
            let _ = self.write(&permission_response(&pending.acp_request_id, None));
        }
    }

    fn emit_permission_rejected(&self, title: Option<&str>, reason: &str) -> Result<(), String> {
        let title = title.map_or_else(
            || "the Antigravity tool request".to_owned(),
            |title| format!("“{title}”"),
        );
        let text = format!("Peckboard automatically rejected {title} because {reason}.");
        self.emit(json!({"kind": "system", "subtype": "permission_rejected", "text": text}))
    }
}

fn once_option<'a>(options: &'a Value, kind: &str) -> Option<&'a str> {
    let options = options.as_array()?;
    let mut choices = options.iter().filter(|option| option["kind"] == kind);
    let id = choices.next()?["optionId"].as_str()?;
    if id.trim().is_empty()
        || choices.next().is_some()
        || options
            .iter()
            .filter(|option| option["optionId"] == id)
            .count()
            != 1
    {
        return None;
    }
    Some(id)
}

fn tool_field<'a>(call: &'a Value, previous: Option<&'a Value>, field: &str) -> Option<&'a Value> {
    if field == "rawInput" {
        // An explicit null clears the input. Only an omitted input inherits it.
        return call
            .get(field)
            .or_else(|| previous.and_then(|tool| tool.get(field)))
            .filter(|value| !value.is_null());
    }
    call.get(field)
        .filter(|value| !value.is_null())
        .or_else(|| {
            previous
                .and_then(|tool| tool.get(field))
                .filter(|value| !value.is_null())
        })
}

fn permission_context(call: &Value, previous: Option<&Value>) -> Option<Value> {
    let raw_input = tool_field(call, previous, "rawInput");
    let locations = tool_field(call, previous, "locations");
    let has_input = raw_input.is_some_and(|input| match input {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(values) => !values.is_empty(),
        _ => true,
    });
    let has_paths = match locations {
        None => false,
        Some(value) => {
            let paths = value.as_array()?;
            if !paths.iter().all(|location| {
                location["path"]
                    .as_str()
                    .is_some_and(|path| !path.trim().is_empty())
            }) {
                return None;
            }
            !paths.is_empty()
        }
    };
    if !has_input && !has_paths {
        return None;
    }

    Some(Value::Object(
        PERMISSION_DETAIL_FIELDS
            .into_iter()
            .filter_map(|field| {
                Some((field.to_owned(), tool_field(call, previous, field)?.clone()))
            })
            .collect(),
    ))
}

fn display_permission_context(context: &Value) -> Option<String> {
    // JSON escaping makes control characters visible without losing the original input.
    let serialized = context.to_string();
    let mut visible = String::new();
    use std::fmt::Write;
    for character in serialized.chars() {
        if invisible_control(character) {
            write!(visible, "\\u{:04x}", character as u32).ok()?;
        } else {
            visible.push(character);
        }
        if visible.len() > PERMISSION_DETAILS_LIMIT {
            return None;
        }
    }
    Some(visible)
}

fn invisible_control(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}'
        )
}
fn permission_response(id: &Value, option: Option<&str>) -> Value {
    let outcome = match option {
        Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
        None => json!({"outcome": "cancelled"}),
    };
    json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}})
}

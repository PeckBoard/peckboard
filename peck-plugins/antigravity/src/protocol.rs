use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

use serde_json::{Value, json};

use crate::events::Events;
use crate::host;

pub const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_GRACE: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(200);

// WASM has no std monotonic clock. Count completed idle polls there.
struct Clock {
    #[cfg(not(target_arch = "wasm32"))]
    started: Instant,
    #[cfg(target_arch = "wasm32")]
    idle: Duration,
}

impl Clock {
    fn new() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            started: Instant::now(),
            #[cfg(target_arch = "wasm32")]
            idle: Duration::ZERO,
        }
    }

    fn elapsed(&self) -> Duration {
        #[cfg(not(target_arch = "wasm32"))]
        return self.started.elapsed();
        #[cfg(target_arch = "wasm32")]
        return self.idle;
    }

    fn observe_poll(&mut self, timed_out: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = timed_out;
        #[cfg(target_arch = "wasm32")]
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

pub struct Client<'a> {
    session_id: &'a str,
    pub acp_id: Option<String>,
    next_id: u64,
    events: Events,
}

impl<'a> Client<'a> {
    pub fn new(session_id: &'a str) -> Self {
        Self {
            session_id,
            acp_id: None,
            next_id: 0,
            events: Events::default(),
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
        let prompt = method == "session/prompt";
        let mut clock = Clock::new();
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
                cancelling = Some((clock.elapsed().saturating_add(CANCEL_GRACE), failure));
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
            let Some(raw) = line["line"].as_str().filter(|raw| !raw.trim().is_empty()) else {
                continue;
            };
            let Ok(frame) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            if frame["jsonrpc"] != "2.0" {
                continue;
            }
            if frame["method"].is_string() {
                self.agent_frame(&frame, prompt && cancelling.is_none())?;
                continue;
            }
            if frame["id"].as_u64() != Some(id) {
                continue;
            }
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
                for event in self.events.update(&params["update"]) {
                    self.emit(event)?;
                }
            }
            (Some("session/request_permission"), Some(id)) => {
                let visible = in_prompt && same_session;
                let option = if visible {
                    reject_once(&params["options"])
                } else {
                    None
                };
                self.write(&permission_response(id, option))?;
                if visible {
                    self.emit_permission_denied(params)?;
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

    fn emit_permission_denied(&self, params: &Value) -> Result<(), String> {
        let call = &params["toolCall"];
        let previous = call["toolCallId"]
            .as_str()
            .and_then(|id| self.events.tool(id));
        let title = call["title"]
            .as_str()
            .or_else(|| previous.and_then(|tool| tool["title"].as_str()))
            .filter(|title| !title.trim().is_empty());
        let text = match title {
            Some(title) => {
                let title: String = title.chars().take(160).collect();
                format!("Antigravity requested permission for “{title}”. Peckboard denied the request because interactive approval is unavailable.")
            }
            None => "Peckboard denied an Antigravity tool request because interactive approval is unavailable.".to_owned(),
        };
        self.emit(json!({"kind": "system", "subtype": "permission_denied", "text": text}))
    }
}

fn reject_once(options: &Value) -> Option<&str> {
    let options = options.as_array()?;
    let mut rejects = options
        .iter()
        .filter(|option| option["kind"] == "reject_once");
    let id = rejects.next()?["optionId"].as_str()?;
    if id.is_empty()
        || rejects.next().is_some()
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

fn permission_response(id: &Value, option: Option<&str>) -> Value {
    let outcome = match option {
        Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
        None => json!({"outcome": "cancelled"}),
    };
    json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}})
}

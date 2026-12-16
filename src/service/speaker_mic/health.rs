//! Per-speaker microphone health, shown on the speaker's settings row: is the
//! hub connected, and the latest problem in plain words, so a failure such as
//! a speech server without a speech-to-text model is visible without reading
//! the server log. In memory only; a restart starts every speaker clean.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use serde::Serialize;

/// Longest problem text kept (server errors can carry long bodies).
const MAX_PROBLEM_CHARS: usize = 300;

/// Which step a problem came from; that step working again clears it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Reaching the speaker's hub WebSocket.
    Hub,
    /// Turning a phrase into text on the speech server.
    Speech,
    /// Handing a matched request to its assistant.
    Turn,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct MicHealth {
    /// `connecting`, `connected` or `failed`.
    pub hub: &'static str,
    pub problem: Option<String>,
    pub problem_step: Option<Step>,
    /// RFC 3339.
    pub problem_at: Option<String>,
    /// When the mic last heard a phrase (RFC 3339).
    pub last_heard_at: Option<String>,
}

static HEALTH: LazyLock<Mutex<HashMap<String, MicHealth>>> = LazyLock::new(Default::default);

fn with<R>(id: &str, f: impl FnOnce(&mut MicHealth) -> R) -> R {
    let mut map = HEALTH.lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(id.to_string()).or_insert_with(|| MicHealth {
        hub: "connecting",
        ..Default::default()
    });
    f(entry)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// The mic health of speaker `id`, `None` when its mic is not running.
pub fn get(id: &str) -> Option<MicHealth> {
    HEALTH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .cloned()
}

/// Hub state changed. `connected` clears a hub problem; `failed` records one.
pub(crate) fn hub(id: &str, state: &'static str, problem: Option<String>) {
    with(id, |h| {
        h.hub = state;
        match problem {
            Some(p) => set(h, Step::Hub, p),
            None if state == "connected" => clear_step(h, Step::Hub),
            None => {}
        }
    });
}

/// `step` failed with `problem`.
pub(crate) fn problem(id: &str, step: Step, problem: String) {
    with(id, |h| set(h, step, problem));
}

/// `step` worked: drop its problem, if it was the latest one.
pub(crate) fn ok(id: &str, step: Step) {
    with(id, |h| clear_step(h, step));
}

/// The mic heard a phrase.
pub(crate) fn heard(id: &str) {
    with(id, |h| h.last_heard_at = Some(now()));
}

/// The mic stopped (turned off, speaker deleted or changed).
pub(crate) fn clear(id: &str) {
    HEALTH.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
}

fn set(h: &mut MicHealth, step: Step, problem: String) {
    let mut text: String = problem.chars().take(MAX_PROBLEM_CHARS).collect();
    if text.len() < problem.len() {
        text.push('…');
    }
    h.problem = Some(text);
    h.problem_step = Some(step);
    h.problem_at = Some(now());
}

fn clear_step(h: &mut MicHealth, step: Step) {
    if h.problem_step == Some(step) {
        h.problem = None;
        h.problem_step = None;
        h.problem_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_mic_health_records_and_clears_problems_by_step() {
        let id = "health-test-speaker";
        clear(id);
        assert!(get(id).is_none());

        hub(id, "connecting", None);
        assert_eq!(get(id).unwrap().hub, "connecting");

        hub(
            id,
            "failed",
            Some("Can't reach the speaker's hub: refused".into()),
        );
        let h = get(id).unwrap();
        assert_eq!(h.hub, "failed");
        assert_eq!(h.problem_step, Some(Step::Hub));

        hub(id, "connected", None);
        let h = get(id).unwrap();
        assert_eq!(h.hub, "connected");
        assert!(
            h.problem.is_none(),
            "a connected hub clears the hub problem"
        );

        heard(id);
        problem(id, Step::Speech, "x".repeat(1000));
        let h = get(id).unwrap();
        assert!(h.last_heard_at.is_some());
        assert_eq!(
            h.problem.as_ref().unwrap().chars().count(),
            MAX_PROBLEM_CHARS + 1
        );

        // Another step working leaves the speech problem; speech working clears it.
        ok(id, Step::Turn);
        assert!(get(id).unwrap().problem.is_some());
        ok(id, Step::Speech);
        assert!(get(id).unwrap().problem.is_none());

        clear(id);
        assert!(get(id).is_none());
    }
}

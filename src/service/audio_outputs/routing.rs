//! Which speaker a turn's reply belongs to.
//!
//! A reply plays on the speaker that heard the turn, and only then: typed
//! chat, scheduled tasks and browser voice answer through the browser. The
//! origin travels with the turn's [`UserMessage`] to the dispatch chokepoint
//! (`SessionManager::send_message_locked`), which records it here as the
//! session's current turn; `provider::agent::emit_event` stamps it on that
//! turn's agent events, and `replies::complete` routes only from the stamp.
//!
//! A speaker turn sent while the assistant is busy waits in the durable
//! queue like any message. Its speaker is kept here by queue row, and the
//! drain never merges a speaker row with another row — so two speakers
//! talking to one assistant each get their own turn and their own reply.
//! This map is memory only: after a restart a still-queued speaker turn is
//! an ordinary message (merged, answered in the browser).
//!
//! [`UserMessage`]: crate::provider::message::UserMessage

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

/// Session id → speaker of the turn running (or last run) in it. Absent =
/// the turn did not come from a speaker.
static TURNS: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

/// (session id, queue row id) → speaker of a queued speaker turn.
static QUEUED: LazyLock<Mutex<HashMap<(String, i64), String>>> = LazyLock::new(Default::default);

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A new turn was dispatched into `session_id`, from `audio_output_id`'s
/// microphone or (None) from anywhere else.
pub fn begin_turn(session_id: &str, audio_output_id: Option<&str>) {
    let mut turns = lock(&TURNS);
    match audio_output_id {
        Some(id) => {
            turns.insert(session_id.to_owned(), id.to_owned());
        }
        None => {
            turns.remove(session_id);
        }
    }
}

/// The speaker whose turn `session_id` is answering, if any.
pub fn turn_output(session_id: &str) -> Option<String> {
    lock(&TURNS).get(session_id).cloned()
}

/// Queue row `row_id` of `session_id` is a turn heard by `audio_output_id`.
pub fn note_queued(session_id: &str, row_id: i64, audio_output_id: &str) {
    lock(&QUEUED).insert((session_id.to_owned(), row_id), audio_output_id.to_owned());
}

/// The speaker of queue row `row_id`, if it is a speaker turn.
pub fn queued_output(session_id: &str, row_id: i64) -> Option<String> {
    lock(&QUEUED).get(&(session_id.to_owned(), row_id)).cloned()
}

/// Queue row `row_id` was delivered or removed.
pub fn forget_queued(session_id: &str, row_id: i64) {
    lock(&QUEUED).remove(&(session_id.to_owned(), row_id));
}

/// How many rows from the head of a queue go out as the next turn: a
/// speaker row alone, otherwise every row before the first speaker row
/// (ordinary messages still merge, as before).
pub fn next_batch_len(speakers: &[Option<String>]) -> usize {
    match speakers.first() {
        None => 0,
        Some(Some(_)) => 1,
        Some(None) => speakers
            .iter()
            .position(Option::is_some)
            .unwrap_or(speakers.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_rows_never_merge() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(next_batch_len(&[]), 0);
        assert_eq!(next_batch_len(&[None, None]), 2);
        assert_eq!(next_batch_len(&[None, s("a"), None]), 1);
        assert_eq!(next_batch_len(&[s("a"), s("b")]), 1);
        assert_eq!(next_batch_len(&[s("a"), None]), 1);
    }

    #[test]
    fn turn_and_queue_routes_are_per_session() {
        begin_turn("routing-test-s1", Some("spk"));
        assert_eq!(turn_output("routing-test-s1").as_deref(), Some("spk"));
        assert_eq!(turn_output("routing-test-s2"), None);
        begin_turn("routing-test-s1", None);
        assert_eq!(turn_output("routing-test-s1"), None);
        note_queued("routing-test-s1", 7, "spk");
        assert_eq!(queued_output("routing-test-s1", 7).as_deref(), Some("spk"));
        assert_eq!(queued_output("routing-test-s2", 7), None);
        forget_queued("routing-test-s1", 7);
        assert_eq!(queued_output("routing-test-s1", 7), None);
    }
}

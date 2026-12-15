//! Speaker microphones: core holds ONE hub WebSocket per speaker with
//! `mic_enabled`, detects speech, transcribes it, and matches the start of
//! the transcript against every assistant's `wake_phrase`. A match becomes a
//! user turn in that assistant's ONE voice conversation, tagged with the
//! speaker that heard it; that turn's reply plays on that speaker.
//!
//! Interface used by other modules (stable; bodies filled in by the
//! listener work):
//! - [`start`]: boot entry point, skipped under `PECKBOARD_NO_RESUME`.
//! - [`turn_finished`]: the reply path reports the end of a speaker turn's
//!   reply, which opens the follow-up window and sets the ring back.

use std::sync::Arc;

use crate::state::AppState;

/// Boot entry: keep one hub link per mic-enabled speaker, following
/// speaker settings changes. Returns immediately (spawns its own tasks).
pub fn start(_state: Arc<AppState>) {}

/// A reply to a speaker turn is done on `audio_output_id`. `spoke` is true
/// when audio reached the speaker (it then sets speaking/idle itself), false
/// when nothing was spoken (send `idle`). Non-blocking; safe to call from
/// any task.
pub fn turn_finished(_audio_output_id: &str, _session_id: &str, _spoke: bool) {}

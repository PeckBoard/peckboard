//! Speaker playback belongs to persisted replies, never browser POSTs.
//! Receipts live alongside reply events and use deterministic IDs. A crash
//! after a send cannot cause a reconnect/retry to send that audio again.
use anyhow::Context;
use diesel::prelude::*;
use diesel::sql_types::{BigInt, Text};
use serde_json::{Value, json};

use crate::db::{Db, models::Event, schema::events};
use crate::ws::broadcaster::{Broadcaster, WsEvent};

// RAII clears the voice gate even when a provider task is interrupted.
struct SpeakerActivity(String);
impl SpeakerActivity {
    fn start(session: &str) -> Self {
        crate::service::voice_gate::note_activity(
            session,
            crate::service::voice_gate::Activity::TtsStart,
        );
        Self(session.to_owned())
    }
}
impl Drop for SpeakerActivity {
    fn drop(&mut self) {
        crate::service::voice_gate::note_activity(
            &self.0,
            crate::service::voice_gate::Activity::TtsEnd,
        );
    }
}

// Preserve captions/echo suppression and the existing wire shape for ordinary
// replies. Each clip is at most 500 characters; large replies carry references
// instead of duplicating an unbounded transcript in stored/live receipts.
fn include_short_clips(data: &mut Value, clips: &[String]) {
    if clips.len() <= super::MAX_CLIPS {
        data["clips"] = json!(clips);
    }
}

fn receipt_id(kind: &str, reply_id: &str) -> String {
    format!("{kind}:{reply_id}")
}

/// Insert one receipt atomically; UNIQUE(id) arbitrates concurrent claimants.
async fn receipt(
    db: &Db,
    session: &str,
    reply: &str,
    kind: &str,
    data: Value,
) -> anyhow::Result<Option<Event>> {
    let data = data.to_string();
    anyhow::ensure!(
        data.len() <= crate::service::tool_images::MAX_WS_EVENT_DATA_BYTES,
        "speaker receipt exceeds event payload budget"
    );
    let id = receipt_id(kind, reply);
    let session = session.to_owned();
    let kind = kind.to_owned();
    db.with_conn(move |conn| {
        let inserted = diesel::sql_query(
            "INSERT INTO events (id, session_id, seq, ts, kind, data)
             SELECT ?, ?, COALESCE((SELECT MAX(seq) FROM events WHERE session_id = ?), 0) + 1, ?, ?, ?
             ON CONFLICT(id) DO NOTHING",
        )
        .bind::<Text, _>(&id)
        .bind::<Text, _>(&session)
        .bind::<Text, _>(&session)
        .bind::<BigInt, _>(chrono::Utc::now().timestamp_millis())
        .bind::<Text, _>(&kind)
        .bind::<Text, _>(&data)
        .execute(conn)?;
        if inserted == 0 { return Ok(None); }
        Ok(Some(events::table.find(id).select(Event::as_select()).first(conn)?))
    }).await
}

// Proof token: bearer claimed this persisted reply before any external send.
// See complete() for an example.
struct ReplyClaim {
    session_id: String,
    reply_id: String,
}

impl ReplyClaim {
    async fn acquire(
        db: &Db,
        broadcaster: &Broadcaster,
        session: &str,
        reply: &str,
        clips: &[String],
    ) -> anyhow::Result<Option<Self>> {
        // Captions/echo suppression retain all speaker-bound text within the
        // existing total budget. Larger replies show only a short preview.
        let preview = if clips.iter().map(|clip| clip.chars().count()).sum::<usize>()
            <= super::MAX_CLIPS * 500
        {
            clips.join(" ")
        } else {
            clips.first().cloned().unwrap_or_default()
        };
        let mut data = json!({"reply_id": reply, "clip_count": clips.len(), "preview": preview});
        include_short_clips(&mut data, clips);
        Ok(receipt(db, session, reply, "audio-output-start", data)
            .await?
            .map(|event| {
                broadcast(broadcaster, &event);
                Self {
                    session_id: session.to_owned(),
                    reply_id: reply.to_owned(),
                }
            }))
    }
}

/// Snapshot only this reply, including providers that reuse a process and emit
/// no new agent-start. The first top-level text event is its canonical identity.
/// A `user` event is no boundary: a message sent mid-turn waits in the queue
/// for a turn of its own, so text after it still answers this turn.
async fn reply_text(db: &Db, end: &Event) -> anyhow::Result<Vec<Event>> {
    let session = end.session_id.clone();
    let seq = end.seq;
    db.read(move |conn| {
        let boundary: Option<i32> = events::table
            .filter(events::session_id.eq(&session))
            .filter(events::seq.lt(seq))
            .filter(events::kind.eq_any(["agent-start", "agent-end", "agent-crashed", "interrupt"]))
            .select(diesel::dsl::max(events::seq))
            .first(conn)?;
        Ok(events::table
            .filter(events::session_id.eq(session))
            .filter(events::seq.gt(boundary.unwrap_or(0)))
            .filter(events::seq.lt(seq))
            .filter(events::kind.eq("agent-text"))
            .order(events::seq.asc())
            .select(Event::as_select())
            .load(conn)?)
    })
    .await
}

// Both live completion and fallback decode the same persisted source. Browser
// copies may be truncated to fit WS frames; they cannot authorize speech.
fn top_level_data(event: &Event) -> Option<Value> {
    let data: Value = serde_json::from_str(&event.data).ok()?;
    if data.get("parent_tool_use_id").is_some_and(|v| !v.is_null())
        || data.get("parentToolUseId").is_some_and(|v| !v.is_null())
    {
        return None;
    }
    Some(data)
}

async fn fallback_clips(
    db: &Db,
    session: &str,
    reply: &str,
    result: &Value,
) -> anyhow::Result<Vec<String>> {
    // Read receipts written before compact references were introduced too.
    if let Some(legacy) = result.get("clips") {
        return Ok(serde_json::from_value(legacy.clone())?);
    }
    let end = db
        .get_event(
            result["end_id"]
                .as_str()
                .context("missing speaker reply boundary")?,
        )
        .await?
        .context("speaker reply boundary no longer exists")?;
    anyhow::ensure!(
        end.session_id == session && end.kind == "agent-end",
        "invalid speaker reply boundary"
    );
    let source = reply_text(db, &end).await?;
    let top: Vec<_> = source
        .iter()
        .filter_map(|event| top_level_data(event).map(|data| (event, data)))
        .collect();
    anyhow::ensure!(
        top.first().is_some_and(|(event, _)| event.id == reply),
        "speaker reply no longer exists"
    );
    let text: String = top
        .iter()
        .filter_map(|(_, data)| data["text"].as_str())
        .collect();
    let clips = clips(&text);
    anyhow::ensure!(
        result["clip_count"].as_u64() == Some(clips.len() as u64),
        "speaker reply changed"
    );
    Ok(clips)
}
fn broadcast(broadcaster: &Broadcaster, event: &Event) {
    let mut data = serde_json::from_str::<Value>(&event.data).unwrap_or_default();
    if event.data.len() > crate::service::tool_images::MAX_WS_EVENT_DATA_BYTES {
        crate::service::tool_images::cap_ws_event_data(&mut data);
    }
    broadcaster.broadcast(WsEvent {
        event_type: "event".into(),
        session_id: event.session_id.clone(),
        data: json!({"id": event.id, "seq": event.seq, "ts": event.ts, "kind": event.kind,
            "data": data}),
    });
}

/// The speaker that heard a turn learns its reply is over (`spoke`: audio
/// may have reached it). Tests observe the calls through [`test_hook`].
pub fn finish_speaker_turn(audio_output_id: &str, session_id: &str, spoke: bool) {
    #[cfg(test)]
    test_hook::record(audio_output_id, session_id, spoke);
    crate::service::speaker_mic::turn_finished(audio_output_id, session_id, spoke);
}

#[cfg(test)]
pub(crate) mod test_hook {
    use std::sync::Mutex;

    static CALLS: Mutex<Vec<(String, String, bool)>> = Mutex::new(Vec::new());

    pub(super) fn record(output: &str, session: &str, spoke: bool) {
        CALLS.lock().unwrap_or_else(|e| e.into_inner()).push((
            output.to_owned(),
            session.to_owned(),
            spoke,
        ));
    }

    /// `(audio_output_id, spoke)` of every finished speaker turn of `session`.
    pub(crate) fn finished(session: &str) -> Vec<(String, bool)> {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, s, _)| s == session)
            .map(|(o, _, spoke)| (o.clone(), *spoke))
            .collect()
    }
}

fn stamped_output(data: &Value) -> Option<String> {
    data.get("audio_output_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Called directly after persistence of agent-end, even with no WS subscribers.
/// Plays the reply on the speaker stamped on it, which is the speaker that
/// heard the turn; an unstamped or null reply belongs to the browser. A
/// speaker turn always ends with [`finish_speaker_turn`] once its reply was
/// delivered or failed (or had nothing to say), unless another claimant
/// already owns the reply.
pub async fn complete(db: &Db, broadcaster: &Broadcaster, end: &Event) -> anyhow::Result<()> {
    let Some(assistant) = db.assistant_for_session(&end.session_id).await? else {
        return Ok(());
    };
    let text_events = reply_text(db, end).await?;
    let top: Vec<_> = text_events
        .iter()
        .filter_map(|event| top_level_data(event).map(|data| (event, data)))
        .collect();
    // Routing is stamped at emission. Later setting changes must not make
    // browsers and the server choose different outputs for this reply.
    let output_id = match top.first() {
        Some((_, data)) => stamped_output(data),
        None => top_level_data(end).as_ref().and_then(stamped_output),
    };
    let Some(output_id) = output_id else {
        return Ok(());
    };
    match play(db, broadcaster, end, &assistant, &top, &output_id).await {
        Ok(Some(spoke)) => {
            finish_speaker_turn(&output_id, &end.session_id, spoke);
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) => {
            finish_speaker_turn(&output_id, &end.session_id, false);
            Err(error)
        }
    }
}

/// Deliver one speaker reply. `Some(spoke)` when this call owned the reply,
/// `None` when another claimant did.
async fn play(
    db: &Db,
    broadcaster: &Broadcaster,
    end: &Event,
    assistant: &crate::db::models::Assistant,
    top: &[(&Event, Value)],
    output_id: &str,
) -> anyhow::Result<Option<bool>> {
    let Some((first, _)) = top.first() else {
        return Ok(Some(false));
    };
    let text: String = top
        .iter()
        .filter_map(|(_, data)| data["text"].as_str())
        .collect();
    let clips = clips(&text);
    if clips.is_empty() {
        return Ok(Some(false));
    }
    let Some(claim) =
        ReplyClaim::acquire(db, broadcaster, &end.session_id, &first.id, &clips).await?
    else {
        return Ok(None);
    };
    let activity = SpeakerActivity::start(&claim.session_id);
    let delivery = deliver(
        db,
        &claim,
        output_id,
        assistant.voice.as_deref(),
        assistant.speech_rate as f32,
        &clips,
    )
    .await;
    drop(activity);
    let (played, played_clips, ambiguous_clips, error) = match delivery {
        Ok(count) => (true, count, 0, None),
        Err(failure) => (
            false,
            failure.acknowledged_clips,
            failure.ambiguous_clips,
            Some(
                crate::service::tool_images::truncate_with_marker(&failure.error.to_string(), 1024)
                    .unwrap_or_else(|| failure.error.to_string()),
            ),
        ),
    };
    // Audio may have reached the speaker: acknowledged or possibly delivered.
    let spoke = played_clips.saturating_add(ambiguous_clips) > 0;
    let mut data = json!({
        "reply_id": claim.reply_id, "assistant_id": assistant.id, "end_id": end.id,
        "clip_count": clips.len(), "played": played, "played_clips": played_clips,
        "spoken_text": clips[..played_clips.saturating_add(ambiguous_clips).min(clips.len())].join(" "),
        "ambiguous_clips": ambiguous_clips, "error": error,
    });
    include_short_clips(&mut data, &clips);
    if let Some(result) = receipt(
        db,
        &claim.session_id,
        &claim.reply_id,
        "audio-output-result",
        data,
    )
    .await?
    {
        broadcast(broadcaster, &result);
    }
    Ok(Some(spoke))
}

async fn deliver(
    db: &Db,
    _claim: &ReplyClaim,
    output_id: &str,
    voice: Option<&str>,
    speech_rate: f32,
    clips: &[String],
) -> Result<usize, super::PushFailure> {
    let output = db
        .get_audio_output(output_id)
        .await
        .and_then(|row| row.context("speaker no longer exists"))
        .map_err(super::PushFailure::unsent)?;
    // Keep the existing total text budget (32 maximum-sized clips), while
    // allowing more than 32 short sentences. Oversized replies remain intact
    // in the source events and take the single-owner browser fallback.
    if clips.iter().map(|clip| clip.chars().count()).sum::<usize>() > super::MAX_CLIPS * 500 {
        return Err(super::PushFailure::unsent(anyhow::anyhow!(
            "Speech synthesis reply too long for speaker"
        )));
    }
    let mut wavs = Vec::new();
    for batch in clips.chunks(super::MAX_CLIPS) {
        wavs.extend(
            super::synthesize_with_db(db, db.data_dir(), voice, Some(speech_rate), batch)
                .await
                .map_err(|e| {
                    super::PushFailure::unsent(anyhow::anyhow!("Speech synthesis unavailable: {e}"))
                })?,
        );
    }
    super::push_wavs(&output, &wavs).await
}

/// Only a persisted failure authorizes browser speech, and only one claimant
/// receives unsent clips. Retrying a lost response never reauthorizes speech.
pub async fn claim_fallback(db: &Db, session: &str, reply: &str) -> anyhow::Result<Option<Value>> {
    let Some(event) = db
        .get_event(&receipt_id("audio-output-result", reply))
        .await?
    else {
        return Ok(None);
    };
    if event.session_id != session {
        return Ok(None);
    }
    let result: Value = serde_json::from_str(&event.data)?;
    let clips = fallback_clips(db, session, reply, &result).await?;
    let sent = result["played_clips"].as_u64().unwrap_or(0) as usize;
    let ambiguous = result["ambiguous_clips"].as_u64().unwrap_or(0) as usize;
    let fallback_from = sent.saturating_add(ambiguous).min(clips.len());
    let granted = result["played"] == false
        && fallback_from < clips.len()
        && receipt(
            db,
            session,
            reply,
            "audio-output-fallback-claimed",
            json!({"reply_id": reply}),
        )
        .await?
        .is_some();
    Ok(Some(
        json!({"granted": granted, "remaining": if granted { &clips[fallback_from..] } else { &[] },
        "played": result["played"], "played_clips": sent,
        "ambiguous_clips": ambiguous, "error": result["error"]}),
    ))
}

/// Clean whole reply before chunking (code fences may cross streamed chunks).
/// Keep pronunciation hints intact, and enforce Kokoro's Unicode character cap.
fn clips(text: &str) -> Vec<String> {
    use regex::{Captures, Regex};
    let mut text = Regex::new(r"(?s)```.*?(?:```|$)")
        .unwrap()
        .replace_all(text, " code block ")
        .into_owned();
    text = Regex::new(r"!?\[([^\]\n]*)\]\(([^)\n]*)\)")
        .unwrap()
        .replace_all(&text, |c: &Captures<'_>| {
            if c[2].starts_with('/') && c[2].ends_with('/') {
                c[0].to_string()
            } else {
                c[1].to_string()
            }
        })
        .into_owned();
    text = Regex::new(r"https?://\S+")
        .unwrap()
        .replace_all(&text, " link ")
        .into_owned();
    text = Regex::new(r"(?m)^\s*(?:#{1,6}|>|[-*+]|\d+\.)\s+")
        .unwrap()
        .replace_all(&text, "")
        .into_owned();
    text = text.replace(['`', '*', '_', '~', '|'], "");
    let mut result = Vec::new();
    let mut clip = String::new();
    for word in text.split_whitespace() {
        if !clip.is_empty() && clip.chars().count() + 1 + word.chars().count() > 500 {
            result.push(std::mem::take(&mut clip));
        }
        // A single oversized token still needs bounded requests.
        for c in word.chars() {
            if clip.chars().count() == 500 {
                result.push(std::mem::take(&mut clip));
            }
            clip.push(c);
        }
        if word.ends_with(['.', '!', '?', '…', ':', ';']) {
            result.push(std::mem::take(&mut clip));
        } else {
            clip.push(' ');
        }
    }
    if !clip.trim().is_empty() {
        result.push(clip.trim().to_owned());
    }
    result.into_iter().map(|s| s.trim().to_owned()).collect()
}

#[cfg(test)]
#[path = "replies_tests.rs"]
mod tests;

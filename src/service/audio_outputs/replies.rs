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
        .bind::<Text, _>(data.to_string())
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
        Ok(receipt(
            db,
            session,
            reply,
            "audio-output-start",
            json!({"reply_id": reply, "clips": clips}),
        )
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
async fn reply_text(db: &Db, end: &Event) -> anyhow::Result<Vec<Event>> {
    let session = end.session_id.clone();
    let seq = end.seq;
    db.read(move |conn| {
        let boundary: Option<i32> = events::table
            .filter(events::session_id.eq(&session))
            .filter(events::seq.lt(seq))
            .filter(events::kind.eq_any([
                "user",
                "agent-start",
                "agent-end",
                "agent-crashed",
                "interrupt",
            ]))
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

fn broadcast(broadcaster: &Broadcaster, event: &Event) {
    broadcaster.broadcast(WsEvent {
        event_type: "event".into(),
        session_id: event.session_id.clone(),
        data: json!({"id": event.id, "seq": event.seq, "ts": event.ts, "kind": event.kind,
            "data": serde_json::from_str::<Value>(&event.data).unwrap_or_default()}),
    });
}

/// Called directly after persistence of agent-end, even with no WS subscribers.
pub async fn complete(db: &Db, broadcaster: &Broadcaster, end: &Event) -> anyhow::Result<()> {
    let Some(assistant) = db.assistant_for_session(&end.session_id).await? else {
        return Ok(());
    };
    let text_events = reply_text(db, end).await?;
    let top: Vec<_> = text_events
        .iter()
        .filter_map(|event| {
            let data: Value = serde_json::from_str(&event.data).ok()?;
            if data.get("parent_tool_use_id").is_some_and(|v| !v.is_null())
                || data.get("parentToolUseId").is_some_and(|v| !v.is_null())
            {
                return None;
            }
            Some((event, data))
        })
        .collect();
    let Some((first, first_data)) = top.first() else {
        return Ok(());
    };
    // Routing is stamped on text at emission. Later setting changes must not
    // make browsers and the server choose different outputs for this reply.
    let output_id = if first_data.get("audio_output_id").is_some() {
        first_data["audio_output_id"].as_str()
    } else {
        assistant.audio_output_id.as_deref()
    };
    let Some(output_id) = output_id else {
        return Ok(());
    };
    let text: String = top
        .iter()
        .filter_map(|(_, data)| data["text"].as_str())
        .collect();
    let clips = clips(&text);
    if clips.is_empty() {
        return Ok(());
    }
    let Some(claim) =
        ReplyClaim::acquire(db, broadcaster, &end.session_id, &first.id, &clips).await?
    else {
        return Ok(());
    };
    let activity = SpeakerActivity::start(&claim.session_id);
    let delivery = deliver(db, &claim, output_id, assistant.voice.as_deref(), &clips).await;
    drop(activity);
    let (played, played_clips, ambiguous_clips, error) = match delivery {
        Ok(count) => (true, count, 0, None),
        Err(failure) => (
            false,
            failure.acknowledged_clips,
            failure.ambiguous_clips,
            Some(failure.error.to_string()),
        ),
    };
    if let Some(result) = receipt(
        db,
        &claim.session_id,
        &claim.reply_id,
        "audio-output-result",
        json!({
            "reply_id": claim.reply_id, "assistant_id": assistant.id,
            "clips": clips, "played": played, "played_clips": played_clips,
            "ambiguous_clips": ambiguous_clips, "error": error,
        }),
    )
    .await?
    {
        broadcast(broadcaster, &result);
    }
    Ok(())
}

async fn deliver(
    db: &Db,
    _claim: &ReplyClaim,
    output_id: &str,
    voice: Option<&str>,
    clips: &[String],
) -> Result<usize, super::PushFailure> {
    let output = db
        .get_audio_output(output_id)
        .await
        .and_then(|row| row.context("speaker no longer exists"))
        .map_err(super::PushFailure::unsent)?;
    let wavs = super::synthesize_with_db(db, db.data_dir(), voice, None, clips)
        .await
        .map_err(|e| {
            super::PushFailure::unsent(anyhow::anyhow!("Speech synthesis unavailable: {e}"))
        })?;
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
    let clips = result["clips"]
        .as_array()
        .context("invalid speaker result")?;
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

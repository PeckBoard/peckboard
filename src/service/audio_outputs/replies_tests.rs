use super::*;
use crate::db::models::{AudioOutput, NewFolder, NewSession};
use crate::provider::{agent::emit_event, stream::ProviderEvent};
use crate::service::audio_outputs::routing;

/// An assistant session `sid` and an HTTP speaker `speaker` that refuses
/// connections. Each test uses its own session id: the turn route is
/// process-wide state.
async fn fixture(sid: &str) -> Db {
    let db = Db::in_memory().unwrap();
    db.create_folder(NewFolder {
        id: "f".into(),
        name: "f".into(),
        path: ".".into(),
        created_at: String::new(),
    })
    .await
    .unwrap();
    db.create_session(NewSession {
        id: sid.into(),
        name: "Assistant".into(),
        folder_id: "f".into(),
        expert_kind: Some("voice".into()),
        is_expert: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let assistant = db.default_assistant().await.unwrap();
    db.set_assistant_session(&assistant.id, Some(sid))
        .await
        .unwrap();
    db.create_audio_output(AudioOutput {
        id: "speaker".into(),
        name: "Speaker".into(),
        kind: "http_wav".into(),
        address: "http://127.0.0.1:1/play".into(),
        sample_rate: 24_000,
        volume: 1.0,
        allow_public_address: false,
        created_at: String::new(),
        updated_at: String::new(),
        mic_enabled: false,
        hub_url: None,
        hub_token: None,
        eq_bass_db: 0.0,
        eq_mid_db: 0.0,
        eq_treble_db: 0.0,
    })
    .await
    .unwrap();
    db
}

async fn text(db: &Db, broadcaster: &Broadcaster, sid: &str, text: &str) {
    emit_event(
        db,
        broadcaster,
        sid,
        ProviderEvent::Text {
            text: text.into(),
            parent_tool_use_id: None,
        },
    )
    .await;
}

async fn completed(db: &Db, broadcaster: &Broadcaster, sid: &str) {
    emit_event(
        db,
        broadcaster,
        sid,
        ProviderEvent::Completed {
            conversation_id: None,
            result_meta: json!({}),
        },
    )
    .await;
}

/// `audio_output_id` stamped on every event of `kind`, oldest first.
async fn stamps(db: &Db, sid: &str, kind: &str) -> Vec<Value> {
    db.list_events_by_session(sid, None)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| serde_json::from_str::<Value>(&e.data).unwrap()["audio_output_id"].clone())
        .collect()
}

#[tokio::test]
async fn oversized_reply_has_bounded_receipts_and_one_complete_fallback() {
    const SID: &str = "replies-oversized";
    let db = fixture(SID).await;
    routing::begin_turn(SID, Some("speaker"));
    let broadcaster = Broadcaster::new();
    let mut frames = broadcaster.subscribe_all();
    // Exceeds the normal WS event budget, including multibyte characters.
    let text = format!(
        "{}Final sentence.",
        "Keep café speech intact. ".repeat(50_000)
    );
    assert!(text.len() > crate::service::tool_images::MAX_WS_EVENT_DATA_BYTES);
    emit_event(
        &db,
        &broadcaster,
        SID,
        ProviderEvent::Text {
            text: text.clone(),
            parent_tool_use_id: None,
        },
    )
    .await;
    emit_event(
        &db,
        &broadcaster,
        SID,
        ProviderEvent::Text {
            text: "Child narration stays silent.".into(),
            parent_tool_use_id: Some("child".into()),
        },
    )
    .await;
    completed(&db, &broadcaster, SID).await;
    let end = db
        .latest_event_of_kinds(SID, &["agent-end"])
        .await
        .unwrap()
        .unwrap();
    // Fresh broadcaster proves receipts, not an in-memory cache, arbitrate retries.
    let fresh = Broadcaster::new();
    let (a, b) = tokio::join!(complete(&db, &fresh, &end), complete(&db, &fresh, &end));
    a.unwrap();
    b.unwrap();

    let events = db.list_events_by_session(SID, None).await.unwrap();
    let receipts: Vec<_> = events
        .iter()
        .filter(|e| e.kind.starts_with("audio-output-"))
        .collect();
    assert_eq!(receipts.len(), 2);
    for receipt in &receipts {
        assert!(receipt.data.len() < 4096);
        assert!(
            serde_json::from_str::<Value>(&receipt.data)
                .unwrap()
                .get("clips")
                .is_none()
        );
    }
    let mut receipt_frames = 0;
    while let Ok(frame) = frames.try_recv() {
        assert!(
            frame.data["data"].to_string().len()
                <= crate::service::tool_images::MAX_WS_EVENT_DATA_BYTES
        );
        if frame.data["kind"]
            .as_str()
            .unwrap_or_default()
            .starts_with("audio-output-")
        {
            receipt_frames += 1;
            assert!(frame.data.to_string().len() < 4096);
        }
    }
    assert_eq!(receipt_frames, 2);
    let result: Value = serde_json::from_str(&receipts[1].data).unwrap();
    assert_eq!(result["played"], false);
    assert_eq!(result["played_clips"], 0);
    assert_eq!(result["ambiguous_clips"], 0);
    let reply = result["reply_id"].as_str().unwrap();
    assert!(
        claim_fallback(&db, "different-session", reply)
            .await
            .unwrap()
            .is_none()
    );
    let (a, b) = tokio::join!(
        claim_fallback(&db, SID, reply),
        claim_fallback(&db, SID, reply)
    );
    let claims = [a.unwrap().unwrap(), b.unwrap().unwrap()];
    assert_eq!(claims.iter().filter(|v| v["granted"] == true).count(), 1);
    let winning = claims.iter().find(|v| v["granted"] == true).unwrap();
    let remaining: Vec<String> = serde_json::from_value(winning["remaining"].clone()).unwrap();
    assert_eq!(remaining.len(), 50_001);
    assert_eq!(remaining.join(" "), text);
    assert_eq!(
        claim_fallback(&db, SID, reply).await.unwrap().unwrap()["granted"],
        false
    );
    let receipts = db.list_events_by_session(SID, None).await.unwrap();
    assert_eq!(
        receipts
            .iter()
            .filter(|e| e.kind.starts_with("audio-output-"))
            .count(),
        3
    );
    routing::begin_turn(SID, None);
}

#[tokio::test]
async fn legacy_receipts_keep_unsent_only_single_owner_fallback() {
    const SID: &str = "replies-legacy";
    let db = fixture(SID).await;
    receipt(
        &db,
        SID,
        "old-reply",
        "audio-output-result",
        json!({
            "reply_id": "old-reply", "clips": ["Acknowledged.", "Uncertain.", "Unsent."],
            "played": false, "played_clips": 1, "ambiguous_clips": 1,
        }),
    )
    .await
    .unwrap();
    let first = claim_fallback(&db, SID, "old-reply")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first["remaining"], json!(["Unsent."]));
    assert_eq!(
        claim_fallback(&db, SID, "old-reply")
            .await
            .unwrap()
            .unwrap()["granted"],
        false
    );
}

/// A turn heard by a speaker stamps that speaker on its events and plays
/// there; a typed turn stamps null and leaves the reply to the browser.
#[tokio::test]
async fn a_speaker_turn_answers_on_its_speaker_and_a_typed_turn_in_the_browser() {
    const SID: &str = "replies-routing";
    let db = fixture(SID).await;
    let broadcaster = Broadcaster::new();

    routing::begin_turn(SID, Some("speaker"));
    emit_event(
        &db,
        &broadcaster,
        SID,
        ProviderEvent::Started {
            model: "mock:echo".into(),
            conversation_id: None,
            metadata: json!({}),
        },
    )
    .await;
    text(&db, &broadcaster, SID, "Heard you.").await;
    completed(&db, &broadcaster, SID).await;

    routing::begin_turn(SID, None);
    text(&db, &broadcaster, SID, "Typed answer.").await;
    completed(&db, &broadcaster, SID).await;

    assert_eq!(
        stamps(&db, SID, "agent-start").await,
        vec![json!("speaker")]
    );
    assert_eq!(
        stamps(&db, SID, "agent-text").await,
        vec![json!("speaker"), Value::Null]
    );
    assert_eq!(
        stamps(&db, SID, "agent-end").await,
        vec![json!("speaker"), Value::Null]
    );
    // Only the speaker turn went to the speaker (and failed: no TTS here).
    let results: Vec<Value> = db
        .list_events_by_session(SID, None)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "audio-output-result")
        .map(|e| serde_json::from_str(&e.data).unwrap())
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["played"], false);
    assert_eq!(
        test_hook::finished(SID),
        vec![("speaker".to_string(), false)]
    );
}

/// A speaker turn that ends with nothing to say, or crashes, still tells
/// its speaker the turn is over.
#[tokio::test]
async fn a_speaker_turn_with_nothing_to_say_still_finishes() {
    const SID: &str = "replies-silent";
    let db = fixture(SID).await;
    let broadcaster = Broadcaster::new();
    routing::begin_turn(SID, Some("speaker"));
    // A turn that ends without a word (only tool calls)...
    completed(&db, &broadcaster, SID).await;
    // ...and one that crashes.
    emit_event(
        &db,
        &broadcaster,
        SID,
        ProviderEvent::Crashed {
            reason: "boom".into(),
            error_kind: crate::provider::stream::CrashKind::Unknown,
            exit_code: None,
            stderr: None,
        },
    )
    .await;
    routing::begin_turn(SID, None);
    assert_eq!(
        test_hook::finished(SID),
        vec![
            ("speaker".to_string(), false),
            ("speaker".to_string(), false)
        ]
    );
    assert!(
        db.list_events_by_session(SID, None)
            .await
            .unwrap()
            .iter()
            .all(|e| !e.kind.starts_with("audio-output-"))
    );
}

/// Text after a message queued mid-turn still answers this turn: the queued
/// message waits for a turn of its own.
#[tokio::test]
async fn a_message_queued_mid_turn_does_not_cut_the_reply() {
    const SID: &str = "replies-queued-mid-turn";
    let db = fixture(SID).await;
    let broadcaster = Broadcaster::new();
    text(&db, &broadcaster, SID, "First half.").await;
    db.append_event(SID, "user", json!({"text": "next question"}))
        .await
        .unwrap();
    text(&db, &broadcaster, SID, " Second half.").await;
    completed(&db, &broadcaster, SID).await;
    let end = db
        .latest_event_of_kinds(SID, &["agent-end"])
        .await
        .unwrap()
        .unwrap();
    let texts: Vec<String> = reply_text(&db, &end)
        .await
        .unwrap()
        .iter()
        .map(|e| {
            serde_json::from_str::<Value>(&e.data).unwrap()["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(texts, ["First half.", " Second half."]);
}

#[test]
fn receipt_broadcast_uses_normal_ws_payload_guard() {
    let broadcaster = Broadcaster::new();
    let mut frames = broadcaster.subscribe_all();
    let event = Event {
        id: "result".into(),
        session_id: "voice".into(),
        seq: 1,
        ts: 0,
        kind: "audio-output-result".into(),
        data: json!({"error": "界".repeat(crate::service::tool_images::MAX_WS_EVENT_DATA_BYTES)})
            .to_string(),
    };
    broadcast(&broadcaster, &event);
    let frame = frames.try_recv().unwrap();
    assert!(
        frame.data["data"].to_string().len() < crate::service::tool_images::MAX_WS_EVENT_DATA_BYTES
    );
    assert_eq!(frame.data["data"]["errorTruncated"], true);
}

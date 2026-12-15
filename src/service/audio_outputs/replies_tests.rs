use super::*;
use crate::db::models::{AudioOutput, NewFolder, NewSession};
use crate::provider::{agent::emit_event, stream::ProviderEvent};

async fn fixture() -> Db {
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
        id: "voice".into(),
        name: "Assistant".into(),
        folder_id: "f".into(),
        expert_kind: Some("voice".into()),
        is_expert: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let assistant = db.default_assistant().await.unwrap();
    db.set_assistant_session(&assistant.id, Some("voice"))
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
    })
    .await
    .unwrap();
    db.set_assistant_audio_output(&assistant.id, Some("speaker"))
        .await
        .unwrap();
    db
}

#[tokio::test]
async fn oversized_reply_has_bounded_receipts_and_one_complete_fallback() {
    let db = fixture().await;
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
        "voice",
        ProviderEvent::Text {
            text: text.clone(),
            parent_tool_use_id: None,
        },
    )
    .await;
    emit_event(
        &db,
        &broadcaster,
        "voice",
        ProviderEvent::Text {
            text: "Child narration stays silent.".into(),
            parent_tool_use_id: Some("child".into()),
        },
    )
    .await;
    emit_event(
        &db,
        &broadcaster,
        "voice",
        ProviderEvent::Completed {
            conversation_id: None,
            result_meta: json!({}),
        },
    )
    .await;
    let end = db
        .latest_event_of_kinds("voice", &["agent-end"])
        .await
        .unwrap()
        .unwrap();
    // Fresh broadcaster proves receipts, not an in-memory cache, arbitrate retries.
    let fresh = Broadcaster::new();
    let (a, b) = tokio::join!(complete(&db, &fresh, &end), complete(&db, &fresh, &end));
    a.unwrap();
    b.unwrap();

    let events = db.list_events_by_session("voice", None).await.unwrap();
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
        claim_fallback(&db, "voice", reply),
        claim_fallback(&db, "voice", reply)
    );
    let claims = [a.unwrap().unwrap(), b.unwrap().unwrap()];
    assert_eq!(claims.iter().filter(|v| v["granted"] == true).count(), 1);
    let winning = claims.iter().find(|v| v["granted"] == true).unwrap();
    let remaining: Vec<String> = serde_json::from_value(winning["remaining"].clone()).unwrap();
    assert_eq!(remaining.len(), 50_001);
    assert_eq!(remaining.join(" "), text);
    assert_eq!(
        claim_fallback(&db, "voice", reply).await.unwrap().unwrap()["granted"],
        false
    );
    let receipts = db.list_events_by_session("voice", None).await.unwrap();
    assert_eq!(
        receipts
            .iter()
            .filter(|e| e.kind.starts_with("audio-output-"))
            .count(),
        3
    );
}

#[tokio::test]
async fn legacy_receipts_keep_unsent_only_single_owner_fallback() {
    let db = fixture().await;
    receipt(
        &db,
        "voice",
        "old-reply",
        "audio-output-result",
        json!({
            "reply_id": "old-reply", "clips": ["Acknowledged.", "Uncertain.", "Unsent."],
            "played": false, "played_clips": 1, "ambiguous_clips": 1,
        }),
    )
    .await
    .unwrap();
    let first = claim_fallback(&db, "voice", "old-reply")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first["remaining"], json!(["Unsent."]));
    assert_eq!(
        claim_fallback(&db, "voice", "old-reply")
            .await
            .unwrap()
            .unwrap()["granted"],
        false
    );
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

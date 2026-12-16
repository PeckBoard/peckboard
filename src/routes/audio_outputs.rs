//! Admin network-speaker settings and reply playback.
//! GET/POST /api/audio-outputs; PATCH/DELETE /api/audio-outputs/{id};
//! GET /api/audio-outputs/{id}/status; POST /api/audio-outputs/{id}/test.
//! POST /api/voice/audio-outputs/fallback claims unsent clips from a server outcome.

use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;

use crate::auth::middleware::{AuthUser, require_admin, require_auth};
use crate::db::models::AudioOutput;
use crate::service::audio_outputs;
use crate::state::AppState;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let admin = Router::new()
        .route("/api/audio-outputs", get(list).post(create))
        .route(
            "/api/audio-outputs/{id}",
            axum::routing::patch(update).delete(remove),
        )
        .route("/api/audio-outputs/{id}/status", get(status))
        .route("/api/audio-outputs/{id}/volume", post(set_volume))
        .route("/api/audio-outputs/{id}/test", post(test))
        .route_layer(middleware::from_fn(require_admin));
    admin
        .merge(
            Router::new()
                .route("/api/voice/audio-outputs/play", post(play))
                .route("/api/voice/audio-outputs/fallback", post(claim_fallback)),
        )
        .route_layer(middleware::from_fn_with_state(state, require_auth))
}

fn error(status: StatusCode, message: impl ToString) -> Response {
    (status, Json(json!({"error": message.to_string()}))).into_response()
}
fn checked_name(name: &str) -> Result<String, Response> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "speaker name must be 1–80 characters",
        ));
    }
    Ok(name.to_string())
}

/// A speaker as clients see it: the row (never its hub token) plus
/// `has_hub_token`.
fn speaker_json(row: &AudioOutput) -> serde_json::Value {
    let mut value = json!(row);
    value["has_hub_token"] = row.hub_token.is_some().into();
    value
}

/// Speaker microphone settings, checked together after a create or patch:
/// the microphone needs a raw-PCM speaker; the hub URL is a `ws://` URL
/// under the speaker's address policy; the token is at most 512 characters.
fn checked_mic(row: &AudioOutput) -> Result<(), Response> {
    if row.mic_enabled && row.kind != "tcp_pcm" {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "the microphone needs a tcp_pcm speaker",
        ));
    }
    if let Some(url) = row.hub_url.as_deref()
        && let Err(e) = audio_outputs::validate_hub_url(url, row.allow_public_address)
    {
        return Err(error(StatusCode::BAD_REQUEST, e));
    }
    if row
        .hub_token
        .as_deref()
        .is_some_and(|t| t.chars().count() > 512)
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "hub token must be at most 512 characters",
        ));
    }
    Ok(())
}

/// Equalizer gains are finite and within ±12 dB.
fn checked_eq(row: &AudioOutput) -> Result<(), Response> {
    if audio_outputs::eq::EqSettings::of(row).is_valid() {
        Ok(())
    } else {
        Err(error(
            StatusCode::BAD_REQUEST,
            "equalizer gains must be from -12 to 12 dB",
        ))
    }
}

/// Trimmed; blank means "not set".
fn blank_none(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Present-and-null clears a field; absent leaves it alone.
fn nullable<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_audio_outputs().await {
        Ok(outputs) => Json(json!({
            "audio_outputs": outputs.iter().map(speaker_json).collect::<Vec<_>>()
        }))
        .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn default_sample_rate() -> i32 {
    24_000
}
fn default_volume() -> f64 {
    1.0
}
fn checked_audio(sample_rate: i32, volume: f64) -> Result<(), Response> {
    if ![16_000, 22_050, 24_000, 44_100, 48_000].contains(&sample_rate) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "unsupported speaker sample rate",
        ));
    }
    if !volume.is_finite() || !(0.0..=1.0).contains(&volume) {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "speaker volume must be from 0 to 1",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct CreateBody {
    name: String,
    kind: String,
    address: String,
    #[serde(default = "default_sample_rate")]
    sample_rate: i32,
    #[serde(default = "default_volume")]
    volume: f64,
    #[serde(default)]
    allow_public_address: bool,
    /// Listen through the speaker's microphone (tcp_pcm only).
    #[serde(default)]
    mic_enabled: bool,
    /// Hub WebSocket; blank = port 8080 on the speaker's host.
    #[serde(default)]
    hub_url: Option<String>,
    /// Write-only: never returned (see `has_hub_token`).
    #[serde(default)]
    hub_token: Option<String>,
    /// Equalizer gains in dB, -12..=12 (0 = flat).
    #[serde(default)]
    eq_bass_db: f64,
    #[serde(default)]
    eq_mid_db: f64,
    #[serde(default)]
    eq_treble_db: f64,
}

async fn create(State(state): State<Arc<AppState>>, Json(body): Json<CreateBody>) -> Response {
    let name = match checked_name(&body.name) {
        Ok(name) => name,
        Err(r) => return r,
    };
    let address = body.address.trim();
    if let Err(e) = audio_outputs::validate_address(&body.kind, address, body.allow_public_address)
    {
        return error(StatusCode::BAD_REQUEST, e);
    }
    if let Err(r) = checked_audio(body.sample_rate, body.volume) {
        return r;
    }
    match state.db.list_audio_outputs().await {
        Ok(rows) if rows.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) => {
            return error(StatusCode::CONFLICT, "speaker name is already in use");
        }
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
        _ => {}
    }
    let now = chrono::Utc::now().to_rfc3339();
    let row = AudioOutput {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        kind: body.kind,
        address: address.to_string(),
        sample_rate: body.sample_rate,
        volume: body.volume,
        allow_public_address: body.allow_public_address,
        created_at: now.clone(),
        updated_at: now,
        mic_enabled: body.mic_enabled,
        hub_url: blank_none(body.hub_url),
        hub_token: blank_none(body.hub_token),
        eq_bass_db: body.eq_bass_db,
        eq_mid_db: body.eq_mid_db,
        eq_treble_db: body.eq_treble_db,
    };
    if let Err(r) = checked_mic(&row) {
        return r;
    }
    if let Err(r) = checked_eq(&row) {
        return r;
    }
    match state.db.create_audio_output(row).await {
        Ok(row) => (StatusCode::CREATED, Json(speaker_json(&row))).into_response(),
        Err(e) => error(StatusCode::CONFLICT, e),
    }
}

#[derive(Deserialize)]
struct UpdateBody {
    name: Option<String>,
    kind: Option<String>,
    address: Option<String>,
    sample_rate: Option<i32>,
    volume: Option<f64>,
    allow_public_address: Option<bool>,
    mic_enabled: Option<bool>,
    /// Null or blank clears it.
    #[serde(default, deserialize_with = "nullable")]
    hub_url: Option<Option<String>>,
    /// Null or blank clears it; absent keeps the stored token.
    #[serde(default, deserialize_with = "nullable")]
    hub_token: Option<Option<String>>,
    eq_bass_db: Option<f64>,
    eq_mid_db: Option<f64>,
    eq_treble_db: Option<f64>,
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateBody>,
) -> Response {
    let mut row = match state.db.get_audio_output(&id).await {
        Ok(Some(row)) => row,
        Ok(None) => return error(StatusCode::NOT_FOUND, "speaker not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if let Some(name) = body.name {
        row.name = match checked_name(&name) {
            Ok(name) => name,
            Err(r) => return r,
        };
    }
    if let Some(kind) = body.kind {
        row.kind = kind;
    }
    if let Some(address) = body.address {
        row.address = address.trim().to_string();
    }
    if let Some(allow) = body.allow_public_address {
        row.allow_public_address = allow;
    }
    if let Some(rate) = body.sample_rate {
        row.sample_rate = rate;
    }
    if let Some(volume) = body.volume {
        row.volume = volume;
    }
    if let Some(mic) = body.mic_enabled {
        row.mic_enabled = mic;
    }
    if let Some(url) = body.hub_url {
        row.hub_url = blank_none(url);
    }
    if let Some(token) = body.hub_token {
        row.hub_token = blank_none(token);
    }
    if let Some(db) = body.eq_bass_db {
        row.eq_bass_db = db;
    }
    if let Some(db) = body.eq_mid_db {
        row.eq_mid_db = db;
    }
    if let Some(db) = body.eq_treble_db {
        row.eq_treble_db = db;
    }
    if let Err(r) = checked_mic(&row) {
        return r;
    }
    if let Err(r) = checked_eq(&row) {
        return r;
    }
    if let Err(r) = checked_audio(row.sample_rate, row.volume) {
        return r;
    }
    if let Err(e) =
        audio_outputs::validate_address(&row.kind, &row.address, row.allow_public_address)
    {
        return error(StatusCode::BAD_REQUEST, e);
    }
    row.updated_at = chrono::Utc::now().to_rfc3339();
    let volume_changed = body.volume.is_some();
    match state.db.update_audio_output(row.clone()).await {
        Ok(true) => {
            if volume_changed {
                // Best effort: a speaker that sets its own volume follows now.
                let _ = audio_outputs::set_device_volume(&row, row.volume).await;
            }
            Json(speaker_json(&row)).into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "speaker not found"),
        Err(e) => error(StatusCode::CONFLICT, e),
    }
}

#[derive(Deserialize)]
struct VolumeBody {
    volume: f64,
}

/// Live volume (the speaker row's slider): saved, and on a speaker that sets
/// its own volume applied at once to whatever is playing. `device` says
/// which happened; without it the new volume applies to the next audio.
async fn set_volume(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<VolumeBody>,
) -> Response {
    let mut row = match output(&state, &id).await {
        Ok(row) => row,
        Err(r) => return r,
    };
    if let Err(r) = checked_audio(row.sample_rate, body.volume) {
        return r;
    }
    row.volume = body.volume;
    row.updated_at = chrono::Utc::now().to_rfc3339();
    if let Err(e) = state.db.update_audio_output(row.clone()).await {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let device = audio_outputs::set_device_volume(&row, row.volume)
        .await
        .unwrap_or(false);
    Json(json!({"volume": row.volume, "device": device})).into_response()
}

async fn remove(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match state.db.delete_audio_output(&id).await {
        Ok(true) => {
            crate::routes::assistants::notify_roster_changed(&state).await;
            Json(json!({"deleted": true})).into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "speaker not found"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn output(state: &AppState, id: &str) -> Result<AudioOutput, Response> {
    match state.db.get_audio_output(id).await {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err(error(StatusCode::NOT_FOUND, "speaker not found")),
        Err(e) => Err(error(StatusCode::INTERNAL_SERVER_ERROR, e)),
    }
}

/// Reachability, plus `mic`: the microphone's health (hub state and the
/// latest problem, e.g. a speech server without a speech-to-text model) while
/// its mic is on, else `null`.
async fn status(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let row = match output(&state, &id).await {
        Ok(row) => row,
        Err(r) => return r,
    };
    let mic = row
        .mic_enabled
        .then(|| crate::service::speaker_mic::health::get(&row.id))
        .flatten();
    let mut body = match audio_outputs::status(&row).await {
        Ok(Some(volume)) => json!({"online": true, "volume": volume}),
        Ok(None) => json!({"online": true}),
        Err(e) => json!({"online": false, "error": e.to_string()}),
    };
    body["mic"] = json!(mic);
    Json(body).into_response()
}

/// Optional Test body: `sample: "music"` plays a short music-like clip
/// instead of speech (to hear the equalizer), and `eq` previews unsaved
/// equalizer gains for this one playback.
#[derive(Deserialize, Default)]
struct TestBody {
    #[serde(default)]
    sample: Option<String>,
    #[serde(default)]
    eq: Option<EqPreview>,
}

#[derive(Deserialize)]
struct EqPreview {
    bass_db: f64,
    mid_db: f64,
    treble_db: f64,
}

async fn test(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Option<Json<TestBody>>,
) -> Response {
    let mut row = match output(&state, &id).await {
        Ok(row) => row,
        Err(r) => return r,
    };
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if let Some(eq) = body.eq {
        row.eq_bass_db = eq.bass_db;
        row.eq_mid_db = eq.mid_db;
        row.eq_treble_db = eq.treble_db;
        if let Err(r) = checked_eq(&row) {
            return r;
        }
    }
    if body.sample.as_deref() == Some("music") {
        let wav = audio_outputs::eq::sample_wav(24_000);
        return match audio_outputs::push_media_wavs(&row, &[wav]).await {
            Ok(_) => Json(json!({"ok": true})).into_response(),
            Err(failure) => {
                Json(json!({"ok": false, "error": failure.error.to_string()})).into_response()
            }
        };
    }
    // The browser suite supplies deterministic PCM through the local VoiceStudio fixture.
    let voice = (std::env::var("PECKBOARD_E2E_SPEAKER_TEST_FIXTURE").as_deref() == Ok("1"))
        .then_some("studio:speaker-fixture");
    let wavs = match audio_outputs::synthesize_reply(
        &state,
        voice,
        None,
        &["Hello from PeckBoard".to_string()],
    )
    .await
    {
        Ok(wavs) => wavs,
        Err(e) => {
            return Json(json!({"ok": false, "error": format!("Kokoro unavailable: {e}")}))
                .into_response();
        }
    };
    match audio_outputs::push_wavs(&row, &wavs).await {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(failure) => {
            Json(json!({"ok": false, "error": failure.error.to_string()})).into_response()
        }
    }
}

#[derive(Deserialize)]
struct FallbackBody {
    assistant_id: String,
    reply_id: String,
}

// Old clients must never initiate speaker playback for normal replies.
async fn play() -> Response {
    error(StatusCode::GONE, "Reply playback is owned by the server")
}

async fn claim_fallback(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(body): Json<FallbackBody>,
) -> Response {
    let assistant = match state.db.get_assistant(&body.assistant_id).await {
        Ok(Some(a)) => a,
        Ok(None) => return error(StatusCode::NOT_FOUND, "assistant not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let Some(session_id) = assistant.session_id.as_deref() else {
        return error(StatusCode::NOT_FOUND, "assistant not found");
    };
    let session = match state.db.get_session(session_id).await {
        Ok(Some(session)) => session,
        Ok(None) => return error(StatusCode::NOT_FOUND, "assistant not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if !crate::auth::access::may_access_session(
        user.is_admin(),
        &user.user_id,
        session.user_id.as_deref(),
        session.project_id.as_deref(),
    ) {
        return error(StatusCode::NOT_FOUND, "assistant not found");
    }
    match audio_outputs::replies::claim_fallback(&state.db, session_id, &body.reply_id).await {
        Ok(Some(result)) => Json(result).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "reply outcome not found"),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::middleware::tests::{
        seed_authenticated_user, seed_authenticated_user_with_suffix, test_state,
    };
    use axum::{body::Body, http::Request};
    use serde_json::Value;
    use tower::ServiceExt;

    async fn call(
        app: &Router,
        token: &str,
        method: &str,
        uri: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn speakers_are_standalone_with_write_only_hub_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let assistant = state.db.default_assistant().await.unwrap();
        let app = router(state.clone())
            .merge(crate::routes::assistants::router(state.clone()))
            .with_state(state.clone());
        let member = seed_authenticated_user_with_suffix(&state, "member", "speaker").await;
        let (status, _) = call(&app, &member, "GET", "/api/audio-outputs", json!({})).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = call(
            &app,
            &member,
            "POST",
            "/api/voice/audio-outputs/fallback",
            json!({"assistant_id": assistant.id, "reply_id": "missing"}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(
            &app,
            &token,
            "POST",
            "/api/audio-outputs",
            json!({
                "name": "Unsafe", "kind": "http_wav", "address": "http://8.8.8.8:9000/audio"
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let (status, output) = call(&app, &token, "POST", "/api/audio-outputs", json!({
            "name": "Living Room", "kind": "tcp_pcm", "address": format!("tcp://127.0.0.1:{port}"),
            "sample_rate": 48_000, "volume": 0.5
        })).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(output["sample_rate"], 48_000);
        assert_eq!(output["volume"], 0.5);
        let id = output["id"].as_str().unwrap();
        let stored = state.db.get_audio_output(id).await.unwrap().unwrap();
        assert_eq!(stored.sample_rate, 48_000);
        assert_eq!(stored.volume, 0.5);
        let (status, patched) = call(
            &app,
            &token,
            "PATCH",
            &format!("/api/audio-outputs/{id}"),
            json!({"sample_rate": 22_050, "volume": 0.25}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(patched["sample_rate"], 22_050);
        assert_eq!(
            state.db.get_audio_output(id).await.unwrap().unwrap().volume,
            0.25
        );
        let (status, body) = call(
            &app,
            &token,
            "GET",
            &format!("/api/audio-outputs/{id}/status"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["online"], false);
        // Mic off: no microphone health.
        assert_eq!(body["mic"], serde_json::Value::Null);
        let (status, body) = call(
            &app,
            &token,
            "POST",
            &format!("/api/audio-outputs/{id}/test"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], false);

        // Speakers are not assigned to assistants any more: an old client's
        // field is ignored, and the assistant shows no speaker.
        let (status, body) = call(
            &app,
            &token,
            "PATCH",
            &format!("/api/assistants/{}", assistant.id),
            json!({"audio_output_id": id, "job": "Helps."}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.get("audio_output_id").is_none(), "{body}");
        let row = state
            .db
            .get_assistant(&assistant.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.audio_output_id, None);
        // Assistants are woken by their wake phrase, unique across them.
        let (status, body) = call(
            &app,
            &token,
            "PATCH",
            &format!("/api/assistants/{}", assistant.id),
            json!({"wake_phrase": "  Hey   Peck "}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["wake_phrase"], "Hey Peck");
        let (status, body) = call(
            &app,
            &token,
            "POST",
            "/api/assistants",
            json!({"name": "Nova", "wake_phrase": "hey, peck!"}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["code"], "wake_phrase_taken");
        assert!(body["error"].as_str().unwrap().contains(&assistant.name));
        let (status, body) = call(
            &app,
            &token,
            "PATCH",
            &format!("/api/assistants/{}", assistant.id),
            json!({"wake_phrase": "x"}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

        // The microphone: on, with a hub and a token the API never returns.
        let path = format!("/api/audio-outputs/{id}");
        let (status, mic) = call(
            &app,
            &token,
            "PATCH",
            &path,
            json!({"mic_enabled": true, "hub_url": " ws://127.0.0.1:8080/ ", "hub_token": "s3cret"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{mic}");
        assert_eq!(mic["mic_enabled"], true);
        assert_eq!(mic["hub_url"], "ws://127.0.0.1:8080/");
        assert_eq!(mic["has_hub_token"], true);
        assert!(mic.get("hub_token").is_none());
        assert!(!mic.to_string().contains("s3cret"));
        let stored = state.db.get_audio_output(id).await.unwrap().unwrap();
        assert_eq!(stored.hub_token.as_deref(), Some("s3cret"));
        let (_, listed) = call(&app, &token, "GET", "/api/audio-outputs", json!({})).await;
        assert_eq!(listed["audio_outputs"][0]["has_hub_token"], true);
        assert!(!listed.to_string().contains("s3cret"));
        // Absent keeps the token; other edits don't touch it.
        let (_, kept) = call(&app, &token, "PATCH", &path, json!({"volume": 0.5})).await;
        assert_eq!(kept["has_hub_token"], true);

        for (patch, why) in [
            (json!({"hub_url": "ws://8.8.8.8:8080/"}), "public hub"),
            (json!({"hub_url": "http://127.0.0.1:8080/"}), "not ws"),
            (
                json!({"hub_url": "ws://u:p@127.0.0.1:8080/"}),
                "credentials",
            ),
            (
                json!({"kind": "http_wav", "address": "http://127.0.0.1:9/play"}),
                "mic on an http_wav speaker",
            ),
        ] {
            let (status, body) = call(&app, &token, "PATCH", &path, patch).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{why}: {body}");
        }
        // The admin override allows a public hub, like a public speaker.
        let (status, _) = call(
            &app,
            &token,
            "PATCH",
            &path,
            json!({"allow_public_address": true, "hub_url": "ws://8.8.8.8:8080/"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        // Blank clears the hub URL and the token.
        let (status, cleared) = call(
            &app,
            &token,
            "PATCH",
            &path,
            json!({"hub_url": "", "hub_token": "", "allow_public_address": false}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cleared["hub_url"], Value::Null);
        assert_eq!(cleared["has_hub_token"], false);
        assert_eq!(
            state
                .db
                .get_audio_output(id)
                .await
                .unwrap()
                .unwrap()
                .hub_token,
            None
        );
        let (status, _) = call(
            &app,
            &token,
            "POST",
            "/api/audio-outputs",
            json!({
                "name": "Hall", "kind": "http_wav", "address": "http://127.0.0.1:9/play",
                "mic_enabled": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, _) = call(&app, &token, "DELETE", &path, json!({})).await;
        assert_eq!(status, StatusCode::OK);
    }
}

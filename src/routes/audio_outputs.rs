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

async fn list(State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_audio_outputs().await {
        Ok(outputs) => Json(json!({"audio_outputs": outputs})).into_response(),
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
        mic_enabled: false,
        hub_url: None,
        hub_token: None,
    };
    match state.db.create_audio_output(row).await {
        Ok(row) => (StatusCode::CREATED, Json(json!(row))).into_response(),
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
    if let Err(r) = checked_audio(row.sample_rate, row.volume) {
        return r;
    }
    if let Err(e) =
        audio_outputs::validate_address(&row.kind, &row.address, row.allow_public_address)
    {
        return error(StatusCode::BAD_REQUEST, e);
    }
    row.updated_at = chrono::Utc::now().to_rfc3339();
    match state.db.update_audio_output(row.clone()).await {
        Ok(true) => Json(json!(row)).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "speaker not found"),
        Err(e) => error(StatusCode::CONFLICT, e),
    }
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

async fn status(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let row = match output(&state, &id).await {
        Ok(row) => row,
        Err(r) => return r,
    };
    match audio_outputs::status(&row).await {
        Ok(Some(volume)) => Json(json!({"online": true, "volume": volume})).into_response(),
        Ok(None) => Json(json!({"online": true})).into_response(),
        Err(e) => Json(json!({"online": false, "error": e.to_string()})).into_response(),
    }
}

async fn test(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let row = match output(&state, &id).await {
        Ok(row) => row,
        Err(r) => return r,
    };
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
    async fn speaker_api_keeps_browser_default_and_clears_deleted_output() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let assistant = state.db.default_assistant().await.unwrap();
        assert_eq!(assistant.audio_output_id, None);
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

        let (status, body) = call(
            &app,
            &token,
            "PATCH",
            &format!("/api/assistants/{}", assistant.id),
            json!({"audio_output_id": id}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["audio_output_id"], id);
        let (status, _) = call(
            &app,
            &token,
            "DELETE",
            &format!("/api/audio-outputs/{id}"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            state
                .db
                .get_assistant(&assistant.id)
                .await
                .unwrap()
                .unwrap()
                .audio_output_id,
            None
        );
    }
}

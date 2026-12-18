//! `/api/settings/*` — app-level settings surfaced to the authenticated user.
//!
//! - Approved commands: the programs granted a persistent "always" approval
//!   by `run_command` (stored under the `core.common-tools` plugin id,
//!   `cli_always` collection). The UI reads them so grants can be reviewed
//!   and revoked.
//! - Caveman mode: global output-style level (`off` | `lite` | `full`) for
//!   interactive sessions, stored in the same plugin-store KV under
//!   [`SETTINGS_NS`]/[`SETTINGS_COLLECTION`] and read at dispatch time by
//!   `SessionManager::send_message_locked`.
//! - Pre-hatcher model: which model the pre-hatcher plugin researches on
//!   read per turn by the `session.message.before` dispatch path.
//! - Provider base prompts: per-provider replacement for the standing
//!   system prompt (see `provider::base_prompt`). Admin-only — the text
//!   steers every user's agents on this host.
//! - Provider model tiers: which models fill each tier on a provider (see
//!   `provider::tiers`). Admin-only, like the base prompts.
//!   read per turn by the `session.message.before` dispatch path.
//!
//! The surface is split in two: [`admin_router`] holds everything that reads
//! or mutates host-wide state (the Claude permission gate, the approved-command
//! list, the MCP server list and its program-spawning probe routes) and is
//! admin-only; [`user_router`] holds the rest, open to any authenticated user.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    middleware,
    response::IntoResponse,
    routing::{delete, get, post, put},
};
use std::collections::HashSet;
use std::sync::Arc;

use crate::auth::middleware::{require_admin, require_auth};
use crate::db::Db;
use crate::provider::base_prompt;
use crate::provider::registry::split_model_account;
use crate::provider::tiers::{self, TIER_LEVELS, TierAssignments};
use crate::service::acme;
use crate::service::mcp_server::user_servers;
use crate::service::tls::{self, TlsSource};
use crate::state::AppState;

/// Plugin id / collection the native `run_command` tool records "always"
/// approvals under (see `service::mcp_server::common_tools`).
const NS: &str = "core.common-tools";
const ALWAYS_COLLECTION: &str = "cli_always";

/// Plugin-store namespace for core app settings (shared with the dispatch
/// path in `provider::manager`, which reads `caveman_mode` per turn).
pub const SETTINGS_NS: &str = "core.settings";
pub const SETTINGS_COLLECTION: &str = "app";

const CAVEMAN_LEVELS: &[&str] = &["off", "lite", "full"];

/// Plugin-store key for the pre-hatcher research-model override
/// (`{"model": "provider:model"}`; empty/missing ⇒ auto — the provider's
/// cheapest priced model).
const PRE_HATCHER_MODEL_KEY: &str = "pre_hatcher_model";

/// Plugin-store key for the app-wide default model (`{"model":
/// "provider:model"}`; empty/missing ⇒ effort-based routing). Sessions,
/// cards, and reviews dispatched without an explicit model resolve to this
/// in `provider::manager::send_message_locked`.
pub const DEFAULT_MODEL_KEY: &str = "default_model";

/// Plugin-store key for the pre-hatcher research system-prompt selection — a
/// library prompt NAME (see `system_prompts`). Empty/missing ⇒ the default.
const PRE_HATCHER_SYSTEM_PROMPT_KEY: &str = "pre_hatcher_system_prompt";

/// The pre-hatcher's default research system prompt when none is configured.
/// Resolved to its body at dispatch time; falls back to no override if the
/// named prompt has been deleted from the library.
pub const PRE_HATCHER_DEFAULT_SYSTEM_PROMPT: &str = "fable 5";
const HIDDEN_PROVIDERS_KEY: &str = "hidden_providers";

/// Plugin-store key for data-retention limits (repeating-task run sessions,
/// terminal-session events, report files). See [`RetentionSettings`].
pub const RETENTION_KEY: &str = "retention";

/// Plugin-store key for the agent permission-bypass escape hatch
/// (`{"bypass": bool}`; missing ⇒ false = enforced). See
/// `bypass_permissions_for_db`. The stored key keeps its original
/// `claude_`-prefixed name so existing installs don't silently reset to
/// enforced when they upgrade — the setting itself is provider-agnostic.
const BYPASS_KEY: &str = "claude_bypass_permissions";

/// Plugin-store key for first-run setup wizard completion
/// (`{"completed": bool}`). Missing ⇒ treated as `true` — fail safe, so an
/// existing install is never trapped behind a wizard it never had. Written
/// once at startup by `ensure_setup_state`, and again when an admin
/// finishes the wizard via `POST /api/settings/setup/complete`.
const SETUP_STATE_KEY: &str = "setup_state";

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    admin_router()
        .merge(user_router())
        .route_layer(middleware::from_fn_with_state(state, require_auth))
}

/// Settings that read or mutate **host-wide** state: the agent permission
/// gate (`--dangerously-skip-permissions` plus the `run_command` approval
/// prompt, for every project and every user on this host), the persistent
/// `run_command` approval list, the global MCP
/// server list — whose probe/check-command routes spawn a program named in the
/// request body — and the TLS routes, which read and replace the key material
/// the whole host is served with.
/// None of that is partitioned per user, so an admin-created non-admin must
/// not be able to reach it.
///
/// Layers run outer-to-inner on the request, so `require_admin` is appended
/// here and `require_auth` in [`router`] afterwards, which puts `AuthUser`
/// into the extensions before this middleware reads it.
fn admin_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/settings/model-availability",
            put(set_model_availability),
        )
        .route(
            "/api/models/availability-history",
            get(get_availability_history),
        )
        .route("/api/settings/approved-commands", get(list_approved))
        .route(
            "/api/settings/approved-commands/{program}",
            delete(delete_approved),
        )
        .route(
            "/api/settings/tool-permissions",
            get(get_tool_permissions).put(set_tool_permissions),
        )
        // Deprecated alias for the pre-rename path, kept so a cached web
        // bundle from an older release keeps working. Same admin gate.
        .route(
            "/api/settings/claude-permissions",
            get(get_tool_permissions).put(set_tool_permissions),
        )
        .route(
            "/api/settings/mcp-servers",
            get(get_mcp_servers).put(set_mcp_servers),
        )
        .route(
            "/api/settings/mcp-servers/check-command",
            post(check_mcp_command),
        )
        .route("/api/settings/mcp-servers/probe", post(probe_mcp_server))
        .route(
            "/api/settings/retention",
            get(get_retention).put(set_retention),
        )
        .route("/api/settings/retention/preview", post(preview_retention))
        .route("/api/settings/retention/usage", get(retention_usage))
        .route("/api/settings/database/stats", get(database_stats))
        .route(
            "/api/settings/database/cleanup/preview",
            post(database_cleanup_preview),
        )
        .route("/api/settings/database/cleanup", post(database_cleanup))
        .route("/api/settings/database/compact", post(database_compact))
        .route("/api/settings/database/check", post(database_check))
        .route("/api/settings/database/slow", get(database_slow))
        .route(
            "/api/settings/memory",
            get(get_memory_settings).put(set_memory_settings),
        )
        .route(
            "/api/settings/speaker-listening",
            get(get_speaker_listening).put(set_speaker_listening),
        )
        .route("/api/settings/tls", get(get_tls))
        .route(
            "/api/settings/tls/cert",
            post(upload_tls_cert).delete(delete_tls_cert),
        )
        .route("/api/settings/tls/regenerate", post(regenerate_tls_cert))
        .route(
            "/api/settings/tls/dns-credentials",
            post(create_dns_credential),
        )
        .route(
            "/api/settings/tls/dns-credentials/{id}",
            delete(delete_dns_credential),
        )
        .route(
            "/api/settings/tls/dns-credentials/{id}/test",
            post(test_dns_credential),
        )
        .route("/api/settings/tls/certificates", post(create_certificate))
        .route(
            "/api/settings/tls/certificates/{id}",
            delete(delete_certificate),
        )
        .route(
            "/api/settings/tls/certificates/{id}/renew",
            post(renew_certificate),
        )
        .route("/api/settings/provider-prompts", get(get_provider_prompts))
        .route(
            "/api/settings/provider-prompts/{provider}",
            put(set_provider_prompt),
        )
        .route(
            "/api/settings/provider-tiers/{provider}",
            get(get_provider_tiers).put(set_provider_tiers),
        )
        .route("/api/settings/setup/complete", post(complete_setup))
        .route("/api/settings/setup/progress", put(set_setup_progress))
        // Loosening the agent sandbox is a host-wide security change.
        .route(
            "/api/settings/agent-sandbox/config",
            put(crate::sandbox::settings::put_sandbox),
        )
        .route_layer(middleware::from_fn(require_admin))
}

/// Settings any authenticated user may read and change. These are still
/// host-wide values rather than per-user preferences (see
/// `docs/auth-security.md`), but they only steer agent output style and model
/// pickers — they can't loosen a security boundary or execute anything.
fn user_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/settings/model-availability",
            get(get_model_availability),
        )
        .route("/api/settings/caveman", get(get_caveman).put(set_caveman))
        .route(
            "/api/settings/focus-mode",
            get(get_focus_mode).put(set_focus_mode),
        )
        .route(
            "/api/settings/pre-hatcher",
            get(get_pre_hatcher).put(set_pre_hatcher),
        )
        .route(
            "/api/settings/pre-hatcher-prompt",
            get(get_pre_hatcher_prompt).put(set_pre_hatcher_prompt),
        )
        .route(
            "/api/settings/default-model",
            get(get_default_model).put(set_default_model),
        )
        .route("/api/settings/providers", get(get_providers))
        .route("/api/settings/setup", get(get_setup))
        .route("/api/settings/providers/{id}", put(set_provider_hidden))
        // Read-only status: every user sees the "agents are unsandboxed" banner.
        .route(
            "/api/settings/agent-sandbox",
            get(crate::sandbox::settings::get_sandbox),
        )
}

async fn get_model_availability(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match crate::provider::availability::AvailabilitySettings::load(&state.db).await {
        Ok(settings) => Ok(Json(settings)),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )),
    }
}

async fn set_model_availability(
    State(state): State<Arc<AppState>>,
    Json(settings): Json<crate::provider::availability::AvailabilitySettings>,
) -> impl IntoResponse {
    settings.validate().map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e})),
        )
    })?;
    settings.save(&state.db).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )
    })?;
    Ok::<_, (StatusCode, Json<serde_json::Value>)>(StatusCode::NO_CONTENT)
}

async fn get_availability_history(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match crate::provider::rate_limits::RateLimits::history(&state.db).await {
        Ok(history) => Ok(Json(serde_json::json!({"history": history}))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e.to_string()})),
        )),
    }
}
/// GET /api/settings/caveman → `{"level":"off|lite|full"}` (default "off").
async fn get_caveman(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let db = state.db.clone();
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, "caveman_mode")
    })
    .await;
    let level = match raw {
        Ok(Ok(Some(json))) => serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| v.get("level").and_then(|l| l.as_str()).map(str::to_string))
            .unwrap_or_else(|| "off".into()),
        _ => "off".into(),
    };
    Json(serde_json::json!({ "level": level }))
}

#[derive(serde::Deserialize)]
struct CavemanBody {
    level: String,
}

/// PUT /api/settings/caveman `{"level":"off|lite|full"}` → 204. Takes effect
/// on each session's next dispatched turn.
async fn set_caveman(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CavemanBody>,
) -> impl IntoResponse {
    if !CAVEMAN_LEVELS.contains(&body.level.as_str()) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "level must be off, lite, or full" })),
        ));
    }
    let db = state.db.clone();
    let value = serde_json::json!({ "level": body.level }).to_string();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, "caveman_mode", &value)
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}
/// GET /api/settings/focus-mode → `{"enabled": bool}` (default true). While
/// on, messages other sessions send a chat the user is talking to are held
/// (`service::chat_focus`).
async fn get_focus_mode(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let db = state.db.clone();
    let enabled =
        tokio::task::spawn_blocking(move || crate::service::chat_focus::enabled_blocking(&db))
            .await
            .unwrap_or(true);
    Json(serde_json::json!({ "enabled": enabled }))
}

#[derive(serde::Deserialize)]
struct FocusModeBody {
    enabled: bool,
}

/// PUT /api/settings/focus-mode `{"enabled": bool}` → 204.
async fn set_focus_mode(
    State(state): State<Arc<AppState>>,
    Json(body): Json<FocusModeBody>,
) -> impl IntoResponse {
    let db = state.db.clone();
    let value = serde_json::json!({ "enabled": body.enabled }).to_string();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(
            SETTINGS_NS,
            SETTINGS_COLLECTION,
            crate::service::chat_focus::FOCUS_MODE_KEY,
            &value,
        )
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err(setup_write_error(e.to_string())),
        Err(e) => Err(setup_write_error(e.to_string())),
    }
}

/// Whether the agent permission-bypass escape hatch is on (default off =
/// enforced). Read at dispatch time by
/// `SessionManager::send_message_locked` for spawns that leave
/// `SpawnConfig::permission_mode` unset, and by the `run_command` MCP tool
/// before it asks the user to approve a command.
pub(crate) async fn bypass_permissions_for_db(db: Db) -> bool {
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, BYPASS_KEY)
    })
    .await;
    match raw {
        Ok(Ok(Some(json))) => serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| v.get("bypass").and_then(|b| b.as_bool()))
            .unwrap_or(false),
        _ => false,
    }
}

/// GET /api/settings/tool-permissions → `{"bypass": bool}` (default false).
///
/// `bypass = false` (enforced, the default): Claude CLI spawns run with the
/// stdio permission tool, so every tool call not pre-approved via
/// `--allowedTools` round-trips through Peckboard's sandbox gate
/// (project-folder containment + terminal-tool deny), and `run_command` asks
/// the user before running anything not already approved. `bypass = true`
/// restores the legacy `--dangerously-skip-permissions` behavior and drops
/// the `run_command` prompt, host-wide, for every provider.
async fn get_tool_permissions(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let bypass = bypass_permissions_for_db(state.db.clone()).await;
    Json(serde_json::json!({ "bypass": bypass }))
}

#[derive(serde::Deserialize)]
struct ToolPermissionsBody {
    bypass: bool,
}

/// PUT /api/settings/tool-permissions `{"bypass": bool}` → 204. Takes
/// effect on each session's next dispatched spawn — a running CLI child
/// keeps its spawn-time mode until it exits and respawns. The `run_command`
/// approval gate reads it per call, so that half takes effect immediately.
async fn set_tool_permissions(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ToolPermissionsBody>,
) -> impl IntoResponse {
    let db = state.db.clone();
    let value = serde_json::json!({ "bypass": body.bypass }).to_string();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, BYPASS_KEY, &value)
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// The pre-hatcher research-model override, or `None` when unset/empty
/// (auto — dispatch falls back to the provider's cheapest priced model).
/// Read per turn by the `session.message.before` dispatch path.
pub async fn pre_hatcher_model(state: &Arc<AppState>) -> Option<String> {
    let db = state.db.clone();
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, PRE_HATCHER_MODEL_KEY)
    })
    .await;
    match raw {
        Ok(Ok(Some(json))) => serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
            .filter(|m| !m.trim().is_empty()),
        _ => None,
    }
}

/// GET /api/settings/pre-hatcher → `{"model": "provider:model" | ""}` ("" =
/// auto: the session provider's cheapest priced model).
async fn get_pre_hatcher(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let model = pre_hatcher_model(&state).await.unwrap_or_default();
    Json(serde_json::json!({ "model": model }))
}

#[derive(serde::Deserialize)]
struct PreHatcherBody {
    model: String,
}

/// PUT /api/settings/pre-hatcher `{"model": "provider:model" | ""}` → 204.
/// Empty clears the override (auto). Takes effect on each chat's next
/// message.
async fn set_pre_hatcher(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PreHatcherBody>,
) -> impl IntoResponse {
    let model = body.model.trim().to_string();
    if model.chars().count() > 200 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "model id too long" })),
        ));
    }
    let db = state.db.clone();
    let value = serde_json::json!({ "model": model }).to_string();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(
            SETTINGS_NS,
            SETTINGS_COLLECTION,
            PRE_HATCHER_MODEL_KEY,
            &value,
        )
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// The app-wide default model, or `None` when unset/empty/auto. The dispatch
/// path reads the same key straight off the blocking store
/// (`provider::manager::send_message_locked`); this helper serves the route.
pub(crate) async fn default_model_setting(state: &Arc<AppState>) -> Option<String> {
    let db = state.db.clone();
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, DEFAULT_MODEL_KEY)
    })
    .await;
    match raw {
        Ok(Ok(Some(json))) => serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
            .filter(|m| !crate::provider::is_auto_model(m)),
        _ => None,
    }
}

/// GET /api/settings/default-model → `{"model": "provider:model" | ""}`
/// ("" = unset: dispatch falls back to effort-based routing).
async fn get_default_model(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let model = default_model_setting(&state).await.unwrap_or_default();
    Json(serde_json::json!({ "model": model }))
}

#[derive(serde::Deserialize)]
struct DefaultModelBody {
    model: String,
}
/// PUT /api/settings/default-model `{"model": "provider:model" | ""}` → 204.
/// Empty clears the setting. Applies to every session, card, and review
/// dispatched without an explicit model, from its next turn. A non-empty
/// value must resolve against the live provider/model/account registry —
/// otherwise every "default"-routed dispatch would silently hard-fail on a
/// typo'd or since-deleted model/account until someone re-picks it.
async fn set_default_model(
    State(state): State<Arc<AppState>>,
    Json(body): Json<DefaultModelBody>,
) -> impl IntoResponse {
    let model = body.model.trim().to_string();
    if model.chars().count() > 200 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "model id too long" })),
        ));
    }
    if !model.is_empty() && !crate::provider::is_auto_model(&model) {
        let (provider, rest) =
            crate::provider::registry::ProviderRegistry::parse_model_id(&model, "claude");
        let full = format!("{provider}:{rest}");
        let catalog = state.provider_registry.list_all_models().await;
        if !catalog.iter().any(|(id, _)| *id == full) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("unknown model '{full}'") })),
            ));
        }
    }
    set_default_model_value(&state, &model).await
}

/// 400 when `model` is a bare id on an account provider (see
/// `registry::check_model`). Every HTTP route that stores a model on a
/// session, card, project, or repeating task, or overrides one per message,
/// gates on this.
pub(crate) fn check_model_or_400(
    model: Option<&str>,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    crate::provider::registry::check_model(model).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e })),
        )
    })
}

/// Shared by the route above and the account-delete guard (clearing a
/// default pinned to the account being force-deleted).
pub(crate) async fn set_default_model_value(
    state: &Arc<AppState>,
    model: &str,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    let db = state.db.clone();
    let value = serde_json::json!({ "model": model }).to_string();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, DEFAULT_MODEL_KEY, &value)
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// The stored first-run setup state. Every field is optional on disk, so
/// older blobs (`{"completed": false}`) keep parsing; a missing key or an
/// unparsable blob reads as completed (fail safe — never trap an existing
/// install behind a wizard).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct SetupState {
    #[serde(default = "default_true")]
    completed: bool,
    /// The bootstrap admin replaced the temporary password (wizard step 1).
    /// `None` only in blobs written before 0.1.150 tracked it: those are
    /// filled in from the admin row on first read (see `read_setup_state`).
    #[serde(default)]
    password_changed: Option<bool>,
    /// Furthest wizard step reached (0-based), so a reload resumes there even
    /// for steps that can be skipped without being done.
    #[serde(default)]
    step: u8,
}

fn default_true() -> bool {
    true
}

impl Default for SetupState {
    fn default() -> Self {
        Self {
            completed: true,
            password_changed: Some(false),
            step: 0,
        }
    }
}

/// Highest step index the wizard has (Welcome, Connect, Folder, Ready).
const SETUP_LAST_STEP: u8 = 3;

async fn read_setup_state(db: &Db) -> SetupState {
    let read_db = db.clone();
    let raw = tokio::task::spawn_blocking(move || {
        read_db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, SETUP_STATE_KEY)
    })
    .await;
    let mut value: SetupState = match raw {
        Ok(Ok(Some(json))) => serde_json::from_str(&json).unwrap_or_default(),
        _ => SetupState::default(),
    };
    if !value.completed && value.password_changed.is_none() {
        // A pre-0.1.150 install that is mid-wizard: the password change was
        // never recorded. The bootstrap admin row is written once with
        // `updated_at == created_at`; a password change bumps `updated_at`.
        let changed = match db.list_users().await {
            Ok(users) => users
                .iter()
                .any(|u| u.role == "admin" && u.updated_at != u.created_at),
            Err(_) => false,
        };
        value.password_changed = Some(changed);
        if let Err(e) = write_setup_state(db, value).await {
            tracing::warn!("Failed to record the inferred setup password step: {e}");
        }
    }
    value
}

async fn write_setup_state(db: &Db, value: SetupState) -> Result<(), String> {
    let db = db.clone();
    let json = serde_json::to_string(&value).map_err(|e| e.to_string())?;
    match tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, SETUP_STATE_KEY, &json)
    })
    .await
    {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(e) => Err(e.to_string()),
    }
}

fn setup_write_error(e: String) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": e })),
    )
}

/// Whether first-run setup is complete.
async fn setup_completed(db: &Db) -> bool {
    read_setup_state(db).await.completed
}

/// GET /api/settings/setup → `{"completed", "password_changed", "step"}`.
/// Any authenticated user may read it — the UI needs it to decide whether
/// to render the wizard, and where to resume it.
async fn get_setup(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let value = read_setup_state(&state.db).await;
    Json(serde_json::json!({
        "completed": value.completed,
        "password_changed": value.password_changed.unwrap_or(false),
        "step": value.step,
    }))
}

/// POST /api/settings/setup/complete → 204. Marks first-run setup done;
/// only an admin (the one running the wizard) may finish it.
async fn complete_setup(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut value = read_setup_state(&state.db).await;
    value.completed = true;
    write_setup_state(&state.db, value)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(setup_write_error)
}

#[derive(serde::Deserialize)]
struct SetupProgressBody {
    step: u8,
}

/// PUT /api/settings/setup/progress `{step}` → 204. Records the furthest
/// wizard step reached. Only ever moves forward, so a stale tab or a Back
/// click can't rewind where the wizard resumes.
async fn set_setup_progress(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SetupProgressBody>,
) -> impl IntoResponse {
    let mut value = read_setup_state(&state.db).await;
    let step = body.step.min(SETUP_LAST_STEP);
    if value.completed || step <= value.step {
        return Ok(StatusCode::NO_CONTENT);
    }
    value.step = step;
    write_setup_state(&state.db, value)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(setup_write_error)
}

/// Called after an admin changes their password: while first-run setup is
/// still open, that finishes the wizard's mandatory first step, however it
/// was done (the wizard or Settings).
pub async fn note_admin_password_changed(db: &Db) {
    let mut value = read_setup_state(db).await;
    if value.completed || value.password_changed == Some(true) {
        return;
    }
    value.password_changed = Some(true);
    if let Err(e) = write_setup_state(db, value).await {
        tracing::warn!("Failed to record the setup password step: {e}");
    }
}

/// Startup: write the first-run setup flag exactly once, and never touch
/// it again if a key already exists. `fresh_install` is
/// `ensure_admin_user`'s `Some(_)` signal — a bootstrap admin was just
/// created because the DB was empty, so this is a brand-new install and
/// the wizard should show. An existing install (`fresh_install = false`)
/// must never see the wizard, so a missing key there is written as
/// already completed.
pub async fn ensure_setup_state(db: &Db, fresh_install: bool) {
    let existing_db = db.clone();
    let existing = tokio::task::spawn_blocking(move || {
        existing_db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, SETUP_STATE_KEY)
    })
    .await;
    if matches!(existing, Ok(Ok(Some(_)))) {
        return;
    }
    let db = db.clone();
    let value =
        serde_json::json!({ "completed": !fresh_install, "password_changed": false }).to_string();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, SETUP_STATE_KEY, &value)
    })
    .await;
    if let Ok(Err(e)) = res {
        tracing::warn!("Failed to write first-run setup state: {e}");
    }
}

/// Data-retention limits enforced by the periodic sweeper
/// (`service::retention`). Every field is a count/day bound; `0` means
/// "keep forever" — the default for an install that existed before a limit
/// was added, so upgrading never starts deleting existing data until an
/// admin opts in. A new install starts with the file limits of
/// [`RetentionSettings::with_recommended_file_limits`] instead
/// ([`ensure_retention_defaults`]). The one exception is the plugin audit
/// log, new with the component plugin runtime: it is kept 30 days unless
/// the admin changes that.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionSettings {
    /// Delete a repeating-task run session once it's older than this many
    /// days (by `last_activity`). 0 = no age bound.
    #[serde(default)]
    pub repeating_session_max_age_days: u32,
    /// Per repeating task, keep only the newest N run sessions. 0 = no
    /// count bound.
    #[serde(default)]
    pub repeating_session_max_per_task: u32,
    /// For non-worker sessions idle longer than this many days, delete
    /// their events older than the same cutoff. 0 = no age bound.
    #[serde(default)]
    pub event_max_age_days: u32,
    /// For any non-worker session, keep only the newest N events. 0 = no
    /// count bound.
    #[serde(default)]
    pub event_max_count_per_session: u32,
    /// Delete report files older than this many days (by mtime). 0 = no
    /// age bound.
    #[serde(default)]
    pub report_max_age_days: u32,
    /// Keep only the newest N report files overall. 0 = no count bound.
    #[serde(default)]
    pub report_max_count: u32,
    /// Delete a recorded browser run once nothing in its folder was
    /// written for this many days. 0 = keep forever.
    #[serde(default)]
    pub browser_run_max_age_days: u32,
    /// Delete tool images (screenshots a tool returned) older than this
    /// many days. The chat then shows "image expired". 0 = keep forever.
    #[serde(default)]
    pub tool_image_max_age_days: u32,
    /// Delete provider CLI transcripts in Peckboard-managed account folders
    /// once they are this many days old and no session active within that
    /// time points at them; sessions idle that long start their next turn
    /// in a fresh conversation. 0 = keep forever.
    #[serde(default)]
    pub transcript_max_age_days: u32,
    /// Delete files agents shared into a chat (`shared-files`) once they
    /// are this many days old. The chat keeps the card, which then says
    /// the file is no longer stored. 0 = keep forever.
    #[serde(default)]
    pub shared_file_max_age_days: u32,
    /// Delete device activity log rows (what a paired device was asked to
    /// do) older than this many days. 0 = keep forever.
    #[serde(default)]
    pub device_activity_max_age_days: u32,
    /// Delete plugin audit log rows (`plugin_audit`: denials and allowed
    /// network, program, SSH, path and session-control calls) older than
    /// this many days. Default 30; 0 = keep forever.
    #[serde(default = "default_plugin_audit_max_age_days")]
    pub plugin_audit_max_age_days: u32,
}

/// The plugin audit log is kept this many days unless the admin changes it.
pub const DEFAULT_PLUGIN_AUDIT_MAX_AGE_DAYS: u32 = 30;

fn default_plugin_audit_max_age_days() -> u32 {
    DEFAULT_PLUGIN_AUDIT_MAX_AGE_DAYS
}

impl Default for RetentionSettings {
    /// Everything 0 (keep forever) except the plugin audit log (30 days).
    fn default() -> Self {
        RetentionSettings {
            repeating_session_max_age_days: 0,
            repeating_session_max_per_task: 0,
            event_max_age_days: 0,
            event_max_count_per_session: 0,
            report_max_age_days: 0,
            report_max_count: 0,
            browser_run_max_age_days: 0,
            tool_image_max_age_days: 0,
            transcript_max_age_days: 0,
            shared_file_max_age_days: 0,
            device_activity_max_age_days: 0,
            plugin_audit_max_age_days: DEFAULT_PLUGIN_AUDIT_MAX_AGE_DAYS,
        }
    }
}

impl RetentionSettings {
    const MAX_BOUND: u32 = 36_500; // 100 years / 100k rows-ish — guards against fat-fingered input, not a real limit
    /// The file-cleanup limits a new install starts with, and what the
    /// "Use recommended limits" button in Settings fills in. The other
    /// limits (sessions, events, reports) are left as they are.
    pub fn with_recommended_file_limits(mut self) -> Self {
        self.browser_run_max_age_days = 7;
        self.tool_image_max_age_days = 30;
        self.shared_file_max_age_days = 30;
        self.transcript_max_age_days = 30;
        self
    }

    fn validate(&self) -> Result<(), &'static str> {
        let fields = [
            self.repeating_session_max_age_days,
            self.repeating_session_max_per_task,
            self.event_max_age_days,
            self.event_max_count_per_session,
            self.report_max_age_days,
            self.report_max_count,
            self.browser_run_max_age_days,
            self.tool_image_max_age_days,
            self.transcript_max_age_days,
            self.device_activity_max_age_days,
            self.shared_file_max_age_days,
            self.plugin_audit_max_age_days,
        ];
        if fields.iter().any(|&v| v > Self::MAX_BOUND) {
            return Err("retention values must be 36500 or less");
        }
        Ok(())
    }
}

/// Read the retention settings from the plugin store. Defaults to
/// [`RetentionSettings::default`] (everything 0 = keep forever) on
/// missing/unparseable data.
pub async fn retention_settings(state: &AppState) -> RetentionSettings {
    let db = state.db.clone();
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, RETENTION_KEY)
    })
    .await;
    match raw {
        Ok(Ok(Some(json))) => serde_json::from_str(&json).unwrap_or_default(),
        _ => RetentionSettings::default(),
    }
}

/// Startup: give a brand-new install (`fresh_install`, the same signal as
/// [`ensure_setup_state`]) the recommended file-cleanup limits, once. An
/// existing install is never touched: its files stay until an admin turns
/// the limits on in Settings.
pub async fn ensure_retention_defaults(db: &Db, fresh_install: bool) {
    if !fresh_install {
        return;
    }
    let db = db.clone();
    let res = tokio::task::spawn_blocking(move || {
        if db
            .plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, RETENTION_KEY)?
            .is_some()
        {
            return Ok(());
        }
        let value =
            serde_json::to_string(&RetentionSettings::default().with_recommended_file_limits())
                .unwrap();
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, RETENTION_KEY, &value)
            .map(|_| ())
    })
    .await;
    if let Ok(Err(e)) = res {
        tracing::warn!("Failed to write the default retention limits: {e}");
    }
}

/// GET /api/settings/retention/usage → how much disk each kind of prunable
/// file uses right now, plus the recommended limits for the button that
/// turns them on.
async fn retention_usage(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(serde_json::json!({
        "usage": crate::service::retention::measure_usage(&state.config.data_dir).await,
        "recommended": RetentionSettings::default().with_recommended_file_limits(),
    }))
}
/// POST /api/settings/retention/preview → what the file-cleanup limits in
/// the body would delete right now (files + bytes per kind, sessions that
/// would start fresh). Deletes nothing.
async fn preview_retention(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RetentionSettings>,
) -> impl IntoResponse {
    if let Err(msg) = body.validate() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        ));
    }
    Ok(Json(
        crate::service::retention::sweep_files(&state, &body, true).await,
    ))
}

/// 500 with the error text, for the database upkeep routes.
fn upkeep_error(e: impl std::fmt::Display) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": e.to_string() })),
    )
}

/// GET /api/settings/database/stats → file size, reclaimable bytes and row
/// counts per table.
async fn database_stats(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    crate::service::db_maintenance::stats(&state)
        .await
        .map(Json)
        .map_err(upkeep_error)
}

/// POST /api/settings/database/cleanup/preview → what a cleanup would remove
/// right now, per kind. Deletes nothing.
async fn database_cleanup_preview(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    crate::service::db_maintenance::preview_cleanup(&state)
        .await
        .map(Json)
        .map_err(upkeep_error)
}

/// POST /api/settings/database/cleanup → removes leftover and expired rows
/// and reports what went, per kind.
async fn database_cleanup(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    crate::service::db_maintenance::run_cleanup(&state)
        .await
        .map(Json)
        .map_err(upkeep_error)
}

/// POST /api/settings/database/compact → file size before and after. 507
/// when the disk has no room for the temporary copy.
async fn database_compact(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    use crate::service::db_maintenance::CompactError;
    match crate::service::db_maintenance::compact(&state).await {
        Ok(report) => Ok(Json(report)),
        Err(e @ CompactError::NotEnoughSpace { .. }) => Err((
            StatusCode::INSUFFICIENT_STORAGE,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err(upkeep_error(e)),
    }
}

/// POST /api/settings/database/check → `{ok, problems}` from SQLite's
/// integrity check.
async fn database_check(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    crate::service::db_maintenance::check(&state)
        .await
        .map(Json)
        .map_err(upkeep_error)
}

/// GET /api/settings/database/slow → the call sites whose database calls
/// were slow since the server started (`db::slow_ops`), worst first.
async fn database_slow(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let slow = state.db.slow_ops();
    Json(serde_json::json!({
        "threshold_ms": crate::db::slow_ops::SLOW_MS,
        "since": slow.started_at(),
        "operations": slow.top(15),
    }))
}
/// GET /api/settings/retention → [`RetentionSettings`] as JSON.
async fn get_retention(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(retention_settings(&state).await)
}

/// PUT /api/settings/retention → 204. Applies on the sweeper's next hourly
/// tick (it reloads settings every pass), not immediately.
async fn set_retention(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RetentionSettings>,
) -> impl IntoResponse {
    if let Err(msg) = body.validate() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        ));
    }
    let db = state.db.clone();
    let value = serde_json::to_string(&body).unwrap();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, RETENTION_KEY, &value)
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// Plugin-store key for memory settings (`{"short_term_hours": N}`).
const MEMORY_KEY: &str = "memory";

/// How long a short-term memory note lives after it was last written, in
/// hours. Missing/unparseable ⇒ the default; always within the allowed
/// bounds. Read when a note is written and when the prompt is rendered.
pub async fn short_term_memory_hours(db: &crate::db::Db) -> i64 {
    use crate::db::crud::{DEFAULT_SHORT_TERM_HOURS, MAX_SHORT_TERM_HOURS, MIN_SHORT_TERM_HOURS};
    let db = db.clone();
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, MEMORY_KEY)
    })
    .await;
    match raw {
        Ok(Ok(Some(json))) => serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| v.get("short_term_hours").and_then(|h| h.as_i64()))
            .map(|h| h.clamp(MIN_SHORT_TERM_HOURS, MAX_SHORT_TERM_HOURS))
            .unwrap_or(DEFAULT_SHORT_TERM_HOURS),
        _ => DEFAULT_SHORT_TERM_HOURS,
    }
}

/// GET /api/settings/memory → `{"short_term_hours": N, "min_hours", "max_hours"}`.
async fn get_memory_settings(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(serde_json::json!({
        "short_term_hours": short_term_memory_hours(&state.db).await,
        "min_hours": crate::db::crud::MIN_SHORT_TERM_HOURS,
        "max_hours": crate::db::crud::MAX_SHORT_TERM_HOURS,
    }))
}

#[derive(serde::Deserialize)]
struct MemorySettingsBody {
    short_term_hours: i64,
}

/// PUT /api/settings/memory `{"short_term_hours": N}` → 204. Applies to
/// notes written from now on; existing notes keep the time they were given.
async fn set_memory_settings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<MemorySettingsBody>,
) -> impl IntoResponse {
    use crate::db::crud::{MAX_SHORT_TERM_HOURS, MIN_SHORT_TERM_HOURS};
    if !(MIN_SHORT_TERM_HOURS..=MAX_SHORT_TERM_HOURS).contains(&body.short_term_hours) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!(
                    "short-term memory must last between {MIN_SHORT_TERM_HOURS} and {MAX_SHORT_TERM_HOURS} hours"
                ),
            })),
        ));
    }
    let db = state.db.clone();
    let value = serde_json::json!({ "short_term_hours": body.short_term_hours }).to_string();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, MEMORY_KEY, &value)
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// GET /api/settings/speaker-listening → the speaker listening settings
/// plus their bounds.
async fn get_speaker_listening(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    use crate::service::speaker_mic::settings as s;
    let v = s::load(&state.db).await;
    Json(serde_json::json!({
        "end_silence_ms": v.end_silence_ms,
        "follow_up_secs": v.follow_up_secs,
        "end_on_wrap_up": v.end_on_wrap_up,
        "end_silence_min_ms": s::END_SILENCE_MIN_MS,
        "end_silence_max_ms": s::END_SILENCE_MAX_MS,
        "follow_up_max_secs": s::FOLLOW_UP_MAX_SECS,
    }))
}

/// PUT /api/settings/speaker-listening `{end_silence_ms, follow_up_secs,
/// end_on_wrap_up}` → the stored (clamped) settings. Speakers pick them up
/// within a few seconds.
async fn set_speaker_listening(
    State(state): State<Arc<AppState>>,
    Json(body): Json<crate::service::speaker_mic::settings::Listening>,
) -> impl IntoResponse {
    match crate::service::speaker_mic::settings::save(&state.db, body).await {
        Ok(v) => Ok(Json(v)),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}
/// The pre-hatcher research system-prompt NAME: the configured library name,
/// or [`PRE_HATCHER_DEFAULT_SYSTEM_PROMPT`] when unset/empty. Read per turn by
/// the `session.message.before` dispatch path, which resolves it to a body.
pub async fn pre_hatcher_system_prompt_name(state: &Arc<AppState>) -> String {
    let db = state.db.clone();
    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(
            SETTINGS_NS,
            SETTINGS_COLLECTION,
            PRE_HATCHER_SYSTEM_PROMPT_KEY,
        )
    })
    .await;
    let configured = match raw {
        Ok(Ok(Some(json))) => serde_json::from_str::<serde_json::Value>(&json)
            .ok()
            .and_then(|v| v.get("name").and_then(|m| m.as_str()).map(str::to_string))
            .filter(|m| !m.trim().is_empty()),
        _ => None,
    };
    configured.unwrap_or_else(|| PRE_HATCHER_DEFAULT_SYSTEM_PROMPT.to_string())
}

/// GET /api/settings/pre-hatcher-prompt → `{"name": "fable 5"}` (the effective
/// name, defaulting when unset).
async fn get_pre_hatcher_prompt(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let name = pre_hatcher_system_prompt_name(&state).await;
    Json(serde_json::json!({ "name": name }))
}

#[derive(serde::Deserialize)]
struct PreHatcherPromptBody {
    name: String,
}

/// PUT /api/settings/pre-hatcher-prompt `{"name": "fable 5"}` → 204. Empty
/// clears the override (reverts to the default). Takes effect on each chat's
/// next message. The name is validated at dispatch time — an unknown name
/// simply resolves to no system-prompt override.
async fn set_pre_hatcher_prompt(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PreHatcherPromptBody>,
) -> impl IntoResponse {
    let name = body.name.trim().to_string();
    if name.chars().count() > 200 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "name too long" })),
        ));
    }
    let db = state.db.clone();
    let value = serde_json::json!({ "name": name }).to_string();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(
            SETTINGS_NS,
            SETTINGS_COLLECTION,
            PRE_HATCHER_SYSTEM_PROMPT_KEY,
            &value,
        )
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// GET /api/settings/approved-commands → `{"programs":[...]}`, sorted asc.
async fn list_approved(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let db = state.db.clone();
    let rows =
        tokio::task::spawn_blocking(move || db.plugin_store_list_blocking(NS, ALWAYS_COLLECTION))
            .await;

    match rows {
        Ok(Ok(rows)) => {
            // The list is already key-ascending from the DB, but sort again
            // defensively so the contract holds regardless of storage order.
            let mut programs: Vec<String> = rows.into_iter().map(|(key, _)| key).collect();
            programs.sort();
            Ok(Json(serde_json::json!({ "programs": programs })))
        }
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// DELETE /api/settings/approved-commands/{program} → 204. Revokes an
/// "always" grant; a missing program is a no-op (still 204).
async fn delete_approved(
    State(state): State<Arc<AppState>>,
    Path(program): Path<String>,
) -> impl IntoResponse {
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_delete_blocking(NS, ALWAYS_COLLECTION, &program)
    })
    .await;

    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// Read hidden-provider settings for dispatch and availability decisions.
pub(crate) async fn load_hidden_providers(db: Db) -> anyhow::Result<HashSet<String>> {
    #[derive(serde::Deserialize)]
    struct HiddenProviders {
        ids: HashSet<String>,
    }

    let raw = tokio::task::spawn_blocking(move || {
        db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, HIDDEN_PROVIDERS_KEY)
            .map_err(|e| anyhow::anyhow!("{e}"))
    })
    .await??;
    match raw {
        Some(json) => Ok(serde_json::from_str::<HiddenProviders>(&json)?.ids),
        None => Ok(HashSet::new()),
    }
}

pub(crate) async fn hidden_providers_for_db(db: Db) -> HashSet<String> {
    load_hidden_providers(db).await.unwrap_or_default()
}
/// Returns the set of hidden provider ids. Empty → nothing hidden (default).
pub async fn hidden_providers(state: &Arc<AppState>) -> HashSet<String> {
    hidden_providers_for_db(state.db.clone()).await
}

/// GET /api/settings/providers → `{"providers":[{"id","display_name","hidden"}]}`
/// All registered providers (static list), sorted by display_name.
/// Whether the built-in `mock` provider (used by e2e's `mock:*` models)
/// should appear in the Providers & Accounts settings UI. It's always
/// registered and always reachable via `/api/models` — gating here only
/// hides the toggle from production users, it never affects registration
/// or model dispatch.
fn dev_providers_visible() -> bool {
    cfg!(debug_assertions) || std::env::var("PECKBOARD_SHOW_MOCK_PROVIDER").is_ok_and(|v| v == "1")
}

async fn get_providers(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let hidden = hidden_providers(&state).await;
    let show_mock = dev_providers_visible();
    let mut providers = state.provider_registry.list_providers().await;
    providers.retain(|p| show_mock || p.id != "mock");
    providers.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    Json(serde_json::json!({
        "providers": providers.iter().map(|p| serde_json::json!({
            "id": p.id,
            "display_name": p.display_name,
            "hidden": hidden.contains(&p.id),
        })).collect::<Vec<_>>(),
    }))
}

#[derive(serde::Deserialize)]
struct ProviderHiddenBody {
    hidden: bool,
}

/// PUT /api/settings/providers/{id} `{"hidden": bool}` → 204.
/// 404 if the provider id is not in the registry.
async fn set_provider_hidden(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ProviderHiddenBody>,
) -> impl IntoResponse {
    if state.provider_registry.get_info(&id).await.is_none() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown provider" })),
        ));
    }
    let db = state.db.clone();
    let hidden = body.hidden;
    let res = tokio::task::spawn_blocking(move || {
        let current_json =
            db.plugin_store_get_blocking(SETTINGS_NS, SETTINGS_COLLECTION, HIDDEN_PROVIDERS_KEY)?;
        let mut ids: HashSet<String> = current_json
            .as_deref()
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .and_then(|v| {
                v.get("ids").and_then(|arr| arr.as_array()).map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
            })
            .unwrap_or_default();
        if hidden {
            ids.insert(id);
        } else {
            ids.remove(&id);
        }
        let mut sorted: Vec<String> = ids.into_iter().collect();
        sorted.sort();
        let value = serde_json::json!({ "ids": sorted }).to_string();
        db.plugin_store_put_blocking(
            SETTINGS_NS,
            SETTINGS_COLLECTION,
            HIDDEN_PROVIDERS_KEY,
            &value,
        )
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}
/// One provider's base-prompt state for the settings UI.
async fn provider_prompt_json(
    registry: &crate::provider::registry::ProviderRegistry,
    id: &str,
    label: &str,
    overrides: &std::collections::BTreeMap<String, String>,
) -> serde_json::Value {
    let provider = registry.get_provider(id).await;
    let default = match provider
        .as_ref()
        .and_then(|provider| provider.provider_release())
    {
        Some((_, description)) => format!(
            "{}{}",
            description.base_prompt.as_deref().unwrap_or_default(),
            crate::provider::WORKING_STYLE
        ),
        None => base_prompt::default_base_prompt(id),
    };
    serde_json::json!({
        "provider": id,
        "label": label,
        "default": default,
        "override": overrides.get(id).filter(|s| !s.trim().is_empty()),
    })
}

/// GET /api/settings/provider-prompts → `[{provider, label, default,
/// override}]` for every registered provider (`override` null = default in
/// use), sorted like `/api/settings/providers`.
async fn get_provider_prompts(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let show_mock = dev_providers_visible();
    let mut providers = state.provider_registry.list_providers().await;
    providers.retain(|p| show_mock || p.id != "mock");
    providers.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    let overrides = base_prompt::overrides(&state.db).await;
    let mut values = Vec::with_capacity(providers.len());
    for provider in providers {
        values.push(
            provider_prompt_json(
                &state.provider_registry,
                &provider.id,
                &provider.display_name,
                &overrides,
            )
            .await,
        );
    }
    Json(values)
}

#[derive(serde::Deserialize)]
struct ProviderPromptBody {
    text: Option<String>,
}

/// PUT /api/settings/provider-prompts/{provider} `{"text": string|null}` →
/// the updated entry. `null` or blank text resets to the default. 404 for
/// an unregistered provider. Takes effect on each session's next turn.
async fn set_provider_prompt(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ProviderPromptBody>,
) -> impl IntoResponse {
    let Some(info) = state.provider_registry.get_info(&id).await else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown provider" })),
        ));
    };
    if let Err(e) = base_prompt::set_override(&state.db, &id, body.text).await {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        ));
    }
    let overrides = base_prompt::overrides(&state.db).await;
    Ok(Json(
        provider_prompt_json(
            &state.provider_registry,
            &id,
            &info.display_name,
            &overrides,
        )
        .await,
    ))
}

/// One tier row, in both directions of `/api/settings/provider-tiers/{id}`.
#[derive(serde::Deserialize)]
struct ProviderTierRow {
    tier: i32,
    #[serde(default)]
    models: Vec<String>,
}

#[derive(serde::Deserialize)]
struct ProviderTiersBody {
    tiers: Vec<ProviderTierRow>,
}

/// Account-scoped catalogs label entries `[Account] Model`; a tier row names
/// the model on every account, so the prefix would mislead.
fn strip_account_label<'a>(display_name: &'a str, id: &str) -> &'a str {
    if split_model_account(id).1.is_none() {
        return display_name;
    }
    display_name
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .map_or(display_name, |(_, name)| name)
}

/// The settings view of one provider's tiers: every level with its assigned
/// models, plus the catalog deduped to base models with each one's own tier.
/// `None` for an unknown provider.
async fn provider_tiers_json(state: &AppState, id: &str) -> Option<serde_json::Value> {
    let info = state.provider_registry.get_info(id).await?;
    let models = state.provider_registry.catalog_models(id).await?;
    let assignments = state.provider_registry.tier_assignments(id);
    let mut seen = HashSet::new();
    let catalog: Vec<serde_json::Value> = models
        .iter()
        .filter(|m| seen.insert(split_model_account(&m.id).0))
        .map(|m| {
            serde_json::json!({
                "id": split_model_account(&m.id).0,
                "display_name": strip_account_label(&m.display_name, &m.id),
                "default_tier": m.tier,
            })
        })
        .collect();
    let tiers: Vec<serde_json::Value> = TIER_LEVELS
        .iter()
        .map(|(tier, label)| {
            serde_json::json!({
                "tier": tier,
                "label": label,
                "models": assignments.models_in(*tier),
            })
        })
        .collect();
    Some(serde_json::json!({
        "provider": id,
        "display_name": info.display_name,
        "tiers": tiers,
        "catalog": catalog,
    }))
}

/// GET /api/settings/provider-tiers/{provider} → the provider's tier view.
/// Probes the provider's catalog, so it can take as long as a model refresh.
async fn get_provider_tiers(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match provider_tiers_json(&state, &id).await {
        Some(body) => Ok(Json(body)),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown provider" })),
        )),
    }
}

/// PUT /api/settings/provider-tiers/{provider} `{"tiers":[{"tier","models"}]}`
/// → the updated view. Replaces the provider's assignments; no models at all
/// resets to the catalog's own tiers. 400 for an unknown tier or a model
/// assigned twice. Models aren't checked against the catalog: one that is
/// missing may only be gone temporarily, and resolution skips it meanwhile.
async fn set_provider_tiers(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<ProviderTiersBody>,
) -> impl IntoResponse {
    let error = |status: StatusCode, message: String| {
        (status, Json(serde_json::json!({ "error": message })))
    };
    if state.provider_registry.get_info(&id).await.is_none() {
        return Err(error(StatusCode::NOT_FOUND, "unknown provider".to_string()));
    }
    let mut raw: std::collections::BTreeMap<i32, Vec<String>> = Default::default();
    for row in body.tiers {
        raw.entry(row.tier).or_default().extend(row.models);
    }
    let assignments = TierAssignments::new(raw).map_err(|e| error(StatusCode::BAD_REQUEST, e))?;
    tiers::save(&state.db, &state.provider_registry, &id, assignments)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    provider_tiers_json(&state, &id)
        .await
        .map(Json)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "unknown provider".to_string()))
}

/// GET /api/settings/mcp-servers → the user-defined MCP server list plus
/// which providers can consume it (the UI greys out the rest).
async fn get_mcp_servers(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let servers = user_servers::load(&state.db).await;
    Json(serde_json::json!({
        "servers": servers,
        "supported_providers": user_servers::MCP_SUPPORTED_PROVIDERS,
    }))
}

#[derive(serde::Deserialize)]
struct McpServersBody {
    servers: Vec<user_servers::UserMcpServer>,
}

/// PUT /api/settings/mcp-servers `{"servers":[...]}` → 204. Validated as a
/// whole list; applies from each session's next dispatched turn (the
/// per-session config file is rewritten before every turn, see
/// `service::mcp_server::user_servers`).
async fn set_mcp_servers(
    State(state): State<Arc<AppState>>,
    Json(body): Json<McpServersBody>,
) -> impl IntoResponse {
    if let Err(msg) = user_servers::validate(&body.servers) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        ));
    }
    let value = match serde_json::to_string(&body.servers) {
        Ok(v) => v,
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            ));
        }
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.plugin_store_put_blocking(
            SETTINGS_NS,
            SETTINGS_COLLECTION,
            user_servers::MCP_SERVERS_KEY,
            &value,
        )
    })
    .await;
    match res {
        Ok(Ok(_)) => Ok(StatusCode::NO_CONTENT),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// POST /api/settings/mcp-servers/probe — connect to ONE server entry (saved
/// or a yet-unsaved editor draft) and list its tools. Always 200: a dead
/// server is a result (`{"ok":false,"error"}`), not a transport error. The
/// stdio probe runs the configured command server-side — the same trust model
/// as dispatch, which already launches every enabled server each turn.
async fn probe_mcp_server(
    State(state): State<Arc<AppState>>,
    Json(server): Json<user_servers::UserMcpServer>,
) -> impl IntoResponse {
    if let Err(msg) = user_servers::validate(std::slice::from_ref(&server)) {
        return Json(serde_json::json!({ "ok": false, "error": msg }));
    }
    let mut entry = user_servers::entry_json(&server);
    // OAuth servers probe with the same injected Authorization header a
    // session would get — including the just-connected, not-yet-saved case.
    if server.auth == "oauth" {
        match crate::service::mcp_server::oauth::bearer_for_server(&state.db, &server).await {
            Some(bearer) => {
                entry["headers"]["Authorization"] = serde_json::Value::String(bearer);
            }
            None => {
                return Json(serde_json::json!({
                    "ok": false,
                    "error": "not signed in yet — use the Sign in button above first",
                }));
            }
        }
    }
    let probe = async {
        let mut client = crate::service::mcp_client::McpClient::connect(&server.name, &entry)
            .await
            .map_err(|e| e.to_string())?;
        client
            .list_tools()
            .await
            .map_err(|e| format!("connected, but tools/list failed: {e}"))
    };
    // The client's own SETUP_TIMEOUT covers each request; this caps the whole
    // probe so the settings UI never hangs on a slow-to-die process.
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), probe).await;
    let payload = match result {
        Ok(Ok(tools)) => serde_json::json!({
            "ok": true,
            "tools": tools
                .iter()
                .map(|t| serde_json::json!({ "name": t.name, "description": t.description }))
                .collect::<Vec<_>>(),
        }),
        Ok(Err(e)) => serde_json::json!({ "ok": false, "error": e }),
        Err(_) => serde_json::json!({ "ok": false, "error": "probe timed out after 20 seconds" }),
    };
    Json(payload)
}

#[derive(serde::Deserialize)]
struct CheckCommandBody {
    command: String,
}

/// POST /api/settings/mcp-servers/check-command — does a stdio server's
/// `command` exist on this host's PATH? Returns install hints and a
/// suggested working folder for a one-off install session when it doesn't.
async fn check_mcp_command(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CheckCommandBody>,
) -> impl IntoResponse {
    use crate::service::mcp_server::command_check;
    let checked = command_check::check_command(&body.command);
    let suggested = command_check::suggested_install_folder(&body.command, &state.config.data_dir);
    Json(serde_json::json!({
        "found": checked.found,
        "resolved_path": checked.resolved_path.map(|p| p.to_string_lossy().to_string()),
        "hints": command_check::install_hints(&body.command),
        "suggested_folder_path": suggested.to_string_lossy().to_string(),
    }))
}

/// The TLS blob every route below answers with: what the HTTPS listener is
/// serving right now, plus the port it listens on. `source` is spelled for
/// the UI (`self-signed`), not with [`TlsSource`]'s snake_case serde name.
fn tls_status_json(state: &AppState) -> serde_json::Value {
    let status = state.tls.snapshot();
    let source = match status.source {
        Some(TlsSource::Uploaded) => "uploaded",
        Some(TlsSource::SelfSigned) => "self-signed",
        None => "none",
    };
    serde_json::json!({
        "https_enabled": status.https_enabled,
        "https_port": state.config.https_port,
        "source": source,
        "sans": status.sans,
        "not_after": status.not_after,
        "error": status.last_error,
    })
}

/// GET /api/settings/tls → the current TLS status, plus the managed
/// certificates, stored DNS credentials (masked) and the provider catalog.
async fn get_tls(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut body = tls_status_json(&state);
    let certificates: Vec<_> = match state.db.list_tls_certificates().await {
        Ok(rows) => rows.iter().map(acme::certificate_json).collect(),
        Err(e) => {
            tracing::warn!("Failed to list TLS certificates: {e:#}");
            Vec::new()
        }
    };
    let credentials: Vec<_> = match state.db.list_dns_credentials().await {
        Ok(rows) => rows
            .iter()
            .map(|r| acme::credential_json(&state.ssh_vault_key, r))
            .collect(),
        Err(e) => {
            tracing::warn!("Failed to list DNS credentials: {e:#}");
            Vec::new()
        }
    };
    body["certificates"] = serde_json::json!(certificates);
    body["dns_credentials"] = serde_json::json!(credentials);
    body["dns_providers"] = serde_json::json!(acme::dns::catalog());
    Json(body)
}

#[derive(serde::Deserialize)]
struct TlsCertBody {
    cert_pem: String,
    key_pem: String,
}

/// Shared tail for the three mutating TLS routes. On success
/// `https_enabled` is recomputed and the startup failure banner is
/// cleared: the HTTPS listener is bound once at boot and serves whatever
/// the resolver hands out, so a cert that loads now means HTTPS works now
/// — as long as the socket bound in the first place. When it didn't, new
/// material changes nothing that is actually being served, so the banner
/// stays up (refreshed to say what is really wrong) instead of telling
/// the operator the problem is fixed.
async fn finish_tls_change(
    state: &Arc<AppState>,
    res: Result<anyhow::Result<()>, tokio::task::JoinError>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let err = |e: String| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
    };
    match res {
        Ok(Ok(())) => {
            let bound = state.tls.snapshot().listener_bound;
            state.tls.set_https_enabled(bound);
            let announced = if bound {
                tls::clear_failure_announcement(&state.db).await
            } else {
                tls::announce_failure(
                    &state.db,
                    &format!(
                        "the HTTPS listener never bound on port {}; free the port and restart Peckboard",
                        state.config.https_port
                    ),
                )
                .await
            };
            if let Err(e) = announced {
                tracing::warn!("Failed to update TLS failure announcement: {e}");
            }
            Ok(Json(tls_status_json(state)))
        }
        Ok(Err(e)) => Err(err(format!("{e:#}"))),
        Err(e) => Err(err(e.to_string())),
    }
}

/// POST /api/settings/tls/cert → install an operator-supplied pair and
/// hot-swap it in. 400 if the pair doesn't validate.
async fn upload_tls_cert(
    State(state): State<Arc<AppState>>,
    Json(body): Json<TlsCertBody>,
) -> impl IntoResponse {
    if let Err(e) = tls::validate_pem_pair(body.cert_pem.as_bytes(), body.key_pem.as_bytes()) {
        let msg = format!("{e:#}");
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        ));
    }

    let data_dir = state.config.data_dir.clone();
    let tls_state = state.tls.clone();
    let res = tokio::task::spawn_blocking(move || {
        let material = tls::install_uploaded(&data_dir, &body.cert_pem, &body.key_pem)?;
        tls_state.load_from(&data_dir, &material)
    })
    .await;
    finish_tls_change(&state, res).await
}

/// DELETE /api/settings/tls/cert → drop the uploaded pair and fall back to
/// the self-signed cert, generating one if none is on disk.
async fn delete_tls_cert(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let data_dir = state.config.data_dir.clone();
    let tls_state = state.tls.clone();
    let res = tokio::task::spawn_blocking(move || {
        tls::clear_uploaded(&data_dir)?;
        let material = tls::ensure_certs(&data_dir)?;
        tls_state.load_from(&data_dir, &material)
    })
    .await;
    finish_tls_change(&state, res).await
}

/// POST /api/settings/tls/regenerate → issue a fresh self-signed cert over
/// the SANs this host answers on *now*, so addresses gained since boot are
/// covered. Uploaded material still wins if the operator has some
/// installed: this refreshes the fallback, it does not revert to it (that's
/// `DELETE /api/settings/tls/cert`).
async fn regenerate_tls_cert(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let data_dir = state.config.data_dir.clone();
    let tls_state = state.tls.clone();
    let res = tokio::task::spawn_blocking(move || {
        tls::regenerate_self_signed(&data_dir)?;
        let material = tls::ensure_certs(&data_dir)?;
        tls_state.load_from(&data_dir, &material)
    })
    .await;
    finish_tls_change(&state, res).await
}

type ApiError = (StatusCode, Json<serde_json::Value>);

fn api_err(status: StatusCode, msg: impl Into<String>) -> ApiError {
    (status, Json(serde_json::json!({ "error": msg.into() })))
}

fn internal(e: anyhow::Error) -> ApiError {
    api_err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

#[derive(serde::Deserialize)]
struct DnsCredentialBody {
    provider: String,
    label: String,
    #[serde(default)]
    fields: acme::dns::Credentials,
}

/// POST /api/settings/tls/dns-credentials → 201 masked credential.
async fn create_dns_credential(
    State(state): State<Arc<AppState>>,
    Json(body): Json<DnsCredentialBody>,
) -> Result<impl IntoResponse, ApiError> {
    let label = body.label.trim().to_string();
    if label.is_empty() {
        return Err(api_err(StatusCode::BAD_REQUEST, "label is required"));
    }
    let fields = acme::validate_credentials(&body.provider, &body.fields)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let row = crate::db::models::DnsCredentialRow {
        id: uuid::Uuid::new_v4().to_string(),
        provider: body.provider,
        label,
        credentials: acme::seal_credentials(&state.ssh_vault_key, &fields).map_err(internal)?,
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    state
        .db
        .insert_dns_credential(row.clone())
        .await
        .map_err(internal)?;
    Ok((
        StatusCode::CREATED,
        Json(acme::credential_json(&state.ssh_vault_key, &row)),
    ))
}

/// DELETE /api/settings/tls/dns-credentials/{id} → 204; 409 while a
/// certificate still references it.
async fn delete_dns_credential(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    match state
        .db
        .delete_dns_credential(&id)
        .await
        .map_err(internal)?
    {
        Some(true) => Ok(StatusCode::NO_CONTENT),
        Some(false) => Err(api_err(
            StatusCode::CONFLICT,
            "a certificate still uses this DNS credential; delete the certificate first",
        )),
        None => Err(api_err(StatusCode::NOT_FOUND, "DNS credential not found")),
    }
}

#[derive(serde::Deserialize)]
struct TestCredentialBody {
    domain: String,
}

/// POST /api/settings/tls/dns-credentials/{id}/test → create + delete a
/// `_acme-challenge` TXT record through the provider.
async fn test_dns_credential(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<TestCredentialBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cred = state
        .db
        .get_dns_credential(&id)
        .await
        .map_err(internal)?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "DNS credential not found"))?;
    let raw = body.domain.trim();
    let domain = acme::normalize_domains(&[raw.strip_prefix("*.").unwrap_or(raw).to_string()])
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?
        .remove(0);
    acme::test_credential(&state.ssh_vault_key, &cred, &domain)
        .await
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(serde::Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum CertificateBody {
    Acme {
        domains: Vec<String>,
        dns_credential_id: String,
        #[serde(default)]
        acme_email: Option<String>,
        #[serde(default)]
        staging: bool,
    },
    Uploaded {
        cert_pem: String,
        key_pem: String,
    },
}

/// POST /api/settings/tls/certificates → 202 pending ACME cert (issued in
/// the background) or 201 uploaded cert.
async fn create_certificate(
    State(state): State<Arc<AppState>>,
    body: Result<Json<CertificateBody>, axum::extract::rejection::JsonRejection>,
) -> Result<impl IntoResponse, ApiError> {
    let Json(body) = body.map_err(|e| api_err(StatusCode::BAD_REQUEST, e.body_text()))?;
    match body {
        CertificateBody::Uploaded { cert_pem, key_pem } => {
            let row = acme::install_uploaded(&state, &cert_pem, &key_pem)
                .await
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            Ok((StatusCode::CREATED, Json(acme::certificate_json(&row))))
        }
        CertificateBody::Acme {
            domains,
            dns_credential_id,
            acme_email,
            staging,
        } => {
            let domains = acme::normalize_domains(&domains)
                .map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
            let email = acme_email
                .map(|e| e.trim().to_string())
                .filter(|e| !e.is_empty());
            if let Some(e) = &email
                && (!e.contains('@') || e.contains(char::is_whitespace))
            {
                return Err(api_err(StatusCode::BAD_REQUEST, "invalid ACME email"));
            }
            if state
                .db
                .get_dns_credential(&dns_credential_id)
                .await
                .map_err(internal)?
                .is_none()
            {
                return Err(api_err(StatusCode::BAD_REQUEST, "unknown DNS credential"));
            }
            let now = chrono::Utc::now().to_rfc3339();
            let row = crate::db::models::TlsCertificateRow {
                id: uuid::Uuid::new_v4().to_string(),
                source: "acme".into(),
                domains: serde_json::to_string(&domains).map_err(|e| internal(e.into()))?,
                dns_credential_id: Some(dns_credential_id),
                acme_email: email,
                staging,
                status: "pending".into(),
                last_error: None,
                not_after: None,
                created_at: now.clone(),
                updated_at: now,
            };
            state
                .db
                .insert_tls_certificate(row.clone())
                .await
                .map_err(internal)?;
            acme::spawn_issue(state.clone(), row.id.clone())
                .await
                .map_err(internal)?;
            Ok((StatusCode::ACCEPTED, Json(acme::certificate_json(&row))))
        }
    }
}

/// POST /api/settings/tls/certificates/{id}/renew → 202 (ACME only). A
/// renewal already running is left alone.
async fn renew_certificate(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let row = state
        .db
        .get_tls_certificate(&id)
        .await
        .map_err(internal)?
        .ok_or_else(|| api_err(StatusCode::NOT_FOUND, "certificate not found"))?;
    if row.source != "acme" {
        return Err(api_err(
            StatusCode::BAD_REQUEST,
            "only Let's Encrypt certificates can be renewed",
        ));
    }
    acme::spawn_issue(state.clone(), id.clone())
        .await
        .map_err(internal)?;
    let row = state
        .db
        .get_tls_certificate(&id)
        .await
        .map_err(internal)?
        .unwrap_or(row);
    Ok((StatusCode::ACCEPTED, Json(acme::certificate_json(&row))))
}

/// DELETE /api/settings/tls/certificates/{id} → 204.
async fn delete_certificate(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if acme::delete_certificate(&state, &id)
        .await
        .map_err(internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(api_err(StatusCode::NOT_FOUND, "certificate not found"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::middleware::tests::{seed_authenticated_user, test_state};
    use axum::body::Body;
    use axum::http::{Request, header};
    use tower::ServiceExt;

    fn app(state: Arc<AppState>) -> Router {
        Router::new().merge(router(state.clone())).with_state(state)
    }

    /// A throwaway cert/key pair standing in for operator-supplied material.
    fn generate_pem_pair(dns: &str) -> (String, String) {
        let key_pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.subject_alt_names = vec![rcgen::SanType::DnsName(dns.try_into().unwrap())];
        let cert = params.self_signed(&key_pair).unwrap();
        (cert.pem(), key_pair.serialize_pem())
    }

    async fn call(
        state: &Arc<AppState>,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let req = match body {
            Some(v) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let resp = app(state.clone()).oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    /// The TLS routes read and replace the key material the whole host is
    /// served with, so an admin-created non-admin must not reach any of
    /// them — not even the read.
    #[tokio::test]
    async fn non_admin_cannot_reach_the_tls_routes() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "user").await;
        let (cert_pem, key_pem) = generate_pem_pair("uploaded.example");

        for (method, uri, body) in [
            ("GET", "/api/settings/tls", None),
            (
                "POST",
                "/api/settings/tls/cert",
                Some(serde_json::json!({ "cert_pem": cert_pem, "key_pem": key_pem })),
            ),
            ("DELETE", "/api/settings/tls/cert", None),
            ("POST", "/api/settings/tls/regenerate", None),
        ] {
            let (status, _) = call(&state, &token, method, uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        }
        assert!(
            !dir.path().join("certs").exists(),
            "a rejected request must not write any cert material"
        );
    }

    #[tokio::test]
    async fn admin_reads_the_tls_status() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;

        let (status, body) = call(&state, &token, "GET", "/api/settings/tls", None).await;
        assert_eq!(status, StatusCode::OK);
        // Nothing loaded in a bare test state.
        assert_eq!(body["source"], "none");
        assert_eq!(body["https_enabled"], false);
        assert_eq!(body["https_port"], 0);
        assert_eq!(body["error"], serde_json::Value::Null);
    }
    /// Test mode end to end: store a mock DNS credential (masked on the way
    /// out), request an ACME cert, watch it reach `issued` with its TXT
    /// records cleaned up, see it served by SNI, and see the credential
    /// refuse deletion while the cert uses it.
    #[tokio::test]
    async fn acme_test_mode_issues_a_managed_certificate() {
        // The mock DNS provider is env-gated; test-mode issuance is forced
        // on this state directly.
        unsafe { std::env::set_var(acme::TEST_ENV, "1") };
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        state.tls.acme.set_test_mode(true);
        let token = seed_authenticated_user(&state, "admin").await;

        let (status, cred) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/dns-credentials",
            Some(serde_json::json!({
                "provider": "mock",
                "label": "Mock zone",
                "fields": { "token": "supersecret1234" },
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{cred}");
        assert_eq!(cred["fields"]["token"], "••••1234");
        let cred_id = cred["id"].as_str().unwrap().to_string();

        let (status, _) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/certificates",
            Some(serde_json::json!({
                "source": "acme",
                "domains": ["a.*.example.com"],
                "dns_credential_id": cred_id,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, cert) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/certificates",
            Some(serde_json::json!({
                "source": "acme",
                "domains": [" App.Peck-Route.test ", "*.peck-route.test"],
                "dns_credential_id": cred_id,
                "acme_email": "ops@example.com",
                "staging": true,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{cert}");
        assert_eq!(cert["status"], "pending");
        assert_eq!(
            cert["domains"],
            serde_json::json!(["app.peck-route.test", "*.peck-route.test"])
        );
        let cert_id = cert["id"].as_str().unwrap().to_string();

        let mut issued = serde_json::Value::Null;
        for _ in 0..200 {
            let (_, body) = call(&state, &token, "GET", "/api/settings/tls", None).await;
            let c = body["certificates"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == cert_id.as_str())
                .cloned()
                .unwrap();
            if c["status"] != "pending" {
                issued = c;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(issued["status"], "issued", "{issued}");
        assert!(issued["not_after"].is_string());
        assert!(
            !acme::dns::mock::records()
                .iter()
                .any(|(fqdn, _)| fqdn.ends_with("peck-route.test")),
            "challenge TXT records must be deleted after issuance"
        );
        assert!(state.tls.managed_ids().contains(&cert_id));

        let (status, _) = call(
            &state,
            &token,
            "DELETE",
            &format!("/api/settings/tls/dns-credentials/{cred_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);

        let (status, _) = call(
            &state,
            &token,
            "DELETE",
            &format!("/api/settings/tls/certificates/{cert_id}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(state.tls.managed_ids().is_empty());
    }

    #[tokio::test]
    async fn a_malformed_upload_is_rejected_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;

        let (status, body) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/cert",
            Some(serde_json::json!({ "cert_pem": "not a pem", "key_pem": "nor is this" })),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"].as_str().unwrap().contains("no certificate"),
            "got {body}"
        );
        assert!(!dir.path().join("certs/uploaded-cert.pem").exists());
    }

    #[tokio::test]
    async fn a_certificate_without_its_key_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let (cert_pem, _) = generate_pem_pair("uploaded.example");

        let (status, body) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/cert",
            Some(serde_json::json!({ "cert_pem": cert_pem, "key_pem": "" })),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"].as_str().unwrap().contains("no private key"),
            "got {body}"
        );
        assert!(!dir.path().join("certs/uploaded-cert.pem").exists());
    }

    /// Both halves parse, but they're from different pairs — the gate is
    /// `with_single_cert`, which compares the key against the leaf.
    #[tokio::test]
    async fn a_key_that_does_not_match_the_certificate_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let (cert_pem, _) = generate_pem_pair("one.example");
        let (_, key_pem) = generate_pem_pair("two.example");

        let (status, body) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/cert",
            Some(serde_json::json!({ "cert_pem": cert_pem, "key_pem": key_pem })),
        )
        .await;

        assert_eq!(status, StatusCode::BAD_REQUEST, "got {body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("do not work together"),
            "got {body}"
        );
        assert!(!dir.path().join("certs/uploaded-cert.pem").exists());
    }

    #[tokio::test]
    async fn admin_upload_hot_swaps_and_reports_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let (cert_pem, key_pem) = generate_pem_pair("uploaded.example");

        let (status, body) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/cert",
            Some(serde_json::json!({ "cert_pem": cert_pem, "key_pem": key_pem })),
        )
        .await;

        assert_eq!(status, StatusCode::OK, "got {body}");
        assert_eq!(body["source"], "uploaded");
        assert_eq!(body["error"], serde_json::Value::Null);
        assert!(body["not_after"].is_string(), "got {body}");
        assert!(dir.path().join("certs/uploaded-cert.pem").exists());
        assert!(dir.path().join("certs/uploaded-key.pem").exists());

        // The status route agrees, so the swap really landed in TlsState.
        let (_, again) = call(&state, &token, "GET", "/api/settings/tls", None).await;
        assert_eq!(again["source"], "uploaded");
    }

    #[tokio::test]
    async fn deleting_the_uploaded_certificate_reverts_to_self_signed() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let (cert_pem, key_pem) = generate_pem_pair("uploaded.example");

        let (status, _) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/cert",
            Some(serde_json::json!({ "cert_pem": cert_pem, "key_pem": key_pem })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) = call(&state, &token, "DELETE", "/api/settings/tls/cert", None).await;
        assert_eq!(status, StatusCode::OK, "got {body}");
        assert_eq!(body["source"], "self-signed");
        assert!(
            !body["sans"].as_array().unwrap().is_empty(),
            "self-signed material reports its SANs: {body}"
        );
        assert!(!dir.path().join("certs/uploaded-cert.pem").exists());
        assert!(!dir.path().join("certs/uploaded-key.pem").exists());
    }

    #[tokio::test]
    async fn regenerate_issues_a_fresh_self_signed_certificate() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let cert_path = dir.path().join("certs/cert.pem");

        let (status, body) =
            call(&state, &token, "POST", "/api/settings/tls/regenerate", None).await;
        assert_eq!(status, StatusCode::OK, "got {body}");
        assert_eq!(body["source"], "self-signed");
        let first = std::fs::read_to_string(&cert_path).unwrap();

        // A still-valid cert doesn't short-circuit the route the way
        // `ensure_certs` would — this is the "pick up a new IP" path.
        let (status, _) = call(&state, &token, "POST", "/api/settings/tls/regenerate", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(
            first,
            std::fs::read_to_string(&cert_path).unwrap(),
            "regenerate must mint new material, not reuse the current cert"
        );
    }

    /// Regenerate refreshes the self-signed fallback; it is not a way to
    /// silently drop an operator's uploaded certificate.
    #[tokio::test]
    async fn regenerate_keeps_serving_uploaded_material() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let (cert_pem, key_pem) = generate_pem_pair("uploaded.example");

        let (status, _) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/cert",
            Some(serde_json::json!({ "cert_pem": cert_pem, "key_pem": key_pem })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, body) =
            call(&state, &token, "POST", "/api/settings/tls/regenerate", None).await;
        assert_eq!(status, StatusCode::OK, "got {body}");
        assert_eq!(body["source"], "uploaded");
        assert!(
            dir.path().join("certs/cert.pem").exists(),
            "the self-signed fallback is refreshed even while uploaded material serves"
        );
    }
    /// New material only fixes HTTPS if the socket is there. When the
    /// listener never bound (port already in use at boot), a successful
    /// upload must leave the "HTTPS is disabled" banner up rather than
    /// telling the operator it's fixed while nothing is serving.
    #[tokio::test]
    async fn a_successful_upload_keeps_the_banner_while_the_listener_is_down() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let (cert_pem, key_pem) = generate_pem_pair("uploaded.example");
        tls::announce_failure(&state.db, "failed to bind HTTPS listener")
            .await
            .unwrap();

        // listener_bound is false on a bare test state: nothing bound.
        let (status, body) = call(
            &state,
            &token,
            "POST",
            "/api/settings/tls/cert",
            Some(serde_json::json!({ "cert_pem": cert_pem, "key_pem": key_pem })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "got {body}");
        assert_eq!(body["https_enabled"], false);
        let banners = state.db.list_announcements().await.unwrap();
        assert_eq!(banners.len(), 1, "the banner must survive, not duplicate");
        assert_eq!(banners[0].id, tls::TLS_FAILURE_ANNOUNCEMENT_ID);

        // Once the socket is there, the same route clears it.
        state.tls.set_listener_bound(true);
        let (status, body) =
            call(&state, &token, "POST", "/api/settings/tls/regenerate", None).await;
        assert_eq!(status, StatusCode::OK, "got {body}");
        assert_eq!(body["https_enabled"], true);
        assert!(state.db.list_announcements().await.unwrap().is_empty());
    }

    /// A non-admin may check whether setup is done (the UI needs this to
    /// decide whether to render the wizard) but must not be able to finish
    /// it themselves.
    #[tokio::test]
    async fn non_admin_can_read_setup_but_not_complete_it() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "user").await;

        let (status, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(status, StatusCode::OK, "got {body}");

        let (status, _) = call(&state, &token, "POST", "/api/settings/setup/complete", None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// A missing key must read as completed — fail safe, so an install
    /// that predates this feature (or has otherwise never written the key)
    /// never gets trapped behind a wizard it never had.
    #[tokio::test]
    async fn missing_setup_key_reads_as_completed() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;

        let (status, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["completed"], true);
    }

    /// `POST /api/settings/setup/complete` flips the flag, and it stays
    /// flipped across subsequent reads.
    #[tokio::test]
    async fn complete_setup_flips_the_flag_and_it_sticks() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;

        ensure_setup_state(&state.db, true).await;
        let (_, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(body["completed"], false);

        let (status, _) = call(&state, &token, "POST", "/api/settings/setup/complete", None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (_, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(body["completed"], true);

        // A repeated ensure_setup_state (as if the server restarted) must
        // not clobber a completed flag back to false.
        ensure_setup_state(&state.db, true).await;
        let (_, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(
            body["completed"], true,
            "ensure_setup_state must not overwrite an existing key"
        );
    }

    /// Fresh install (bootstrap admin just created) starts the wizard
    /// showing; an existing install (users already present) never sees it.
    #[tokio::test]
    async fn ensure_setup_state_matches_fresh_install_signal() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());

        ensure_setup_state(&state.db, true).await;
        assert!(
            !setup_completed(&state.db).await,
            "fresh install must show the wizard"
        );

        let dir2 = tempfile::tempdir().unwrap();
        let state2 = test_state(dir2.path());
        ensure_setup_state(&state2.db, false).await;
        assert!(
            setup_completed(&state2.db).await,
            "an existing install must never see the wizard"
        );
    }

    /// Only a brand-new install gets the recommended file limits, and only
    /// while nothing is stored: an existing install's files are never put
    /// on a clock by an upgrade, and an admin's own choice is never reset.
    #[tokio::test]
    async fn retention_defaults_apply_to_a_new_install_only() {
        let dir = tempfile::tempdir().unwrap();
        let existing = test_state(dir.path());
        ensure_retention_defaults(&existing.db, false).await;
        assert_eq!(
            retention_settings(&existing).await,
            RetentionSettings::default()
        );

        let dir2 = tempfile::tempdir().unwrap();
        let fresh = test_state(dir2.path());
        ensure_retention_defaults(&fresh.db, true).await;
        let got = retention_settings(&fresh).await;
        assert_eq!(got.browser_run_max_age_days, 7);
        assert_eq!(got.shared_file_max_age_days, 30);
        assert_eq!(got.event_max_age_days, 0);

        let chosen = RetentionSettings {
            report_max_count: 5,
            ..Default::default()
        };
        let value = serde_json::to_string(&chosen).unwrap();
        let db = fresh.db.clone();
        tokio::task::spawn_blocking(move || {
            db.plugin_store_put_blocking(SETTINGS_NS, SETTINGS_COLLECTION, RETENTION_KEY, &value)
        })
        .await
        .unwrap()
        .unwrap();
        ensure_retention_defaults(&fresh.db, true).await;
        assert_eq!(retention_settings(&fresh).await, chosen);
    }

    /// The wizard resumes from stored progress: the step reached only moves
    /// forward, and an admin's password change marks step 1 done — both
    /// without disturbing `completed`.
    #[tokio::test]
    async fn setup_progress_moves_forward_and_records_the_password_step() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        ensure_setup_state(&state.db, true).await;

        let (_, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(body["password_changed"], false);
        assert_eq!(body["step"], 0);

        note_admin_password_changed(&state.db).await;
        let put = |step: u8| {
            let (state, token) = (state.clone(), token.clone());
            async move {
                call(
                    &state,
                    &token,
                    "PUT",
                    "/api/settings/setup/progress",
                    Some(serde_json::json!({ "step": step })),
                )
                .await
            }
        };
        assert_eq!(put(2).await.0, StatusCode::NO_CONTENT);
        // Going back never rewinds the resume point.
        assert_eq!(put(1).await.0, StatusCode::NO_CONTENT);

        let (_, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(body["completed"], false);
        assert_eq!(body["password_changed"], true);
        assert_eq!(body["step"], 2);
    }

    /// A pre-0.1.150 blob (`{"completed": false}`, no password flag) infers
    /// the password step from the admin row: untouched reads as not done, a
    /// bumped `updated_at` reads as done.
    #[tokio::test]
    async fn legacy_setup_blob_infers_the_password_step_from_the_admin_row() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let token = seed_authenticated_user(&state, "admin").await;
        let legacy = |db: Db| async move {
            tokio::task::spawn_blocking(move || {
                db.plugin_store_put_blocking(
                    SETTINGS_NS,
                    SETTINGS_COLLECTION,
                    SETUP_STATE_KEY,
                    r#"{"completed":false}"#,
                )
            })
            .await
            .unwrap()
            .unwrap();
        };

        legacy(state.db.clone()).await;
        let (_, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(body["password_changed"], false);

        legacy(state.db.clone()).await;
        state
            .db
            .update_user(
                "u1",
                crate::db::models::UpdateUser {
                    updated_at: Some("2099-01-01T00:00:00+00:00".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let (_, body) = call(&state, &token, "GET", "/api/settings/setup", None).await;
        assert_eq!(body["completed"], false);
        assert_eq!(body["password_changed"], true);
    }
}

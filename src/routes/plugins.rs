//! `/api/plugins` — built-in plugin catalog and per-plugin settings.
//!
//! Three endpoints:
//!
//! * `GET /api/plugins` — list installed plugins, their permissions,
//!   status, and settings schemas (so the UI can render the form
//!   without a second round trip).
//! * `GET /api/plugins/:plugin_id/settings` — current stored values,
//!   merged with schema defaults. Secret values are redacted (`null`)
//!   and the response carries `has_value` + `masked` flags so the UI
//!   can render "•••••• (set)" vs an empty placeholder.
//! * `PUT /api/plugins/:plugin_id/settings` — bulk update. Validates
//!   every value against the plugin's declared schema and returns 400
//!   with `{field, message}` on the first violation. Built-in plugins
//!   are always enabled today; there is intentionally no enable/disable
//!   route — the user can only adjust the settings they're allowed to
//!   change.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{Extension, Path, State},
    http::StatusCode,
    middleware,
    response::IntoResponse,
    routing::{delete, get, post, put},
};

use crate::auth::middleware::{AuthUser, require_admin, require_auth};
use crate::plugin::crates;
use crate::plugin::provider_packages::PackageStore;
use crate::plugin::provider_releases;
use crate::plugin::registry;
use crate::plugin::settings::{apply_updates, redact_for_wire};
use crate::state::AppState;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    admin_router()
        .merge(user_router())
        .route_layer(middleware::from_fn_with_state(state, require_auth))
}

/// Routes that load, remove, or reconfigure a plugin: none of this is
/// partitioned per user, so installing or uninstalling one is host-wide
/// (every session on this instance) — same reasoning as `routes/settings.rs`.
///
/// Layers run outer-to-inner on the request, so `require_admin` is appended
/// here and `require_auth` in [`router`] afterwards, which puts `AuthUser`
/// into the extensions before this middleware reads it.
fn admin_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/plugins/{plugin_id}", delete(uninstall_plugin))
        .route("/api/plugins/{plugin_id}/rollback", post(rollback_provider))
        .route("/api/plugins/{plugin_id}/grants", post(record_grants))
        .route("/api/plugins/{plugin_id}/limits", put(set_limits))
        .route("/api/plugins/{plugin_id}/audit", get(plugin_audit))
        .route(
            "/api/plugins/repositories",
            post(add_repository).delete(remove_repository),
        )
        .route("/api/plugins/registry/install", post(install_registry))
        .route_layer(middleware::from_fn(require_admin))
}

/// Routes any authenticated user may reach. `/settings` mixes a read (any
/// user) with a write (admin only) on the same path, which the
/// admin_router/user_router split can't express as a route-layer — so
/// `update_settings` checks `AuthUser::is_admin()` itself, same idiom as
/// `routes/auth.rs::create_user`.
fn user_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/plugins", get(list_plugins))
        .route(
            "/api/plugins/{plugin_id}/settings",
            get(get_settings).put(update_settings),
        )
        .route("/api/plugins/repositories", get(list_repositories))
        .route("/api/plugins/registry", get(list_registry))
}

/// The full set of registry repositories to aggregate: the operator's
/// configured rows plus the optional environment override (which is not
/// removable). Each is `(label, url, removable)`.
async fn all_repositories(state: &AppState) -> anyhow::Result<Vec<(String, String, bool)>> {
    let mut repos: Vec<(String, String, bool)> = Vec::new();
    if let Some((label, url)) = registry::env_repository() {
        repos.push((label, url, false));
    }
    for row in state.db.list_plugin_repositories().await? {
        // De-dupe against the env override by url.
        if repos.iter().any(|(_, u, _)| u == &row.url) {
            continue;
        }
        repos.push((row.label, row.url, true));
    }
    Ok(repos)
}

/// GET /api/plugins — list installed plugins with their requested
/// permissions, status, and settings schemas, plus the UI panels any
/// loaded WASM plugin contributes. Shape mirrors what the UI consumes
/// directly; see `web/src/components/PluginsSection.tsx`.
///
/// `plugins` is the built-in (statically linked) catalog. `ui_panels` is
/// a flat, validated list of panels declared by loaded WASM plugins —
/// each `{ plugin, id, title, path }` — surfaced alongside the catalog so
/// the Settings UI gets them in the one request it already makes. Panels
/// with an unsafe `path` are dropped by `PluginManager::ui_panels`.
async fn list_plugins(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    // Crate catalog rows only for INSTALLED crate plugins — uninstalled ones
    // live in the registry browser, not the installed list.
    let installed_crates = crate::plugin::crates::installed_set(&state.db)
        .await
        .unwrap_or_default();
    let mut entries: Vec<_> = state
        .builtin_plugins
        .list()
        .await
        .into_iter()
        .filter(|e| {
            !crate::plugin::crates::is_crate_plugin_id(&e.metadata.id)
                || installed_crates.contains(&e.metadata.id)
        })
        .collect();
    for entry in &mut entries {
        if let Some(provider) = state
            .provider_registry
            .get_provider(&entry.metadata.id)
            .await
            && let Some((version, description)) = provider.provider_release()
        {
            entry.metadata.version = version.into();
            entry.settings_schema =
                crate::provider::crate_provider::manifest_settings_schema(&description.manifest);
        }
    }
    let ui_panels = state.plugins.ui_panels().await;
    // Left-rail entries declared by active WASM plugins (same validation +
    // inert-plugin exclusion as ui_panels).
    let sidebar_items = state.plugins.sidebar_items().await;
    // Full-page entries declared for the project / session pages (same
    // validation + inert-plugin exclusion).
    let project_items = state.plugins.project_items().await;
    let session_items = state.plugins.session_items().await;
    // Full-page entries declared for a Folders page row — the surface for a
    // page whose subject is the folder itself (same validation).
    let folder_items = state.plugins.folder_items().await;
    // Loaded WASM plugins and their approval status. Hide stems that ship
    // as crate plugins so Settings lists each id once (Bundled).
    let wasm_plugins = state
        .plugins
        .wasm_plugins()
        .await
        .into_iter()
        .filter(|p| !crate::plugin::crates::is_crate_plugin_id(&p.name))
        .collect::<Vec<_>>();
    Json(serde_json::json!({
        "plugins": entries,
        "ui_panels": ui_panels,
        "sidebar_items": sidebar_items,
        "project_items": project_items,
        "session_items": session_items,
        "folder_items": folder_items,
        "wasm_plugins": wasm_plugins,
    }))
}
/// Body of `POST /api/plugins/{id}/grants`.
#[derive(serde::Deserialize)]
struct LimitsBody {
    /// Calls handled at once (1–16); `null` for the default.
    #[serde(default)]
    calls_at_once: Option<u8>,
    /// Seconds one call may run (1–610); `null` for the default.
    #[serde(default)]
    call_deadline_secs: Option<u32>,
}

/// `PUT /api/plugins/{id}/limits` (admin): how many calls the plugin
/// handles at once and how long one may run. Applies at once (the plugin
/// restarts under the same grant) and is kept across plugin updates. 400
/// for a value out of range, a plugin not allowed yet or a built-in one.
async fn set_limits(
    State(state): State<Arc<AppState>>,
    Path(plugin_id): Path<String>,
    Json(body): Json<LimitsBody>,
) -> impl IntoResponse {
    match state
        .plugins
        .set_limits(&plugin_id, body.calls_at_once, body.call_deadline_secs)
        .await
    {
        Ok(Some(info)) => {
            state
                .broadcaster
                .broadcast(crate::ws::broadcaster::WsEvent {
                    event_type: "plugin-approval".into(),
                    session_id: String::new(),
                    data: serde_json::json!({ "plugin": info.name, "status": info.status }),
                });
            Ok(Json(serde_json::json!({ "plugin": info })))
        }
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown plugin" })),
        )),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

#[derive(serde::Deserialize)]
struct GrantsBody {
    /// `grant` (or `approve`) or `deny`.
    decision: String,
    /// The grant to record; omitted means everything the manifest requests.
    #[serde(default)]
    grant: Option<peckboard_plugin_runtime::manifest::Grant>,
    /// SHA-256 of the component the consent screen showed (`sha256` of the
    /// plugin in `GET /api/plugins`). Required: the decision applies to
    /// those bytes only.
    #[serde(default)]
    sha256: Option<String>,
    /// Manifest version the consent screen showed (checked when given).
    #[serde(default)]
    version: Option<String>,
}

/// POST /api/plugins/{id}/grants (admin) — record the operator's capability
/// grant (or denial) for an installed plugin; the plugin starts (or stops)
/// at once. 400 for a grant beyond what the manifest requests or without
/// the reviewed `sha256`; 409 when the installed component is no longer
/// the reviewed one (the body then names the current `sha256` and
/// `version`, and the client shows the new request).
async fn record_grants(
    State(state): State<Arc<AppState>>,
    Path(plugin_id): Path<String>,
    Json(body): Json<GrantsBody>,
) -> impl IntoResponse {
    use crate::plugin::manager::{ComponentChanged, GrantDecision, Reviewed};
    let decision = match (body.decision.as_str(), body.grant) {
        ("grant" | "approve", Some(g)) => GrantDecision::Grant(Box::new(g)),
        ("grant" | "approve", None) => GrantDecision::All,
        ("deny", _) => GrantDecision::Deny,
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "decision must be \"grant\" or \"deny\"" })),
            ));
        }
    };
    let Some(sha256) = body
        .sha256
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "sha256 of the reviewed component is required"
            })),
        ));
    };
    let reviewed = Reviewed {
        sha256,
        version: body.version,
    };
    match state
        .plugins
        .grant_reviewed(&plugin_id, decision, &reviewed)
        .await
    {
        Ok(Some(info)) => {
            // Tell every connected client so open prompts and lists update.
            state
                .broadcaster
                .broadcast(crate::ws::broadcaster::WsEvent {
                    event_type: "plugin-approval".into(),
                    session_id: String::new(),
                    data: serde_json::json!({ "plugin": info.name, "status": info.status }),
                });
            Ok(Json(serde_json::json!({ "plugin": info })))
        }
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown plugin" })),
        )),
        Err(e) => match e.downcast_ref::<ComponentChanged>() {
            Some(changed) => Err((
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": changed.to_string(),
                    "changed": true,
                    "sha256": changed.sha256,
                    "version": changed.version,
                })),
            )),
            None => Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )),
        },
    }
}
/// Query of `GET /api/plugins/{id}/audit`.
#[derive(serde::Deserialize)]
struct AuditQuery {
    /// Rows with an id below this (the previous page's `next_before`).
    before: Option<i32>,
    /// Page size, 1 to 500 (default 100).
    limit: Option<i64>,
    /// `allowed` or `denied`.
    outcome: Option<String>,
}

/// GET /api/plugins/{id}/audit (admin) — one page of a plugin's audit log,
/// newest first: every denial, every allowed network, program, SSH, path
/// and session-control call, and operator writes to its origin and secret
/// settings. `next_before` is the cursor of the next page (`null` at the
/// end). `lost_records`: required records (allowed operations) of this
/// plugin that could not be written to the database since the server
/// started (each was logged at error instead).
async fn plugin_audit(
    State(state): State<Arc<AppState>>,
    Path(plugin_id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<AuditQuery>,
) -> impl IntoResponse {
    if let Some(o) = q.outcome.as_deref()
        && o != "allowed"
        && o != "denied"
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "outcome must be \"allowed\" or \"denied\"" })),
        ));
    }
    let limit = q
        .limit
        .unwrap_or(100)
        .clamp(1, crate::db::crud::PLUGIN_AUDIT_MAX_PAGE);
    let entries = state
        .plugins
        .audit_log(&plugin_id, q.before, q.outcome.as_deref(), limit)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    if entries.is_empty() && !state.plugins.knows(&plugin_id) {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown plugin" })),
        ));
    }
    let next_before = (entries.len() as i64 == limit)
        .then(|| entries.last().map(|r| r.id))
        .flatten();
    Ok(Json(serde_json::json!({
        "plugin_id": plugin_id,
        "entries": entries,
        "next_before": next_before,
        "lost_records": state.plugins.audit_lost_records(&plugin_id),
    })))
}
/// DELETE /api/plugins/:plugin_id — uninstall an installed component plugin
/// (or remove a legacy file): stops it, deletes its component, its grant and
/// its settings so a later reinstall starts clean. A crate plugin is compiled
/// in, so uninstalling one just deactivates it (provider unregistered,
/// session-control switched off) and drops it from the installed set —
/// reinstall from the registry re-activates.
async fn uninstall_plugin(
    State(state): State<Arc<AppState>>,
    Path(plugin_id): Path<String>,
) -> impl IntoResponse {
    if crate::plugin::crates::is_crate_plugin_id(&plugin_id) {
        let _lock = crates::INSTALL_LOCK.lock().await;
        let mut set = crate::plugin::crates::installed_set(&state.db)
            .await
            .unwrap_or_default();
        if !set.remove(&plugin_id) {
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "plugin is not installed" })),
            ));
        }
        crate::plugin::crates::write_installed(&state.db, &set).await;
        crate::plugin::crates::deactivate(
            &plugin_id,
            &state.provider_registry,
            &state.db,
            &state.plugins,
        )
        .await;
        state
            .broadcaster
            .broadcast(crate::ws::broadcaster::WsEvent {
                event_type: "plugin-approval".into(),
                session_id: String::new(),
                data: serde_json::json!({ "plugin": plugin_id, "status": "removed" }),
            });
        return Ok(Json(serde_json::json!({ "removed": plugin_id })));
    }
    match state.plugins.uninstall(&plugin_id).await {
        Ok(true) => {
            state
                .broadcaster
                .broadcast(crate::ws::broadcaster::WsEvent {
                    event_type: "plugin-approval".into(),
                    session_id: String::new(),
                    data: serde_json::json!({ "plugin": plugin_id, "status": "removed" }),
                });
            Ok(Json(serde_json::json!({ "removed": plugin_id })))
        }
        Ok(false) => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown plugin" })),
        )),
        Err(e) => Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// Resolve the settings schema for a plugin id: built-in plugins first
/// (when they actually declare fields), then a loaded WASM plugin. Empty
/// crate stubs must not shadow the WASM schema while native settings are
/// still pending.
///
/// Every server-side reader of a plugin's settings must resolve through
/// this, not `state.plugins.settings_schema_for` alone: first-party
/// providers are crate plugins that live in the built-in registry, so the
/// WASM-only lookup finds no schema and `PluginSettingsStore::load` drops
/// every stored value (e.g. codex/kimi login ignored `cli_path`).
pub(crate) async fn settings_schema_for(
    state: &AppState,
    plugin_id: &str,
) -> Option<crate::plugin::settings::SettingsSchema> {
    if let Some(provider) = state.provider_registry.get_provider(plugin_id).await
        && let Some((_, description)) = provider.provider_release()
    {
        return Some(crate::provider::crate_provider::manifest_settings_schema(
            &description.manifest,
        ));
    }
    if let Some(schema) = state.builtin_plugins.settings_schema_for(plugin_id).await
        && !schema.is_empty()
    {
        return Some(schema);
    }
    state.plugins.settings_schema_for(plugin_id).await
}
/// GET /api/plugins/:plugin_id/settings — current values, redacted for
/// wire transmission. Always returns 200 with `settings: []` when the
/// plugin exists but has no schema, so the UI can render an empty form
/// without a special-case.
async fn get_settings(
    State(state): State<Arc<AppState>>,
    Path(plugin_id): Path<String>,
) -> impl IntoResponse {
    let Some(schema) = settings_schema_for(&state, &plugin_id).await else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown plugin" })),
        ));
    };
    let stored = match state.db.list_plugin_settings(&plugin_id).await {
        Ok(s) => s,
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            ));
        }
    };
    let wire = redact_for_wire(&schema, &stored);
    Ok(Json(serde_json::json!({
        "plugin_id": plugin_id,
        "schema": schema,
        "settings": wire,
    })))
}

/// PUT /api/plugins/:plugin_id/settings — bulk update. Body shape:
/// `{"updates": {"base_url": "http://…", "additional_headers": [...]}}`.
/// A field set to `null` (or an empty string/array) deletes the stored
/// row so the schema default takes over.
async fn update_settings(
    State(state): State<Arc<AppState>>,
    Extension(auth_user): Extension<AuthUser>,
    Path(plugin_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if !auth_user.is_admin() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "admin only" })),
        ));
    }

    let Some(schema) = settings_schema_for(&state, &plugin_id).await else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown plugin" })),
        ));
    };

    let updates = match body.get("updates").and_then(|v| v.as_object()) {
        Some(obj) => obj.clone(),
        None => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "missing or invalid `updates` object" })),
            ));
        }
    };

    let stored = match apply_updates(&state.db, &plugin_id, &schema, &updates).await {
        Ok(s) => s,
        Err(e) => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": e.message,
                    "field": e.field,
                })),
            ));
        }
    };
    // An origin setting takes effect for the plugin's next request at once;
    // the change (and any secret write) goes to the plugin's audit log
    // before the request is answered.
    if let Err(e) = state
        .plugins
        .audit_settings_update(&plugin_id, &auth_user.user_id, &updates)
        .await
    {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": format!("settings saved, but the audit record could not be written: {e}"),
            })),
        ));
    }

    let wire = redact_for_wire(&schema, &stored);
    Ok(Json(serde_json::json!({
        "plugin_id": plugin_id,
        "schema": schema,
        "settings": wire,
    })))
}

/// GET /api/plugins/repositories — list configured registry repositories
/// (the environment override, if any, plus the operator's rows).
async fn list_repositories(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match all_repositories(&state).await {
        Ok(repos) => Ok(Json(serde_json::json!({
            "repositories": repos
                .into_iter()
                .map(|(label, url, removable)| serde_json::json!({
                    "label": label, "url": url, "removable": removable,
                }))
                .collect::<Vec<_>>(),
        }))),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// POST /api/plugins/repositories — add a registry repository. Body:
/// `{"repository": "owner/repo" | "https://…/registry-v2.json"}`. The input
/// is resolved to an index URL (a slug → GitHub raw `registry-v2.json`)
/// before storage.
async fn add_repository(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let input = body
        .get("repository")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let (label, url) = match registry::resolve_repo_input(&input) {
        Ok(pair) => pair,
        Err(e) => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            ));
        }
    };
    match state.db.add_plugin_repository(&url, &label).await {
        Ok(()) => Ok(Json(
            serde_json::json!({ "repository": { "label": label, "url": url, "removable": true } }),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// DELETE /api/plugins/repositories — remove a repository by its resolved
/// URL. Body: `{"url": "…"}`. The environment override can't be removed.
async fn remove_repository(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let url = body.get("url").and_then(|v| v.as_str()).unwrap_or("");
    if url.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "missing `url`" })),
        ));
    }
    if registry::env_repository().is_some_and(|(_, u)| u == url) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "the environment registry can't be removed" })),
        ));
    }
    match state.db.remove_plugin_repository(url).await {
        Ok(true) => Ok(Json(serde_json::json!({ "removed": url }))),
        Ok(false) => Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "no such repository" })),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

/// GET /api/plugins/registry — aggregate the plugins across every
/// configured repository. Core proxies the fetches (no browser CORS, URLs
/// resolved server-side). Returns each repository with a reachability
/// status and the merged plugin list, every entry tagged with its source
/// repository and whether it's already installed. A single repository
/// being down doesn't fail the whole response — it's reported per-repo.
async fn list_registry(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let repos = match all_repositories(&state).await {
        Ok(r) => r,
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            ));
        }
    };

    // Installed wasm plugins, keyed name → what's loaded, so each registry
    // entry can be tagged with the installed version, whether a newer one is
    // on offer, and — crucially — whether the installed copy is actually
    // running or still sitting inert awaiting approval.
    let loaded_plugins = state.plugins.wasm_plugins().await;
    // A plugin is badged experimental when either its index entry or the
    // installed manifest says so.
    let experimental_installed: std::collections::HashSet<String> = loaded_plugins
        .iter()
        .filter(|p| p.stability.is_experimental())
        .map(|p| p.name.clone())
        .collect();
    let installed: std::collections::HashMap<String, (String, &'static str, Vec<String>)> =
        loaded_plugins
            .into_iter()
            .map(|p| (p.name, (p.version, p.status, p.permissions)))
            .collect();
    let running = registry::peckboard_version();

    let client = crate::http_client::client();
    let mut repo_statuses = Vec::new();
    let mut plugins = Vec::new();
    let mut releases = std::collections::HashMap::new();
    let mut mcp_servers = Vec::new();
    for (label, url, removable) in repos {
        let fetched = registry::fetch_index_following_v2(&client, &url).await;
        // A stored repository that serves no v2 index is "old format".
        let old_format = registry::old_format_reason(&url, &fetched);
        match fetched {
            Ok(index) => {
                repo_statuses.push(serde_json::json!({
                    "label": label, "url": url, "removable": removable,
                    "ok": old_format.is_none(),
                    "old_format": old_format.is_some(),
                    "error": old_format,
                }));
                if registry::provider_release_source(&url) {
                    for entry in index.provider_releases.clone() {
                        if crates::is_crate_provider_id(&entry.id) {
                            releases
                                .entry(entry.id.clone())
                                .or_insert_with(|| (entry, url.clone(), label.clone()));
                        }
                    }
                }
                // Plugins and MCP server templates come from v2 indexes only.
                let (index_plugins, index_mcp_servers) = index.into_v2_listings();
                for e in index_plugins {
                    if crate::plugin::crates::is_crate_plugin_id(&e.id) {
                        continue;
                    }
                    let loaded = installed.get(&e.id);
                    let installed_version = loaded.map(|(v, _, _)| v.clone());
                    let compatible = registry::is_compatible(running, e.min_peckboard.as_deref());
                    // An upgrade is offered only when installed AND the index
                    // version is strictly newer than what's loaded.
                    let upgrade_available = installed_version
                        .as_deref()
                        .map(|iv| registry::is_newer(&e.version, iv))
                        .unwrap_or(false);
                    let stability = if experimental_installed.contains(&e.id) {
                        registry::PluginStability::Experimental
                    } else {
                        e.stability
                    };
                    plugins.push(serde_json::json!({
                        "id": e.id,
                        "name": e.name,
                        "description": e.description,
                        "author": e.author,
                        "homepage": e.homepage,
                        "version": e.version,
                        "hooks": e.hooks,
                        // Declared by the publisher in the index — shown
                        // before the download so the capability ask isn't a
                        // post-install surprise.
                        "permissions": e.permissions,
                        "tags": e.tags,
                        "category": e.category,
                        "stability": stability,
                        "repository": url,
                        "repository_label": label,
                        "installed": installed_version.is_some(),
                        "installed_version": installed_version,
                        // Approval state of the loaded copy: an installed
                        // plugin is inert until its hooks + permissions are
                        // approved, so the UI must not just say "Installed".
                        "installed_status": loaded.map(|(_, s, _)| *s),
                        // What the loaded manifest actually asks for — the
                        // truth that supersedes the index's declaration.
                        "installed_permissions": loaded.map(|(_, _, p)| p.clone()),
                        "min_peckboard": e.min_peckboard,
                        "compatible": compatible,
                        "upgrade_available": upgrade_available,
                    }));
                }
                for m in index_mcp_servers {
                    let compatible = registry::is_compatible(running, m.min_peckboard.as_deref());
                    mcp_servers.push(serde_json::json!({
                        "id": m.id,
                        "name": m.name,
                        "description": m.description,
                        "author": m.author,
                        "homepage": m.homepage,
                        "transport": m.transport,
                        "command": m.command,
                        "args": m.args,
                        "env": m.env,
                        "url": m.url,
                        "headers": m.headers,
                        "url_options": m.url_options,
                        "oauth": m.oauth,
                        "setup_note": m.setup_note,
                        "install": m.install,
                        "tags": m.tags,
                        "category": m.category,
                        "repository": url,
                        "repository_label": label,
                        "min_peckboard": m.min_peckboard,
                        "compatible": compatible,
                    }));
                }
            }
            Err(e) => {
                let error = old_format.clone().unwrap_or_else(|| e.to_string());
                repo_statuses.push(serde_json::json!({
                    "label": label, "url": url, "removable": removable,
                    "ok": false, "old_format": old_format.is_some(), "error": error,
                }));
            }
        }
    }
    if crate::plugin::provider_packages::signing_key_configured()
        && let Ok(Ok(index)) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            registry::fetch_index(&client, registry::PROVIDER_CATALOG_URL),
        )
        .await
    {
        for entry in index.provider_releases {
            if crates::is_crate_provider_id(&entry.id) {
                releases.entry(entry.id.clone()).or_insert_with(|| {
                    (
                        entry,
                        registry::PROVIDER_CATALOG_URL.into(),
                        "Peckboard".into(),
                    )
                });
            }
        }
    }
    use futures_util::StreamExt;
    let package_store = PackageStore::new(&state.plugins.data_dir());
    let mut releases =
        futures_util::stream::iter(releases.into_values().map(|(entry, url, label)| {
            let store = &package_store;
            async move {
                let info = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    store.inspect(&entry.id, &entry.source),
                )
                .await
                .ok()?
                .ok()?;
                if info.version != entry.version || info.min_peckboard != entry.min_peckboard {
                    return None;
                }
                Some((entry.id, (info, url, label)))
            }
        }))
        .buffer_unordered(8)
        .filter_map(futures_util::future::ready)
        .collect::<std::collections::HashMap<_, _>>()
        .await;
    let installed_crates = crates::installed_config(&state.db)
        .await
        .unwrap_or_default()
        .unwrap_or_default();
    for p in state.builtin_plugins.list().await {
        let id = &p.metadata.id;
        let is_installed = installed_crates.ids.contains(id);
        let active = if is_installed {
            state.provider_registry.get_provider(id).await
        } else {
            None
        };
        let active_release = active
            .as_ref()
            .and_then(|provider| provider.provider_release());
        let available = releases.remove(id);
        if crates::is_crate_provider_id(id)
            && crates::hooks_for(id).is_none()
            && available.is_none()
            && active_release.is_none()
        {
            continue;
        }
        let package_row = available.is_some() || active_release.is_some();
        let (version, minimum, repository, label) = match available.as_ref() {
            Some((entry, url, label)) => (
                entry.version.as_str(),
                Some(entry.min_peckboard.as_str()),
                url.as_str(),
                label.as_str(),
            ),
            None => (
                active_release.map_or(p.metadata.version.as_str(), |(version, _)| version),
                None,
                "bundled",
                "Peckboard",
            ),
        };
        let is_installed = is_installed && (!crates::is_crate_provider_id(id) || active.is_some());
        let installed_version = is_installed
            .then(|| active_release.map_or(p.metadata.version.as_str(), |(version, _)| version));
        let previous = installed_crates
            .provider_releases
            .get(id)
            .filter(|selection| active_release.is_some_and(|(v, _)| v == selection.current))
            .and_then(|selection| selection.previous.as_deref());
        let upgrade = available.is_some()
            && is_installed
            && active_release.is_none_or(|(active, _)| registry::is_newer(version, active));
        let permissions = p.permissions.iter().map(|perm| perm.id).collect::<Vec<_>>();
        plugins.insert(
            0,
            serde_json::json!({
                "id": id,
                "name": p.metadata.display_name,
                "description": p.metadata.description,
                "author": p.metadata.author,
                "homepage": serde_json::Value::Null,
                "version": version,
                "hooks": [],
                "permissions": permissions,
                "tags": if package_row { &["provider"][..] } else { &["bundled", "crate"][..] },
                "category": if package_row { "providers" } else { "bundled" },
                "kind": if package_row { "provider" } else { "crate" },
                "repository": repository,
                "repository_label": label,
                "installed": is_installed,
                "installed_version": installed_version,
                "installed_status": is_installed.then_some("approved"),
                "installed_permissions": is_installed.then_some(permissions),
                "min_peckboard": minimum,
                "compatible": available.as_ref().is_none_or(|(info, _, _)| info.compatible),
                "upgrade_available": upgrade,
                "installed_bundled": package_row && is_installed && active_release.is_none(),
                "previous_version": previous,
            }),
        );
    }
    Ok(Json(serde_json::json!({
        "repositories": repo_statuses,
        "plugins": plugins,
        "mcp_servers": mcp_servers,
        "peckboard_version": running,
    })))
}

/// Enable a built-in plugin or an independent provider on a core-only build.
pub(crate) async fn activate_crate_plugin(state: &Arc<AppState>, id: &str) -> anyhow::Result<()> {
    if crates::is_crate_provider_id(id) && crates::hooks_for(id).is_none() {
        let config = crates::installed_config(&state.db)
            .await?
            .unwrap_or_default();
        if config.ids.contains(id) && state.provider_registry.get_provider(id).await.is_some() {
            return Ok(());
        }
        if let Some(selection) = config.provider_releases.get(id)
            && let Ok(staged) = PackageStore::new(&state.plugins.data_dir())
                .local(id, &selection.current)
                .await
        {
            provider_releases::install(state.clone(), staged).await?;
        } else {
            install_provider_release(state.clone(), id, None).await?;
        }
        return Ok(());
    }

    let _lock = crates::INSTALL_LOCK.lock().await;
    let mut config = crates::installed_config(&state.db)
        .await?
        .unwrap_or_default();
    if config.ids.insert(id.to_string()) {
        crates::save_config(&state.db, &config).await?;
        crates::activate(id, &state.provider_registry, &state.db, &state.plugins).await;
        provider_releases::changed(state, id);
    }
    Ok(())
}

async fn install_provider_release(
    state: Arc<AppState>,
    id: &str,
    repository: Option<&str>,
) -> anyhow::Result<String> {
    let sources = if let Some(url) = repository {
        anyhow::ensure!(
            registry::provider_release_source(url),
            "unknown provider registry"
        );
        vec![url.to_owned()]
    } else {
        all_repositories(&state)
            .await?
            .into_iter()
            .map(|(_, url, _)| url)
            .filter(|url| registry::provider_release_source(url))
            .chain(std::iter::once(registry::PROVIDER_CATALOG_URL.to_owned()))
            .collect()
    };
    let client = crate::http_client::client();
    for source in sources {
        let index = match registry::fetch_index_following_v2(&client, &source).await {
            Ok(index) => index,
            Err(error) if repository.is_some() => return Err(error),
            Err(_) => continue,
        };
        let Some(release) = index
            .provider_releases
            .into_iter()
            .find(|entry| entry.id == id)
        else {
            continue;
        };
        let staged = PackageStore::new(&state.plugins.data_dir())
            .stage(id, &release.source)
            .await?;
        anyhow::ensure!(
            staged.version == release.version,
            "provider release version does not match the registry"
        );
        return provider_releases::install(state, staged).await;
    }
    anyhow::bail!("no provider release listed for '{id}'")
}

/// POST /api/plugins/registry/install — install a registry plugin. Body:
/// `{"id": "api", "repository": "<resolved url>"}`. Core fetches that
/// repository's index (or searches all repositories when `repository` is
/// omitted), looks the id up there (never trusting a client-supplied
/// download URL), downloads the component, verifies its SHA-256, then
/// installs it **pending** (`PluginManager::install`): it runs nothing until
/// the operator grants it capabilities (`POST /api/plugins/{id}/grants`).
async fn install_registry(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    let id = match body.get("id").and_then(|v| v.as_str()) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "missing or empty `id`" })),
            ));
        }
    };
    let requested_repository = body.get("repository").and_then(|v| v.as_str());
    if crates::is_crate_provider_id(&id)
        && let Some(source) =
            requested_repository.filter(|url| registry::provider_release_source(url))
    {
        let version = install_provider_release(state, &id, Some(source))
            .await
            .map_err(provider_release_error)?;
        return Ok(Json(serde_json::json!({
            "installed": id, "kind": "provider", "status": "approved", "version": version,
        })));
    }
    if crate::plugin::crates::is_crate_plugin_id(&id) {
        // Compiled in — "install" activates the bundled code, no download.
        activate_crate_plugin(&state, &id)
            .await
            .map_err(provider_release_error)?;
        return Ok(Json(serde_json::json!({
            "installed": id,
            "kind": "crate",
            "status": "approved",
        })));
    }
    let repository = body
        .get("repository")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let all = match all_repositories(&state).await {
        Ok(r) => r,
        Err(e) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            ));
        }
    };
    // Restrict to the named repository when given; otherwise search all.
    let candidates: Vec<(String, String, bool)> = match &repository {
        Some(url) => all.into_iter().filter(|(_, u, _)| u == url).collect(),
        None => all,
    };
    if candidates.is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "unknown repository" })),
        ));
    }

    let client = crate::http_client::client();
    // Find the entry for `id` in the candidate repositories.
    let mut found: Option<registry::RegistryEntry> = None;
    for (_, url, _) in &candidates {
        if let Ok(index) = registry::fetch_index_following_v2(&client, url).await
            && let Some(entry) = index.into_v2_listings().0.into_iter().find(|e| e.id == id)
        {
            found = Some(entry);
            break;
        }
    }
    let Some(entry) = found else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": format!("no plugin '{id}' in the registry") })),
        ));
    };

    // Refuse an install/upgrade the running Peckboard can't support. The UI
    // already greys the button out; this is the matching server-side guard so
    // a direct API call can't bypass the floor.
    let running = registry::peckboard_version();
    if !registry::is_compatible(running, entry.min_peckboard.as_deref()) {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!(
                    "plugin '{id}' requires Peckboard >= {} (running {running})",
                    entry.min_peckboard.as_deref().unwrap_or("?"),
                ),
            })),
        ));
    }

    // Download + integrity-check against the index's sha256.
    let bytes = match registry::download_and_verify(&client, &entry.url, &entry.sha256).await {
        Ok(bytes) => bytes,
        Err(e) => {
            return Err((
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": format!("download failed: {e}") })),
            ));
        }
    };

    match state.plugins.install(&entry.id, &bytes).await {
        Ok(mut info) => {
            // The component has no stability; the index entry does.
            if let Err(e) = state
                .plugins
                .record_stability(&entry.id, entry.stability)
                .await
            {
                tracing::warn!("plugin '{}': stability not recorded: {e}", entry.id);
            }
            info.stability = entry.stability;
            state
                .broadcaster
                .broadcast(crate::ws::broadcaster::WsEvent {
                    event_type: "plugin-approval".into(),
                    session_id: String::new(),
                    data: serde_json::json!({ "plugin": info.name, "status": info.status }),
                });
            Ok(Json(serde_json::json!({ "plugin": info })))
        }
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )),
    }
}

fn provider_release_error(error: anyhow::Error) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::CONFLICT,
        Json(serde_json::json!({"error": error.to_string()})),
    )
}

async fn rollback_provider(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    if !crates::is_crate_provider_id(&id) {
        return Err(provider_release_error(anyhow::anyhow!(
            "unknown provider '{id}'"
        )));
    }
    let version = provider_releases::rollback(state, id.clone())
        .await
        .map_err(provider_release_error)?;
    Ok(Json(
        serde_json::json!({"installed": id, "version": version}),
    ))
}

use axum::{
    Json, Router,
    extract::{ConnectInfo, Extension, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::service::mcp_server::{McpToolRegistry, ToolCallContext};
use crate::service::oauth_server::{self, HttpsListener, RequestOrigin};
use crate::service::remote_access::tunnel::Tunnelled;
use crate::state::AppState;

// ── JSON-RPC types ─────────────────────────────────────────────────

#[derive(Deserialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    method: String,
    #[serde(default)]
    params: Option<Value>,
    // Absent for JSON-RPC notifications (e.g. `notifications/initialized`),
    // which carry no `id` and expect no response body.
    #[serde(default)]
    id: Option<Value>,
}

#[derive(Serialize)]
struct JsonRpcResponse {
    jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
    id: Value,
}

#[derive(Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

impl JsonRpcResponse {
    fn success(id: Value, result: Value) -> Self {
        JsonRpcResponse {
            jsonrpc: "2.0".into(),
            result: Some(result),
            error: None,
            id,
        }
    }

    fn error(id: Value, code: i32, message: String) -> Self {
        JsonRpcResponse {
            jsonrpc: "2.0".into(),
            result: None,
            error: Some(JsonRpcError {
                code,
                message,
                data: None,
            }),
            id,
        }
    }
}

// ── Router ─────────────────────────────────────────────────────────

/// MCP route -- not behind the normal auth middleware.
/// Uses its own bearer token auth and network gating (see [`McpPrincipal`]).
pub fn router(_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new().route("/mcp", post(mcp_handler))
}

// ── Principal ──────────────────────────────────────────────────────

/// Who a `/mcp` bearer token speaks for. Resolved once per request by
/// [`resolve_principal`], which also applies the principal's network gate,
/// so holding one means "this token is valid AND allowed from where the
/// request came from".
#[derive(Debug, Clone)]
pub enum McpPrincipal {
    /// A per-dispatch agent token from the in-memory `McpTokenRegistry`.
    /// Loopback only.
    Agent {
        session_id: String,
        project_id: Option<String>,
    },
    /// An OAuth `client_credentials` access token (`oauth_access_tokens`).
    /// Loopback or the HTTPS listener, never tunnelled. `folder_id` and
    /// `project_id` come from the client row — the grant the admin made —
    /// not from the backing session.
    OAuthClient {
        client_row_id: String,
        session_id: String,
        folder_id: String,
        project_id: Option<String>,
    },
}

impl McpPrincipal {
    pub fn session_id(&self) -> &str {
        match self {
            McpPrincipal::Agent { session_id, .. }
            | McpPrincipal::OAuthClient { session_id, .. } => session_id,
        }
    }

    pub fn project_id(&self) -> Option<&str> {
        match self {
            McpPrincipal::Agent { project_id, .. }
            | McpPrincipal::OAuthClient { project_id, .. } => project_id.as_deref(),
        }
    }
}

/// Why a request has no principal.
enum AuthFailure {
    /// Not allowed from this network origin at all.
    Forbidden,
    /// Missing/unknown/expired bearer.
    Unauthorized(&'static str),
}

/// Agent registry first, then the OAuth token table. Each principal kind is
/// checked against its own network policy.
async fn resolve_principal(
    state: &AppState,
    origin: RequestOrigin,
    token: Option<&str>,
) -> Result<McpPrincipal, AuthFailure> {
    // Nothing but loopback, or OAuth over HTTPS, may even try.
    if !origin.agent_allowed() && !origin.oauth_allowed() {
        return Err(AuthFailure::Forbidden);
    }
    let Some(token) = token else {
        return Err(AuthFailure::Unauthorized(
            "missing or invalid Authorization header",
        ));
    };
    if let Some((session_id, project_id)) = state.mcp_tokens.lookup(token).await {
        if !origin.agent_allowed() {
            return Err(AuthFailure::Forbidden);
        }
        return Ok(McpPrincipal::Agent {
            session_id,
            project_id,
        });
    }
    if token.starts_with(oauth_server::ACCESS_TOKEN_PREFIX) && origin.oauth_allowed() {
        let hash = oauth_server::hash_secret(token);
        if let Ok(Some(client)) = state.db.lookup_oauth_access_token(&hash).await {
            if let Err(e) = state.db.touch_oauth_client(&client.id).await {
                tracing::debug!(client = %client.id, "oauth last_used_at update failed: {e}");
            }
            return Ok(McpPrincipal::OAuthClient {
                client_row_id: client.id,
                session_id: client.session_id,
                folder_id: client.folder_id,
                project_id: client.project_id,
            });
        }
    }
    Err(AuthFailure::Unauthorized("invalid MCP token"))
}

// ── Handler ────────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn mcp_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    tunnelled: Option<Extension<Tunnelled>>,
    https: Option<Extension<HttpsListener>>,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<JsonRpcRequest>,
) -> Response {
    let rpc_json =
        |resp: JsonRpcResponse| Json(serde_json::to_value(resp).unwrap_or(serde_json::json!({})));
    let id = body.id.clone().unwrap_or(Value::Null);

    // Network gating. Agent tokens: loopback only (127.0.0.1 / ::1).
    // Relay-tunnelled requests are already attributed to the device's real
    // (non-loopback) address; the explicit marker check is a second guard so
    // a remote device can never reach agent tooling. OAuth tokens: loopback
    // or the HTTPS listener, never tunnelled, never plain remote HTTP.
    let origin = RequestOrigin::new(addr, https.is_some(), tunnelled.is_some());

    // Validate JSON-RPC version (only once the origin may talk to us at all).
    if (origin.agent_allowed() || origin.oauth_allowed()) && body.jsonrpc != "2.0" {
        return (
            StatusCode::BAD_REQUEST,
            rpc_json(JsonRpcResponse::error(
                id,
                -32600,
                "invalid jsonrpc version".into(),
            )),
        )
            .into_response();
    }

    let token = extract_bearer(&headers);
    let principal = match resolve_principal(&state, origin, token.as_deref()).await {
        Ok(p) => p,
        Err(AuthFailure::Forbidden) => {
            return (
                StatusCode::FORBIDDEN,
                rpc_json(JsonRpcResponse::error(id, -32000, "loopback only".into())),
            )
                .into_response();
        }
        Err(AuthFailure::Unauthorized(msg)) => {
            let mut resp = (
                StatusCode::UNAUTHORIZED,
                rpc_json(JsonRpcResponse::error(id, -32000, msg.into())),
            )
                .into_response();
            // A remote MCP client discovers the authorization server from
            // here (RFC 9728). Loopback callers are local agent CLIs holding
            // a per-dispatch token; inviting them into an OAuth flow would
            // only derail them.
            if !origin.loopback {
                let base = oauth_server::base_url(&headers, &uri, origin.https, state.config.port);
                if let Ok(v) = HeaderValue::from_str(&format!(
                    "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""
                )) {
                    resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
                }
            }
            return resp;
        }
    };

    handle_rpc(state, principal, body).await.into_response()
}

/// Serve one JSON-RPC message for an authenticated, network-gated principal.
async fn handle_rpc(
    state: Arc<AppState>,
    principal: McpPrincipal,
    body: JsonRpcRequest,
) -> (StatusCode, Json<Value>) {
    // Helper to convert JsonRpcResponse to Json<Value>
    let rpc_json =
        |resp: JsonRpcResponse| Json(serde_json::to_value(resp).unwrap_or(serde_json::json!({})));

    // Requests carry an `id`; notifications don't. For error responses (which
    // a notification never triggers a meaningful one for) fall back to null.
    let is_notification = body.id.is_none();
    let id = body.id.clone().unwrap_or(Value::Null);
    let session_id = principal.session_id().to_string();
    let token_project_id = principal.project_id().map(str::to_string);

    // An OAuth client whose backing session was deleted has nothing to act
    // as; refuse it outright rather than fall back to the ungated
    // `ToolGate::none()` surface in `tools/list`.
    if matches!(principal, McpPrincipal::OAuthClient { .. })
        && !matches!(state.db.get_session(&session_id).await, Ok(Some(_)))
    {
        return (
            StatusCode::UNAUTHORIZED,
            rpc_json(JsonRpcResponse::error(
                id,
                -32000,
                "session not found for token".into(),
            )),
        );
    }

    // Notifications (no `id`) — e.g. `notifications/initialized` after the
    // handshake — expect no JSON-RPC response, just an HTTP 202. This path
    // used to be answered locally by the node stdio proxy; it now lives here
    // so the CLI can speak HTTP transport straight to this route.
    if is_notification {
        return (StatusCode::ACCEPTED, Json(serde_json::json!({})));
    }

    let registry = McpToolRegistry::new();

    match body.method.as_str() {
        // MCP lifecycle handshake. Echo the client's requested protocol
        // version (or the documented default) and advertise the tools
        // capability — the only one this server implements.
        "initialize" => {
            let protocol_version = body
                .params
                .as_ref()
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("2024-11-05")
                .to_string();
            (
                StatusCode::OK,
                rpc_json(JsonRpcResponse::success(
                    id,
                    serde_json::json!({
                        "protocolVersion": protocol_version,
                        "serverInfo": { "name": "peckboard", "version": "1.0.0" },
                        "capabilities": { "tools": {} },
                    }),
                )),
            )
        }
        "tools/list" => {
            // Every session gets a role-trimmed tool surface via
            // `ToolGate` — the same hard-gate logic the Ollama in-process
            // tool path uses (see `service::mcp_server::gates`), so this
            // route and that path can't drift apart again. Advertisement
            // only here; the per-handler scope checks remain the boundary
            // enforcement point, and `tools/call` below re-checks the gate
            // as the hard enforcement point.
            let session_row = state.db.get_session(&session_id).await.ok().flatten();
            let plugin_tools = state.plugins.mcp_tools().await;
            let gate = session_row
                .as_ref()
                .map(crate::service::mcp_server::ToolGate::from_session)
                .unwrap_or_else(crate::service::mcp_server::ToolGate::none)
                .with_plugin_tools(&plugin_tools);
            let advertised = |name: &str| gate.advertised(name);
            let mut tools: Vec<Value> = registry
                .tool_definitions()
                .iter()
                .filter(|t| advertised(t.name.as_str()))
                .map(|t| {
                    serde_json::json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": gate.input_schema(&t.name, &t.input_schema),
                        // Hints, not gates. A client that decides whether a
                        // call needs human approval reads these; a tool
                        // shipping none reads as "unknown, assume a write".
                        "annotations": crate::service::mcp_server::tool_annotations(&t.name),
                    })
                })
                .collect();

            // Merge in tools contributed by active plugins. A core tool name
            // always wins — a plugin tool colliding with one is dropped with
            // a warning rather than shadowing core behaviour.
            let core_names: std::collections::HashSet<&str> = registry
                .tool_definitions()
                .iter()
                .map(|t| t.name.as_str())
                .collect();
            for t in plugin_tools {
                if core_names.contains(t.name.as_str()) {
                    tracing::warn!(
                        plugin = %t.plugin, tool = %t.name,
                        "plugin mcp_tool collides with a core tool name; dropping"
                    );
                    continue;
                }
                if !advertised(t.name.as_str()) {
                    continue;
                }
                tools.push(serde_json::json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": gate.input_schema(&t.name, &t.input_schema),
                    // No annotations for plugin tools: only the plugin knows
                    // whether its tool writes, and inventing a hint here
                    // would advertise a guess as fact.
                }));
            }

            (
                StatusCode::OK,
                rpc_json(JsonRpcResponse::success(
                    id.clone(),
                    serde_json::json!({ "tools": tools }),
                )),
            )
        }
        "tools/call" => {
            let params = body.params.unwrap_or(serde_json::json!({}));
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or(serde_json::json!({}));

            // Token-scope enforcement now lives inside each handler via
            // `ToolCallContext::scope_project` / `scope_card` /
            // `scope_session`, which produce a `ScopedProjectId` proof
            // token before any project- or card-scoped DB access. The
            // route layer is intentionally a no-op for scoping — the
            // earlier `extract_target_project_id` only covered three
            // tools and silently let `create_card`, `complete_step`,
            // `send_worker_message`, etc. bypass scope by passing a
            // different project/card/session id in the arguments.

            // Look up the session row once to derive both `card_id` and
            // `folder_id` for the tool-call context. The folder is the
            // load-bearing boundary every scope check enforces, so a
            // missing session row is fatal here — without a folder we'd
            // have to pick "deny everything" or "allow everything" by
            // default, and either way the call is broken.
            let session_row = match state.db.get_session(&session_id).await {
                Ok(Some(s)) => s,
                _ => {
                    return (
                        StatusCode::UNAUTHORIZED,
                        rpc_json(JsonRpcResponse::error(
                            id.clone(),
                            -32000,
                            "session not found for token".into(),
                        )),
                    );
                }
            };

            // Hard gate, not advertisement: derive the same `ToolGate` used
            // in `tools/list` above — and by the Ollama in-process tool
            // path, so the two can't drift apart — and refuse outright if
            // it blocks this tool, whatever the model asked for by name.
            let gate = crate::service::mcp_server::ToolGate::from_session(&session_row)
                .with_plugin_tools(&state.plugins.mcp_tools().await);
            if let Some(reason) = gate.blocked(tool_name) {
                return (
                    StatusCode::OK,
                    rpc_json(JsonRpcResponse::error(id.clone(), -32000, reason)),
                );
            }

            let card_id = session_row.card_id.clone();
            // An OAuth client is bounded by the folder its grant names, even
            // if its backing session row was later moved elsewhere.
            let folder_id = match &principal {
                McpPrincipal::OAuthClient { folder_id, .. } => folder_id.clone(),
                McpPrincipal::Agent { .. } => session_row.folder_id.clone(),
            };

            let ctx = ToolCallContext {
                session_id,
                project_id: token_project_id,
                card_id,
                folder_id,
                db: Arc::new(state.db.clone()),
                broadcaster: state.broadcaster.clone(),
                provider_registry: Some(state.provider_registry.clone()),
                data_dir: Some(state.config.data_dir.clone()),
                device_registry: Some(state.device_registry.clone()),
                background: Some(state.background.clone()),
            };

            // Run the call through the shared dispatcher: it routes the call
            // to the owning plugin or core. Any handler failure comes back as
            // `Err`, which we surface as a JSON-RPC error below.
            let tool_result = crate::service::mcp_server::dispatch_tool_call(
                &state.plugins,
                &registry,
                tool_name,
                arguments,
                &ctx,
            )
            .await;

            match tool_result {
                Ok(mut result) => {
                    // Handlers return an image (e.g. browser_screenshot) by
                    // embedding `_image_base64` (+ optional `_image_mime`):
                    // emitted as an MCP image content block so vision models
                    // see pixels, with the remaining fields as text.
                    let image = result.as_object_mut().and_then(|o| {
                        let data = o.remove("_image_base64")?;
                        let mime = o
                            .remove("_image_mime")
                            .and_then(|m| m.as_str().map(str::to_string))
                            .unwrap_or_else(|| "image/png".into());
                        Some((data, mime))
                    });
                    // `_begin_handover` (switch_session_model with
                    // compact:true): run the compacting handover to the new
                    // model here, where the AppState/session_manager it needs
                    // is in hand. The outgoing model writes a summary, the
                    // incoming one resumes on that compacted context. The
                    // marker is stripped so it never reaches the model.
                    if let Some((from, to)) = result.as_object_mut().and_then(|o| {
                        let hand = o.remove("_begin_handover")?;
                        let from = hand.get("from").and_then(|v| v.as_str())?.to_string();
                        let to = hand.get("to").and_then(|v| v.as_str())?.to_string();
                        Some((from, to))
                    }) {
                        if let Err(e) = crate::handover::begin_handover(
                            &state,
                            &ctx.session_id,
                            &from,
                            &to,
                            None,
                        )
                        .await
                        {
                            tracing::warn!(
                                session_id = %ctx.session_id,
                                error = %e,
                                "compacting handover dispatch failed"
                            );
                        }
                    }
                    // `_dispatch_session` (spawn_subagent): drive the freshly
                    // created child session's first turn here, where the
                    // AppState-backed dispatcher lives. Fire-and-forget so the
                    // tool result returns to the caller immediately; the
                    // prompt is already persisted as the child's user event.
                    if let Some((child_id, text)) = result.as_object_mut().and_then(|o| {
                        let d = o.remove("_dispatch_session")?;
                        let sid = d.get("session_id").and_then(|v| v.as_str())?.to_string();
                        let text = d.get("text").and_then(|v| v.as_str())?.to_string();
                        Some((sid, text))
                    }) {
                        let dispatcher =
                            crate::service::mcp_server::AppExpertDispatcher::new(state.clone());
                        let dispatch_state = state.clone();
                        tokio::spawn(async move {
                            use crate::service::mcp_server::ExpertDispatcher;
                            if let Err(e) = dispatcher.resume_session(&child_id, &text).await {
                                tracing::warn!(
                                    session_id = %child_id,
                                    "subagent first-turn dispatch failed: {e}"
                                );
                                crate::subagent::fail_subagent_dispatch(
                                    &dispatch_state,
                                    &child_id,
                                    &e.to_string(),
                                )
                                .await;
                            }
                        });
                    }
                    // `_resolve_question` (answer_question): the handler has
                    // validated the caller and the pending question; resolve
                    // it here, where the AppState lives. Awaited — it returns
                    // once the resolution is durable (the resume is spawned)
                    // — so a failure reaches the model as a tool error.
                    if let Some((target, user_id, data)) = result.as_object_mut().and_then(|o| {
                        let r = o.remove("_resolve_question")?;
                        let target = r.get("session_id").and_then(|v| v.as_str())?.to_string();
                        let user_id = r.get("user_id").and_then(|v| v.as_str())?.to_string();
                        Some((target, user_id, r.get("data")?.clone()))
                    }) && let Err(e) = crate::service::questions::resolve_question(
                        state.clone(),
                        user_id,
                        target,
                        data,
                    )
                    .await
                    {
                        return (
                            StatusCode::OK,
                            rpc_json(JsonRpcResponse::error(id.clone(), -32000, e)),
                        );
                    }
                    // `_reattach_worker` (reattach_worker): the handler has
                    // scope-checked the card; re-scope it for the proof token
                    // and reattach here, under the session manager's lock.
                    if let Some(r) = result
                        .as_object_mut()
                        .and_then(|o| o.remove("_reattach_worker"))
                    {
                        let s = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or_default();
                        let unblock = r.get("unblock").and_then(|v| v.as_bool()).unwrap_or(true);
                        let outcome = match ctx.scope_card(s("card_id")).await {
                            Ok(project) => {
                                crate::worker::reattach::reattach_worker(
                                    &state,
                                    &project,
                                    s("card_id"),
                                    s("session_id"),
                                    unblock,
                                    s("reason"),
                                )
                                .await
                            }
                            Err(e) => Err(e),
                        };
                        match outcome {
                            Ok(v) => result = v,
                            Err(e) => {
                                return (
                                    StatusCode::OK,
                                    rpc_json(JsonRpcResponse::error(
                                        id.clone(),
                                        -32000,
                                        e.to_string(),
                                    )),
                                );
                            }
                        }
                    }
                    // Assistant write handlers validate and return a marker
                    // because the registry has no AppState. Apply it here
                    // through the same handlers as /api/assistants.
                    if let Some(marker) = result
                        .as_object_mut()
                        .and_then(|o| o.remove("_assistant_action"))
                    {
                        let Some(user_id) = session_row.user_id.as_deref() else {
                            return (
                                StatusCode::OK,
                                rpc_json(JsonRpcResponse::error(
                                    id.clone(),
                                    -32000,
                                    "the calling voice session has no owner".to_string(),
                                )),
                            );
                        };
                        match crate::routes::assistants::apply_mcp_action(
                            state.clone(),
                            user_id,
                            marker,
                        )
                        .await
                        {
                            Ok(value) => result = value,
                            Err(e) => {
                                return (
                                    StatusCode::OK,
                                    rpc_json(JsonRpcResponse::error(id.clone(), -32000, e)),
                                );
                            }
                        }
                    }
                    if let Some(marker) =
                        result.as_object_mut().and_then(|o| o.remove("_hub_action"))
                    {
                        let Some(user_id) = session_row.user_id.as_deref() else {
                            return (
                                StatusCode::OK,
                                rpc_json(JsonRpcResponse::error(
                                    id.clone(),
                                    -32000,
                                    "the calling session has no owner".to_string(),
                                )),
                            );
                        };
                        match crate::service::mcp_server::apply_hub_action(
                            state.clone(),
                            user_id,
                            marker,
                        )
                        .await
                        {
                            Ok(value) => result = value,
                            Err(e) => {
                                return (
                                    StatusCode::OK,
                                    rpc_json(JsonRpcResponse::error(id.clone(), -32000, e)),
                                );
                            }
                        }
                    }
                    let text_block = serde_json::json!({
                        "type": "text",
                        "text": serde_json::to_string(&result).unwrap_or_default(),
                    });
                    let mut content = match image {
                        Some((data, mime)) => vec![
                            serde_json::json!({ "type": "image", "data": data, "mimeType": mime }),
                            text_block,
                        ],
                        None => vec![text_block],
                    };
                    // A per-turn provider can't take input mid-turn; its tool
                    // calls are the only channel that reaches it before the
                    // turn ends. Hand over anything queued meanwhile.
                    let delivered = state
                        .session_manager
                        .take_queued_for_tool_result(&ctx.session_id, &state.db, &state.broadcaster)
                        .await;
                    if !delivered.is_empty() {
                        content.push(serde_json::json!({
                            "type": "text",
                            "text": queued_delivery_note(&delivered),
                        }));
                    }
                    (
                        StatusCode::OK,
                        rpc_json(JsonRpcResponse::success(
                            id.clone(),
                            serde_json::json!({ "content": content }),
                        )),
                    )
                }
                Err(e) => (
                    StatusCode::OK,
                    rpc_json(JsonRpcResponse::error(id.clone(), -32000, e.to_string())),
                ),
            }
        }
        _ => (
            StatusCode::OK,
            rpc_json(JsonRpcResponse::error(
                id.clone(),
                -32601,
                format!("method not found: {}", body.method),
            )),
        ),
    }
}

/// The note a busy per-turn agent reads in a tool result when messages
/// arrived for its session while it worked.
fn queued_delivery_note(messages: &[String]) -> String {
    format!(
        "[Peckboard] New message(s) for this session arrived while you were working. \
         They are delivered here because your turn is still running; read them now \
         and act on them before you continue:\n\n{}",
        messages.join("\n\n---\n\n")
    )
}

/// Extract bearer token from the Authorization header.
fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?;
    let s = value.to_str().ok()?;
    let token = s.strip_prefix("Bearer ")?;
    Some(token.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_bearer() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer abc123".parse().unwrap());
        assert_eq!(extract_bearer(&headers), Some("abc123".to_string()));
    }

    #[test]
    fn test_extract_bearer_missing() {
        let headers = HeaderMap::new();
        assert_eq!(extract_bearer(&headers), None);
    }

    #[test]
    fn test_extract_bearer_wrong_scheme() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
        assert_eq!(extract_bearer(&headers), None);
    }

    #[test]
    fn test_jsonrpc_response_success() {
        let resp = JsonRpcResponse::success(serde_json::json!(1), serde_json::json!({"ok": true}));
        assert_eq!(resp.jsonrpc, "2.0");
        assert!(resp.result.is_some());
        assert!(resp.error.is_none());
    }

    #[test]
    fn test_jsonrpc_response_error() {
        let resp = JsonRpcResponse::error(serde_json::json!(1), -32600, "bad request".into());
        assert_eq!(resp.jsonrpc, "2.0");
        assert!(resp.result.is_none());
        assert!(resp.error.is_some());
        assert_eq!(resp.error.unwrap().code, -32600);
    }
}

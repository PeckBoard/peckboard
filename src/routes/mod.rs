pub mod account_delete_guard;
pub mod admin_restart;
pub mod agent_vars;
pub mod askpass;
pub mod assistant;
pub mod assistants;
pub mod attachments;
pub mod audio_outputs;
pub mod auth;
pub mod background;
pub mod backup;
pub mod claude_accounts;
pub mod codex_accounts;
pub mod dashboard_cards;
pub mod dashboard_ops;
pub mod demo_project;
pub mod devices;
pub mod doc_reviews;
pub mod env_vars;
pub mod folder_files;
pub mod folders;
pub mod grok_accounts;
pub mod kimi_accounts;
pub mod link_preview;
pub mod mcp;
pub mod mcp_oauth;
pub mod me;
pub mod memory_items;
pub mod misc;
pub mod mockup_frame;
pub mod notifications;
pub mod oauth_server;
pub mod ollama;
pub mod pairing;
pub mod plans;
pub mod plugin_api;
pub mod plugin_ui;
pub mod plugin_ws;
pub mod plugins;
pub mod projects;
pub mod provider_setup;
pub mod remote_access;
pub mod repeating_tasks;
pub mod reports;
pub mod sessions;
pub mod settings;
pub mod shared_files;
pub mod skills;
pub mod ssh_keys;
pub mod system_prompts;
pub mod teams;
pub mod terminals;
pub mod tool_images;
pub mod update;
pub mod usage;
pub mod views;
pub mod voice;
pub mod voice_actions;
pub mod voice_lexicon;
pub mod voice_prompt;
pub mod voice_tts;
pub mod website;
pub mod workflows;

use crate::frontend::static_handler;
use crate::state::AppState;
use crate::ws::agent::agent_ws_handler;
use crate::ws::handler::ws_handler;
use crate::ws::plugin_ui::plugin_ws_handler;
use crate::ws::terminal::terminal_ws_handler;
use crate::ws::voice_stt::voice_stt_ws_handler;
use axum::{Router, routing::get};
use std::sync::Arc;

pub fn api_router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/health", get(health))
        .route("/ws", get(ws_handler))
        // Restricted plugin-page WS: authenticated by a one-time ticket the
        // logged-in app minted seconds earlier (POST /api/plugin-ws/ticket),
        // not by JWT — the sandboxed iframe holding the socket never sees
        // the user's token. See src/ws/plugin_ui.rs.
        .route("/ws/plugin-ui", get(plugin_ws_handler))
        // Interactive SSH terminal WS: JWT in the first frame (like /ws),
        // owner-only. See src/ws/terminal.rs + src/terminal/.
        .route("/ws/terminal/{id}", get(terminal_ws_handler))
        // Voice assistant speech recognition, relayed to the speech server:
        // JWT in the first frame (like /ws), admin-only. Outside the
        // header-authed voice router — browsers can't set WS headers. See
        // src/ws/voice_stt.rs.
        .route("/api/voice/stt", get(voice_stt_ws_handler))
        // Remote-control daemon WS: authenticated by the device's enrollment
        // token (hashed against devices.secret_hash) BEFORE the upgrade —
        // never by JWT. Daemons send no Origin, so origin_check passes them.
        // See src/ws/agent.rs.
        .route("/ws/agent", get(agent_ws_handler))
        // Sudo askpass bridge -- /api/askpass is token-authed (called by the
        // generated helper from inside sessions), the answer route is JWT'd.
        .merge(askpass::router(state.clone()))
        // MCP route -- no auth middleware, uses its own token auth + loopback gating
        // OAuth client_credentials for /mcp: /oauth/token + .well-known
        // metadata are public; /api/oauth-clients/* is JWT + admin.
        .merge(oauth_server::router(state.clone()))
        .merge(mcp::router(state.clone()))
        // MCP-server OAuth: /api/* routes are JWT'd; GET /oauth/callback is
        // public — the provider redirect is claimed by its one-time state.
        .merge(mcp_oauth::router(state.clone()))
        .merge(auth::router(state.clone()))
        .merge(claude_accounts::router(state.clone()))
        .merge(grok_accounts::router(state.clone()))
        .merge(codex_accounts::router(state.clone()))
        .merge(kimi_accounts::router(state.clone()))
        .merge(provider_setup::router(state.clone()))
        // Read-only file browser: JWT + admin; the raw media route under
        // /api/folder-files/raw/{grant} is authorised by its opaque grant.
        .merge(folder_files::router(state.clone()))
        .merge(folders::router(state.clone()))
        .merge(sessions::router(state.clone()))
        .merge(demo_project::router(state.clone()))
        .merge(projects::router(state.clone()))
        .merge(doc_reviews::router(state.clone()))
        .merge(plans::router(state.clone()))
        .merge(repeating_tasks::router(state.clone()))
        .merge(reports::router(state.clone()))
        .merge(attachments::router(state.clone()))
        .merge(tool_images::router(state.clone()))
        .merge(notifications::router(state.clone()))
        .merge(background::router(state.clone()))
        .merge(dashboard_cards::router(state.clone()))
        // Signed image-proxy GET is public (the HMAC is the credential);
        // the preview itself is JWT'd, its settings admin-only.
        .merge(link_preview::router(state.clone()))
        // Signed-URL GET is public (the HMAC is the credential); minting
        // the URL is JWT + session-access gated.
        .merge(shared_files::router(state.clone()))
        .merge(dashboard_ops::router(state.clone()))
        .merge(me::router(state.clone()))
        .merge(views::router(state.clone()))
        .merge(assistant::router(state.clone()))
        .merge(voice::router(state.clone()))
        .merge(voice_actions::router(state.clone()))
        .merge(voice_tts::router(state.clone()))
        .merge(audio_outputs::router(state.clone()))
        // What the website dashboard shows (assistants, skills, memory items,
        // teams): a successful write through these routes re-sends it now.
        .merge(crate::service::website::dirty_on_write(
            assistants::router(state.clone()),
            state.clone(),
        ))
        .merge(crate::service::website::dirty_on_write(
            memory_items::router(state.clone()),
            state.clone(),
        ))
        .merge(voice_prompt::router(state.clone()))
        .merge(website::router(state.clone()))
        .merge(voice_lexicon::router(state.clone()))
        .merge(agent_vars::router(state.clone()))
        .merge(ssh_keys::router(state.clone()))
        .merge(pairing::router(state.clone()))
        .merge(env_vars::router(state.clone()))
        .merge(remote_access::router(state.clone()))
        .merge(devices::router(state.clone()))
        .merge(settings::router(state.clone()))
        .merge(terminals::router(state.clone()))
        .merge(system_prompts::router(state.clone()))
        .merge(ollama::router(state.clone()))
        .merge(plugins::router(state.clone()))
        .merge(backup::router(state.clone()))
        .merge(crate::service::website::dirty_on_write(
            skills::router(state.clone()),
            state.clone(),
        ))
        .merge(crate::service::website::dirty_on_write(
            teams::router(state.clone()),
            state.clone(),
        ))
        // Public, plugin-owned HTTP surface. Intentionally NOT behind the
        // `/api/*` auth middleware — the serving plugin owns its own auth.
        .merge(plugin_api::router(state.clone()))
        // Authenticated plugin app-UI surface (behind `require_auth`); the
        // plugin acts under the logged-in user's authority.
        .merge(plugin_ui::router(state.clone()))
        // One-time tickets for the restricted plugin-page WS (JWT'd; the
        // ticket itself is what the sandboxed iframe redeems on /ws/plugin-ui).
        .merge(plugin_ws::router(state.clone()))
        .merge(usage::router(state.clone()))
        .merge(usage::trends::router(state.clone()))
        .merge(admin_restart::router(state.clone()))
        .merge(update::router(state.clone()))
        .merge(workflows::router(state.clone()))
        .merge(misc::router(state))
        // Public, empty page that agent HTML mockups run inside; it owns its
        // CSP and an opaque origin. See src/routes/mockup_frame.rs.
        .merge(mockup_frame::router())
        .fallback(static_handler)
}

async fn health() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({ "ok": true }))
}

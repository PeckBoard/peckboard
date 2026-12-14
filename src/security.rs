use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

// No `style-src-attr 'unsafe-inline'`: inline `style=""` attributes
// are a CSS-based exfiltration vector when combined with any other
// XSS toehold, and the React app uses class/CSS-module styling
// rather than dynamic inline `style` for almost everything.
// `media-src blob:`: iOS plays Kokoro speech through an <audio> element
// fed a blob: URL of the fetched WAV (see web/src/voice/kokoro.ts).
// `base-uri 'none'` stops an injected `<base>` from re-pointing relative
// script/asset URLs; `form-action 'self'` stops an injected `<form>` from
// posting to another origin (neither falls back to `default-src`).
// `frame-src` is exactly 'self' plus the link-preview embed origins, derived
// from the provider table (`service::link_preview::providers`).
static CSP: std::sync::LazyLock<HeaderValue> = std::sync::LazyLock::new(|| {
    let frames = crate::service::link_preview::providers::frame_src_origins().join(" ");
    let csp = format!(
        "default-src 'self'; \
         script-src 'self'; \
         style-src 'self'; \
         img-src 'self' data: blob:; \
         media-src 'self' blob:; \
         connect-src 'self'; \
         frame-src 'self' {frames}; \
         frame-ancestors 'none'; \
         object-src 'none'; \
         base-uri 'none'; \
         form-action 'self'"
    );
    HeaderValue::from_str(&csp).expect("CSP is a valid header value")
});
/// Core's own policy for plugin pages: every response under `/plugin-api/*`
/// and `/api/plugin-ui/*` carries it **in addition to** any policy the plugin
/// sends (a browser enforces every `Content-Security-Policy` header, so the
/// effective policy is the intersection).
///
/// - Loads: `default-src` / `script-src` / `style-src` allow the page's own
///   origin and inline code (existing pages use inline scripts and styles)
///   and WebAssembly compilation, never another origin and never `eval`, so
///   no fetch type (script, style, prefetch, worker, manifest, font, …) can
///   carry data out. `connect-src` adds the serving plugin's `ui.connect`
///   origins (validated `http(s)` origins; anything else is dropped here as
///   well).
/// - Isolation: `sandbox` gives the page an opaque origin even when it is
///   opened top-level in a tab, so it can never read the app's storage or
///   call `/api/*` with the user's credentials. The tokens match the app's
///   iframe sandbox (`web/src/utils/pluginFrameSandbox.ts`): scripts, forms,
///   downloads, plus `allow-popups` when the manifest asks for `ui.popups`.
///   `frame-ancestors 'self'` lets only the app frame the page.
pub fn plugin_page_csp(connect: &[String], popups: bool) -> HeaderValue {
    let mut connect_src = String::from("'self'");
    for origin in connect.iter().filter(|o| is_csp_origin(o)) {
        connect_src.push(' ');
        connect_src.push_str(origin);
    }
    let popups = if popups { " allow-popups" } else { "" };
    let csp = format!(
        "connect-src {connect_src}; \
         default-src 'self' data: blob:; \
         script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; \
         style-src 'self' 'unsafe-inline'; \
         img-src 'self' data: blob:; \
         media-src 'self' data: blob:; \
         font-src 'self' data:; \
         frame-src 'self'; \
         form-action 'self'; \
         object-src 'none'; \
         base-uri 'none'; \
         frame-ancestors 'self'; \
         sandbox allow-scripts allow-forms allow-downloads{popups}"
    );
    HeaderValue::from_str(&csp).unwrap_or_else(|_| plugin_page_csp(&[], false))
}

/// An `http(s)://host[:port]` origin safe to put in a CSP source list.
fn is_csp_origin(o: &str) -> bool {
    let Some(rest) = o
        .strip_prefix("https://")
        .or_else(|| o.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

/// Response extension a plugin route sets: the serving plugin's
/// `ui.connect` origins and its `ui.popups` flag, read by
/// [`security_headers`] to build [`plugin_page_csp`]. Absent (no plugin
/// served the request) = no origins, no popups.
#[derive(Clone, Debug, Default)]
pub struct PluginConnect {
    /// `ui.connect`: extra `connect-src` origins.
    pub origins: Vec<String>,
    /// `ui.popups`: the `sandbox` directive keeps `allow-popups`.
    pub popups: bool,
}

/// Security headers middleware — adds CSP, X-Content-Type-Options, X-Frame-Options.
///
/// Plugin pages (`/plugin-api/*`, `/api/plugin-ui/*`) are the exception: a
/// plugin returns the headers for its response in its verdict, and core
/// passes an allow-list of them (`plugin::http_response`), the plugin's own
/// CSP included — that is how a plugin keeps its own script and style policy
/// and its framing. Core's global headers would clobber that (`script-src
/// 'self'` stops inline scripts, `frame-ancestors 'none'` /
/// `X-Frame-Options` forbid embedding), so there core adds only
/// [`plugin_page_csp`], which limits what the page may load and where it
/// may send data, and sandboxes it into an opaque origin.
pub async fn security_headers(request: Request, next: Next) -> Response {
    // The mockup frame sets its own sandboxing CSP; the global one would stop
    // its scripts from running and `X-Frame-Options: DENY` would stop the app
    // from framing it. See `routes::mockup_frame`.
    let path = request.uri().path();
    let plugin_page = is_plugin_page(path);
    let exempt = path == crate::routes::mockup_frame::MOCKUP_FRAME_PATH;
    let mut response = next.run(request).await;
    if plugin_page {
        let connect = response
            .extensions_mut()
            .remove::<PluginConnect>()
            .unwrap_or_default();
        response.headers_mut().append(
            "Content-Security-Policy",
            plugin_page_csp(&connect.origins, connect.popups),
        );
        // A route that answered without the plugin (404, 400) still never
        // lets the browser sniff a type.
        response
            .headers_mut()
            .entry("X-Content-Type-Options")
            .or_insert(HeaderValue::from_static("nosniff"));
        return response;
    }
    if exempt {
        return response;
    }
    let headers = response.headers_mut();

    headers.insert("Content-Security-Policy", CSP.clone());

    headers.insert(
        "X-Content-Type-Options",
        HeaderValue::from_static("nosniff"),
    );

    headers.insert("X-Frame-Options", HeaderValue::from_static("DENY"));

    headers.insert(
        "Referrer-Policy",
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );

    response
}

/// True for the plugin page surfaces: the public `/plugin-api/*` and the
/// authenticated `/api/plugin-ui/*`.
fn is_plugin_page(path: &str) -> bool {
    is_plugin_api(path) || path == "/api/plugin-ui" || path.starts_with("/api/plugin-ui/")
}

/// True for paths under the plugin-owned public surface `/plugin-api/`.
///
/// This prefix is exempt from [`origin_check`]: it authenticates with an
/// explicit bearer API key and carries no ambient cookie credentials, so
/// Origin-based CSRF defense is both ineffective and actively wrong there
/// (it would block legitimate cross-origin API clients and the opaque-origin
/// panel iframe). `/api/*` is deliberately NOT covered.
fn is_plugin_api(path: &str) -> bool {
    path == "/plugin-api" || path.starts_with("/plugin-api/")
}

/// Origin/CSRF protection middleware.
/// Compares Origin header against Host header.
/// Absent Origin is treated as same-origin.
pub async fn origin_check(request: Request, next: Next) -> Response {
    // The plugin-owned `/plugin-api/*` surface is bearer-authenticated with no
    // ambient cookie credentials, so Origin-based CSRF defense does not apply;
    // its embedded iframe sends `Origin: null`, which this check would 403.
    if is_plugin_api(request.uri().path()) {
        return next.run(request).await;
    }

    // The plugin-page WS (`/ws/plugin-ui`) is authenticated by a one-time,
    // plugin-scoped ticket minted seconds earlier by the logged-in app — no
    // cookies, no ambient credentials — so Origin-based CSRF defense adds
    // nothing, and the sandboxed opaque-origin iframe that legitimately
    // holds the socket sends `Origin: null`, which this check would 403.
    // See src/ws/plugin_ui.rs for the ticket model.
    let path = request.uri().path();
    if path == "/ws/plugin-ui" {
        return next.run(request).await;
    }

    let origin = request.headers().get(header::ORIGIN).cloned();
    let host = request.headers().get(header::HOST).cloned();

    // If Origin is absent, treat as same-origin (curl, MCP subprocess, etc.)
    if origin.is_none() {
        return next.run(request).await;
    }

    let origin_str = origin.unwrap();
    let origin_val = origin_str.to_str().unwrap_or("");

    if let Some(host_val) = host {
        let host_str = host_val.to_str().unwrap_or("");
        // Extract hostname from Origin URL (strip protocol)
        let origin_host = origin_val
            .strip_prefix("http://")
            .or_else(|| origin_val.strip_prefix("https://"))
            .unwrap_or(origin_val);

        // Compare hostnames only (strip port) — allows different ports on same host
        // (e.g. Vite dev server on :5173 talking to backend on :3333)
        let origin_hostname = origin_host.split(':').next().unwrap_or(origin_host);
        let host_hostname = host_str.split(':').next().unwrap_or(host_str);

        if origin_hostname.eq_ignore_ascii_case(host_hostname) {
            return next.run(request).await;
        }
    }

    // Note: there is no `/mcp` carve-out here. MCP clients run as
    // subprocesses on the loopback interface and don't send an Origin
    // header at all (they hit the absent-Origin branch above), so they
    // pass without needing an exception. A browser hitting `/mcp` from
    // a foreign origin is exactly the case we want to block.
    (
        StatusCode::FORBIDDEN,
        axum::Json(serde_json::json!({"error": "cross-origin request blocked"})),
    )
        .into_response()
}

/// Body size limit constant: 20 MB for JSON bodies.
pub const MAX_JSON_BODY_SIZE: usize = 20 * 1024 * 1024;

/// Startup state repair: detect dangling agent-starts and synthesize agent-end events.
///
/// A turn is dangling when its session's newest lifecycle event is an
/// `agent-start` — not merely when the very last event is one: a turn killed
/// mid-tool ends on `agent-tool-*` / `agent-text` rows. Returns the ids of
/// the sessions repaired (the turns this restart killed), which
/// [`crate::restart_resume::plan`] resumes.
pub async fn repair_dangling_sessions(db: &crate::db::Db) -> anyhow::Result<Vec<String>> {
    let sessions = db.list_sessions().await?;
    let mut repaired = Vec::new();

    for session in sessions {
        let last = db
            .latest_event_of_kinds(&session.id, &["agent-start", "agent-end"])
            .await?;
        if last.is_some_and(|e| e.kind == "agent-start") {
            // Dangling agent-start — synthesize a crashed agent-end
            db.append_event(
                &session.id,
                "agent-end",
                serde_json::json!({
                    "status": "crashed",
                    "reason": "server-shutdown",
                }),
            )
            .await?;
            tracing::warn!("Repaired dangling agent-start for session {}", session.id);
            repaired.push(session.id);
        }
    }

    if !repaired.is_empty() {
        tracing::info!("Repaired {} dangling session(s)", repaired.len());
    }

    // Resume interrupted workers: at startup no processes are running, so
    // any non-terminal, non-blocked card with a worker_session_id has a dead
    // worker. Clear the ref so the orchestrator can re-spawn them.
    let projects = db.list_projects().await.unwrap_or_default();
    let mut workers_recovered = 0u32;

    for project in &projects {
        if project.status != "active" {
            continue;
        }

        let cards = db
            .list_cards_by_project(&project.id)
            .await
            .unwrap_or_default();
        for card in &cards {
            if card.step == "done" || card.step == "wont_do" {
                continue;
            }
            let session_id = match &card.worker_session_id {
                Some(sid) => sid.clone(),
                None => continue,
            };
            if card.blocked {
                continue;
            }

            // At startup, no processes are alive. Clear the worker ref.
            let now = chrono::Utc::now().to_rfc3339();
            let _ = db
                .update_card(
                    &card.id,
                    crate::db::models::UpdateCard {
                        worker_session_id: Some(None),
                        updated_at: Some(now),
                        ..Default::default()
                    },
                )
                .await;
            workers_recovered += 1;
            tracing::info!(
                card_id = %card.id,
                session_id = %session_id,
                "Recovering interrupted worker for card \"{}\"",
                card.title
            );
        }
    }

    if workers_recovered > 0 {
        tracing::info!("Recovered {workers_recovered} interrupted worker(s) for re-spawning");
    }

    Ok(repaired)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::db::models::{NewCard, NewFolder, NewProject, NewSession, UpdateCard};
    use axum::{Router, body::Body, http::Request, middleware, routing::get};
    use tower::ServiceExt;

    async fn send(app: Router, request: Request<Body>) -> Response {
        app.oneshot(request).await.unwrap()
    }

    #[tokio::test]
    async fn security_headers_are_added() {
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(middleware::from_fn(security_headers));

        let response = send(
            app,
            Request::builder().uri("/").body(Body::empty()).unwrap(),
        )
        .await;
        let headers = response.headers();

        let csp = headers
            .get("Content-Security-Policy")
            .and_then(|v| v.to_str().ok())
            .unwrap();
        assert!(csp.contains("default-src 'self'"));
        // Kokoro speech on iOS plays its WAV from a blob: URL.
        assert!(csp.contains("media-src 'self' blob:"));
        assert!(csp.contains("frame-ancestors 'none'"));
        // Frames: same-origin plus exactly the link-preview embed hosts.
        let frames = crate::service::link_preview::providers::frame_src_origins();
        assert!(frames.contains(&"https://www.youtube-nocookie.com".to_string()));
        assert!(csp.contains(&format!("frame-src 'self' {};", frames.join(" "))));
        assert!(csp.contains("base-uri 'none'"));
        assert!(csp.contains("form-action 'self'"));
        assert_eq!(headers.get("X-Content-Type-Options").unwrap(), "nosniff");
        assert_eq!(headers.get("X-Frame-Options").unwrap(), "DENY");
        assert_eq!(
            headers.get("Referrer-Policy").unwrap(),
            "strict-origin-when-cross-origin"
        );
    }

    #[tokio::test]
    async fn plugin_pages_get_core_policy_and_keep_their_own() {
        // Plugin pages: core adds its load/outbound and sandbox policy, next
        // to the plugin's own CSP, and no framing headers.
        async fn page() -> Response {
            let mut r = (
                [(
                    "Content-Security-Policy",
                    "script-src 'unsafe-inline'; frame-ancestors 'self'",
                )],
                "<html></html>",
            )
                .into_response();
            r.extensions_mut().insert(PluginConnect {
                origins: vec![
                    "https://api.example.com".into(),
                    "https://evil.example; script-src *".into(),
                ],
                popups: false,
            });
            r
        }
        async fn popup_page() -> Response {
            let mut r = "<html></html>".into_response();
            r.extensions_mut().insert(PluginConnect {
                origins: Vec::new(),
                popups: true,
            });
            r
        }
        let app = Router::new()
            .route("/plugin-api/v1/admin", get(page))
            .route("/plugin-api/v1/popups", get(popup_page))
            .route("/api/plugin-ui/x/y", get(|| async { "{}" }))
            .layer(middleware::from_fn(security_headers));

        let response = send(
            app.clone(),
            Request::builder()
                .uri("/plugin-api/v1/admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let headers = response.headers();
        let csps: Vec<&str> = headers
            .get_all("Content-Security-Policy")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(csps.len(), 2, "{csps:?}");
        assert_eq!(
            csps[0],
            "script-src 'unsafe-inline'; frame-ancestors 'self'"
        );
        assert_eq!(
            csps[1],
            "connect-src 'self' https://api.example.com; default-src 'self' data: blob:; \
             script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; \
             style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
             media-src 'self' data: blob:; font-src 'self' data:; frame-src 'self'; \
             form-action 'self'; object-src 'none'; base-uri 'none'; \
             frame-ancestors 'self'; sandbox allow-scripts allow-forms allow-downloads"
        );
        // No other origin for any fetch type, no eval; an opaque origin
        // even top-level (no `allow-same-origin`), no popups unless asked.
        assert!(!csps[1].contains("'unsafe-eval'") && !csps[1].contains('*'));
        assert!(!csps[1].contains("allow-same-origin") && !csps[1].contains("allow-popups"));
        assert_eq!(headers.get("X-Content-Type-Options").unwrap(), "nosniff");
        assert!(
            headers.get("X-Frame-Options").is_none(),
            "core must not set X-Frame-Options on plugin pages"
        );

        // `ui.popups` keeps `allow-popups` in the sandbox.
        let response = send(
            app.clone(),
            Request::builder()
                .uri("/plugin-api/v1/popups")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let csp = response
            .headers()
            .get("Content-Security-Policy")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(
            csp.ends_with("; sandbox allow-scripts allow-forms allow-downloads allow-popups"),
            "{csp}"
        );

        // The authenticated surface too; no plugin connect origins there.
        let response = send(
            app,
            Request::builder()
                .uri("/api/plugin-ui/x/y")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let csps: Vec<&str> = response
            .headers()
            .get_all("Content-Security-Policy")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(csps.len(), 1, "{csps:?}");
        assert!(csps[0].starts_with("connect-src 'self'; "), "{}", csps[0]);
        assert!(csps[0].contains("; sandbox allow-scripts "), "{}", csps[0]);
    }

    fn origin_app() -> Router {
        Router::new()
            .route("/", get(|| async { "ok" }))
            .route("/plugin-api/v1/keys", get(|| async { "ok" }))
            .layer(middleware::from_fn(origin_check))
    }

    #[tokio::test]
    async fn origin_check_exempts_plugin_api() {
        // A foreign Origin (and the iframe's `Origin: null`) is allowed through
        // on /plugin-api — bearer auth, no ambient cookies, so no CSRF surface.
        for origin in ["http://evil.example.com", "null"] {
            let mut builder = Request::builder().uri("/plugin-api/v1/keys");
            builder = builder.header(header::ORIGIN, origin);
            builder = builder.header(header::HOST, "localhost:3344");
            let response = send(origin_app(), builder.body(Body::empty()).unwrap()).await;
            assert_eq!(response.status(), StatusCode::OK, "origin {origin}");
        }
    }

    fn origin_request(origin: Option<&str>, host: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder().uri("/");
        if let Some(o) = origin {
            builder = builder.header(header::ORIGIN, o);
        }
        if let Some(h) = host {
            builder = builder.header(header::HOST, h);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn origin_check_allows_absent_origin() {
        // curl / MCP subprocess case
        let response = send(origin_app(), origin_request(None, Some("localhost:3344"))).await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn origin_check_allows_same_host_any_port() {
        for origin in [
            "http://localhost:3344",
            "https://localhost:3345",
            "http://localhost:5173", // Vite dev server
            "http://LOCALHOST:3344", // case-insensitive
        ] {
            let response = send(
                origin_app(),
                origin_request(Some(origin), Some("localhost:3344")),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK, "origin {origin}");
        }
    }

    #[tokio::test]
    async fn origin_check_blocks_cross_origin() {
        for origin in ["http://evil.example.com", "https://evil.example.com:3344"] {
            let response = send(
                origin_app(),
                origin_request(Some(origin), Some("localhost:3344")),
            )
            .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "origin {origin}");
        }
    }

    #[tokio::test]
    async fn origin_check_blocks_when_host_header_missing() {
        let response = send(
            origin_app(),
            origin_request(Some("http://localhost:3344"), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    // ── repair_dangling_sessions ─────────────────────────────────────

    async fn seed_session(db: &Db, id: &str) {
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_session(NewSession {
            id: id.into(),
            name: format!("Session {id}"),
            folder_id: "f1".into(),
            created_at: ts.clone(),
            last_activity: ts,
            ..Default::default()
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn repairs_dangling_agent_start() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts,
        })
        .await
        .unwrap();

        // s1 ends with a dangling agent-start; s2 ended cleanly; s3 died
        // mid-tool (the 0.1.46 restart shape: tool rows after the start).
        seed_session(&db, "s1").await;
        seed_session(&db, "s2").await;
        seed_session(&db, "s3").await;
        db.append_event("s3", "agent-start", serde_json::json!({}))
            .await
            .unwrap();
        db.append_event("s3", "agent-tool-end", serde_json::json!({}))
            .await
            .unwrap();
        db.append_event("s1", "agent-start", serde_json::json!({}))
            .await
            .unwrap();
        db.append_event("s2", "agent-start", serde_json::json!({}))
            .await
            .unwrap();
        db.append_event("s2", "agent-end", serde_json::json!({"status": "done"}))
            .await
            .unwrap();

        let mut repaired = repair_dangling_sessions(&db).await.unwrap();
        repaired.sort();
        assert_eq!(repaired, vec!["s1".to_string(), "s3".to_string()]);

        // A turn killed mid-tool ends on tool rows, not on its agent-start.
        let tail = db.events_tail("s3", 1).await.unwrap();
        assert_eq!(tail[0].kind, "agent-end");

        let tail = db.events_tail("s1", 1).await.unwrap();
        assert_eq!(tail[0].kind, "agent-end");
        let data: serde_json::Value = serde_json::from_str(&tail[0].data).unwrap();
        assert_eq!(data["status"], "crashed");

        // Clean session untouched: still exactly two events.
        let s2_tail = db.events_tail("s2", 10).await.unwrap();
        assert_eq!(s2_tail.len(), 2);

        // Repair is idempotent — re-running finds nothing dangling.
        assert!(repair_dangling_sessions(&db).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn clears_worker_refs_on_active_project_cards() {
        let db = Db::in_memory().unwrap();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        db.create_project(NewProject {
            id: "p1".into(),
            name: "P".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count: 1,
            status: "active".into(),
            workflow: "default".into(),
            model: None,
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: false,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();

        let new_card = |id: &str, step: &str, blocked: bool| NewCard {
            id: id.into(),
            project_id: "p1".into(),
            title: format!("Card {id}"),
            description: "".into(),
            step: step.into(),
            priority: 0,
            workflow: "default".into(),
            model: None,
            effort: None,
            blocked,
            block_reason: None,
            created_at: ts.clone(),
            updated_at: ts.clone(),
            system_prompt_name: None,
        };
        db.create_card(new_card("c1", "doing", false))
            .await
            .unwrap();
        db.create_card(new_card("c2", "done", false)).await.unwrap();
        db.create_card(new_card("c3", "doing", true)).await.unwrap();
        for id in ["c1", "c2", "c3"] {
            // worker_session_id has an FK to sessions — seed a real one.
            seed_session(&db, &format!("ws-{id}")).await;
            db.update_card(
                id,
                UpdateCard {
                    worker_session_id: Some(Some(format!("ws-{id}"))),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }

        repair_dangling_sessions(&db).await.unwrap();

        let cards = db.list_cards_by_project("p1").await.unwrap();
        let by_id = |id: &str| cards.iter().find(|c| c.id == id).unwrap();
        assert_eq!(
            by_id("c1").worker_session_id,
            None,
            "in-flight card's dead worker ref must be cleared"
        );
        assert_eq!(
            by_id("c2").worker_session_id.as_deref(),
            Some("ws-c2"),
            "done card left alone"
        );
        assert_eq!(
            by_id("c3").worker_session_id.as_deref(),
            Some("ws-c3"),
            "blocked card left alone"
        );
    }
}

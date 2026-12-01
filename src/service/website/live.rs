//! The outgoing socket to the hub (`/api/live`, API.md "Server Live
//! Channel"), so website requests reach this server at once.
//!
//! Only a PeckBoard that registered with the websites ever connects (the
//! register-on-first-use rule), and boot skips all of this under
//! `PECKBOARD_NO_RESUME`. While the socket is down the signed GET routes are
//! polled instead, so nothing depends on it. Everything pushed is a hint:
//! the data is still read through those routes, and actions go through
//! [`gate::handle`].

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use peckboard_skill_format::actions::ActionRequest;
use peckboard_skill_format::live::{self, DashboardSnapshot, HubToServer, ServerToHub, close};
use serde_json::json;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use super::requests::{self, PendingLogin};
use super::{gate, runtime, settings, snapshot};
use crate::service::push::PushMessage;
use crate::service::skills::{collab, hub, install_requests, sources, web_login};
use crate::service::teams;
use crate::state::AppState;

/// While the socket is up, poll this seldom (every n-th fallback tick).
const SLOW_POLL_EVERY: u32 = 15;
/// How often the dashboard is re-checked when nothing said it changed.
const DASH_RECHECK: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Why a connection ended.
#[derive(Debug)]
enum End {
    /// The hub asked for an immediate reconnect.
    Reconnect,
    /// Another socket with this server's key took over.
    Replaced,
    /// This key is banned: stop until restart.
    Banned,
    Failed(String),
}

/// Start the live client, its action worker, the request watcher and the
/// fallback poll.
pub fn spawn(state: Arc<AppState>) {
    requests::spawn_watcher(state.clone());
    let (actions_tx, actions_rx) = mpsc::channel(64);
    tokio::spawn(run_actions(state.clone(), actions_rx));
    tokio::spawn(run_poll(state.clone()));
    tokio::spawn(run_socket(state, actions_tx));
}

/// Actions run one at a time, in the order they arrived.
async fn run_actions(state: Arc<AppState>, mut rx: mpsc::Receiver<ActionRequest>) {
    while let Some(request) = rx.recv().await {
        if let Some(result) = gate::handle(&state, request).await {
            runtime(&state.config.data_dir).send(ServerToHub::ActionResult { result });
        }
    }
}

async fn registered(state: &AppState) -> bool {
    matches!(web_login::local_identity(&state.db).await, Ok(Some(_)))
}

/// Read what a push would have announced.
async fn sync(state: &Arc<AppState>) {
    if let Err(e) = install_requests::check(
        &state.db,
        &state.config.data_dir,
        Some(&state.broadcaster),
        Some(&state.push_service),
    )
    .await
    {
        tracing::debug!("website live: install requests: {e}");
    }
    requests::refresh_joins(state).await;
    runtime(&state.config.data_dir).mark_dirty();
}

/// The fallback: every [`live::FALLBACK_POLL_SECS`] while the socket is
/// down, far less often while it is up.
async fn run_poll(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(live::FALLBACK_POLL_SECS));
    tick.tick().await;
    let mut n = 0u32;
    loop {
        tick.tick().await;
        n = n.wrapping_add(1);
        let connected = runtime(&state.config.data_dir).connected();
        if (connected && !n.is_multiple_of(SLOW_POLL_EVERY)) || !registered(&state).await {
            continue;
        }
        sync(&state).await;
    }
}

/// `base` ±[`live::RECONNECT_JITTER_PERCENT`].
fn jitter(base: u64) -> Duration {
    let spread = live::RECONNECT_JITTER_PERCENT * 2;
    let percent = 100 - live::RECONNECT_JITTER_PERCENT + rand::random::<u64>() % (spread + 1);
    Duration::from_millis(base * 10 * percent)
}

async fn run_socket(state: Arc<AppState>, actions: mpsc::Sender<ActionRequest>) {
    let rt = runtime(&state.config.data_dir);
    let mut wait = live::RECONNECT_INITIAL_SECS;
    loop {
        if !registered(&state).await {
            tokio::select! {
                () = rt.kick.notified() => {}
                () = tokio::time::sleep(Duration::from_secs(live::FALLBACK_POLL_SECS)) => {}
            }
            continue;
        }
        let mut up_since = None;
        let end = serve(&state, &actions, &mut up_since).await;
        rt.set_outbox(None);
        if up_since
            .is_some_and(|t: Instant| t.elapsed().as_secs() >= live::RECONNECT_RESET_AFTER_SECS)
        {
            wait = live::RECONNECT_INITIAL_SECS;
        }
        let mut pause = jitter(wait);
        match end {
            End::Banned => {
                tracing::warn!(
                    "website live: the PeckBoard websites have blocked this PeckBoard; not \
                     connecting again until restart"
                );
                return;
            }
            End::Replaced => {
                tracing::warn!(
                    "website live: replaced by another connection; another server may be using \
                     this server's identity key"
                );
                pause = pause.max(Duration::from_secs(live::REPLACED_MIN_WAIT_SECS));
            }
            End::Reconnect => {
                wait = live::RECONNECT_INITIAL_SECS;
                pause = jitter(wait);
            }
            End::Failed(e) => tracing::debug!("website live: {e}"),
        }
        tokio::time::sleep(pause).await;
        wait = (wait * 2).min(live::RECONNECT_MAX_SECS);
    }
}

fn failed(e: impl std::fmt::Display) -> End {
    End::Failed(e.to_string())
}

/// The signed upgrade request for the hub of the public source.
async fn handshake(
    state: &AppState,
) -> Result<tokio_tungstenite::tungstenite::handshake::client::Request, End> {
    let source = collab::public_source(&state.db).await.map_err(failed)?;
    let base = sources::hub_base_url(&source);
    let url = reqwest::Url::parse(&format!(
        "{}{}",
        base.trim_end_matches('/'),
        live::LIVE_PATH
    ))
    .map_err(failed)?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        other => return Err(failed(format!("unsupported hub URL scheme {other}"))),
    };
    let host = match (url.host_str(), url.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        _ => return Err(failed("the hub URL has no host")),
    }
    .to_ascii_lowercase();
    let identity = hub::identity(&state.db, &state.config.data_dir)
        .await
        .map_err(failed)?;
    let key = STANDARD.encode(identity.public_key());
    let time = chrono::Utc::now().timestamp();
    let nonce = hex::encode(rand::random::<[u8; 16]>());
    let message = live::handshake_message(&host, url.path(), time, &nonce, &key);
    let signature = identity
        .sign_live_handshake(&message)
        .ok_or_else(|| failed("handshake without the live context"))?;
    let mut request = format!("{scheme}://{host}{}", url.path())
        .into_client_request()
        .map_err(failed)?;
    for (name, value) in [
        ("x-peck-key", key),
        ("x-peck-live-time", time.to_string()),
        ("x-peck-live-nonce", nonce),
        ("x-peck-signature", STANDARD.encode(signature)),
    ] {
        request
            .headers_mut()
            .insert(name, value.parse().map_err(failed)?);
    }
    Ok(request)
}

fn refused(e: WsError) -> End {
    if let WsError::Http(response) = &e
        && response.status().as_u16() == 403
        && response
            .body()
            .as_deref()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
            .is_some_and(|v| v["code"] == "banned")
    {
        return End::Banned;
    }
    failed(e)
}

fn closed(code: u16) -> End {
    match code {
        close::RECONNECT => End::Reconnect,
        close::REPLACED => End::Replaced,
        close::BANNED => End::Banned,
        other => failed(format!("closed with {other}")),
    }
}

async fn status_frame(state: &AppState) -> Option<(bool, ServerToHub)> {
    let s = settings::load(&state.db).await.ok()?;
    Some((
        s.direct,
        ServerToHub::Status {
            version: env!("CARGO_PKG_VERSION").into(),
            actions_enabled: s.direct,
            allowed: if s.direct { s.allowed } else { Vec::new() },
        },
    ))
}

/// A snapshot with the time blanked, to tell whether anything changed.
fn comparable(mut s: DashboardSnapshot) -> DashboardSnapshot {
    s.generated_at.clear();
    s
}

/// One connection, until it ends.
async fn serve(
    state: &Arc<AppState>,
    actions: &mpsc::Sender<ActionRequest>,
    up_since: &mut Option<Instant>,
) -> End {
    let request = match handshake(state).await {
        Ok(r) => r,
        Err(end) => return end,
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(live::MAX_HUB_FRAME_BYTES))
        .max_frame_size(Some(live::MAX_HUB_FRAME_BYTES));
    let connect = tokio_tungstenite::connect_async_with_config(request, Some(config), false);
    let socket = match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Ok(Ok((socket, _))) => socket,
        Ok(Err(e)) => return refused(e),
        Err(_) => return failed("the connection timed out"),
    };
    let (mut sink, mut stream) = socket.split();
    let rt = runtime(&state.config.data_dir);
    let (tx, mut outbox) = mpsc::channel::<ServerToHub>(64);
    // The status and dashboard are built beside the read loop: building asks
    // the network, and pings must be answered meanwhile.
    let resend = Arc::new(Notify::new());
    // Held only so the task stops with the connection.
    let mut _dashboard: Option<AbortOnDrop> = None;
    let silence = Duration::from_secs(live::SERVER_HUB_SILENCE_SECS);
    let deadline = tokio::time::sleep(silence);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            () = &mut deadline => return failed("the hub went silent"),
            message = stream.next() => {
                deadline.as_mut().reset(Instant::now() + silence);
                match message {
                    Some(Ok(Message::Text(text))) => {
                        let frame: HubToServer = match serde_json::from_str(text.as_str()) {
                            Ok(f) => f,
                            Err(e) => {
                                tracing::debug!("website live: unreadable frame: {e}");
                                continue;
                            }
                        };
                        match frame {
                            HubToServer::Hello { .. } => {
                                *up_since = Some(Instant::now());
                                rt.set_outbox(Some(tx.clone()));
                                resend_results(state).await;
                                _dashboard = Some(AbortOnDrop(tokio::spawn(run_dashboard(
                                    state.clone(),
                                    tx.clone(),
                                    resend.clone(),
                                ))));
                                let state = state.clone();
                                tokio::spawn(async move { sync(&state).await });
                            }
                            HubToServer::WantDashboard => resend.notify_one(),
                            other => handle_frame(state, actions, other),
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {
                        // The pong is queued by the read; push it out.
                        if let Err(e) = sink.flush().await {
                            return failed(e);
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return closed(frame.map_or(1005, |f| u16::from(f.code)));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return failed(e),
                    None => return failed("the connection ended"),
                }
            }
            Some(frame) = outbox.recv() => {
                if let Err(e) = send(&mut sink, &frame).await {
                    return failed(e);
                }
            }
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Queue the status and dashboard after `hello`, on `want_dashboard` and on
/// change, at most every [`live::DASHBOARD_MIN_INTERVAL_SECS`].
async fn run_dashboard(state: Arc<AppState>, tx: mpsc::Sender<ServerToHub>, resend: Arc<Notify>) {
    let mut changes = runtime(&state.config.data_dir).changes();
    let mut sent_status: Option<ServerToHub> = None;
    // Whether the empty dashboard already went out since the last real one.
    let mut blanked = false;
    let mut sent: Option<DashboardSnapshot> = None;
    loop {
        if let Some((direct, status)) = status_frame(&state).await {
            if sent_status.as_ref() != Some(&status) {
                if tx.send(status.clone()).await.is_err() {
                    return;
                }
                sent_status = Some(status);
            }
            // The website gets a dashboard only with website actions on AND
            // a website session open here. Without one (never signed in,
            // ended, "End all") nothing is built, and a snapshot the hub
            // still holds is replaced once by an empty one, so no
            // assistant's job text stays there.
            if direct && dashboard_wanted(&state).await {
                blanked = false;
                match snapshot::build(&state).await {
                    Ok(s) if sent.as_ref() != Some(&comparable(s.clone())) => {
                        sent = Some(comparable(s.clone()));
                        if tx
                            .send(ServerToHub::Dashboard { snapshot: s })
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => tracing::debug!("website live: dashboard: {e:#}"),
                }
            } else {
                sent = None;
                if !blanked {
                    blanked = true;
                    let blank = ServerToHub::Dashboard {
                        snapshot: blank_snapshot(),
                    };
                    if tx.send(blank).await.is_err() {
                        return;
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(live::DASHBOARD_MIN_INTERVAL_SECS)).await;
        tokio::select! {
            changed = changes.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            () = resend.notified() => sent = None,
            () = tokio::time::sleep(DASH_RECHECK) => {}
        }
    }
}

/// Whether a website session is open on this server: a sign-in an admin
/// approved here that is neither ended nor past its hard end. Only then does
/// the website get the dashboard (every assistant's job text among it).
async fn dashboard_wanted(state: &AppState) -> bool {
    let now = chrono::Utc::now().timestamp();
    state
        .db
        .live_website_approvals(now)
        .await
        .is_ok_and(|live| !live.is_empty())
}

/// What the hub is sent in place of a dashboard when no website session is
/// open: it keeps only the newest snapshot, so this replaces one left from
/// an earlier session.
fn blank_snapshot() -> DashboardSnapshot {
    DashboardSnapshot {
        generated_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        server_label: String::new(),
        version: env!("CARGO_PKG_VERSION").into(),
        items: Vec::new(),
        assistants: Vec::new(),
        teams: Vec::new(),
        pending_confirmations: 0,
    }
}

async fn send<S>(sink: &mut S, frame: &ServerToHub) -> Result<(), String>
where
    S: futures_util::Sink<Message> + Unpin,
    S::Error: std::fmt::Display,
{
    let text = serde_json::to_string(frame).map_err(|e| e.to_string())?;
    if text.len() > live::MAX_SERVER_FRAME_BYTES {
        tracing::warn!("website live: a frame was too large to send");
        return Ok(());
    }
    sink.send(Message::text(text))
        .await
        .map_err(|e| e.to_string())
}

/// Results decided in the last hour, in case the hub missed one.
async fn resend_results(state: &AppState) {
    let since = chrono::Utc::now().timestamp() - 3600;
    let rows = state
        .db
        .website_actions_decided_since(since)
        .await
        .unwrap_or_default();
    let rt = runtime(&state.config.data_dir);
    // A refused replay quotes the id of the original: it must not
    // overwrite that one's result.
    for result in rows
        .iter()
        .filter(|r| r.code.as_deref() != Some("replayed"))
        .filter_map(gate::row_result)
    {
        rt.send(ServerToHub::ActionResult { result });
    }
}

fn handle_frame(state: &Arc<AppState>, actions: &mpsc::Sender<ActionRequest>, frame: HubToServer) {
    match frame {
        HubToServer::Action { request } => {
            if actions.try_send(request).is_err() {
                tracing::warn!("website live: too many actions at once; one was dropped");
            }
        }
        HubToServer::InstallRequest { .. } | HubToServer::InstallRequestClosed { .. } => {
            let state = state.clone();
            tokio::spawn(async move { sync(&state).await });
        }
        HubToServer::JoinRequest { team_id, .. } => {
            let state = state.clone();
            tokio::spawn(async move {
                if let Err(e) = teams::refresh(&state.db, &state.config.data_dir, &team_id).await {
                    tracing::debug!("website live: team refresh: {}", e.message);
                }
                requests::refresh_joins(&state).await;
                super::to_admins(&state, super::TEAM_CHANGED_EVENT, json!({})).await;
            });
        }
        HubToServer::LoginPending {
            site,
            browser,
            expires_at,
        } => {
            let login = PendingLogin {
                site: short(&site),
                browser: short(&browser),
                expires_at: short(&expires_at),
            };
            notify_login(state, &login);
            requests::add_login(state, login);
        }
        // Handled by the connection itself.
        HubToServer::Hello { .. } | HubToServer::WantDashboard => {}
    }
}

fn short(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(120).collect()
}

fn notify_login(state: &Arc<AppState>, login: &PendingLogin) {
    if crate::service::push::delivery_suppressed() {
        return;
    }
    let msg = PushMessage {
        title: "Website sign-in waiting".into(),
        body: format!(
            "{} on {} wants to sign in. Type its code in Settings → Marketplace → Requests.",
            login.browser, login.site
        ),
        url: "/settings/requests".into(),
        tag: "peckboard-website-login".into(),
    };
    let state = state.clone();
    tokio::spawn(async move {
        state
            .push_service
            .send_to_all(
                &state.db,
                &crate::service::push::http_client(),
                &msg,
                10 * 60,
            )
            .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::website::approvals;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use peckboard_skill_format::actions::{BrowserKey, BrowserKeyAlg};

    #[tokio::test]
    async fn the_dashboard_goes_out_only_while_a_website_session_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        // No sign-in yet: nothing to send a dashboard to.
        assert!(!dashboard_wanted(&state).await);

        let sk = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
        let key = BrowserKey {
            alg: BrowserKeyAlg::Es256,
            public_key: URL_SAFE_NO_PAD.encode(sk.verifying_key().to_encoded_point(false)),
        };
        approvals::record(
            &state.db,
            approvals::NewApproval {
                approval_id: &"a".repeat(24),
                key: &key,
                host: "skills.example",
                browser: "Firefox",
                admin_id: "u1",
                expires_at: chrono::Utc::now().timestamp() + 3600,
            },
        )
        .await
        .unwrap();
        assert!(dashboard_wanted(&state).await);

        // "End all website sessions".
        approvals::revoke_all(&state.db).await.unwrap();
        assert!(!dashboard_wanted(&state).await);
        // What replaces a held snapshot is a valid, empty one.
        let blank = blank_snapshot();
        blank.validate().unwrap();
        assert!(blank.assistants.is_empty() && blank.items.is_empty());
    }
}

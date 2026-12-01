//! Live channels (see `API.md`, "Live Updates" and "Server Live Channel"):
//! the in-memory registry of open sockets and `GET /api/live`, the socket a
//! PeckBoard server holds to the hub. The browser side is
//! [`crate::web::live`].
//!
//! Everything here is in memory: presence, dashboard snapshots and pending
//! action results are gone when the process restarts, and the pages fall
//! back to their server-rendered state.
//!
//! Lock order: the store may be held while calling into [`Live`]; [`Live`]
//! never touches the store while holding its own lock.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{Extensions, HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use peckboard_skill_format::actions::{ActionKind, ActionRequest, ActionResult, ActionStatus};
use peckboard_skill_format::format::Kind;
use peckboard_skill_format::live::{
    self as wire, BrowserEvent, DashboardSnapshot, HubToBrowser, HubToServer, ServerPresence,
    ServerToHub, close,
};
use tokio::sync::mpsc;
use tracing::warn;

use crate::{Hub, auth, rfc3339_at};

/// Outbound frames a browser socket may have waiting; past it the socket is
/// dropped and the page catches up from `/web/live/state`.
const BROWSER_QUEUE: usize = 32;
const SERVER_QUEUE: usize = 64;
/// Longest one write may take before the socket is given up.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Frames a server may send per [`FRAME_WINDOW_SECS`].
const MAX_SERVER_FRAMES: u32 = 200;
const FRAME_WINDOW_SECS: i64 = 10;
/// Actions per web session per [`ACTION_WINDOW_SECS`].
pub const MAX_ACTIONS_PER_WINDOW: usize = 30;
pub const ACTION_WINDOW_SECS: i64 = 10 * 60;
/// How long an action's result is kept.
const ACTION_KEEP_SECS: i64 = 60 * 60;
/// `login_pending` pushes per key per [`ACTION_WINDOW_SECS`].
const MAX_LOGIN_PUSHES: usize = 3;
/// Bounds of the in-memory tables.
const MAX_TRACKED: usize = 20_000;
/// Website actions kept per server key, and for how long, and how many keys.
const MAX_ACTIVITY_PER_KEY: usize = 50;
const ACTIVITY_KEEP_SECS: i64 = 7 * 24 * 3600;
const MAX_ACTIVITY_KEYS: usize = 5_000;
/// `/web/live` connection attempts per address per window.
const MAX_BROWSER_CONNECTS: usize = 60;
const BROWSER_CONNECT_WINDOW_SECS: i64 = 60;
/// Sign-ins one address may start per window (a sign-in lives 10 minutes),
/// so one address cannot fill the pending-login table.
pub(crate) const MAX_LOGINS_PER_ADDRESS: usize = 20;
const LOGIN_START_WINDOW_SECS: i64 = 10 * 60;

// ── frames to a socket task ─────────────────────────────────────────────

/// What a socket task is told to do.
pub(crate) enum Out {
    Text(Utf8Bytes),
    Close(u16, &'static str),
}

/// One live socket counted against the global cap; freed on drop.
pub(crate) struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// ── registry ────────────────────────────────────────────────────────────

struct ServerConn {
    id: u64,
    /// Where the socket came from (`client_address`), for the per-address
    /// cap.
    address: String,
    tx: mpsc::Sender<Out>,
    snapshot: Option<DashboardSnapshot>,
    status: Option<ServerStatus>,
    /// When the last `dashboard` frame was taken (Unix ms).
    last_dashboard_ms: i64,
}

/// Shortest gap between two `dashboard` frames the hub takes from one
/// server. A server promises [`wire::DASHBOARD_MIN_INTERVAL_SECS`]; half of
/// it leaves room for timer jitter, and a server sending faster only loses
/// the extra frames (each costs a parse and a copy under the registry lock).
const DASHBOARD_MIN_GAP_MS: i64 = wire::DASHBOARD_MIN_INTERVAL_SECS as i64 * 1000 / 2;

/// The last `status` frame of a connected server (display only: the server
/// still decides every action).
#[derive(Debug, Clone)]
pub struct ServerStatus {
    pub version: String,
    pub actions_enabled: bool,
    pub allowed: Vec<peckboard_skill_format::actions::ActionKind>,
}

/// Who a browser socket belongs to: a signed-in session, a pending login,
/// or both (signing in again while signed in).
#[derive(Debug, Clone)]
pub(crate) struct Viewer {
    /// `(session id, install key)`.
    pub session: Option<(String, String)>,
    /// The pending login's code.
    pub login: Option<String>,
}

struct BrowserSub {
    viewer: Viewer,
    address: String,
    tx: mpsc::Sender<Out>,
}

/// An action relayed to a server, kept until its result is old.
struct ActionRec {
    session_id: String,
    public_key: String,
    /// The item to count as installed when this install reports `done`.
    install: Option<(Kind, String)>,
    result: Option<ActionResult>,
    created: i64,
}

/// One website action as it passed through the hub, for the dashboard's
/// Activity pane. Only the kind is the hub's own; `code` and `message` are
/// the server's words (escape them).
#[derive(Debug, Clone)]
pub(crate) struct ActivityEntry {
    pub id: String,
    pub kind: ActionKind,
    /// When it was sent, then when the newest answer came (Unix seconds).
    pub at: i64,
    /// `None`: sent, no answer yet.
    pub status: Option<ActionStatus>,
    pub code: Option<String>,
    pub message: Option<String>,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    servers: HashMap<String, ServerConn>,
    /// Last frame time per key, kept after it disconnects.
    seen: HashMap<String, i64>,
    browsers: HashMap<u64, BrowserSub>,
    handshake_nonces: HashMap<(String, String), i64>,
    failed: HashMap<String, VecDeque<i64>>,
    actions: HashMap<String, ActionRec>,
    action_times: HashMap<String, VecDeque<i64>>,
    login_pushes: HashMap<String, VecDeque<i64>>,
    /// Per server key: its recent website actions, oldest first.
    activity: HashMap<String, VecDeque<ActivityEntry>>,
    /// `/web/live` connection attempts per address.
    connects: HashMap<String, VecDeque<i64>>,
    /// Sign-ins started per address.
    login_starts: HashMap<String, VecDeque<i64>>,
}

/// Why an action could not be relayed.
pub(crate) enum RelayError {
    Offline,
    RateLimited,
}

#[derive(Default)]
pub struct Live {
    sockets: Arc<AtomicUsize>,
    inner: Mutex<Inner>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Drop entries older than `window` from the front.
fn trim(q: &mut VecDeque<i64>, now: i64, window: i64) {
    while q.front().is_some_and(|t| now - *t >= window) {
        q.pop_front();
    }
}

/// Count one hit of `key` in `map`; false when it already has `max` within
/// the last `window` seconds. The map is bounded: when full of live entries
/// it starts over rather than grow.
fn within_rate(
    map: &mut HashMap<String, VecDeque<i64>>,
    key: &str,
    max: usize,
    window: i64,
) -> bool {
    let t = now();
    if map.len() >= MAX_TRACKED && !map.contains_key(key) {
        map.retain(|_, q| {
            trim(q, t, window);
            !q.is_empty()
        });
        if map.len() >= MAX_TRACKED {
            map.clear();
        }
    }
    let q = map.entry(key.to_string()).or_default();
    trim(q, t, window);
    if q.len() >= max {
        return false;
    }
    q.push_back(t);
    true
}

/// A website action went out to `key`'s server.
fn note_sent(inner: &mut Inner, key: &str, id: &str, kind: ActionKind, t: i64) {
    if inner.activity.len() >= MAX_ACTIVITY_KEYS && !inner.activity.contains_key(key) {
        inner.activity.clear();
    }
    let q = inner.activity.entry(key.to_string()).or_default();
    while q.front().is_some_and(|e| t - e.at >= ACTIVITY_KEEP_SECS) {
        q.pop_front();
    }
    if q.len() >= MAX_ACTIVITY_PER_KEY {
        q.pop_front();
    }
    q.push_back(ActivityEntry {
        id: id.to_string(),
        kind,
        at: t,
        status: None,
        code: None,
        message: None,
    });
}

/// `key`'s server answered action `result.id`.
fn note_result(inner: &mut Inner, key: &str, result: &ActionResult) {
    if let Some(e) = inner
        .activity
        .get_mut(key)
        .and_then(|q| q.iter_mut().find(|e| e.id == result.id))
    {
        e.at = now();
        e.status = Some(result.status);
        e.code = result.code.clone();
        e.message = result.message.clone();
    }
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A place under the global socket cap, or `None` when it is reached.
    pub(crate) fn slot(&self) -> Option<Slot> {
        self.sockets
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < wire::MAX_LIVE_SOCKETS).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot(self.sockets.clone()))
    }

    /// Live sockets of both channels right now.
    pub fn open_sockets(&self) -> usize {
        self.sockets.load(Ordering::SeqCst)
    }

    // ── servers ─────────────────────────────────────────────────────────

    /// Server sockets from `address` right now.
    fn servers_at(&self, address: &str) -> usize {
        self.lock()
            .servers
            .values()
            .filter(|s| s.address == address)
            .count()
    }

    /// Register `key`'s socket; an older one is closed with 4409.
    fn add_server(&self, key: &str, address: &str, tx: mpsc::Sender<Out>) -> u64 {
        let mut inner = self.lock();
        inner.next_id += 1;
        let id = inner.next_id;
        let old = inner.servers.insert(
            key.to_string(),
            ServerConn {
                id,
                address: address.to_string(),
                tx,
                snapshot: None,
                status: None,
                last_dashboard_ms: 0,
            },
        );
        if let Some(old) = old {
            // A full queue still closes: the sender is dropped here.
            let _ = old.tx.try_send(Out::Close(close::REPLACED, "replaced"));
        }
        touch(&mut inner, key);
        id
    }

    /// Forget `key`'s socket if it still is `id`. True when it was.
    fn remove_server(&self, key: &str, id: u64) -> bool {
        let mut inner = self.lock();
        if inner.servers.get(key).is_some_and(|s| s.id == id) {
            inner.servers.remove(key);
            true
        } else {
            false
        }
    }

    pub fn is_online(&self, key: &str) -> bool {
        self.lock().servers.contains_key(key)
    }

    /// Connected install keys.
    pub(crate) fn online_keys(&self) -> Vec<String> {
        self.lock().servers.keys().cloned().collect()
    }

    pub fn status(&self, key: &str) -> Option<ServerStatus> {
        self.lock().servers.get(key).and_then(|s| s.status.clone())
    }

    pub fn presence(&self, key: &str) -> ServerPresence {
        let inner = self.lock();
        ServerPresence {
            online: inner.servers.contains_key(key),
            last_seen: inner.seen.get(key).map(|t| rfc3339_at(*t)),
        }
    }

    /// The `dashboard` event of `key`: presence and the newest snapshot.
    pub fn dashboard(&self, key: &str) -> BrowserEvent {
        let server = self.presence(key);
        let snapshot = self
            .lock()
            .servers
            .get(key)
            .and_then(|s| s.snapshot.clone());
        BrowserEvent::Dashboard { server, snapshot }
    }

    /// Send a hint to `key`'s server. False when it is not connected.
    pub fn push_server(&self, key: &str, frame: &HubToServer) -> bool {
        let Ok(text) = serde_json::to_string(frame) else {
            return false;
        };
        if text.len() > wire::MAX_HUB_FRAME_BYTES {
            warn!("hub frame too large to send");
            return false;
        }
        {
            let mut inner = self.lock();
            let Some(conn) = inner.servers.get(key) else {
                return false;
            };
            if conn.tx.try_send(Out::Text(text.into())).is_ok() {
                return true;
            }
            inner.servers.remove(key);
        }
        // Dropped here, so its socket task will not report it (its id is
        // gone): tell the pages now that the server is offline.
        self.push_key_browsers(key, self.dashboard(key));
        false
    }

    /// `login_pending` to `key`'s server, at most a few per key per window.
    pub(crate) fn push_login_pending(&self, key: &str, frame: &HubToServer) -> bool {
        {
            let mut inner = self.lock();
            if !inner.servers.contains_key(key) {
                return false;
            }
            let t = now();
            let q = inner.login_pushes.entry(key.to_string()).or_default();
            trim(q, t, ACTION_WINDOW_SECS);
            if q.len() >= MAX_LOGIN_PUSHES {
                return false;
            }
            q.push_back(t);
        }
        self.push_server(key, frame)
    }

    // ── browsers ────────────────────────────────────────────────────────

    /// Register a browser socket within the per-session, per-login and
    /// per-address caps.
    pub(crate) fn add_browser(
        &self,
        viewer: Viewer,
        address: &str,
    ) -> Option<(u64, mpsc::Receiver<Out>)> {
        let mut inner = self.lock();
        let count = |inner: &Inner, f: &dyn Fn(&BrowserSub) -> bool| {
            inner.browsers.values().filter(|b| f(b)).count()
        };
        if let Some((sid, _)) = &viewer.session
            && count(&inner, &|b| {
                b.viewer.session.as_ref().is_some_and(|(s, _)| s == sid)
            }) >= wire::MAX_SOCKETS_PER_SESSION
        {
            return None;
        }
        if let Some(code) = &viewer.login
            && count(&inner, &|b| b.viewer.login.as_deref() == Some(code))
                >= wire::MAX_SOCKETS_PER_LOGIN
        {
            return None;
        }
        if count(&inner, &|b| b.address == address) >= wire::MAX_SOCKETS_PER_ADDRESS {
            return None;
        }
        let (tx, rx) = mpsc::channel(BROWSER_QUEUE);
        inner.next_id += 1;
        let id = inner.next_id;
        inner.browsers.insert(
            id,
            BrowserSub {
                viewer,
                address: address.to_string(),
                tx,
            },
        );
        Some((id, rx))
    }

    pub(crate) fn remove_browser(&self, id: u64) {
        self.lock().browsers.remove(&id);
    }

    /// Whether a page of `key` is connected.
    pub fn has_browser(&self, key: &str) -> bool {
        self.lock()
            .browsers
            .values()
            .any(|b| b.viewer.session.as_ref().is_some_and(|(_, k)| k == key))
    }

    /// Send to every browser socket `pick` selects; a socket whose queue is
    /// full is dropped.
    fn send_browsers(&self, pick: impl Fn(&Viewer) -> bool, make: impl Fn() -> Out) {
        let mut inner = self.lock();
        let mut dead = Vec::new();
        for (id, sub) in &inner.browsers {
            if pick(&sub.viewer) && sub.tx.try_send(make()).is_err() {
                dead.push(*id);
            }
        }
        for id in dead {
            inner.browsers.remove(&id);
        }
    }

    fn push_event(&self, pick: impl Fn(&Viewer) -> bool, event: BrowserEvent) {
        let Ok(text) = serde_json::to_string(&HubToBrowser::Event { event }) else {
            return;
        };
        // One buffer shared by every queue: a clone is a reference count.
        let text = Utf8Bytes::from(text);
        self.send_browsers(pick, || Out::Text(text.clone()));
    }

    /// To every signed-in browser of `key`.
    pub fn push_key_browsers(&self, key: &str, event: BrowserEvent) {
        self.push_event(|v| v.session.as_ref().is_some_and(|(_, k)| k == key), event);
    }

    fn push_session(&self, session_id: &str, event: BrowserEvent) {
        self.push_event(
            |v| v.session.as_ref().is_some_and(|(s, _)| s == session_id),
            event,
        );
    }

    /// To the page waiting on a pending login.
    pub fn push_login(&self, code: &str, event: BrowserEvent) {
        self.push_event(|v| v.login.as_deref() == Some(code), event);
    }

    /// The session ended: close its sockets (4401).
    pub fn close_session(&self, session_id: &str) {
        self.send_browsers(
            |v| v.session.as_ref().is_some_and(|(s, _)| s == session_id),
            || Out::Close(close::SIGNED_OUT, "signed out"),
        );
    }

    /// Every website session of `key` ended.
    pub fn close_key(&self, key: &str) {
        self.send_browsers(
            |v| v.session.as_ref().is_some_and(|(_, k)| k == key),
            || Out::Close(close::SIGNED_OUT, "signed out"),
        );
    }

    // ── actions ─────────────────────────────────────────────────────────

    /// Remember an action and hand it to `key`'s server. Nothing is queued
    /// for a server that is not connected.
    pub(crate) fn relay(
        &self,
        session_id: &str,
        key: &str,
        request: ActionRequest,
        kind: ActionKind,
        install: Option<(Kind, String)>,
    ) -> Result<(), RelayError> {
        let id = request.id.clone();
        {
            let mut inner = self.lock();
            if !inner.servers.contains_key(key) {
                return Err(RelayError::Offline);
            }
            let t = now();
            inner
                .actions
                .retain(|_, a| t - a.created < ACTION_KEEP_SECS);
            if inner.actions.len() >= MAX_TRACKED {
                return Err(RelayError::RateLimited);
            }
            // Sessions come and go; forget the idle ones.
            if inner.action_times.len() >= MAX_TRACKED {
                inner.action_times.retain(|_, q| {
                    trim(q, t, ACTION_WINDOW_SECS);
                    !q.is_empty()
                });
            }
            let q = inner
                .action_times
                .entry(session_id.to_string())
                .or_default();
            trim(q, t, ACTION_WINDOW_SECS);
            if q.len() >= MAX_ACTIONS_PER_WINDOW {
                return Err(RelayError::RateLimited);
            }
            q.push_back(t);
            inner.actions.insert(
                id.clone(),
                ActionRec {
                    session_id: session_id.to_string(),
                    public_key: key.to_string(),
                    install,
                    result: None,
                    created: t,
                },
            );
            note_sent(&mut inner, key, &id, kind, t);
        }
        if !self.push_server(key, &HubToServer::Action { request }) {
            let mut inner = self.lock();
            inner.actions.remove(&id);
            if let Some(q) = inner.activity.get_mut(key) {
                q.retain(|e| e.id != id);
            }
            return Err(RelayError::Offline);
        }
        Ok(())
    }

    /// The action `id` of this session and its newest result.
    pub(crate) fn action(&self, session_id: &str, id: &str) -> Option<Option<ActionResult>> {
        self.lock()
            .actions
            .get(id)
            .filter(|a| a.session_id == session_id)
            .map(|a| a.result.clone())
    }

    /// Newest results of this session's actions (for the state poll).
    pub(crate) fn session_results(&self, session_id: &str) -> Vec<ActionResult> {
        self.lock()
            .actions
            .values()
            .filter(|a| a.session_id == session_id)
            .filter_map(|a| a.result.clone())
            .collect()
    }

    /// A result from `key`'s server. Only that key's own actions count, and
    /// a final result is never replaced. Returns the item to count when an
    /// install finished.
    fn action_result(&self, key: &str, result: ActionResult) -> Option<(Kind, String)> {
        let (session, install) = {
            let mut inner = self.lock();
            let rec = inner.actions.get_mut(&result.id)?;
            if rec.public_key != key || rec.result.as_ref().is_some_and(|r| r.status.is_final()) {
                return None;
            }
            rec.result = Some(result.clone());
            let install = (result.status == ActionStatus::Done)
                .then(|| rec.install.clone())
                .flatten();
            let out = (rec.session_id.clone(), install);
            note_result(&mut inner, key, &result);
            out
        };
        self.push_session(&session, BrowserEvent::Action { result });
        install
    }
    /// The recent website actions relayed to `key`'s server, newest first
    /// (sent, waiting for confirmation, or answered): the dashboard's
    /// Activity pane. Text in them came from the server.
    pub(crate) fn activity(&self, key: &str) -> Vec<ActivityEntry> {
        self.lock()
            .activity
            .get(key)
            .map(|q| q.iter().rev().cloned().collect())
            .unwrap_or_default()
    }

    /// Count one `/web/live` connection attempt from `address`. False when
    /// it has made too many lately (the page then polls).
    pub(crate) fn browser_connect_allowed(&self, address: &str) -> bool {
        within_rate(
            &mut self.lock().connects,
            address,
            MAX_BROWSER_CONNECTS,
            BROWSER_CONNECT_WINDOW_SECS,
        )
    }

    /// Count one new pending sign-in from `address`. False when it already
    /// has [`MAX_LOGINS_PER_ADDRESS`] waiting.
    pub(crate) fn login_start_allowed(&self, address: &str) -> bool {
        within_rate(
            &mut self.lock().login_starts,
            address,
            MAX_LOGINS_PER_ADDRESS,
            LOGIN_START_WINDOW_SECS,
        )
    }

    // ── handshake bookkeeping ───────────────────────────────────────────

    /// Whether `address` has used up its failed handshakes.
    fn failed_too_often(&self, address: &str) -> bool {
        let mut inner = self.lock();
        let t = now();
        let Some(q) = inner.failed.get_mut(address) else {
            return false;
        };
        trim(q, t, wire::FAILED_HANDSHAKE_WINDOW_SECS as i64);
        q.len() >= wire::MAX_FAILED_HANDSHAKES_PER_ADDRESS as usize
    }

    fn count_failure(&self, address: &str) {
        let mut inner = self.lock();
        let t = now();
        if inner.failed.len() >= MAX_TRACKED {
            inner.failed.retain(|_, q| {
                trim(q, t, wire::FAILED_HANDSHAKE_WINDOW_SECS as i64);
                !q.is_empty()
            });
            // Every entry still fresh: start over rather than grow.
            if inner.failed.len() >= MAX_TRACKED {
                inner.failed.clear();
            }
        }
        let q = inner.failed.entry(address.to_string()).or_default();
        q.push_back(t);
        while q.len() > wire::MAX_FAILED_HANDSHAKES_PER_ADDRESS as usize {
            q.pop_front();
        }
    }

    fn nonce_seen(&self, key: &str, nonce: &str) -> bool {
        let mut inner = self.lock();
        let t = now();
        inner
            .handshake_nonces
            .retain(|_, at| t - *at <= wire::NONCE_MEMORY_SECS);
        inner
            .handshake_nonces
            .contains_key(&(key.to_string(), nonce.to_string()))
    }

    /// Remember a verified nonce. False when it was taken meanwhile or the
    /// cache is full.
    fn use_nonce(&self, key: &str, nonce: &str) -> bool {
        let mut inner = self.lock();
        if inner.handshake_nonces.len() >= MAX_TRACKED {
            return false;
        }
        inner
            .handshake_nonces
            .insert((key.to_string(), nonce.to_string()), now())
            .is_none()
    }

    fn set_status(&self, key: &str, id: u64, status: ServerStatus) {
        if let Some(c) = self.lock().servers.get_mut(key)
            && c.id == id
        {
            c.status = Some(status);
        }
    }

    /// Keep `snapshot` as `key`'s newest. False when the socket was replaced
    /// or the frame came sooner than [`DASHBOARD_MIN_GAP_MS`] after the last.
    fn set_snapshot(&self, key: &str, id: u64, snapshot: DashboardSnapshot) -> bool {
        let t = chrono::Utc::now().timestamp_millis();
        match self.lock().servers.get_mut(key) {
            Some(c) if c.id == id && t - c.last_dashboard_ms >= DASHBOARD_MIN_GAP_MS => {
                c.last_dashboard_ms = t;
                c.snapshot = Some(snapshot);
                true
            }
            _ => false,
        }
    }

    fn has_snapshot(&self, key: &str) -> bool {
        self.lock()
            .servers
            .get(key)
            .is_some_and(|c| c.snapshot.is_some())
    }

    /// Ask a connected server for its dashboard when the hub holds none.
    pub(crate) fn want_dashboard(&self, key: &str) {
        if !self.has_snapshot(key) {
            self.push_server(key, &HubToServer::WantDashboard);
        }
    }

    fn touch(&self, key: &str) {
        touch(&mut self.lock(), key);
    }
}

fn touch(inner: &mut Inner, key: &str) {
    let t = now();
    if inner.seen.len() >= MAX_TRACKED && !inner.seen.contains_key(key) {
        inner.seen.clear();
    }
    inner.seen.insert(key.to_string(), t);
}

// ── shared by both channels ─────────────────────────────────────────────

/// Marker on connections that came straight to the hub's own TLS listener
/// (`tls::serve`): no proxy sits in front, so no header names a client.
#[derive(Debug, Clone, Copy)]
pub struct DirectTls;

/// The client's address, for counting only: the TCP peer, or, behind the
/// proxy (plain HTTP mode), the proxy's `X-Real-IP`. A direct TLS
/// connection never believes `X-Real-IP` (the client could set it to
/// anything). Never `X-Forwarded-For`.
pub(crate) fn client_address(headers: &HeaderMap, extensions: &Extensions) -> String {
    let from_proxy = extensions
        .get::<DirectTls>()
        .is_none()
        .then(|| {
            headers
                .get("x-real-ip")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<IpAddr>().ok())
        })
        .flatten();
    from_proxy
        .or_else(|| {
            extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0.ip())
        })
        .map_or_else(|| "unknown".to_string(), |ip| ip.to_string())
}
/// Incoming frames of one socket per [`FRAME_WINDOW_SECS`]: a peer past
/// `max` is flooding and gets closed.
pub(crate) struct FrameRate {
    start: i64,
    n: u32,
    max: u32,
}

impl FrameRate {
    pub(crate) fn new(max: u32) -> Self {
        FrameRate {
            start: now(),
            n: 0,
            max,
        }
    }

    /// Count one frame. True when the peer is over its rate.
    pub(crate) fn hit(&mut self) -> bool {
        let t = now();
        if t - self.start >= FRAME_WINDOW_SECS {
            (self.start, self.n) = (t, 0);
        }
        self.n += 1;
        self.n > self.max
    }
}

/// Bound a socket's buffers: there may be thousands of them.
pub(crate) fn limited(ws: WebSocketUpgrade, max_read: usize) -> WebSocketUpgrade {
    ws.max_message_size(max_read)
        .max_frame_size(max_read)
        .read_buffer_size(4 * 1024)
        .write_buffer_size(4 * 1024)
        .max_write_buffer_size(512 * 1024)
}

/// Write one message; false when the peer is gone or too slow.
pub(crate) async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

pub(crate) async fn send_close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    send(socket, Message::Close(Some(frame))).await;
}

// ── `GET /api/live` ─────────────────────────────────────────────────────

fn refuse(status: StatusCode, code: &str, error: &str) -> Response {
    let mut body = serde_json::json!({ "error": error, "code": code });
    if code == "stale_handshake" {
        body["server_time"] = serde_json::json!(now());
    }
    (
        status,
        [
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        axum::Json(body),
    )
        .into_response()
}

fn bad_signature() -> Response {
    refuse(
        StatusCode::UNAUTHORIZED,
        "bad_signature",
        "The signature does not match this key and request.",
    )
}

/// Steps 1–5 of the handshake. `Ok` is the verified key.
// The refusal is the response itself; boxing it buys nothing here.
#[allow(clippy::result_large_err)]
fn authenticate(hub: &Hub, headers: &HeaderMap, uri: &Uri) -> Result<String, Response> {
    let h = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
    };
    let key = h(auth::H_KEY).ok_or_else(bad_signature)?;
    let nonce = h("x-peck-live-nonce").ok_or_else(bad_signature)?;
    let signature = h(auth::H_SIGNATURE).ok_or_else(bad_signature)?;
    let time: i64 = h("x-peck-live-time")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| {
            refuse(
                StatusCode::UNAUTHORIZED,
                "stale_handshake",
                "The handshake time is missing or malformed.",
            )
        })?;
    wire::check_handshake_fields(time, now(), nonce).map_err(|_| {
        refuse(
            StatusCode::UNAUTHORIZED,
            "stale_handshake",
            "The handshake is too old, too new or malformed. Check the clock.",
        )
    })?;
    let host = h("host")
        .or_else(|| uri.authority().map(|a| a.as_str()))
        .ok_or_else(bad_signature)?
        .to_ascii_lowercase();
    if !hub.cfg.host_allowed(crate::web::pages::strip_port(&host)) || uri.path() != wire::LIVE_PATH
    {
        return Err(bad_signature());
    }
    let (vk, canonical) = auth::parse_public_key(key).ok_or_else(bad_signature)?;
    if hub.live.nonce_seen(&canonical, nonce) {
        return Err(refuse(
            StatusCode::UNAUTHORIZED,
            "nonce_invalid",
            "That handshake was already used.",
        ));
    }
    let message = wire::handshake_message(&host, wire::LIVE_PATH, time, nonce, key);
    if !auth::verify(&vk, &message, signature) {
        return Err(bad_signature());
    }
    let publisher = hub.store().publisher(&canonical).map_err(|e| {
        warn!("live handshake: {e:#}");
        refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Try again.")
    })?;
    match publisher {
        None => Err(refuse(
            StatusCode::FORBIDDEN,
            "not_registered",
            "Register this server first (POST /api/register).",
        )),
        Some(p) if p.banned => Err(refuse(
            StatusCode::FORBIDDEN,
            "banned",
            "This publisher key has been banned from the public skills hub.",
        )),
        // Remembered only now: a key the hub does not know (or has banned)
        // must not be able to fill the nonce cache.
        Some(_) if !hub.live.use_nonce(&canonical, nonce) => Err(refuse(
            StatusCode::UNAUTHORIZED,
            "nonce_invalid",
            "That handshake was already used.",
        )),
        Some(_) => Ok(canonical),
    }
}

/// `GET /api/live`: the PeckBoard server's socket.
pub async fn api_live(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    uri: Uri,
    extensions: Extensions,
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let address = client_address(&headers, &extensions);
    if hub.live.failed_too_often(&address) {
        return refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many failed handshakes. Wait a few minutes.",
        );
    }
    // Generous per address (CGNAT and offices share one), counted like the
    // browser sockets; a server replacing its own socket is the same count.
    if hub.live.servers_at(&address) >= wire::MAX_SOCKETS_PER_ADDRESS {
        return refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many live connections from this address.",
        );
    }
    let Some(slot) = hub.live.slot() else {
        return refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "Too many live connections. Poll instead.",
        );
    };
    let key = match authenticate(&hub, &headers, &uri) {
        Ok(key) => key,
        Err(resp) => {
            if matches!(
                resp.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                hub.live.count_failure(&address);
            }
            return resp;
        }
    };
    match ws {
        Ok(ws) => limited(ws, wire::MAX_SERVER_FRAME_BYTES)
            .on_upgrade(move |socket| server_socket(hub, key, address, slot, socket)),
        Err(rejection) => rejection.into_response(),
    }
}

/// Whether an admin banned the key since it connected.
fn banned(hub: &Hub, key: &str) -> bool {
    hub.store()
        .publisher(key)
        .is_ok_and(|p| p.is_some_and(|p| p.banned))
}

async fn server_socket(
    hub: Arc<Hub>,
    key: String,
    address: String,
    _slot: Slot,
    mut socket: WebSocket,
) {
    let (tx, mut rx) = mpsc::channel(SERVER_QUEUE);
    let id = hub.live.add_server(&key, &address, tx);
    let ping_secs = hub.cfg.live_ping_secs.max(1);
    let hello = HubToServer::Hello {
        connection_id: hex::encode(rand::random::<[u8; 12]>()),
        server_time: crate::now_rfc3339(),
        ping_secs,
        max_frame_bytes: wire::MAX_SERVER_FRAME_BYTES,
    };
    let mut alive = match serde_json::to_string(&hello) {
        Ok(text) => send(&mut socket, Message::Text(text.into())).await,
        Err(_) => false,
    };
    hub.live.push_key_browsers(&key, hub.live.dashboard(&key));
    if hub.live.has_browser(&key) {
        hub.live.want_dashboard(&key);
    }

    let mut ping = tokio::time::interval(Duration::from_secs(ping_secs));
    ping.tick().await;
    let mut missed = 0;
    let (mut window_start, mut frames) = (now(), 0u32);
    let mut closing = None;
    while alive {
        tokio::select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    if now() - window_start >= FRAME_WINDOW_SECS {
                        (window_start, frames) = (now(), 0);
                    }
                    frames += 1;
                    match ServerToHub::parse(&text) {
                        Ok(frame) if frames <= MAX_SERVER_FRAMES => {
                            server_frame(&hub, &key, id, frame);
                        }
                        _ => {
                            closing = Some((close::BAD_FRAME, "bad frame"));
                            break;
                        }
                    }
                }
                Some(Ok(Message::Binary(_))) => {
                    closing = Some((close::BAD_FRAME, "bad frame"));
                    break;
                }
                Some(Ok(Message::Pong(_))) => {
                    missed = 0;
                    hub.live.touch(&key);
                }
                Some(Ok(Message::Ping(_))) => {}
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
            },
            out = rx.recv() => match out {
                Some(Out::Text(text)) => alive = send(&mut socket, Message::Text(text)).await,
                Some(Out::Close(code, reason)) => {
                    closing = Some((code, reason));
                    break;
                }
                None => {
                    closing = Some((close::RECONNECT, "reconnect"));
                    break;
                }
            },
            _ = ping.tick() => {
                if missed >= wire::MAX_MISSED_PONGS {
                    closing = Some((close::IDLE, "pongs missing"));
                    break;
                }
                if banned(&hub, &key) {
                    closing = Some((close::BANNED, "banned"));
                    break;
                }
                missed += 1;
                alive = send(&mut socket, Message::Ping(Default::default())).await;
            }
        }
    }
    if let Some((code, reason)) = closing {
        send_close(&mut socket, code, reason).await;
    }
    if hub.live.remove_server(&key, id) {
        hub.live.push_key_browsers(&key, hub.live.dashboard(&key));
    }
}

/// A verified server's frame. Routed only by the key of its socket.
fn server_frame(hub: &Hub, key: &str, id: u64, frame: ServerToHub) {
    hub.live.touch(key);
    match frame {
        ServerToHub::ActionResult { result } => {
            if let Some((kind, name)) = hub.live.action_result(key, result)
                && let Err(e) = hub.store().record_install(kind, &name, key)
            {
                warn!("count install: {e:#}");
            }
        }
        ServerToHub::Status {
            version,
            actions_enabled,
            allowed,
        } => hub.live.set_status(
            key,
            id,
            ServerStatus {
                version,
                actions_enabled,
                allowed,
            },
        ),
        ServerToHub::Dashboard { snapshot } => {
            // Copied out for browsers only when one is watching.
            if hub.live.set_snapshot(key, id, snapshot) && hub.live.has_browser(key) {
                hub.live.push_key_browsers(key, hub.live.dashboard(key));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_real_ip_is_believed_only_behind_the_proxy() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", "203.0.113.9".parse().unwrap());
        let mut ext = Extensions::new();
        ext.insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 5))));
        // Plain HTTP mode, behind the proxy.
        assert_eq!(client_address(&headers, &ext), "203.0.113.9");
        // The hub's own TLS listener: the header is whatever the client sent.
        ext.insert(DirectTls);
        assert_eq!(client_address(&headers, &ext), "10.0.0.1");
    }

    #[test]
    fn a_flooding_peer_is_told_so_and_a_new_window_starts_clean() {
        let mut rate = FrameRate::new(3);
        assert!(!rate.hit() && !rate.hit() && !rate.hit());
        assert!(rate.hit());
        rate.start -= FRAME_WINDOW_SECS;
        assert!(!rate.hit());
    }

    #[test]
    fn a_dropped_server_tells_its_pages_it_is_offline() {
        let live = Live::default();
        let (tx, _rx) = mpsc::channel(1);
        live.add_server("k", "1.2.3.4", tx);
        let viewer = Viewer {
            session: Some(("s".into(), "k".into())),
            login: None,
        };
        let (_, mut page) = live.add_browser(viewer, "9.9.9.9").unwrap();
        // Fill the one-frame queue, then the next push drops the server.
        assert!(live.push_server("k", &HubToServer::WantDashboard));
        assert!(!live.push_server("k", &HubToServer::WantDashboard));
        assert!(!live.is_online("k"));
        let Ok(Out::Text(text)) = page.try_recv() else {
            panic!("the page was not told");
        };
        assert!(text.contains("\"online\":false"), "{}", &*text);
        assert!(text.contains("\"online\":false"), "{}", &*text);
    }
}

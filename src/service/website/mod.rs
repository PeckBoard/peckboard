//! What the PeckBoard websites may ask of this server, and the live channel
//! they ask over (`peckboard-skills-hub/API.md`, "Server Live Channel",
//! "Browser Keys", "Website Actions").
//!
//! - [`approvals`]: sign-ins whose browser key an admin approved here.
//! - [`gate`]: **the enforcement point.** Verifies each website action and
//!   decides whether it runs at once or waits for an admin. The hub is never
//!   trusted to classify, authorise or vouch.
//! - [`exec`]: what each action kind does, through the existing services.
//! - [`requests`]: everything waiting for an admin, in one list.
//! - [`snapshot`]: what the website's dashboard shows.
//! - [`live`]: the outgoing socket to the hub.

pub mod approvals;
pub mod exec;
pub mod gate;
pub mod live;
pub mod requests;
pub mod settings;
pub mod snapshot;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use peckboard_skill_format::live::ServerToHub;
use serde_json::Value;
use tokio::sync::{Notify, mpsc, watch};

use crate::state::AppState;
use crate::ws::broadcaster::{UserAudience, WsEvent};

/// One website action happened (done, held or refused). Data: the audit row.
pub const ACTION_EVENT: &str = "website-action";
/// Everything waiting for an admin. Data: [`requests::combined`].
pub const REQUESTS_EVENT: &str = "marketplace-requests";
pub const TEAM_CHANGED_EVENT: &str = "team-changed";
pub const SKILLS_CHANGED_EVENT: &str = "skills-changed";

/// Per-server in-memory state (keyed by data dir, so in-process test servers
/// do not share it). Nothing here needs to survive a restart.
#[derive(Default)]
pub struct Runtime {
    connected: AtomicBool,
    /// Frames to send on the live socket, while one is up.
    outbox: Mutex<Option<mpsc::Sender<ServerToHub>>>,
    /// Bumped when something changed: re-send the request list and the
    /// dashboard.
    dirty: watch::Sender<u64>,
    /// This install just registered with the hub: connect now.
    pub kick: Notify,
    pub(crate) pending_logins: Mutex<Vec<requests::PendingLogin>>,
    /// Open join requests of the teams this server manages, last read.
    pub(crate) joins: Mutex<Vec<Value>>,
    pub(crate) cache: snapshot::Cache,
}

impl Runtime {
    pub fn mark_dirty(&self) {
        self.dirty.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.dirty.subscribe()
    }

    /// A sign-in was approved: forget the pending ones from that browser.
    pub(crate) fn login_done(&self, site: &str, browser: &str) {
        self.pending_logins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|l| !(l.site.eq_ignore_ascii_case(site) && l.browser == browser));
        self.mark_dirty();
    }

    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub(crate) fn set_outbox(&self, tx: Option<mpsc::Sender<ServerToHub>>) {
        self.connected.store(tx.is_some(), Ordering::Relaxed);
        *self.outbox.lock().unwrap_or_else(|e| e.into_inner()) = tx;
    }

    /// Queue a frame on the live socket; dropped when it is down (the hub
    /// gets the current state again on the next connect).
    pub(crate) fn send(&self, frame: ServerToHub) {
        let tx = self.outbox.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = tx.as_ref()
            && let Err(e) = tx.try_send(frame)
        {
            tracing::debug!("website live: frame dropped: {e}");
        }
    }
}

static RUNTIMES: LazyLock<Mutex<HashMap<PathBuf, Arc<Runtime>>>> = LazyLock::new(Mutex::default);

pub fn runtime(data_dir: &Path) -> Arc<Runtime> {
    RUNTIMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(data_dir.to_path_buf())
        .or_default()
        .clone()
}

/// Send an event to every tab of every admin (all website matters are
/// admin-only).
pub(crate) async fn to_admins(state: &AppState, event_type: &str, data: Value) {
    let users = match state.db.list_users().await {
        Ok(users) => users,
        Err(e) => {
            tracing::warn!("{event_type}: listing users failed: {e}");
            return;
        }
    };
    for u in users.iter().filter(|u| u.role == "admin") {
        state.broadcaster.send_to_user(
            &u.id,
            UserAudience::AllTabs,
            WsEvent {
                event_type: event_type.into(),
                session_id: String::new(),
                data: data.clone(),
            },
        );
    }
}

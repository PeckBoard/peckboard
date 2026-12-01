//! Live channels of the hub websites (`peckboard-skills-hub/API.md`, "Live
//! Updates" and "Server Live Channel"):
//!
//! - **hub → browser** `GET /web/live`: **push only**. The hub sends a page
//!   [`HubToBrowser`] frames about the session's own things; the page sends
//!   nothing (any data frame from it closes the socket). Every action stays
//!   on an Origin-checked `POST`.
//! - **PeckBoard server ⇄ hub** `GET /api/live`: one WebSocket per install
//!   key, opened by the server with a signed handshake
//!   ([`handshake_message`], [`check_handshake_fields`]); the hub pushes
//!   [`HubToServer`] frames, the server answers with [`ServerToHub`].
//!
//! Every frame is one JSON text message with a `type` field. Unknown types
//! and fields are refused, and a frame over its size cap closes the socket.
//! No token or id ever goes in a WebSocket URL or query string: the browser
//! socket is authorised by its cookies, the server socket by its headers.

use serde::{Deserialize, Serialize};

use crate::actions::{
    ActionKind, ActionRequest, ActionResult, valid_hex, valid_ref_id, valid_team_id,
};
use crate::format::Kind;

// ---- Both channels ----

/// The hub sends a WebSocket ping on every socket this often ...
pub const PING_SECS: u64 = 25;
/// ... and closes it (close 4408) when this many pongs in a row are
/// missing. Browsers answer pings by themselves; no page code is involved.
pub const MAX_MISSED_PONGS: u32 = 2;

/// Close codes of both channels.
pub mod close {
    /// Normal end, reconnect at once (lifetime reached, hub restarting).
    pub const RECONNECT: u16 = 4000;
    /// A frame that is not valid JSON of a known type, too large, or any
    /// data frame from a browser (the browser socket is push only).
    pub const BAD_FRAME: u16 = 4400;
    /// Not signed in any more (session ended or signed out), or the login
    /// cookie expired. Do not reconnect; reload the page.
    pub const SIGNED_OUT: u16 = 4401;
    /// Banned key (server channel).
    pub const BANNED: u16 = 4403;
    /// Pongs missing.
    pub const IDLE: u16 = 4408;
    /// Server channel: a newer socket for the same key replaced this one.
    pub const REPLACED: u16 = 4409;
    /// Too many sockets (per session, per address, or in total).
    pub const TOO_MANY: u16 = 4429;
}

// ---- Browser channel (`/web/live`) ----
/// Caps on browser sockets: per web session (tabs), per pending login, per
/// client address, and in total. Past any of them the upgrade is refused
/// (close 4429) and the page polls instead. The client address is the
/// `X-Real-IP` header the proxy sets (it overwrites any client value), else
/// the TCP peer; never `X-Forwarded-For`. It only counts sockets and
/// failures; it never authorises anything. Generous because offices and
/// CGNAT share one address.
pub const MAX_SOCKETS_PER_SESSION: usize = 4;
pub const MAX_SOCKETS_PER_LOGIN: usize = 2;
pub const MAX_SOCKETS_PER_ADDRESS: usize = 64;
/// Global cap on **all** live sockets of one hub process, browser and
/// server channels together. Past it every new upgrade is refused (4429
/// for a browser, 503 before the upgrade for a server, which then polls).
pub const MAX_LIVE_SOCKETS: usize = 2_000;
/// Largest message the hub reads from a browser socket. The page sends no
/// data frames at all; this bounds what the hub buffers before it closes
/// the socket (4400).
pub const MAX_BROWSER_MESSAGE_BYTES: usize = 1024;
/// The hub closes every browser socket after this long (close 4000); the
/// page reconnects, which re-checks the session.
pub const BROWSER_MAX_LIFETIME_SECS: u64 = 60 * 60;
/// Most install / join request events the hub tracks per session (the
/// newest pending ones).
pub const MAX_TRACKED_REQUESTS: usize = 50;
/// Poll interval of the JSON fallback (`GET /web/live/state`): on the
/// sign-in page, and everywhere else.
pub const POLL_LOGIN_SECS: u64 = 3;
pub const POLL_SECS: u64 = 10;

/// State of a pending website login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginState {
    Pending,
    /// Approved: the page loads `GET /web/login`, which claims the session
    /// (a WebSocket cannot set the cookie).
    Approved,
    Expired,
}

/// The states of an install request (API.md, "Request States").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallState {
    Pending,
    Installed,
    Declined,
    Cancelled,
    Expired,
}

/// The states of a join request, as `GET /api/teams/<id>/requests/<rid>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinState {
    Pending,
    Approved,
    Rejected,
}

/// Whether the session's server holds a live socket to the hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerPresence {
    pub online: bool,
    /// RFC 3339 UTC of the last frame from the server; `None` if never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
}
/// Something that changed. Nothing is subscribed: every socket of a web
/// session gets the events about its own key's things (install requests,
/// its own join requests, its server, its actions), and a socket that only
/// holds a login cookie gets `login` events and nothing else.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "topic", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserEvent {
    Login {
        state: LoginState,
    },
    InstallRequest {
        id: String,
        state: InstallState,
    },
    JoinRequest {
        team_id: String,
        request_id: String,
        state: JoinState,
    },
    Dashboard {
        server: ServerPresence,
        /// The newest snapshot the server sent while connected; `None`
        /// when it has not sent one or is offline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<DashboardSnapshot>,
    },
    Action {
        result: ActionResult,
    },
}

impl BrowserEvent {
    /// Ids in an event are the hub's own, but check them anyway before a
    /// page uses one in a selector or URL.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            BrowserEvent::InstallRequest { id, .. } if !valid_hex(id, 24) => {
                Err("malformed install request id".into())
            }
            BrowserEvent::JoinRequest {
                team_id,
                request_id,
                ..
            } if !valid_team_id(team_id) || !valid_ref_id(request_id) => {
                Err("malformed join request id".into())
            }
            BrowserEvent::Dashboard {
                snapshot: Some(s), ..
            } => s.validate(),
            BrowserEvent::Action { result } => result.validate(),
            _ => Ok(()),
        }
    }
}

/// Hub → browser (the only direction).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HubToBrowser {
    /// First frame after the upgrade, followed by the current state of
    /// everything the socket gets events for.
    Hello {
        /// Unix seconds by the hub's clock: the page corrects the `ts` of
        /// the actions it signs with it.
        server_time: i64,
        ping_secs: u64,
        signed_in: bool,
    },
    Event {
        event: BrowserEvent,
    },
}

// ---- Server channel (`/api/live`) ----
/// Signed-message prefix of the server channel handshake.
pub const LIVE_CONTEXT: &str = "peckboard-live-v1";
/// The path the handshake signs.
pub const LIVE_PATH: &str = "/api/live";
/// Most a handshake's time may differ from the hub's clock, in seconds.
pub const HANDSHAKE_MAX_SKEW_SECS: i64 = 60;
/// How long the hub remembers a handshake nonce per key (twice the skew,
/// so a nonce can never be reused while its time is still accepted).
pub const NONCE_MEMORY_SECS: i64 = 2 * HANDSHAKE_MAX_SKEW_SECS;
/// Failed `/api/live` handshakes (any 401/403) allowed per client address
/// (see [`MAX_SOCKETS_PER_ADDRESS`] for what the address is) per
/// [`FAILED_HANDSHAKE_WINDOW_SECS`]; past it the hub answers 429 before
/// checking anything.
pub const MAX_FAILED_HANDSHAKES_PER_ADDRESS: u32 = 20;
pub const FAILED_HANDSHAKE_WINDOW_SECS: u64 = 10 * 60;
/// Largest frame on the server channel, per direction (hub → server holds
/// a signed action of up to `MAX_ACTION_PAYLOAD_BYTES`).
pub const MAX_HUB_FRAME_BYTES: usize = 64 * 1024;
pub const MAX_SERVER_FRAME_BYTES: usize = 256 * 1024;
/// The server drops the socket when the hub has sent nothing (not even a
/// ping) for this long: three ping intervals.
pub const SERVER_HUB_SILENCE_SECS: u64 = 3 * PING_SECS;
/// Reconnect backoff of the server: first wait, cap, jitter (± percent),
/// and how long a socket must stay up before the wait resets.
pub const RECONNECT_INITIAL_SECS: u64 = 1;
pub const RECONNECT_MAX_SECS: u64 = 300;
pub const RECONNECT_JITTER_PERCENT: u64 = 20;
pub const RECONNECT_RESET_AFTER_SECS: u64 = 60;
/// Least wait after close 4409 (replaced by a newer socket for the key).
pub const REPLACED_MIN_WAIT_SECS: u64 = 60;
/// While the socket is down the server polls the signed GET routes
/// (install requests, join requests) this often.
pub const FALLBACK_POLL_SECS: u64 = 60;
/// Least time between two dashboard snapshots from one server.
pub const DASHBOARD_MIN_INTERVAL_SECS: u64 = 2;

/// The text the server signs to open `/api/live`:
/// `"peckboard-live-v1\n" + host + "\n" + path + "\n" + time + "\n" + nonce
/// + "\n" + key`. `host` is the hub hostname as sent in the `Host` header
/// (lowercase, with a port only if the URL has one) and `path` the request
/// path ([`LIVE_PATH`]), so a signature is good for one hub and one route.
pub fn handshake_message(
    host: &str,
    path: &str,
    time: i64,
    nonce: &str,
    public_key: &str,
) -> String {
    format!(
        "{LIVE_CONTEXT}\n{}\n{path}\n{time}\n{nonce}\n{public_key}",
        host.to_ascii_lowercase()
    )
}

/// Why a handshake was refused before its signature was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandshakeError {
    /// The nonce is not 32 lowercase hex chars.
    BadNonce,
    /// The time is more than [`HANDSHAKE_MAX_SKEW_SECS`] off.
    Stale,
}

/// The time and nonce checks of a handshake. The hub also checks that the
/// signed host is the request's `Host` (and listed) and the signed path is
/// [`LIVE_PATH`], that the nonce is not in its replay cache for this key
/// (kept [`NONCE_MEMORY_SECS`]), the signature, and that the key is
/// registered and not banned.
pub fn check_handshake_fields(time: i64, now: i64, nonce: &str) -> Result<(), HandshakeError> {
    if !valid_hex(nonce, 32) {
        return Err(HandshakeError::BadNonce);
    }
    if (now - time).abs() > HANDSHAKE_MAX_SKEW_SECS {
        return Err(HandshakeError::Stale);
    }
    Ok(())
}

/// A pending install request, as `GET /api/web/install-requests` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallRequestInfo {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub version: String,
    pub site: String,
    pub browser: String,
    pub created_at: String,
}

/// Where a join request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinSource {
    Invite,
    Public,
}

/// Hub → server. Each is a hint to act or fetch; the server still reads the
/// authoritative data through its signed routes (the team log, the request
/// list) and never treats a push as approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HubToServer {
    /// First frame after the upgrade.
    Hello {
        connection_id: String,
        server_time: String,
        ping_secs: u64,
        max_frame_bytes: usize,
    },
    /// A new install request for this key.
    InstallRequest { request: InstallRequestInfo },
    /// An install request ended on the website (`cancelled` or `expired`).
    InstallRequestClosed { id: String, state: InstallState },
    /// A new join request for a team where this key is owner or admin.
    JoinRequest {
        team_id: String,
        request_id: String,
        source: JoinSource,
    },
    /// A browser started a sign-in naming this server (the optional
    /// `handle` on `POST /web/login`). Carries **no code**: the user must
    /// still type the code their own browser shows, so a stranger's login
    /// can't be approved by a single click.
    LoginPending {
        site: String,
        browser: String,
        expires_at: String,
    },
    /// A website action to run or hold for confirmation.
    Action { request: ActionRequest },
    /// A browser is watching the dashboard and the hub has no snapshot.
    WantDashboard,
}

/// Server → hub.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerToHub {
    ActionResult {
        result: ActionResult,
    },
    /// Sent after `hello` and whenever it changes. For display only: the
    /// websites grey out what is not allowed; the server still decides.
    Status {
        version: String,
        actions_enabled: bool,
        allowed: Vec<ActionKind>,
    },
    Dashboard {
        snapshot: DashboardSnapshot,
    },
}

impl ServerToHub {
    /// Parse a frame a server sent, with the size cap and content checks.
    pub fn parse(text: &str) -> Result<ServerToHub, String> {
        if text.len() > MAX_SERVER_FRAME_BYTES {
            return Err("frame too large".into());
        }
        let frame: ServerToHub = serde_json::from_str(text).map_err(|e| e.to_string())?;
        match &frame {
            ServerToHub::ActionResult { result } => result.validate()?,
            ServerToHub::Status {
                version, allowed, ..
            } => {
                if version.is_empty() || version.len() > 32 || allowed.len() > ActionKind::ALL.len()
                {
                    return Err("malformed status".into());
                }
            }
            ServerToHub::Dashboard { snapshot } => snapshot.validate()?,
        }
        Ok(frame)
    }
}

/// Bounds of a [`DashboardSnapshot`].
pub const MAX_DASH_ITEMS: usize = 1_000;
pub const MAX_DASH_ASSISTANTS: usize = 16;
pub const MAX_DASH_TEAMS: usize = 20;
pub const MAX_DASH_REQUESTS_PER_TEAM: usize = 50;
pub const MAX_DASH_TEXT_CHARS: usize = 200;

/// What the "my server" page shows. Built by the server from its own data;
/// the hub keeps only the newest one per key, **in memory**, and sends it
/// only to that key's own web sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardSnapshot {
    pub generated_at: String,
    pub server_label: String,
    pub version: String,
    pub items: Vec<DashItem>,
    pub assistants: Vec<DashAssistant>,
    pub teams: Vec<DashTeam>,
    /// Website actions waiting for a confirmation inside PeckBoard.
    pub pending_confirmations: u32,
}

/// An installed skill or preset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashItem {
    pub kind: Kind,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    /// The newest listed version when newer than `version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_available: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashAssistant {
    pub id: String,
    pub name: String,
    pub job: String,
    /// `#rrggbb`, or empty.
    pub color: String,
    pub is_default: bool,
    /// The preset it was installed from (its name), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The preset version installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_version: Option<String>,
    /// The job or notes were changed here since it was installed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    /// The newest listed preset version when newer than `origin_version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_available: Option<String>,
    /// How many skills are attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<u32>,
    /// How many memory notes it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashTeam {
    pub team_id: String,
    pub name: String,
    /// This server's role: `owner`, `admin` or `member`.
    pub role: String,
    pub members: u32,
    pub listed: bool,
    /// Open join requests (owner/admin servers only; empty otherwise).
    pub requests: Vec<DashJoinRequest>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashJoinRequest {
    pub request_id: String,
    pub label: String,
    pub source: JoinSource,
    /// The code both people compare, computed by the server: an invited
    /// request's verification code, or the public request code.
    pub code: String,
    pub created_at: String,
}

fn short_text(s: &str, max_chars: usize) -> bool {
    s.chars().count() <= max_chars && !s.chars().any(char::is_control)
}

impl DashboardSnapshot {
    pub fn validate(&self) -> Result<(), String> {
        let bad = |what: &str| Err(format!("dashboard: {what} is malformed or too large"));
        if !short_text(&self.server_label, MAX_DASH_TEXT_CHARS)
            || !short_text(&self.version, 32)
            || !short_text(&self.generated_at, 40)
        {
            return bad("header");
        }
        if self.items.len() > MAX_DASH_ITEMS
            || self.items.iter().any(|i| {
                !crate::format::valid_skill_name(&i.name)
                    || !short_text(&i.version, 64)
                    || i.update_available
                        .as_deref()
                        .is_some_and(|v| !short_text(v, 64))
            })
        {
            return bad("items");
        }
        if self.assistants.len() > MAX_DASH_ASSISTANTS
            || self.assistants.iter().any(|a| {
                !valid_ref_id(&a.id)
                    || !short_text(&a.name, crate::actions::MAX_ASSISTANT_NAME_CHARS)
                    || a.job.chars().count() > crate::actions::MAX_ASSISTANT_JOB_CHARS
                    || a.origin
                        .as_deref()
                        .is_some_and(|o| !crate::format::valid_skill_name(o))
                    || [&a.origin_version, &a.update_available]
                        .into_iter()
                        .any(|v| v.as_deref().is_some_and(|v| !short_text(v, 64)))
                    || !(a.color.is_empty() || crate::format::valid_color(&a.color))
            })
        {
            return bad("assistants");
        }
        if self.teams.len() > MAX_DASH_TEAMS
            || self.teams.iter().any(|t| {
                !valid_team_id(&t.team_id)
                    || !short_text(&t.name, MAX_DASH_TEXT_CHARS)
                    || !matches!(t.role.as_str(), "owner" | "admin" | "member")
                    || t.requests.len() > MAX_DASH_REQUESTS_PER_TEAM
                    || t.requests.iter().any(|r| {
                        !valid_ref_id(&r.request_id)
                            || !short_text(&r.label, MAX_DASH_TEXT_CHARS)
                            || !short_text(&r.code, 32)
                            || !short_text(&r.created_at, 40)
                    })
            })
        {
            return bad("teams");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{
        ActionPayload, ActionStatus, EditAssistantJobParams, SignedAction, WebAction,
    };

    const TEAM: &str = "0123456789abcdef0123456789abcdef";

    fn snapshot() -> DashboardSnapshot {
        DashboardSnapshot {
            generated_at: "2026-12-01T10:00:00Z".into(),
            server_label: "Home box".into(),
            version: "0.1.180".into(),
            items: vec![DashItem {
                kind: Kind::Skill,
                name: "pr-review".into(),
                version: "1.0.0".into(),
                enabled: true,
                update_available: Some("1.1.0".into()),
            }],
            assistants: vec![DashAssistant {
                id: "a1".into(),
                name: "Pam".into(),
                job: "Keep the board tidy.".into(),
                color: "#22c55e".into(),
                is_default: true,
                origin: Some("project-manager".into()),
                origin_version: Some("1.0.0".into()),
                edited: true,
                ..Default::default()
            }],
            teams: vec![DashTeam {
                team_id: TEAM.into(),
                name: "Anvil Makers".into(),
                role: "owner".into(),
                members: 3,
                listed: true,
                requests: vec![DashJoinRequest {
                    request_id: "r_1".into(),
                    label: "Bob's server".into(),
                    source: JoinSource::Public,
                    code: "abcd ef01 2345 6789".into(),
                    created_at: "2026-12-01T09:00:00Z".into(),
                }],
            }],
            pending_confirmations: 1,
        }
    }

    #[test]
    fn browser_frames_are_push_only_and_roundtrip() {
        for ev in [
            HubToBrowser::Hello {
                server_time: 1_700_000_000,
                ping_secs: PING_SECS,
                signed_in: false,
            },
            HubToBrowser::Event {
                event: BrowserEvent::Login {
                    state: LoginState::Approved,
                },
            },
            HubToBrowser::Event {
                event: BrowserEvent::JoinRequest {
                    team_id: TEAM.into(),
                    request_id: "r_1".into(),
                    state: JoinState::Approved,
                },
            },
            HubToBrowser::Event {
                event: BrowserEvent::Dashboard {
                    server: ServerPresence {
                        online: true,
                        last_seen: Some("2026-12-01T10:00:00Z".into()),
                    },
                    snapshot: Some(snapshot()),
                },
            },
            HubToBrowser::Event {
                event: BrowserEvent::Action {
                    result: ActionResult {
                        id: "0123456789abcdef01234567".into(),
                        status: ActionStatus::Done,
                        code: None,
                        message: None,
                    },
                },
            },
        ] {
            if let HubToBrowser::Event { event } = &ev {
                event.validate().unwrap();
            }
            let json = serde_json::to_string(&ev).unwrap();
            assert_eq!(serde_json::from_str::<HubToBrowser>(&json).unwrap(), ev);
        }
        let json = serde_json::to_value(HubToBrowser::Event {
            event: BrowserEvent::InstallRequest {
                id: "0123456789abcdef01234567".into(),
                state: InstallState::Installed,
            },
        })
        .unwrap();
        assert_eq!(json["type"], "event");
        assert_eq!(json["event"]["topic"], "install_request");
        assert_eq!(json["event"]["state"], "installed");
        assert!(
            BrowserEvent::InstallRequest {
                id: "\"><img>".into(),
                state: InstallState::Pending,
            }
            .validate()
            .is_err()
        );
        // There is no browser-to-hub frame type: what a page might send
        // (an old subscribe, a ping) is not a frame of this channel.
        assert!(
            serde_json::from_str::<HubToBrowser>(r#"{"type":"subscribe","topics":[]}"#).is_err()
        );
    }

    #[test]
    fn handshake_is_bound_to_host_path_time_and_nonce() {
        let nonce = "00112233445566778899aabbccddeeff";
        let m = handshake_message(
            "Skills.PeckBoard.com",
            LIVE_PATH,
            1_700_000_000,
            nonce,
            "KEY=",
        );
        assert_eq!(
            m,
            format!(
                "peckboard-live-v1\nskills.peckboard.com\n/api/live\n1700000000\n{nonce}\nKEY="
            )
        );
        assert_ne!(
            m,
            handshake_message(
                "team.peckboard.com",
                LIVE_PATH,
                1_700_000_000,
                nonce,
                "KEY="
            )
        );
        assert_ne!(
            m,
            handshake_message(
                "skills.peckboard.com",
                "/api/other",
                1_700_000_000,
                nonce,
                "KEY="
            )
        );
        assert_eq!(check_handshake_fields(100, 160, nonce), Ok(()));
        assert_eq!(
            check_handshake_fields(100, 161, nonce),
            Err(HandshakeError::Stale)
        );
        assert_eq!(
            check_handshake_fields(161, 100, nonce),
            Err(HandshakeError::Stale)
        );
        assert_eq!(
            check_handshake_fields(100, 100, "short"),
            Err(HandshakeError::BadNonce)
        );
        assert_eq!(
            check_handshake_fields(100, 100, &nonce.to_uppercase()),
            Err(HandshakeError::BadNonce)
        );
    }

    #[test]
    fn server_frames_roundtrip_and_are_bounded() {
        let payload = ActionPayload {
            v: 1,
            server: "0123456789abcdef".into(),
            host: "skills.peckboard.com".into(),
            ts: 1_700_000_000,
            nonce: "00112233445566778899aabbccddeeff".into(),
            action: WebAction::EditAssistantJob(EditAssistantJobParams {
                assistant_id: "a1".into(),
                // The largest job, all 4-byte chars: still fits a frame.
                job: "\u{1F600}".repeat(crate::actions::MAX_ASSISTANT_JOB_CHARS),
            }),
        };
        let hub = [
            HubToServer::Hello {
                connection_id: "c1".into(),
                server_time: "2026-12-01T10:00:00Z".into(),
                ping_secs: PING_SECS,
                max_frame_bytes: MAX_SERVER_FRAME_BYTES,
            },
            HubToServer::InstallRequest {
                request: InstallRequestInfo {
                    id: "0123456789abcdef01234567".into(),
                    kind: Kind::Assistant,
                    name: "coder".into(),
                    version: "1.0.0".into(),
                    site: "assistant.peckboard.com".into(),
                    browser: "Firefox on Linux".into(),
                    created_at: "2026-12-01T10:00:00Z".into(),
                },
            },
            HubToServer::JoinRequest {
                team_id: TEAM.into(),
                request_id: "r_1".into(),
                source: JoinSource::Invite,
            },
            HubToServer::LoginPending {
                site: "skills.peckboard.com".into(),
                browser: "Safari on iPhone".into(),
                expires_at: "2026-12-01T10:10:00Z".into(),
            },
            HubToServer::Action {
                request: ActionRequest {
                    id: "0123456789abcdef01234567".into(),
                    approval_id: "abcdef0123456789abcdef01".into(),
                    site: "skills.peckboard.com".into(),
                    browser: "Firefox on Linux".into(),
                    signed: SignedAction {
                        payload: serde_json::to_string(&payload).unwrap(),
                        signature: "A".repeat(86),
                    },
                },
            },
            HubToServer::WantDashboard,
        ];
        for f in hub {
            let json = serde_json::to_string(&f).unwrap();
            assert!(json.len() <= MAX_HUB_FRAME_BYTES, "{}", json.len());
            assert_eq!(serde_json::from_str::<HubToServer>(&json).unwrap(), f);
        }
        // A login push never carries a code.
        assert!(
            serde_json::from_str::<HubToServer>(
                r#"{"type":"login_pending","site":"s","browser":"b","expires_at":"t","code":"ABCD-EFGH"}"#
            )
            .is_err()
        );

        for f in [
            ServerToHub::Status {
                version: "0.1.180".into(),
                actions_enabled: true,
                allowed: vec![ActionKind::RenameAssistant, ActionKind::Invite],
            },
            ServerToHub::Dashboard {
                snapshot: snapshot(),
            },
        ] {
            let json = serde_json::to_string(&f).unwrap();
            assert_eq!(ServerToHub::parse(&json).unwrap(), f);
        }
        let mut big = snapshot();
        big.assistants = vec![big.assistants[0].clone(); MAX_DASH_ASSISTANTS + 1];
        assert!(big.validate().is_err());
        let mut odd = snapshot();
        odd.teams[0].role = "god".into();
        assert!(odd.validate().is_err());
        let mut css = snapshot();
        css.assistants[0].color = "red;x:url(y)".into();
        assert!(css.validate().is_err());
        assert!(ServerToHub::parse(&" ".repeat(MAX_SERVER_FRAME_BYTES + 1)).is_err());
    }
}

//! Website actions: what a signed-in hub website session may ask its own
//! PeckBoard server to do (`peckboard-skills-hub/API.md`, "Website
//! Actions"). Shared by the hub (early feedback, display) and PeckBoard
//! (the enforcement point).
//!
//! **The hub can relay an action but never make one.** Every action is
//! signed in the browser by a non-extractable WebCrypto key
//! ([`BrowserKey`]) whose public key the user approved in PeckBoard
//! together with the sign-in code. The PeckBoard server verifies that
//! signature over the exact [`SignedAction::payload`] bytes, checks the
//! payload names it ([`ActionPayload::server`]) and the hub host the key was
//! approved on, refuses replays (time + nonce), computes the class itself
//! from [`CLASSIFICATION`], applies its allow-list and the trusted window
//! ([`trusted_until`]), and writes every action to its audit log.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::format::{Kind, valid_name, valid_skill_name};

/// The trusted window: a direct action runs without a confirmation in
/// PeckBoard only while `now < trusted_until(approved_at, last_used)`:
/// sliding [`TRUSTED_IDLE_SECS`] after the last verified action (or the
/// approval), never past [`TRUSTED_MAX_SECS`] after the approval.
pub const TRUSTED_IDLE_SECS: i64 = 8 * 60 * 60;
pub const TRUSTED_MAX_SECS: i64 = 12 * 60 * 60;
/// Most an action's signed time may differ from the server's clock.
pub const ACTION_MAX_SKEW_SECS: i64 = 120;
/// How long the server remembers an action nonce per approval (twice the
/// skew, so a nonce is never forgotten while its time is still accepted).
pub const ACTION_NONCE_MEMORY_SECS: i64 = 2 * ACTION_MAX_SKEW_SECS;
/// Largest signed payload, in bytes.
pub const MAX_ACTION_PAYLOAD_BYTES: usize = 24 * 1024;
/// Longest assistant name, in chars (same as PeckBoard's own limit).
pub const MAX_ASSISTANT_NAME_CHARS: usize = 24;
/// Longest assistant job, in chars (same as PeckBoard's own limit).
pub const MAX_ASSISTANT_JOB_CHARS: usize = 4000;
/// Byte caps on `edit_listing` text. Only a size bound: the listing rules
/// themselves are `Listing::check_new` in `peckboard-team-format`, which the
/// server runs when it signs the listing.
pub const MAX_LISTING_NAME_BYTES: usize = 240;
pub const MAX_LISTING_DESCRIPTION_BYTES: usize = 800;
/// Shortest and longest invite lifetime a website may ask for, in hours
/// (the hub refuses invites more than 7 days ahead).
pub const MIN_INVITE_HOURS: u32 = 1;
pub const MAX_INVITE_HOURS: u32 = 7 * 24;
/// Longest result message, in chars.
pub const MAX_RESULT_MESSAGE_CHARS: usize = 300;

/// End of the trusted window of an approval (Unix seconds).
pub fn trusted_until(approved_at: i64, last_used: i64) -> i64 {
    (last_used.max(approved_at) + TRUSTED_IDLE_SECS).min(approved_at + TRUSTED_MAX_SECS)
}

/// Whether an action may run straight from a trusted website session or
/// always needs the user to confirm inside PeckBoard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionClass {
    /// Runs at once when signed by the approved browser key, inside the
    /// trusted window, and on the server's allow-list.
    Direct,
    /// Always held for a confirmation inside PeckBoard.
    Confirm,
}

/// The name of an action, without parameters: what the allow-list, the
/// audit log and the websites' buttons refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Install,
    Update,
    SetEnabled,
    RenameAssistant,
    EditAssistantJob,
    ApproveJoin,
    DeclineJoin,
    Invite,
    EditListing,
    RemoveSkill,
    DeleteAssistant,
    RemoveMember,
    LeaveTeam,
    Publish,
    Unpublish,
    Transfer,
}

impl ActionKind {
    pub const ALL: [ActionKind; 16] = [
        ActionKind::Install,
        ActionKind::Update,
        ActionKind::SetEnabled,
        ActionKind::RenameAssistant,
        ActionKind::EditAssistantJob,
        ActionKind::ApproveJoin,
        ActionKind::DeclineJoin,
        ActionKind::Invite,
        ActionKind::EditListing,
        ActionKind::RemoveSkill,
        ActionKind::DeleteAssistant,
        ActionKind::RemoveMember,
        ActionKind::LeaveTeam,
        ActionKind::Publish,
        ActionKind::Unpublish,
        ActionKind::Transfer,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ActionKind::Install => "install",
            ActionKind::Update => "update",
            ActionKind::SetEnabled => "set_enabled",
            ActionKind::RenameAssistant => "rename_assistant",
            ActionKind::EditAssistantJob => "edit_assistant_job",
            ActionKind::ApproveJoin => "approve_join",
            ActionKind::DeclineJoin => "decline_join",
            ActionKind::Invite => "invite",
            ActionKind::EditListing => "edit_listing",
            ActionKind::RemoveSkill => "remove_skill",
            ActionKind::DeleteAssistant => "delete_assistant",
            ActionKind::RemoveMember => "remove_member",
            ActionKind::LeaveTeam => "leave_team",
            ActionKind::Publish => "publish",
            ActionKind::Unpublish => "unpublish",
            ActionKind::Transfer => "transfer",
        }
    }

    pub fn parse(s: &str) -> Option<ActionKind> {
        ActionKind::ALL.into_iter().find(|k| k.as_str() == s)
    }
    /// The fixed class of this kind, read from [`CLASSIFICATION`].
    pub fn class(self) -> ActionClass {
        CLASSIFICATION
            .iter()
            .find(|(k, _)| *k == self)
            .map(|(_, c)| *c)
            // Unreachable (a test proves every kind is in the table); a kind
            // missing from it is held for confirmation, never run directly.
            .unwrap_or(ActionClass::Confirm)
    }
}

/// **The one table** that says which website actions run directly from a
/// trusted, browser-key-signed session and which always wait for a
/// confirmation inside PeckBoard (owner decision 2026-12-01, with Infra's
/// review). Change it here only; the hub and PeckBoard both read it, and
/// PeckBoard is the side that enforces it.
///
/// Install, update and enabling are confirmed because a skill is text an
/// agent follows; an assistant's job likewise. Only a name, a team decision
/// already bounded by a proof, an invite whose link never leaves PeckBoard,
/// and the public listing text run directly.
///
/// One parameter rule sits beside the table, in [`WebAction::class`]:
/// `approve_join` with `role: admin` is `Confirm`; with `role: member` it is
/// the table's `Direct`.
pub const CLASSIFICATION: [(ActionKind, ActionClass); 16] = [
    (ActionKind::RenameAssistant, ActionClass::Direct),
    (ActionKind::ApproveJoin, ActionClass::Direct),
    (ActionKind::DeclineJoin, ActionClass::Direct),
    (ActionKind::Invite, ActionClass::Direct),
    (ActionKind::EditListing, ActionClass::Direct),
    (ActionKind::Install, ActionClass::Confirm),
    (ActionKind::Update, ActionClass::Confirm),
    (ActionKind::SetEnabled, ActionClass::Confirm),
    (ActionKind::EditAssistantJob, ActionClass::Confirm),
    (ActionKind::RemoveSkill, ActionClass::Confirm),
    (ActionKind::DeleteAssistant, ActionClass::Confirm),
    (ActionKind::RemoveMember, ActionClass::Confirm),
    (ActionKind::LeaveTeam, ActionClass::Confirm),
    (ActionKind::Publish, ActionClass::Confirm),
    (ActionKind::Unpublish, ActionClass::Confirm),
    (ActionKind::Transfer, ActionClass::Confirm),
];

/// A skill or an assistant preset, by name. `install` / `update` take the
/// text and version from the server's own public source, never from here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemRef {
    pub item_kind: Kind,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetEnabledParams {
    /// An installed skill (skills only).
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssistantRef {
    pub assistant_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameAssistantParams {
    pub assistant_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditAssistantJobParams {
    pub assistant_id: String,
    pub job: String,
}

/// The role a website may approve a join request with. Never `owner`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinRole {
    Member,
    Admin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveJoinParams {
    pub team_id: String,
    pub request_id: String,
    pub role: JoinRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinRequestRef {
    pub team_id: String,
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteParams {
    pub team_id: String,
    pub expires_in_hours: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditListingParams {
    pub team_id: String,
    /// `false` unlists; `name` and `description` are then ignored.
    pub listed: bool,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamRef {
    pub team_id: String,
}

/// A member of a team, by install key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberRef {
    pub team_id: String,
    pub member_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnpublishParams {
    pub item_kind: Kind,
    pub name: String,
    /// One version to yank; `None` yanks every listed version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// One website action with its parameters, as JSON
/// `{"kind": "<action kind>", "params": {…}}`. Unknown kinds and unknown
/// parameter fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "params",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum WebAction {
    // Class of each: see CLASSIFICATION.
    /// Install a skill or preset from the server's public source.
    Install(ItemRef),
    /// Update an installed item to the newest listed version.
    Update(ItemRef),
    /// Turn an installed skill on or off on this server.
    SetEnabled(SetEnabledParams),
    RenameAssistant(RenameAssistantParams),
    EditAssistantJob(EditAssistantJobParams),
    /// Sign the `add` record for a join request (owner/admin servers).
    /// Direct only as `member` and only for an invited request whose proof
    /// the server checks with its own invite secret; approving as `admin`
    /// (see [`WebAction::class`]) and a public-page request (no proof, the
    /// hub's word only) are always held for a confirmation in PeckBoard.
    ApproveJoin(ApproveJoinParams),
    DeclineJoin(JoinRequestRef),
    /// Create an invite. The link holds the invite secret and is shown only
    /// inside PeckBoard: it never travels through the hub.
    Invite(InviteParams),
    /// Sign a new public listing (owner servers).
    EditListing(EditListingParams),
    /// Remove an installed skill or preset.
    RemoveSkill(ItemRef),
    DeleteAssistant(AssistantRef),
    RemoveMember(MemberRef),
    LeaveTeam(TeamRef),
    /// Publish the installed item's current version to the public hub.
    Publish(ItemRef),
    Unpublish(UnpublishParams),
    /// Make `member_key` an owner and step this server down to admin.
    Transfer(MemberRef),
}

impl WebAction {
    pub fn kind(&self) -> ActionKind {
        match self {
            WebAction::Install(_) => ActionKind::Install,
            WebAction::Update(_) => ActionKind::Update,
            WebAction::SetEnabled(_) => ActionKind::SetEnabled,
            WebAction::RenameAssistant(_) => ActionKind::RenameAssistant,
            WebAction::EditAssistantJob(_) => ActionKind::EditAssistantJob,
            WebAction::ApproveJoin(_) => ActionKind::ApproveJoin,
            WebAction::DeclineJoin(_) => ActionKind::DeclineJoin,
            WebAction::Invite(_) => ActionKind::Invite,
            WebAction::EditListing(_) => ActionKind::EditListing,
            WebAction::RemoveSkill(_) => ActionKind::RemoveSkill,
            WebAction::DeleteAssistant(_) => ActionKind::DeleteAssistant,
            WebAction::RemoveMember(_) => ActionKind::RemoveMember,
            WebAction::LeaveTeam(_) => ActionKind::LeaveTeam,
            WebAction::Publish(_) => ActionKind::Publish,
            WebAction::Unpublish(_) => ActionKind::Unpublish,
            WebAction::Transfer(_) => ActionKind::Transfer,
        }
    }

    /// The class of this action: its kind's row in [`CLASSIFICATION`], with
    /// the one parameter rule that belongs to the table: approving a join
    /// as `admin` is always confirmed in PeckBoard (an admin can remove
    /// members and invite others, closer to `remove_member` than to a plain
    /// approval; owner decision 2026-12-01). Use this, not `kind().class()`,
    /// wherever a concrete action is judged.
    pub fn class(&self) -> ActionClass {
        match self {
            WebAction::ApproveJoin(ApproveJoinParams {
                role: JoinRole::Admin,
                ..
            }) => ActionClass::Confirm,
            _ => self.kind().class(),
        }
    }

    /// Shape and size checks on the parameters. Passing them does not mean
    /// the action is allowed: the server still checks that the item, the
    /// assistant, the team and its own role exist and permit it.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            WebAction::Install(i)
            | WebAction::Update(i)
            | WebAction::RemoveSkill(i)
            | WebAction::Publish(i) => check_item(i.item_kind, &i.name),
            WebAction::SetEnabled(p) => check_item(Kind::Skill, &p.name),
            WebAction::RenameAssistant(p) => {
                check_ref_id(&p.assistant_id, "assistant_id")?;
                check_assistant_name(&p.name)
            }
            WebAction::EditAssistantJob(p) => {
                check_ref_id(&p.assistant_id, "assistant_id")?;
                check_assistant_job(&p.job)
            }
            WebAction::DeleteAssistant(p) => check_ref_id(&p.assistant_id, "assistant_id"),
            WebAction::ApproveJoin(p) => {
                check_team_id(&p.team_id)?;
                check_ref_id(&p.request_id, "request_id")
            }
            WebAction::DeclineJoin(p) => {
                check_team_id(&p.team_id)?;
                check_ref_id(&p.request_id, "request_id")
            }
            WebAction::Invite(p) => {
                check_team_id(&p.team_id)?;
                if !(MIN_INVITE_HOURS..=MAX_INVITE_HOURS).contains(&p.expires_in_hours) {
                    return Err(format!(
                        "an invite lasts {MIN_INVITE_HOURS} to {MAX_INVITE_HOURS} hours"
                    ));
                }
                Ok(())
            }
            WebAction::EditListing(p) => {
                check_team_id(&p.team_id)?;
                if p.name.len() > MAX_LISTING_NAME_BYTES
                    || p.description.len() > MAX_LISTING_DESCRIPTION_BYTES
                {
                    return Err("the listing name or description is too long".into());
                }
                if p.listed && p.name.trim().is_empty() {
                    return Err("give the listing a name".into());
                }
                Ok(())
            }
            WebAction::LeaveTeam(p) => check_team_id(&p.team_id),
            WebAction::RemoveMember(p) | WebAction::Transfer(p) => {
                check_team_id(&p.team_id)?;
                if !valid_public_key(&p.member_key) {
                    return Err("member_key must be an install key".into());
                }
                Ok(())
            }
            WebAction::Unpublish(p) => {
                check_item(p.item_kind, &p.name)?;
                match &p.version {
                    Some(v) if semver::Version::parse(v).is_err() => {
                        Err(format!("'{v}' is not a version"))
                    }
                    _ => Ok(()),
                }
            }
        }
    }
}

fn check_item(kind: Kind, name: &str) -> Result<(), String> {
    let ok = match kind {
        Kind::Skill => valid_skill_name(name),
        // Presets and memory items never have fork names.
        Kind::Assistant | Kind::Memory => valid_name(name),
    };
    if ok {
        Ok(())
    } else {
        Err(format!("'{name}' is not a valid {} name", kind.as_str()))
    }
}

fn check_ref_id(id: &str, what: &str) -> Result<(), String> {
    if valid_ref_id(id) {
        Ok(())
    } else {
        Err(format!("{what} is malformed"))
    }
}

fn check_team_id(id: &str) -> Result<(), String> {
    if valid_team_id(id) {
        Ok(())
    } else {
        Err("team_id is malformed".into())
    }
}

fn check_assistant_name(name: &str) -> Result<(), String> {
    let t = name.trim();
    if t.is_empty()
        || t != name
        || t.chars().count() > MAX_ASSISTANT_NAME_CHARS
        || !t
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '\'')
    {
        return Err(format!(
            "the assistant name may use letters, digits, spaces, - and ', 1 to {MAX_ASSISTANT_NAME_CHARS} characters"
        ));
    }
    Ok(())
}

fn check_assistant_job(job: &str) -> Result<(), String> {
    if job.trim().is_empty() {
        return Err("the job must not be empty".into());
    }
    if job.chars().count() > MAX_ASSISTANT_JOB_CHARS {
        return Err(format!(
            "the job must be at most {MAX_ASSISTANT_JOB_CHARS} characters"
        ));
    }
    if job
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err("the job must not contain control characters".into());
    }
    Ok(())
}

/// A team id: 32 lowercase hex chars.
pub fn valid_team_id(id: &str) -> bool {
    valid_hex(id, 32)
}

/// `n` lowercase hex chars.
pub fn valid_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// `[A-Za-z0-9_-]{1,64}`: assistant ids, join-request and invite ids.
pub fn valid_ref_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// An install key as text: standard padded base64 of 32 bytes (44 chars,
/// ending in one `=`).
pub fn valid_public_key(key: &str) -> bool {
    let b = key.as_bytes();
    b.len() == 44
        && b[43] == b'='
        && b[..43]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'+' || *c == b'/')
}

/// Algorithm of a browser key. `es256` (ECDSA P-256 + SHA-256) works in
/// every browser, WebKit included, and is the baseline a page must fall back
/// to; `ed25519` is used where `crypto.subtle.generateKey("Ed25519")`
/// succeeds. The server takes the algorithm from the key it approved, never
/// from an action frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserKeyAlg {
    Es256,
    Ed25519,
}

impl BrowserKeyAlg {
    pub fn as_str(self) -> &'static str {
        match self {
            BrowserKeyAlg::Es256 => "es256",
            BrowserKeyAlg::Ed25519 => "ed25519",
        }
    }
}

/// The public half of the browser's non-extractable WebCrypto signing key,
/// sent with `POST /web/login` and approved in PeckBoard with the code.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserKey {
    pub alg: BrowserKeyAlg,
    /// base64url without padding of `exportKey("raw", publicKey)`: the
    /// 65-byte uncompressed point (`0x04 || x || y`) for `es256`, the 32
    /// bytes for `ed25519`.
    pub public_key: String,
}

impl BrowserKey {
    pub fn validate(&self) -> Result<(), String> {
        let ok = match self.alg {
            // 65 bytes -> 87 chars; 0x04 first -> 'B'.
            BrowserKeyAlg::Es256 => {
                b64url_len(&self.public_key, 87) && self.public_key.starts_with('B')
            }
            BrowserKeyAlg::Ed25519 => b64url_len(&self.public_key, 43),
        };
        if ok {
            Ok(())
        } else {
            Err("the browser key is malformed".into())
        }
    }

    /// What both the sign-in page and PeckBoard show next to the code, so
    /// the user can see the key PeckBoard approves is the one their browser
    /// made: the first 16 hex chars of
    /// `sha256("peckboard-browser-key-v1\n" + alg + "\n" + public_key)`,
    /// in groups of four (`abcd ef01 2345 6789`).
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(
            format!(
                "peckboard-browser-key-v1\n{}\n{}",
                self.alg.as_str(),
                self.public_key
            )
            .as_bytes(),
        );
        let h = hex::encode(digest);
        format!("{} {} {} {}", &h[0..4], &h[4..8], &h[8..12], &h[12..16])
    }
}

fn b64url_len(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// What the browser signs. Sent as JSON text in
/// [`SignedAction::payload`]; the signature covers those exact bytes, so
/// nobody has to re-create a canonical form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionPayload {
    /// Payload version, `1`.
    pub v: u32,
    /// The target server's `key_id` (16 hex, as `POST /api/register` and
    /// the sign-in approval return it). A payload for another server is
    /// refused, so the hub can't redirect an action.
    pub server: String,
    /// The hub host the page runs on (lowercase). Must equal the host the
    /// browser key was approved on.
    pub host: String,
    /// Unix seconds by the page's clock, corrected by the hub's `Date`
    /// header. Within [`ACTION_MAX_SKEW_SECS`] of the server's clock.
    pub ts: i64,
    /// 32 lowercase hex chars from `crypto.getRandomValues`. Never accepted
    /// twice for one approval.
    pub nonce: String,
    pub action: WebAction,
}

/// Why a payload was refused (before the nonce cache and the window).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadError {
    /// Not a well-formed payload (or too large, or bad parameters).
    Malformed(String),
    /// Signed for another server.
    WrongServer,
    /// Signed on another hub host than the key was approved on.
    WrongHost,
    /// The time is too far from the server's clock.
    Stale,
}

impl ActionPayload {
    /// The server's checks on an opened payload: the fields it can judge
    /// without state. The caller then checks the nonce cache and the window.
    pub fn check(
        &self,
        own_key_id: &str,
        approved_host: &str,
        now: i64,
    ) -> Result<(), PayloadError> {
        if self.v != 1 || !valid_hex(&self.nonce, 32) {
            return Err(PayloadError::Malformed("bad version or nonce".into()));
        }
        self.action.validate().map_err(PayloadError::Malformed)?;
        if self.server != own_key_id {
            return Err(PayloadError::WrongServer);
        }
        if !self.host.eq_ignore_ascii_case(approved_host)
            || self.host != self.host.to_ascii_lowercase()
        {
            return Err(PayloadError::WrongHost);
        }
        if (now - self.ts).abs() > ACTION_MAX_SKEW_SECS {
            return Err(PayloadError::Stale);
        }
        Ok(())
    }
}

/// A browser-signed action, exactly as the page sent it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedAction {
    /// The [`ActionPayload`] as JSON text: the signed bytes (UTF-8).
    pub payload: String,
    /// base64url without padding of the 64-byte signature: `r || s` as
    /// WebCrypto's ECDSA returns it (IEEE P1363, not DER) for `es256`, the
    /// plain signature for `ed25519`.
    pub signature: String,
}

impl SignedAction {
    /// The bytes the signature covers.
    pub fn signed_bytes(&self) -> &[u8] {
        self.payload.as_bytes()
    }

    /// Parse the payload strictly. Call it only **after** the signature
    /// over [`SignedAction::signed_bytes`] verified with the approved key.
    pub fn open(&self) -> Result<ActionPayload, PayloadError> {
        if self.payload.len() > MAX_ACTION_PAYLOAD_BYTES {
            return Err(PayloadError::Malformed("payload too large".into()));
        }
        serde_json::from_str(&self.payload).map_err(|e| PayloadError::Malformed(e.to_string()))
    }

    pub fn validate_shape(&self) -> Result<(), String> {
        if self.payload.len() > MAX_ACTION_PAYLOAD_BYTES {
            return Err("payload too large".into());
        }
        if !b64url_len(&self.signature, 86) {
            return Err("signature is malformed".into());
        }
        Ok(())
    }
}

/// An action as the hub hands it to the server (frame `action` on
/// `/api/live`). The hub adds `id`, `approval_id`, `site` and `browser`
/// from the web session; it cannot change the signed part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionRequest {
    /// 24 lowercase hex chars, made by the hub. Results quote it.
    pub id: String,
    /// The sign-in approval whose browser key must have signed this
    /// (returned by `POST /api/web/login/<code>/approve`). The server looks
    /// the key up by this id in its own records; an unknown or revoked one
    /// is refused.
    pub approval_id: String,
    /// The hub host the action came from (display; the signed `host` is
    /// what counts).
    pub site: String,
    /// Browser label, e.g. `Firefox on Linux` (display only).
    pub browser: String,
    pub signed: SignedAction,
}

impl ActionRequest {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_hex(&self.id, 24) {
            return Err("action id is malformed".into());
        }
        if !valid_hex(&self.approval_id, 24) {
            return Err("approval_id is malformed".into());
        }
        if self.site.is_empty() || self.site.len() > 253 || self.browser.len() > 64 {
            return Err("site or browser is malformed".into());
        }
        self.signed.validate_shape()
    }
}

/// Where an action stands, as the server reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    /// Held for the user to confirm inside PeckBoard. A final result
    /// follows with the same id.
    WaitingConfirm,
    /// Done.
    Done,
    /// The user declined it inside PeckBoard.
    Declined,
    /// The server would not run it (not allowed, malformed, expired, …).
    Refused,
    /// It was tried and failed.
    Failed,
}

impl ActionStatus {
    /// No further result follows.
    pub fn is_final(self) -> bool {
        !matches!(self, ActionStatus::WaitingConfirm)
    }
}

/// The server's answer to an [`ActionRequest`] (frame `action_result`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionResult {
    pub id: String,
    pub status: ActionStatus,
    /// Short machine code for `refused` / `failed`: `not_allowed`,
    /// `invalid`, `expired`, `not_found`, `conflict`, `limit`, `internal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// One plain-text line for the person, at most
    /// [`MAX_RESULT_MESSAGE_CHARS`] chars. The hub escapes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ActionResult {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_hex(&self.id, 24) {
            return Err("action id is malformed".into());
        }
        if let Some(c) = &self.code
            && (c.is_empty()
                || c.len() > 32
                || !c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        {
            return Err("result code is malformed".into());
        }
        if let Some(m) = &self.message
            && (m.chars().count() > MAX_RESULT_MESSAGE_CHARS || m.chars().any(char::is_control))
        {
            return Err("result message is too long or not one line".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEAM: &str = "0123456789abcdef0123456789abcdef";
    const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn every_action() -> Vec<WebAction> {
        let item = |k| ItemRef {
            item_kind: k,
            name: "pr-review".into(),
        };
        let member = MemberRef {
            team_id: TEAM.into(),
            member_key: KEY.into(),
        };
        vec![
            WebAction::Install(item(Kind::Skill)),
            WebAction::Update(item(Kind::Assistant)),
            WebAction::SetEnabled(SetEnabledParams {
                name: "pr-review@alice".into(),
                enabled: false,
            }),
            WebAction::RenameAssistant(RenameAssistantParams {
                assistant_id: "a1".into(),
                name: "Pam".into(),
            }),
            WebAction::EditAssistantJob(EditAssistantJobParams {
                assistant_id: "a1".into(),
                job: "Keep the board tidy.\nBe brief.".into(),
            }),
            WebAction::ApproveJoin(ApproveJoinParams {
                team_id: TEAM.into(),
                request_id: "r_1".into(),
                role: JoinRole::Member,
            }),
            WebAction::DeclineJoin(JoinRequestRef {
                team_id: TEAM.into(),
                request_id: "r_1".into(),
            }),
            WebAction::Invite(InviteParams {
                team_id: TEAM.into(),
                expires_in_hours: 24,
            }),
            WebAction::EditListing(EditListingParams {
                team_id: TEAM.into(),
                listed: true,
                name: "Anvil Makers".into(),
                description: String::new(),
            }),
            WebAction::RemoveSkill(item(Kind::Skill)),
            WebAction::DeleteAssistant(AssistantRef {
                assistant_id: "a1".into(),
            }),
            WebAction::RemoveMember(member.clone()),
            WebAction::LeaveTeam(TeamRef {
                team_id: TEAM.into(),
            }),
            WebAction::Publish(item(Kind::Skill)),
            WebAction::Unpublish(UnpublishParams {
                item_kind: Kind::Skill,
                name: "pr-review".into(),
                version: Some("1.2.0".into()),
            }),
            WebAction::Transfer(member),
        ]
    }

    #[test]
    fn every_kind_roundtrips_validates_and_has_its_fixed_class() {
        let all = every_action();
        assert_eq!(all.len(), ActionKind::ALL.len());
        for a in &all {
            a.validate().unwrap_or_else(|e| panic!("{a:?}: {e}"));
            let json = serde_json::to_value(a).unwrap();
            assert_eq!(json["kind"], a.kind().as_str());
            assert_eq!(serde_json::from_value::<WebAction>(json).unwrap(), *a);
            assert_eq!(ActionKind::parse(a.kind().as_str()), Some(a.kind()));
        }
        // The one table names every kind exactly once.
        for k in ActionKind::ALL {
            assert_eq!(CLASSIFICATION.iter().filter(|(c, _)| *c == k).count(), 1);
        }
        let direct: Vec<&str> = ActionKind::ALL
            .into_iter()
            .filter(|k| k.class() == ActionClass::Direct)
            .map(ActionKind::as_str)
            .collect();
        assert_eq!(
            direct,
            [
                "rename_assistant",
                "approve_join",
                "decline_join",
                "invite",
                "edit_listing"
            ]
        );
    }

    #[test]
    fn approving_a_join_as_admin_is_always_confirmed() {
        let approve = |role| {
            WebAction::ApproveJoin(ApproveJoinParams {
                team_id: TEAM.into(),
                request_id: "r1".into(),
                role,
            })
        };
        assert_eq!(approve(JoinRole::Member).class(), ActionClass::Direct);
        assert_eq!(approve(JoinRole::Admin).class(), ActionClass::Confirm);
        // Every other action keeps its kind's row.
        for a in every_action() {
            if !matches!(a, WebAction::ApproveJoin(_)) {
                assert_eq!(a.class(), a.kind().class(), "{a:?}");
            }
        }
    }
    #[test]
    fn the_wire_shape_is_strict() {
        let ok = r#"{"kind":"install","params":{"item_kind":"assistant","name":"coder"}}"#;
        assert!(serde_json::from_str::<WebAction>(ok).is_ok());
        for bad in [
            // A version would let the hub pick what gets installed.
            r#"{"kind":"install","params":{"item_kind":"skill","name":"x","version":"9.9.9"}}"#,
            r#"{"kind":"install","params":{"item_kind":"skill","name":"x"},"class":"direct"}"#,
            r#"{"kind":"format_disk","params":{}}"#,
            r#"{"kind":"approve_join","params":{"team_id":"0123456789abcdef0123456789abcdef","request_id":"r","role":"owner"}}"#,
        ] {
            assert!(serde_json::from_str::<WebAction>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn params_are_bounded() {
        let bad = |a: WebAction| a.validate().is_err();
        let item = |k, n: &str| ItemRef {
            item_kind: k,
            name: n.into(),
        };
        assert!(bad(WebAction::Install(item(Kind::Skill, "Bad Name"))));
        assert!(bad(WebAction::Install(item(Kind::Assistant, "x@alice"))));
        assert!(bad(WebAction::RenameAssistant(RenameAssistantParams {
            assistant_id: "a1".into(),
            name: "<b>".into(),
        })));
        assert!(bad(WebAction::RenameAssistant(RenameAssistantParams {
            assistant_id: "../etc".into(),
            name: "Pam".into(),
        })));
        assert!(bad(WebAction::EditAssistantJob(EditAssistantJobParams {
            assistant_id: "a1".into(),
            job: "x".repeat(MAX_ASSISTANT_JOB_CHARS + 1),
        })));
        assert!(bad(WebAction::EditAssistantJob(EditAssistantJobParams {
            assistant_id: "a1".into(),
            job: "a\u{0}b".into(),
        })));
        assert!(bad(WebAction::Invite(InviteParams {
            team_id: TEAM.into(),
            expires_in_hours: MAX_INVITE_HOURS + 1,
        })));
        assert!(bad(WebAction::LeaveTeam(TeamRef {
            team_id: TEAM.to_uppercase(),
        })));
        assert!(bad(WebAction::RemoveMember(MemberRef {
            team_id: TEAM.into(),
            member_key: "short".into(),
        })));
        assert!(bad(WebAction::EditListing(EditListingParams {
            team_id: TEAM.into(),
            listed: true,
            name: " ".into(),
            description: String::new(),
        })));
        assert!(bad(WebAction::Unpublish(UnpublishParams {
            item_kind: Kind::Skill,
            name: "x".into(),
            version: Some("latest".into()),
        })));
    }

    fn payload(action: WebAction) -> ActionPayload {
        ActionPayload {
            v: 1,
            server: "0123456789abcdef".into(),
            host: "skills.peckboard.com".into(),
            ts: 1_700_000_000,
            nonce: "00112233445566778899aabbccddeeff".into(),
            action,
        }
    }

    #[test]
    fn signed_payloads_bind_server_host_time_and_action() {
        let p = payload(every_action().remove(3));
        let signed = SignedAction {
            payload: serde_json::to_string(&p).unwrap(),
            signature: "A".repeat(86),
        };
        signed.validate_shape().unwrap();
        let opened = signed.open().unwrap();
        assert_eq!(opened, p);
        let now = p.ts + ACTION_MAX_SKEW_SECS;
        assert_eq!(
            opened.check("0123456789abcdef", "skills.peckboard.com", now),
            Ok(())
        );
        assert_eq!(
            opened.check("fedcba9876543210", "skills.peckboard.com", now),
            Err(PayloadError::WrongServer)
        );
        assert_eq!(
            opened.check("0123456789abcdef", "team.peckboard.com", now),
            Err(PayloadError::WrongHost)
        );
        assert_eq!(
            opened.check("0123456789abcdef", "skills.peckboard.com", now + 1),
            Err(PayloadError::Stale)
        );
        // The signed bytes are the payload text itself: any edit by the
        // relay changes them (and so breaks the signature).
        assert_eq!(signed.signed_bytes(), signed.payload.as_bytes());
        // Unknown fields (a hub-added "class") and bad params are refused.
        let mut v = serde_json::to_value(&p).unwrap();
        v["class"] = "direct".into();
        assert!(
            SignedAction {
                payload: v.to_string(),
                ..signed.clone()
            }
            .open()
            .is_err()
        );
        let bad = payload(WebAction::LeaveTeam(TeamRef {
            team_id: "x".into(),
        }));
        assert!(matches!(
            bad.check("0123456789abcdef", "skills.peckboard.com", bad.ts),
            Err(PayloadError::Malformed(_))
        ));
        assert!(
            SignedAction {
                signature: "A".repeat(85),
                ..signed.clone()
            }
            .validate_shape()
            .is_err()
        );
        assert!(
            SignedAction {
                payload: " ".repeat(MAX_ACTION_PAYLOAD_BYTES + 1),
                ..signed
            }
            .open()
            .is_err()
        );
    }

    #[test]
    fn browser_keys_and_the_trusted_window() {
        let es = BrowserKey {
            alg: BrowserKeyAlg::Es256,
            public_key: format!("B{}", "A".repeat(86)),
        };
        es.validate().unwrap();
        let ed = BrowserKey {
            alg: BrowserKeyAlg::Ed25519,
            public_key: "A".repeat(43),
        };
        ed.validate().unwrap();
        assert!(
            BrowserKey {
                alg: BrowserKeyAlg::Ed25519,
                public_key: es.public_key.clone(),
            }
            .validate()
            .is_err()
        );
        assert!(
            BrowserKey {
                alg: BrowserKeyAlg::Es256,
                public_key: format!("C{}", "A".repeat(86)),
            }
            .validate()
            .is_err()
        );
        let fp = es.fingerprint();
        assert_eq!(fp.len(), 19);
        assert_eq!(fp.split(' ').count(), 4);
        assert_ne!(fp, ed.fingerprint());
        let json = serde_json::to_string(&es).unwrap();
        assert!(json.contains(r#""alg":"es256""#));
        assert_eq!(serde_json::from_str::<BrowserKey>(&json).unwrap(), es);

        let h = 3600;
        // Sliding 8 h from the approval or the last use ...
        assert_eq!(trusted_until(0, 0), 8 * h);
        assert_eq!(trusted_until(0, 2 * h), 10 * h);
        // ... never past 12 h after the approval.
        assert_eq!(trusted_until(0, 7 * h), 12 * h);
        assert_eq!(trusted_until(0, 20 * h), 12 * h);
    }

    #[test]
    fn requests_and_results_roundtrip() {
        let req = ActionRequest {
            id: "0123456789abcdef01234567".into(),
            approval_id: "abcdef0123456789abcdef01".into(),
            site: "skills.peckboard.com".into(),
            browser: "Firefox on Linux".into(),
            signed: SignedAction {
                payload: serde_json::to_string(&payload(every_action().remove(0))).unwrap(),
                signature: "A".repeat(86),
            },
        };
        req.validate().unwrap();
        let back: ActionRequest =
            serde_json::from_str(&serde_json::to_string(&req).unwrap()).unwrap();
        assert_eq!(back, req);
        assert!(
            ActionRequest {
                approval_id: "nope".into(),
                ..req.clone()
            }
            .validate()
            .is_err()
        );

        let res = ActionResult {
            id: req.id.clone(),
            status: ActionStatus::WaitingConfirm,
            code: None,
            message: Some("Confirm it in your PeckBoard.".into()),
        };
        res.validate().unwrap();
        let json = serde_json::to_string(&res).unwrap();
        assert!(!json.contains("code"));
        assert_eq!(serde_json::from_str::<ActionResult>(&json).unwrap(), res);
        assert!(!res.status.is_final() && ActionStatus::Done.is_final());
        assert!(
            ActionResult {
                message: Some("two\nlines".into()),
                ..res.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            ActionResult {
                code: Some("Not Allowed".into()),
                ..res
            }
            .validate()
            .is_err()
        );
    }
}

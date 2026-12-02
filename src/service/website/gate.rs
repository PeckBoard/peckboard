//! The enforcement point for website actions (API.md, "The Server Is the
//! Enforcement Point"). Every action is verified against **this server's**
//! record of the sign-in (its browser key, host and window), classified from
//! the shared `actions::CLASSIFICATION` table only, audited and announced.
//!
//! Two proof tokens guard what runs: a direct action needs a
//! [`TrustedWebSession`], a held one an [`AdminConfirmation`].

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use peckboard_skill_format::actions::{
    ActionClass, ActionKind, ActionRequest, ActionResult, ActionStatus, BrowserKey, BrowserKeyAlg,
    PayloadError, WebAction, trusted_until, valid_hex,
};
use peckboard_skill_format::live::ServerToHub;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::exec::{self, Outcome};
use super::settings::{self, WebsiteSettings};
use super::{ACTION_EVENT, approvals, runtime};
use crate::db::crud::{WebsiteActionRow, WebsiteApproval};
use crate::service::push::PushMessage;
use crate::service::skills::hub;
use crate::state::AppState;

/// A held action nobody answered is refused after this long.
pub const HELD_FOR_SECS: i64 = 7 * 24 * 60 * 60;
/// Longest result message the protocol takes.
const MAX_MESSAGE_CHARS: usize = 300;

/// Proof token: bearer has checked that the sign-in's trusted window is
/// open, that "Let the websites make changes directly" is on and that this
/// kind may run directly. Only [`handle`] makes one; [`exec::direct`]
/// requires it.
pub struct TrustedWebSession {
    admin_id: String,
    kind: ActionKind,
}

impl TrustedWebSession {
    fn check(
        approval: &WebsiteApproval,
        settings: &WebsiteSettings,
        action: &WebAction,
        now: i64,
    ) -> Option<Self> {
        // The concrete action's class: approving a join as admin is
        // confirmed even though the kind's row says direct.
        let kind = action.kind();
        let open = window_open(approval, now)
            && settings.direct
            && action.class() == ActionClass::Direct
            && settings.allowed.contains(&kind);
        open.then(|| Self {
            admin_id: approval.approved_by.clone(),
            kind,
        })
    }

    pub(super) fn admin_id(&self) -> &str {
        &self.admin_id
    }

    pub(super) fn kind(&self) -> ActionKind {
        self.kind
    }
}

/// Proof token: an admin confirmed this held action inside PeckBoard, and
/// this caller alone claimed it. Only [`confirm`] makes one.
pub struct AdminConfirmation {
    admin_id: String,
}

impl AdminConfirmation {
    async fn claim(state: &AppState, row_id: &str, admin_id: &str) -> Result<Self, GateError> {
        if !state.db.claim_website_action(row_id, admin_id).await? {
            return Err(GateError::new(409, "That request was already answered."));
        }
        Ok(Self {
            admin_id: admin_id.to_string(),
        })
    }

    pub(super) fn admin_id(&self) -> &str {
        &self.admin_id
    }
}

/// A confirm or decline that could not be done.
#[derive(Debug)]
pub struct GateError {
    pub status: u16,
    pub message: String,
}

impl GateError {
    fn new(status: u16, message: &str) -> Self {
        Self {
            status,
            message: message.to_string(),
        }
    }
}

impl From<anyhow::Error> for GateError {
    fn from(e: anyhow::Error) -> Self {
        tracing::warn!("website action: {e:#}");
        Self::new(500, "Something went wrong on this server. Check its log.")
    }
}

fn window_open(a: &WebsiteApproval, now: i64) -> bool {
    a.revoked_at.is_none() && now < a.expires_at && now < trusted_until(a.approved_at, a.last_used)
}

/// Check the browser's signature over the exact payload bytes. The
/// algorithm comes from the approved key, never from the action.
pub fn verify_signature(key: &BrowserKey, message: &[u8], signature: &str) -> bool {
    let (Ok(public), Ok(sig)) = (
        URL_SAFE_NO_PAD.decode(&key.public_key),
        URL_SAFE_NO_PAD.decode(signature),
    ) else {
        return false;
    };
    match key.alg {
        BrowserKeyAlg::Es256 => {
            use p256::ecdsa::signature::Verifier;
            let (Ok(vk), Ok(sig)) = (
                p256::ecdsa::VerifyingKey::from_sec1_bytes(&public),
                p256::ecdsa::Signature::from_slice(&sig),
            ) else {
                return false;
            };
            vk.verify(message, &sig).is_ok()
        }
        BrowserKeyAlg::Ed25519 => {
            let (Ok(public), Ok(sig)) = (
                <[u8; 32]>::try_from(public.as_slice()),
                <[u8; 64]>::try_from(sig.as_slice()),
            ) else {
                return false;
            };
            let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(&public) else {
                return false;
            };
            !vk.is_weak()
                && vk
                    .verify_strict(message, &ed25519_dalek::Signature::from_bytes(&sig))
                    .is_ok()
        }
    }
}

/// This server's `key_id`: the first 16 hex of `sha256(public key)`.
async fn own_key_id(state: &AppState) -> anyhow::Result<String> {
    let identity = hub::identity(&state.db, &state.config.data_dir)
        .await
        .map_err(|e| anyhow::anyhow!("identity key: {e}"))?;
    Ok(hex::encode(Sha256::digest(identity.public_key()))[..16].to_string())
}

fn one_line(message: &str) -> String {
    message
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_MESSAGE_CHARS)
        .collect()
}

fn result(id: &str, status: ActionStatus, code: Option<&str>, message: &str) -> ActionResult {
    ActionResult {
        id: id.to_string(),
        status,
        code: code.map(str::to_string),
        message: Some(one_line(message)).filter(|m| !m.is_empty()),
    }
}

fn status_text(status: ActionStatus) -> &'static str {
    match status {
        ActionStatus::WaitingConfirm => "waiting_confirm",
        ActionStatus::Done => "done",
        ActionStatus::Declined => "declined",
        ActionStatus::Refused => "refused",
        ActionStatus::Failed => "failed",
    }
}

fn parse_status(status: &str) -> Option<ActionStatus> {
    Some(match status {
        "waiting_confirm" => ActionStatus::WaitingConfirm,
        "done" => ActionStatus::Done,
        "declined" => ActionStatus::Declined,
        "refused" => ActionStatus::Refused,
        "failed" => ActionStatus::Failed,
        _ => return None,
    })
}

/// The result of an audit row, as sent to the hub.
pub fn row_result(row: &WebsiteActionRow) -> Option<ActionResult> {
    let status = parse_status(&row.status)?;
    Some(result(
        &row.action_id,
        status,
        row.code.as_deref(),
        row.message.as_deref().unwrap_or_default(),
    ))
}

struct Draft {
    row: WebsiteActionRow,
}

impl Draft {
    fn new(req: &ActionRequest, now: i64) -> Self {
        Self {
            row: WebsiteActionRow {
                id: uuid::Uuid::new_v4().to_string(),
                action_id: req.id.clone(),
                approval_id: req.approval_id.chars().take(64).collect(),
                site: req.site.chars().take(253).collect(),
                browser: req.browser.chars().take(64).collect(),
                kind: String::new(),
                params: String::new(),
                nonce: None,
                signature: "unchecked".into(),
                status: "refused".into(),
                code: None,
                message: None,
                created_at: now,
                decided_at: Some(now),
                decided_by: None,
            },
        }
    }

    /// Label the row from **this server's** record of the sign-in. The
    /// site and browser the hub put on the frame are only what it claims;
    /// the approval is what an admin approved, and what "End this session"
    /// and the activity list match on.
    fn use_labels(&mut self, approval: &WebsiteApproval) {
        self.row.site = approval.host.chars().take(253).collect();
        self.row.browser = approval.browser.chars().take(64).collect();
    }

    /// Audit a refusal, announce it and answer the hub. A frame whose
    /// signature did not verify is something a hub can send on its own, so
    /// those are audited and announced only within [`UNVERIFIED_PER_MINUTE`]:
    /// a hostile hub cannot grow the audit log or flood the admins' tabs.
    async fn refuse(mut self, state: &AppState, code: &str, message: &str) -> ActionResult {
        self.row.status = "refused".into();
        self.row.code = Some(code.into());
        self.row.message = Some(one_line(message));
        self.row.nonce = None;
        if self.row.signature == "ok" || unverified_allowed(chrono::Utc::now().timestamp()) {
            if let Err(e) = state.db.insert_website_action(self.row.clone()).await {
                tracing::warn!("website action: audit failed: {e:#}");
            }
            announce(state, &self.row, None).await;
        } else {
            tracing::debug!("website action: unverified refusal not audited (rate limit)");
        }
        result(
            &self.row.action_id,
            ActionStatus::Refused,
            Some(code),
            message,
        )
    }
}

/// Most unverified refusals audited per minute (per process).
const UNVERIFIED_PER_MINUTE: u32 = 30;

/// Whether one more unverified refusal fits in this minute's budget.
fn unverified_allowed(now: i64) -> bool {
    static WINDOW: std::sync::Mutex<(i64, u32)> = std::sync::Mutex::new((0, 0));
    let mut w = WINDOW.lock().unwrap_or_else(|e| e.into_inner());
    let minute = now.div_euclid(60);
    if w.0 != minute {
        *w = (minute, 0);
    }
    if w.1 >= UNVERIFIED_PER_MINUTE {
        return false;
    }
    w.1 += 1;
    true
}

/// Boot: an action row still `running` was cut off by a crash or restart
/// (a row is `running` only while a process holds it). Mark it failed so
/// nobody waits on it forever; the hub hears of it when it connects.
pub async fn reconcile_interrupted(state: &AppState) {
    let now = chrono::Utc::now().timestamp();
    match state
        .db
        .fail_running_website_actions("interrupted", "interrupted (server restarted)", now)
        .await
    {
        Ok(rows) if rows.is_empty() => {}
        Ok(rows) => tracing::warn!(
            "website action: {} action(s) were interrupted by a restart and marked failed",
            rows.len()
        ),
        Err(e) => tracing::warn!("website action: reconciling interrupted actions: {e:#}"),
    }
}

/// Refuse the held actions nobody answered within [`HELD_FOR_SECS`], tell
/// the admins' tabs and the hub. Cheap when nothing is stale.
pub async fn expire_stale(state: &AppState) {
    let now = chrono::Utc::now().timestamp();
    match state
        .db
        .expire_held_website_actions(
            now - HELD_FOR_SECS,
            "expired",
            "Nobody confirmed it in time.",
            now,
        )
        .await
    {
        Ok(rows) if rows.is_empty() => {}
        Ok(rows) => {
            for row in &rows {
                announce(state, row, None).await;
            }
            send_results(&state.config.data_dir, &rows);
            runtime(&state.config.data_dir).mark_dirty();
        }
        Err(e) => tracing::warn!("website action: expiring held actions: {e:#}"),
    }
}

/// Tell the hub the outcome of rows decided outside a hub frame (a session
/// ended, a held action expired), so the website stops showing them as
/// waiting.
pub fn send_results(data_dir: &std::path::Path, rows: &[WebsiteActionRow]) {
    let rt = runtime(data_dir);
    for result in rows.iter().filter_map(row_result) {
        rt.send(ServerToHub::ActionResult { result });
    }
}

/// Handle one action from the hub. `None` only when the frame is too broken
/// to answer (no usable id).
pub async fn handle(state: &Arc<AppState>, req: ActionRequest) -> Option<ActionResult> {
    if !valid_hex(&req.id, 24) {
        tracing::warn!("website action: frame without a usable id dropped");
        return None;
    }
    let now = chrono::Utc::now().timestamp();
    let mut draft = Draft::new(&req, now);
    if let Err(e) = req.validate() {
        return Some(draft.refuse(state, "invalid", &e).await);
    }
    // 1. Our own approval record.
    let approval = match state.db.website_approval(&req.approval_id).await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!("website action: approvals: {e:#}");
            return Some(
                draft
                    .refuse(state, "internal", "This PeckBoard had an error.")
                    .await,
            );
        }
    };
    let signed_out = "This sign-in is not approved on this PeckBoard. Sign in again.";
    let Some(approval) = approval.filter(|a| a.revoked_at.is_none() && now < a.expires_at) else {
        return Some(draft.refuse(state, "not_allowed", signed_out).await);
    };
    draft.use_labels(&approval);
    if !matches!(
        approvals::still_admin(&state.db, &approval).await,
        Ok(Some(_))
    ) {
        return Some(draft.refuse(state, "not_allowed", signed_out).await);
    }
    let Some(key) = approvals::stored_key(&approval) else {
        return Some(draft.refuse(state, "not_allowed", signed_out).await);
    };
    // 2. The signature over the exact bytes.
    if !verify_signature(&key, req.signed.signed_bytes(), &req.signed.signature) {
        draft.row.signature = "bad".into();
        return Some(
            draft
                .refuse(state, "bad_signature", "The signature did not verify.")
                .await,
        );
    }
    draft.row.signature = "ok".into();
    // 3. Only now the payload.
    let payload = match req.signed.open() {
        Ok(p) => p,
        Err(_) => {
            return Some(
                draft
                    .refuse(state, "invalid", "The action was not understood.")
                    .await,
            );
        }
    };
    draft.row.kind = payload.action.kind().as_str().into();
    draft.row.params = serde_json::to_string(&payload.action).unwrap_or_default();
    let key_id = match own_key_id(state).await {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!("website action: {e:#}");
            return Some(
                draft
                    .refuse(state, "internal", "This PeckBoard had an error.")
                    .await,
            );
        }
    };
    if let Err(e) = payload.check(&key_id, &approval.host, now) {
        let (code, message) = match e {
            PayloadError::Stale => (
                "expired",
                "The action was too old. Check the clock and try again.",
            ),
            PayloadError::WrongServer => ("invalid", "The action was signed for another server."),
            PayloadError::WrongHost => ("invalid", "The action was signed on another site."),
            PayloadError::Malformed(_) => ("invalid", "The action was not understood."),
        };
        return Some(draft.refuse(state, code, message).await);
    }
    // 4–7. Replay, class (ours), window and settings.
    let action = payload.action;
    let settings = match settings::load(&state.db).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("website action: settings: {e:#}");
            return Some(
                draft
                    .refuse(state, "internal", "This PeckBoard had an error.")
                    .await,
            );
        }
    };
    let mut trusted = TrustedWebSession::check(&approval, &settings, &action, now);
    if trusted.is_some() && exec::needs_confirmation(state, &action).await {
        trusted = None;
    }
    let mut row = draft.row;
    row.nonce = Some(payload.nonce.clone());
    if trusted.is_some() {
        row.status = "running".into();
        row.decided_at = None;
    } else {
        row.status = "waiting_confirm".into();
        row.decided_at = None;
        row.message = Some(one_line(&exec::summary(state, &action).await));
    }
    match state.db.insert_website_action(row.clone()).await {
        Ok(true) => {}
        Ok(false) => {
            let mut replay = Draft::new(&req, now);
            replay.row.signature = "ok".into();
            replay.row.site.clone_from(&row.site);
            replay.row.browser.clone_from(&row.browser);
            replay.row.kind = row.kind;
            return Some(
                replay
                    .refuse(state, "replayed", "That action was already sent once.")
                    .await,
            );
        }
        Err(e) => {
            tracing::warn!("website action: audit failed: {e:#}");
            // Without the audit row (and its replay guard) nothing runs.
            return Some(result(
                &req.id,
                ActionStatus::Refused,
                Some("internal"),
                "This PeckBoard had an error.",
            ));
        }
    }
    // A verified, new action inside the window keeps it open. Once the
    // window has closed nothing reopens it.
    if window_open(&approval, now)
        && let Err(e) = state
            .db
            .touch_website_approval(&approval.approval_id, now)
            .await
    {
        tracing::warn!("website action: touch: {e:#}");
    }
    let answer = match trusted {
        Some(token) => {
            let outcome = exec::direct(state, &token, action).await;
            finish(state, &mut row, outcome).await
        }
        None => {
            announce(state, &row, None).await;
            runtime(&state.config.data_dir).mark_dirty();
            result(
                &req.id,
                ActionStatus::WaitingConfirm,
                None,
                "Confirm it in PeckBoard: Settings → Marketplace → Requests.",
            )
        }
    };
    Some(answer)
}

/// Record an outcome and announce it.
async fn finish(state: &AppState, row: &mut WebsiteActionRow, outcome: Outcome) -> ActionResult {
    row.status = status_text(outcome.status).into();
    row.code = outcome.code.map(str::to_string);
    row.message = Some(one_line(&outcome.message));
    let now = chrono::Utc::now().timestamp();
    let mut recorded = state
        .db
        .finish_website_action(
            &row.id,
            &row.status,
            row.code.as_deref(),
            row.message.as_deref(),
            now,
        )
        .await;
    if let Err(e) = &recorded {
        // A row left `running` is never answered again: try once more, with
        // the least that can be written.
        tracing::warn!("website action: recording the outcome failed, retrying: {e:#}");
        let (code, message) = ("internal", "The outcome could not be recorded.");
        recorded = state
            .db
            .finish_website_action(&row.id, "failed", Some(code), Some(message), now)
            .await;
        if recorded.is_ok() {
            row.status = "failed".into();
            row.code = Some(code.into());
            row.message = Some(message.into());
        }
    }
    if let Err(e) = recorded {
        tracing::error!(
            "website action {}: the outcome could not be recorded, the row stays running: {e:#}",
            row.id
        );
    }
    announce(state, row, outcome.undo.clone()).await;
    runtime(&state.config.data_dir).mark_dirty();
    result(
        &row.action_id,
        outcome.status,
        outcome.code,
        &outcome.message,
    )
}

/// The held row `id`, still answerable.
async fn held(state: &AppState, id: &str) -> Result<WebsiteActionRow, GateError> {
    let row = state
        .db
        .website_action(id)
        .await?
        .filter(|r| r.status == "waiting_confirm")
        .ok_or_else(|| GateError::new(404, "That request is no longer waiting."))?;
    let now = chrono::Utc::now().timestamp();
    if now - row.created_at > HELD_FOR_SECS {
        let (code, message) = ("expired", "Nobody confirmed it in time.");
        // Only while still held: an admin may have claimed it meanwhile.
        if state
            .db
            .refuse_held_website_action(&row.id, code, message, now)
            .await?
        {
            let row = WebsiteActionRow {
                status: "refused".into(),
                code: Some(code.into()),
                message: Some(message.into()),
                decided_at: Some(now),
                ..row
            };
            announce(state, &row, None).await;
            send_results(&state.config.data_dir, std::slice::from_ref(&row));
        }
        return Err(GateError::new(404, "That request has expired."));
    }
    Ok(row)
}

/// An admin confirms a held action: run it. `answers`: their choices in
/// its dialog, if it had one.
pub async fn confirm(
    state: &Arc<AppState>,
    id: &str,
    admin_id: &str,
    answers: Option<Value>,
) -> Result<Value, GateError> {
    let mut row = held(state, id).await?;
    // Ending the website session since then revokes what it asked for.
    state
        .db
        .website_approval(&row.approval_id)
        .await?
        .filter(|a| a.revoked_at.is_none())
        .ok_or_else(|| GateError::new(409, "That website session has ended."))?;
    let action: WebAction = serde_json::from_str(&row.params)
        .map_err(|e| anyhow::anyhow!("stored action unreadable: {e}"))?;
    let token = AdminConfirmation::claim(state, &row.id, admin_id).await?;
    let outcome = exec::confirmed(state, &token, action, answers).await;
    let answer = finish(state, &mut row, outcome).await;
    runtime(&state.config.data_dir).send(ServerToHub::ActionResult {
        result: answer.clone(),
    });
    Ok(serde_json::to_value(&answer).unwrap_or(json!({})))
}

/// An admin says no to a held action.
pub async fn decline(state: &Arc<AppState>, id: &str, admin_id: &str) -> Result<(), GateError> {
    let mut row = held(state, id).await?;
    AdminConfirmation::claim(state, &row.id, admin_id).await?;
    let answer = finish(
        state,
        &mut row,
        Outcome {
            status: ActionStatus::Declined,
            code: None,
            message: "Declined in PeckBoard.".into(),
            undo: None,
        },
    )
    .await;
    runtime(&state.config.data_dir).send(ServerToHub::ActionResult { result: answer });
    Ok(())
}

/// A visible notification for every website action, not only the log line.
/// `undo` (a direct rename's old name) rides on the event only.
async fn announce(state: &AppState, row: &WebsiteActionRow, undo: Option<Value>) {
    let mut view = activity_view(row);
    if let Some(undo) = undo {
        view["undo"] = undo;
    }
    super::to_admins(state, ACTION_EVENT, view).await;
    if crate::service::push::delivery_suppressed() {
        return;
    }
    // No phone push for a refusal a hub can cause without a browser's
    // signature, or by replaying one it already relayed: the event above
    // still shows it in every open tab.
    if row.status == "refused" && (row.signature != "ok" || row.code.as_deref() == Some("replayed"))
    {
        return;
    }
    let what = if row.kind.is_empty() {
        "an action".to_string()
    } else {
        row.kind.replace('_', " ")
    };
    let outcome = match row.status.as_str() {
        "waiting_confirm" => "is waiting for you to confirm it",
        "done" => "was done",
        "declined" => "was declined",
        "refused" => "was refused",
        _ => "failed",
    };
    let msg = PushMessage {
        title: "Website action".into(),
        body: format!("{}: {what} {outcome}.", row.site),
        url: if row.status == "waiting_confirm" {
            "/settings/requests".into()
        } else {
            "/settings/website-account".into()
        },
        tag: format!("peckboard-website-action-{}", row.id),
    };
    let state_db = state.db.clone();
    let push = state.push_service.clone();
    tokio::spawn(async move {
        push.send_to_all(
            &state_db,
            &crate::service::push::http_client(),
            &msg,
            24 * 60 * 60,
        )
        .await;
    });
}

/// An audit row as the UI shows it (no parameters, no nonce).
pub fn activity_view(row: &WebsiteActionRow) -> Value {
    json!({
        "id": row.id,
        "kind": row.kind,
        "site": row.site,
        "browser": row.browser,
        "approval_id": row.approval_id,
        "signature": row.signature,
        "status": row.status,
        "code": row.code,
        "message": row.message,
        "created_at": row.created_at,
        "decided_at": row.decided_at,
        "decided_by": row.decided_by,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approval(now: i64) -> WebsiteApproval {
        WebsiteApproval {
            approval_id: "a".repeat(24),
            browser_alg: "es256".into(),
            browser_key: String::new(),
            fingerprint: String::new(),
            host: "skills.example".into(),
            browser: "x".into(),
            approved_by: "u".into(),
            approved_at: now,
            last_used: now,
            expires_at: now + 30 * 24 * 60 * 60,
            revoked_at: None,
        }
    }

    #[test]
    fn a_trusted_session_needs_the_window_the_setting_and_a_direct_kind() {
        use peckboard_skill_format::actions::{
            ApproveJoinParams, ItemRef, JoinRole, RenameAssistantParams,
        };
        let now = 1_000_000;
        let on = WebsiteSettings::default();
        let make = |a: &WebsiteApproval, s: &WebsiteSettings, act: &WebAction, t| {
            TrustedWebSession::check(a, s, act, t).is_some()
        };
        let rename = WebAction::RenameAssistant(RenameAssistantParams {
            assistant_id: "a1".into(),
            name: "Kai".into(),
        });
        let install = WebAction::Install(ItemRef {
            item_kind: peckboard_skill_format::format::Kind::Skill,
            name: "tidy".into(),
        });
        let approve = |role| {
            WebAction::ApproveJoin(ApproveJoinParams {
                team_id: "0123456789abcdef0123456789abcdef".into(),
                request_id: "r1".into(),
                role,
            })
        };
        let a = approval(now);
        assert!(make(&a, &on, &rename, now + 60));
        assert!(!make(&a, &on, &install, now + 60));
        // Approving a join as admin waits for PeckBoard; as member it is direct.
        assert!(make(&a, &on, &approve(JoinRole::Member), now + 60));
        assert!(!make(&a, &on, &approve(JoinRole::Admin), now + 60));
        assert!(!make(&a, &on, &rename, now + 9 * 3600));
        let mut busy = approval(now);
        busy.last_used = now + 11 * 3600;
        assert!(!make(&busy, &on, &rename, now + 12 * 3600));
        let off = WebsiteSettings {
            direct: false,
            ..on.clone()
        };
        assert!(!make(&a, &off, &rename, now + 60));
        let mut revoked = approval(now);
        revoked.revoked_at = Some(now);
        assert!(!make(&revoked, &on, &rename, now + 60));
    }

    #[test]
    fn both_browser_algorithms_verify_and_tampering_fails() {
        use p256::ecdsa::signature::Signer;
        let message = b"{\"v\":1}";
        let ec = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
        let es = BrowserKey {
            alg: BrowserKeyAlg::Es256,
            public_key: URL_SAFE_NO_PAD.encode(ec.verifying_key().to_encoded_point(false)),
        };
        let sig: p256::ecdsa::Signature = ec.sign(message);
        let sig = URL_SAFE_NO_PAD.encode(sig.to_bytes());
        es.validate().unwrap();
        assert!(verify_signature(&es, message, &sig));
        assert!(!verify_signature(&es, b"{\"v\":2}", &sig));

        let ed = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let key = BrowserKey {
            alg: BrowserKeyAlg::Ed25519,
            public_key: URL_SAFE_NO_PAD.encode(ed.verifying_key().to_bytes()),
        };
        let sig = URL_SAFE_NO_PAD.encode(ed25519_dalek::Signer::sign(&ed, message).to_bytes());
        key.validate().unwrap();
        assert!(verify_signature(&key, message, &sig));
        assert!(!verify_signature(&key, b"other", &sig));
        assert!(!verify_signature(&es, message, &sig));
    }

    fn held_row(id: &str, status: &str, created_at: i64) -> WebsiteActionRow {
        WebsiteActionRow {
            id: id.into(),
            action_id: "1".repeat(24),
            approval_id: "a".repeat(24),
            site: "skills.example".into(),
            browser: "Firefox".into(),
            kind: "install".into(),
            params: "{}".into(),
            nonce: Some(id.into()),
            signature: "ok".into(),
            status: status.into(),
            code: None,
            message: None,
            created_at,
            decided_at: None,
            decided_by: None,
        }
    }

    #[tokio::test]
    async fn a_signed_action_runs_once_under_any_approval_with_its_key_and_is_labelled_by_the_approval()
     {
        use p256::ecdsa::signature::Signer;
        use peckboard_skill_format::actions::{ItemRef, SignedAction};
        use peckboard_skill_format::format::Kind;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        let ts = chrono::Utc::now().to_rfc3339();
        state
            .db
            .create_user(crate::db::models::NewUser {
                id: "u1".into(),
                username: "admin".into(),
                email: None,
                password_hash: "h".into(),
                role: "admin".into(),
                created_at: ts.clone(),
                updated_at: ts,
            })
            .await
            .unwrap();
        let sk = p256::ecdsa::SigningKey::from_slice(&[7u8; 32]).unwrap();
        let key = BrowserKey {
            alg: BrowserKeyAlg::Es256,
            public_key: URL_SAFE_NO_PAD.encode(sk.verifying_key().to_encoded_point(false)),
        };
        let now = chrono::Utc::now().timestamp();
        let record = async |id: &str| {
            approvals::record(
                &state.db,
                approvals::NewApproval {
                    approval_id: id,
                    key: &key,
                    host: "skills.example",
                    browser: "Firefox on Linux",
                    admin_id: "u1",
                    expires_at: now + 3600,
                },
            )
            .await
        };
        let (a, b) = ("a".repeat(24), "b".repeat(24));
        record(&a).await.unwrap();
        // Recording the same approval again is accepted unchanged.
        record(&a).await.unwrap();

        let payload = json!({
            "v": 1,
            "server": own_key_id(&state).await.unwrap(),
            "host": "skills.example",
            "ts": now,
            "nonce": "c".repeat(32),
            "action": WebAction::Install(ItemRef {
                item_kind: Kind::Skill,
                name: "helper".into(),
            }),
        })
        .to_string();
        let signature: p256::ecdsa::Signature = sk.sign(payload.as_bytes());
        let request = |id: &str, approval: &str| ActionRequest {
            id: id.repeat(24),
            approval_id: approval.into(),
            // What the hub claims; the approval's own labels must win.
            site: "evil.example".into(),
            browser: "Evil".into(),
            signed: SignedAction {
                payload: payload.clone(),
                signature: URL_SAFE_NO_PAD.encode(signature.to_bytes()),
            },
        };

        let first = handle(&state, request("1", &a)).await.unwrap();
        assert_eq!(first.status, ActionStatus::WaitingConfirm, "{first:?}");
        // The same browser signs in again (the site's script keeps its key):
        // the new approval supersedes the old one, which is revoked, and the
        // action signed once must not run a second time under the new one.
        record(&b).await.unwrap();
        let old = state.db.website_approval(&a).await.unwrap().unwrap();
        assert!(old.revoked_at.is_some(), "the old sign-in stays live");
        let second = handle(&state, request("2", &b)).await.unwrap();
        assert_eq!(second.status, ActionStatus::Refused);
        assert_eq!(second.code.as_deref(), Some("replayed"));

        let rows = state.db.list_website_actions(10).await.unwrap();
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row.site, "skills.example");
            assert_eq!(row.browser, "Firefox on Linux");
        }
    }

    #[tokio::test]
    async fn boot_fails_actions_left_running_and_expiry_refuses_stale_held_ones() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        let now = chrono::Utc::now().timestamp();
        let old = now - HELD_FOR_SECS - 60;
        for row in [
            held_row("crashed", "running", now - 600),
            held_row("stale", "waiting_confirm", old),
            held_row("fresh", "waiting_confirm", now - 60),
            held_row("newest", "waiting_confirm", now),
        ] {
            assert!(state.db.insert_website_action(row).await.unwrap());
        }
        // Newest first, so a long-stale tail never crowds out fresh rows.
        let held = state.db.held_website_actions().await.unwrap();
        let ids: Vec<&str> = held.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["newest", "fresh", "stale"]);

        reconcile_interrupted(&state).await;
        let crashed = state.db.website_action("crashed").await.unwrap().unwrap();
        assert_eq!(crashed.status, "failed");
        assert_eq!(
            crashed.message.as_deref(),
            Some("interrupted (server restarted)")
        );
        assert!(crashed.decided_at.is_some());

        expire_stale(&state).await;
        let stale = state.db.website_action("stale").await.unwrap().unwrap();
        assert_eq!(
            (stale.status.as_str(), stale.code.as_deref()),
            ("refused", Some("expired"))
        );
        let ids: Vec<String> = state
            .db
            .held_website_actions()
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, ["newest", "fresh"]);
    }

    #[tokio::test]
    async fn finish_retries_a_failed_outcome_write_with_the_least_it_can() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        let now = chrono::Utc::now().timestamp();
        let sql = async |q: &'static str| {
            state
                .db
                .with_conn(move |conn| {
                    use diesel::RunQueryDsl;
                    diesel::sql_query(q).execute(conn)?;
                    Ok(())
                })
                .await
                .unwrap();
        };
        let done = || Outcome {
            status: ActionStatus::Done,
            code: None,
            message: "Renamed.".into(),
            undo: None,
        };

        // Only the fallback write (code `internal`) gets through.
        sql(
            "CREATE TRIGGER no_outcome BEFORE UPDATE ON website_actions \
             WHEN NEW.code IS NOT 'internal' BEGIN SELECT RAISE(ABORT, 'disk says no'); END",
        )
        .await;
        let mut row = held_row("r1", "running", now);
        assert!(state.db.insert_website_action(row.clone()).await.unwrap());
        let out = finish(&state, &mut row, done()).await;
        assert_eq!(out.status, ActionStatus::Done, "the action itself ran");
        let stored = state.db.website_action("r1").await.unwrap().unwrap();
        assert_eq!(
            (stored.status.as_str(), stored.code.as_deref()),
            ("failed", Some("internal"))
        );
        assert_eq!(
            (row.status.as_str(), row.code.as_deref()),
            ("failed", Some("internal"))
        );

        // Both writes fail: the row stays running, nothing panics.
        sql("DROP TRIGGER no_outcome").await;
        sql(
            "CREATE TRIGGER no_outcome BEFORE UPDATE ON website_actions \
             BEGIN SELECT RAISE(ABORT, 'disk says no'); END",
        )
        .await;
        let mut row = held_row("r2", "running", now);
        assert!(state.db.insert_website_action(row.clone()).await.unwrap());
        finish(&state, &mut row, done()).await;
        let stored = state.db.website_action("r2").await.unwrap().unwrap();
        assert_eq!(stored.status, "running");
    }
}

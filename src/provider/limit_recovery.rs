//! Automatic recovery from a provider usage limit.
//!
//! A turn that ends with `rate_limit` ("You've hit your weekly limit ·
//! resets 8am (UTC)") did not fail for a reason a retry fixes now, and it
//! did not fail for good either: the provider says when it will work again.
//! So the account (for Claude, account + model) is held until then — see
//! [`crate::provider::rate_limits`] — and what was in flight continues by
//! itself at the reset:
//!
//! * **Workers** park nothing. The orchestrator owns their prompt; it skips
//!   a card whose model is held, marks it as waiting, and dispatches it on
//!   the first tick after the hold ends. Cards an older release blocked
//!   over a limit are unblocked by [`heal_limit_blocked_cards`].
//! * **Chat sessions** have their turn parked in the durable queue behind a
//!   [`LIMIT_PARKED_KIND`] marker. The queue drain leaves it alone while the
//!   hold stands; [`release_due`] delivers it when the hold ends, and
//!   [`retry_now`] on the user's say-so.
//! * **Subagents** park nothing either: the parent is told at once, with
//!   the provider's message, and decides — it can re-spawn on another model
//!   long before a weekly limit resets, and a parked copy resuming later
//!   would do the work twice.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use diesel::prelude::*;
use diesel::sqlite::SqliteConnection;

use crate::db::events::insert_event_next_seq;
use crate::db::models::{NewQueuedMessage, QueuedMessage, Session, UpdateSession};
use crate::db::schema::{events, queued_messages, sessions};
use crate::provider::availability::{FailoverPolicy, ModelRequirements, canonical};

use crate::db::Db;
use crate::db::models::Event;
use crate::provider::agent::ProcessCompletion;
use crate::provider::manager::DispatchedTurn;
use crate::provider::stream::CrashKind;
use crate::state::AppState;
use crate::ws::broadcaster::WsEvent;

/// Appended to a chat session when a usage limit parked its turn. Carries
/// `model`, `until` (RFC 3339) and the provider's `reason`.
pub const LIMIT_PARKED_KIND: &str = "limit-parked";

/// Appended when the park is lifted. Carries `trigger`: `reset` (the hold
/// ran out), `cleared` (someone dropped the hold) or `manual` (Retry now).
pub const LIMIT_RESUMED_KIND: &str = "limit-resumed";

/// Completion-listener entry point. Called for every settled turn, before
/// auth recovery (which drops the replay snapshot this needs).
pub async fn handle_completion(state: &Arc<AppState>, completion: &ProcessCompletion) {
    let reason = completion.error.as_deref().unwrap_or("");
    if completion.turn_end_only
        || (completion.error_kind != Some(CrashKind::RateLimit)
            && !crate::provider::rate_limits::is_capacity_failure(reason))
    {
        return;
    }
    let manager = &state.session_manager;
    let lock = manager.lock_session(&completion.session_id).await;
    let session_id = lock.session_id();
    let Some(replay) = manager
        .take_dispatched_turn_for_completion(&lock, completion.run_id)
        .await
    else {
        return;
    };
    let Ok(Some(session)) = state.db.get_session(session_id).await else {
        return;
    };
    let model = Some(replay.model.as_str());
    let until = state
        .provider_registry
        .rate_limits
        .note_failure(&state.db, session_id, model, reason, Utc::now())
        .await;
    // The voice relay gate waits on the model that actually ran.
    crate::service::voice_gate::note_limit_hold(session_id, model, session.model.as_deref());

    if session.is_worker || session.parent_session_id.is_some() {
        return;
    }
    // A provider that keeps its child alive across the failed turn would
    // take the replay straight back into a process that already gave up.
    crate::provider::manager::terminate_after_turn_via_registry(
        &state.provider_registry,
        session_id,
    )
    .await;
    // A voice assistant's relay turn (a hand-off, a scheduled task, another
    // session's news) went back into the relay gate when it stopped
    // (`voice_gate::note_limit_stop`): the gate delivers it after the reset
    // at a quiet moment. Parking it here too would replay it outside the
    // gate — the assistant speaking up hours later, unprompted.
    // Only a turn that was exactly the relay turn: one carrying anything
    // else is parked whole.
    let is_voice =
        session.expert_kind.as_deref() == Some(crate::service::voice_relay::VOICE_EXPERT_KIND);
    if is_voice && crate::service::voice_gate::take_limit_requeue(session_id, &replay.text) {
        tracing::warn!(
            session_id = %session_id,
            until = %until,
            "Voice relay turn hit a usage limit; the relay gate holds it until the reset"
        );
        return;
    }
    if !is_voice {
        match try_safe_failover(state, &session, &replay).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => tracing::warn!(session_id, "Automatic failover unavailable: {e}"),
        }
    }
    if let Err(e) = park_turn(state, session_id, &replay, until, reason).await {
        tracing::error!(session_id = %session_id, "Failed to park a turn after a usage limit: {e}");
        // Relays that would have waited in that turn go back to the gate.
        crate::service::voice_gate::note_queue_dropped(session_id);
        return;
    }
    tracing::warn!(
        session_id = %session_id,
        model = %replay.model,
        until = %until,
        "Turn hit a usage limit; parked it until the reset"
    );
}

const MAX_FAILOVER_ATTEMPTS: u8 = 3;

async fn try_safe_failover(
    state: &Arc<AppState>,
    session: &Session,
    replay: &DispatchedTurn,
) -> anyhow::Result<bool> {
    let session_id = &session.id;
    let review = session.expert_kind.as_deref() == Some(crate::service::doc_reviews::EXPERT_KIND);
    if !review
        && crate::provider::availability::AvailabilitySettings::load(&state.db)
            .await?
            .policy()
            == FailoverPolicy::Disabled
    {
        return Ok(false);
    }
    let snapshot = state
        .provider_registry
        .availability_snapshot(&state.db)
        .await?;
    let policy = if review {
        FailoverPolicy::Review
    } else {
        snapshot.settings.policy()
    };
    if policy == FailoverPolicy::Disabled {
        return Ok(false);
    }
    let events = state.db.list_events_by_session(session_id, None).await?;
    let unsafe_turn = events
        .iter()
        .filter(|ev| ev.seq > replay.after_seq)
        .any(|ev| {
            matches!(
                ev.kind.as_str(),
                "agent-tool-start"
                    | "agent-tool-end"
                    | "tool-start"
                    | "tool-end"
                    | "file-diff"
                    | "file-shared"
                    | "question"
                    | "todo"
            ) || (ev.kind == "agent-text"
                && !crate::provider::rate_limits::is_limit_stop(&crate::handover::event_text(
                    &ev.data,
                )))
        });
    if unsafe_turn || replay.failover_attempts >= MAX_FAILOVER_ATTEMPTS {
        let message = if unsafe_turn {
            "This turn produced output or tool activity. Switch models with context to continue safely."
        } else {
            "This turn reached the automatic failover limit. Switch models with context to continue."
        };
        append_marker(
            state,
            session_id,
            "model-unavailable",
            serde_json::json!({
                "model": replay.model, "manual_switch_required": true, "message": message,
            }),
        )
        .await;
        return Ok(true);
    }

    let requirements = ModelRequirements {
        tools: replay.requires_tools,
        images: replay.requires_images,
        reasoning: replay.effort.is_some(),
    };
    let target = match snapshot.resolve_with_requirements(
        &state.provider_registry,
        &replay.model,
        policy,
        requirements,
    ) {
        Ok(target) if target != canonical(&replay.model) => target,
        _ => return Ok(false),
    };
    let history: Vec<_> = events
        .into_iter()
        .filter(|ev| ev.seq <= replay.after_seq)
        .collect();
    let cut = history
        .iter()
        .rposition(|ev| {
            ev.kind == "user" && crate::handover::event_text(&ev.data) == replay.input_text
        })
        .filter(|index| {
            history[*index + 1..]
                .iter()
                .all(|event| event.kind != "handover")
        })
        .unwrap_or(history.len());
    let transcript = crate::handover::trim_transcript_to_tokens(
        &crate::handover::build_recovery_transcript(&history[..cut]),
        crate::handover::context_window_for(&target) / 2,
    );
    let handover = serde_json::json!({
        "from": replay.model, "to": target, "doc": transcript,
        "compaction": false, "recovery": true, "automatic_failover": true,
    });
    let failover = serde_json::json!({
        "from": replay.model, "to": target, "trigger": "failure_before_side_effects",
    });
    let mut retry = replay.clone();
    retry.model = target.clone();
    retry.text.clone_from(&replay.input_text);
    retry.failover_attempts += 1;
    let id = session_id.to_owned();
    let (updated, handover, failover, row, parked) = state
        .db
        .with_conn(move |conn| {
            conn.transaction(|conn| {
                let updated = diesel::update(sessions::table.find(&id))
                    .set((
                        UpdateSession {
                            model: Some(Some(target)),
                            conversation_id: Some(None),
                            pending_handover_doc: Some(
                                (!transcript.is_empty()).then_some(transcript),
                            ),
                            context_reset_ts: Some(Some(Utc::now().timestamp_millis())),
                            pending_plan_review: retry.pending_plan_review.then_some(true),
                            ..Default::default()
                        },
                        retry
                            .pending_doc_review
                            .as_ref()
                            .map(|id| sessions::pending_doc_review.eq(id)),
                    ))
                    .returning(Session::as_returning())
                    .get_result(conn)?;
                let handover = insert_event_next_seq(conn, &id, "handover", &handover.to_string())?;
                let failover =
                    insert_event_next_seq(conn, &id, "model-failover", &failover.to_string())?;
                let (row, parked) = insert_parked_retry(
                    conn,
                    &id,
                    &retry,
                    Utc::now(),
                    "retrying on an available equivalent model",
                )?;
                Ok((updated, handover, failover, row, parked))
            })
        })
        .await?;
    broadcast_session(&state.broadcaster, &updated);
    broadcast_event(&state.broadcaster, &handover);
    broadcast_event(&state.broadcaster, &failover);
    broadcast_parked(state, row, &parked);
    Ok(true)
}

/// Persist the retry and its identity together so the recovery switch can
/// retire exactly this row, even if the process has restarted.
fn insert_parked_retry(
    conn: &mut SqliteConnection,
    session_id: &str,
    turn: &DispatchedTurn,
    until: DateTime<Utc>,
    reason: &str,
) -> anyhow::Result<(QueuedMessage, Event)> {
    let attachment_ids = if turn.attachment_ids.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&turn.attachment_ids)?)
    };
    let row = diesel::insert_into(queued_messages::table)
        .values(NewQueuedMessage {
            session_id: session_id.to_owned(),
            text: turn.text.clone(),
            queued_at: Utc::now().to_rfc3339(),
            model: Some(turn.model.clone()),
            effort: turn.effort.clone(),
            attachment_ids,
            user_event_appended: true,
        })
        .returning(QueuedMessage::as_returning())
        .get_result(conn)?;
    let data = serde_json::json!({
        "model": turn.model,
        "until": until.to_rfc3339(),
        "reason": reason.trim(),
        "queue_id": row.id,
        "failover_attempts": turn.failover_attempts,
    });
    let parked = insert_event_next_seq(conn, session_id, LIMIT_PARKED_KIND, &data.to_string())?;
    Ok((row, parked))
}

async fn park_turn(
    state: &Arc<AppState>,
    session_id: &str,
    turn: &DispatchedTurn,
    until: DateTime<Utc>,
    reason: &str,
) -> anyhow::Result<()> {
    let id = session_id.to_owned();
    let turn = turn.clone();
    let reason = reason.to_owned();
    let (row, parked) = state
        .db
        .with_conn(move |conn| {
            conn.transaction(|conn| insert_parked_retry(conn, &id, &turn, until, &reason))
        })
        .await?;
    broadcast_parked(state, row, &parked);
    Ok(())
}

fn broadcast_parked(state: &AppState, row: QueuedMessage, parked: &Event) {
    state.broadcaster.broadcast(WsEvent {
        event_type: "queue".into(),
        session_id: row.session_id,
        data: serde_json::json!({ "action": "set", "id": row.id }),
    });
    broadcast_event(&state.broadcaster, parked);
}

pub(crate) fn broadcast_event(broadcaster: &crate::ws::broadcaster::Broadcaster, event: &Event) {
    broadcaster.broadcast(WsEvent {
        event_type: "event".into(),
        session_id: event.session_id.clone(),
        data: serde_json::json!({
            "id": event.id,
            "seq": event.seq,
            "ts": event.ts,
            "kind": event.kind,
            "data": serde_json::from_str::<serde_json::Value>(&event.data).unwrap_or_default(),
        }),
    });
}

pub(crate) fn broadcast_session(
    broadcaster: &crate::ws::broadcaster::Broadcaster,
    session: &Session,
) {
    broadcaster.broadcast(WsEvent {
        event_type: "session-updated".into(),
        session_id: session.id.clone(),
        data: serde_json::to_value(session).unwrap_or_default(),
    });
}

async fn append_marker(state: &AppState, session_id: &str, kind: &str, data: serde_json::Value) {
    match state.db.append_event(session_id, kind, data).await {
        Ok(ev) => broadcast_event(&state.broadcaster, &ev),
        Err(e) => tracing::warn!(
            session_id = %session_id,
            "Failed to append the {kind} marker: {e}"
        ),
    }
}

#[derive(Default)]
pub(crate) struct RetiredRetry {
    removed_id: Option<i64>,
    resumed: Option<Event>,
}

impl RetiredRetry {
    pub(crate) fn broadcast(
        self,
        broadcaster: &crate::ws::broadcaster::Broadcaster,
        session_id: &str,
    ) {
        if let Some(id) = self.removed_id {
            broadcaster.broadcast(WsEvent {
                event_type: "queue".into(),
                session_id: session_id.to_owned(),
                data: serde_json::json!({ "action": "cancelled", "id": id }),
            });
        }
        if let Some(resumed) = self.resumed {
            broadcast_event(broadcaster, &resumed);
        }
    }
}

/// Called inside the recovery switch's database transaction, under the session lock.
pub(crate) fn retire_parked_retry(
    conn: &mut SqliteConnection,
    session_id: &str,
) -> anyhow::Result<RetiredRetry> {
    let markers = events::table.filter(events::session_id.eq(session_id));
    let Some(parked) = markers
        .clone()
        .filter(events::kind.eq(LIMIT_PARKED_KIND))
        .order(events::seq.desc())
        .select(Event::as_select())
        .first(conn)
        .optional()?
    else {
        return Ok(RetiredRetry::default());
    };
    let data: serde_json::Value = serde_json::from_str(&parked.data)?;
    let Some(model) = data.get("model").and_then(|value| value.as_str()) else {
        return Ok(RetiredRetry::default());
    };
    let resume: Option<Event> = markers
        .filter(events::kind.eq(LIMIT_RESUMED_KIND))
        .filter(events::seq.gt(parked.seq))
        .order(events::seq.desc())
        .select(Event::as_select())
        .first(conn)
        .optional()?;
    if resume.as_ref().is_some_and(|event| {
        serde_json::from_str::<serde_json::Value>(&event.data)
            .is_ok_and(|data| data["trigger"] == "recovery")
    }) {
        return Ok(RetiredRetry::default());
    }
    let queue_id = match data.get("queue_id") {
        Some(value) => Some(
            value
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("invalid parked retry identity"))?,
        ),
        None => {
            ensure_legacy_retry_is_gone(conn, session_id, model, &parked)?;
            None
        }
    };
    let mut retired = RetiredRetry::default();
    if let Some(id) = queue_id {
        let removed = diesel::delete(
            queued_messages::table
                .filter(queued_messages::session_id.eq(session_id))
                .filter(queued_messages::id.eq(id)),
        )
        .execute(conn)?;
        retired.removed_id = (removed != 0).then_some(id);
    }
    if resume.is_none() || retired.removed_id.is_some() {
        retired.resumed = Some(insert_event_next_seq(
            conn,
            session_id,
            LIMIT_RESUMED_KIND,
            r#"{"trigger":"recovery"}"#,
        )?);
    }
    Ok(retired)
}

/// Older parks lack a durable queue id. A row in their write window
/// could be the retry or a separate message, so require explicit removal.
fn ensure_legacy_retry_is_gone(
    conn: &mut SqliteConnection,
    session_id: &str,
    model: &str,
    parked: &Event,
) -> anyhow::Result<()> {
    let end_ts: Option<i64> = events::table
        .filter(events::session_id.eq(session_id))
        .filter(events::kind.eq("agent-end"))
        .filter(events::seq.lt(parked.seq))
        .order(events::seq.desc())
        .select(events::ts)
        .first(conn)
        .optional()?;
    let Some(end_ts) = end_ts else {
        return Ok(());
    };
    let queued = queued_messages::table
        .filter(queued_messages::session_id.eq(session_id))
        .filter(queued_messages::model.eq(model))
        .filter(queued_messages::user_event_appended.eq(true))
        .select(QueuedMessage::as_select())
        .load(conn)?;
    let possible_retry = queued.iter().any(|row| {
        DateTime::parse_from_rfc3339(&row.queued_at).map_or(true, |ts| {
            (end_ts..=parked.ts).contains(&ts.timestamp_millis())
        })
    });
    anyhow::ensure!(
        !possible_retry,
        "This parked retry has no recorded queue ID. Remove the retry from the queue before switching models."
    );
    Ok(())
}

pub(crate) async fn queued_failover_attempts(
    db: &Db,
    session_id: &str,
    rows: &[QueuedMessage],
) -> anyhow::Result<u8> {
    let parked = db
        .latest_event_of_kinds(session_id, &[LIMIT_PARKED_KIND])
        .await?;
    let Some(parked) = parked else { return Ok(0) };
    let data: serde_json::Value = serde_json::from_str(&parked.data)?;
    let Some(id) = data.get("queue_id").and_then(|v| v.as_i64()) else {
        return Ok(0);
    };
    if !rows.iter().any(|row| row.id == id) {
        return Ok(0);
    }
    Ok(data["failover_attempts"]
        .as_u64()
        .unwrap_or(0)
        .min(u64::from(MAX_FAILOVER_ATTEMPTS)) as u8)
}
/// The model a session's standing park names, or `None` when the session
/// is not parked on a limit.
async fn parked_model(db: &Db, session_id: &str) -> Option<String> {
    let ev = db
        .latest_event_of_kinds(session_id, &[LIMIT_PARKED_KIND, LIMIT_RESUMED_KIND])
        .await
        .ok()
        .flatten()?;
    if ev.kind != LIMIT_PARKED_KIND {
        return None;
    }
    let data: serde_json::Value = serde_json::from_str(&ev.data).ok()?;
    Some(
        data.get("model")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_string(),
    )
}

/// Whether turns of `session_id` cannot run now: its standing limit park
/// still holds, or its model is held. Read-only (unlike [`is_holding`], it
/// never lifts a park), so the voice relay gate can ask every few seconds.
pub async fn holds_turns_of(state: &Arc<AppState>, session_id: &str) -> bool {
    let now = Utc::now();
    let limits = &state.provider_registry.rate_limits;
    if let Some(model) = parked_model(&state.db, session_id).await {
        let model = (!model.is_empty()).then_some(model);
        if limits.is_limited(model.as_deref(), now) {
            return true;
        }
    }
    let model = match state.db.get_session(session_id).await {
        Ok(Some(s)) => s.model,
        _ => return false,
    };
    // A session that names no model runs the app-wide default (as
    // `send_message_locked` resolves it); the hold is under that one.
    let model = match model {
        Some(m) if !crate::provider::is_auto_model(&m) => Some(m),
        other => crate::routes::settings::default_model_setting(state)
            .await
            .or(other),
    };
    limits.is_limited(model.as_deref(), now)
}
/// Whether the queue drain must leave `session_id`'s turn alone: it is
/// parked on a limit and the hold on its model still stands. A park whose
/// hold has ended (reset passed, or dropped by a user) is lifted right
/// here, so whichever drain looks first delivers the turn.
pub async fn is_holding(state: &Arc<AppState>, session_id: &str) -> bool {
    let Some(model) = parked_model(&state.db, session_id).await else {
        return false;
    };
    let model = (!model.is_empty()).then_some(model);
    if state
        .provider_registry
        .rate_limits
        .is_limited(model.as_deref(), Utc::now())
    {
        return true;
    }
    append_marker(
        state,
        session_id,
        LIMIT_RESUMED_KIND,
        serde_json::json!({ "trigger": "reset" }),
    )
    .await;
    false
}

/// Deliver every parked turn whose hold has ended. Called on the
/// orchestrator's 5-second tick; a bounded scan of the queue table and no
/// work beyond that when nothing is parked.
pub async fn release_due(state: &Arc<AppState>) {
    let queued = state
        .db
        .sessions_with_queued_messages()
        .await
        .unwrap_or_default();
    for session_id in queued {
        let Some(model) = parked_model(&state.db, &session_id).await else {
            continue;
        };
        if state
            .provider_registry
            .rate_limits
            .is_limited((!model.is_empty()).then_some(model.as_str()), Utc::now())
        {
            continue;
        }
        // The drain checks and lifts the hold while holding SessionLock.
        if let Err(e) =
            crate::worker::orchestrator::drain_queue_for_session(state, &session_id).await
        {
            tracing::warn!(session_id = %session_id, "Limit release: drain failed: {e}");
        }
    }
}

/// Release one session on the user's say-so: drop the hold on its model and
/// deliver the parked turn. Returns false when the session wasn't parked.
pub async fn retry_now(state: &Arc<AppState>, session_id: &str) -> bool {
    let lock = state.session_manager.lock_session(session_id).await;
    let Some(model) = parked_model(&state.db, session_id).await else {
        return false;
    };
    if !model.is_empty() {
        state.provider_registry.rate_limits.clear(Some(&model));
    }
    append_marker(
        state,
        session_id,
        LIMIT_RESUMED_KIND,
        serde_json::json!({ "trigger": "manual" }),
    )
    .await;
    drop(lock);
    if let Err(e) = crate::worker::orchestrator::drain_queue_for_session(state, session_id).await {
        tracing::warn!(session_id = %session_id, "Manual limit retry: drain failed: {e}");
    }
    true
}

/// True when the newest `agent-end` in `events` (ascending `seq`) was a
/// usage-limit stop: either stamped `errorKind: rate_limit`, or — for turns
/// recorded before limit notices were recognised — a clean completion whose
/// last reply is a limit notice.
pub fn last_turn_hit_limit(events: &[Event]) -> bool {
    let Some(end_at) = events.iter().rposition(|e| e.kind == "agent-end") else {
        return false;
    };
    let data = serde_json::from_str::<serde_json::Value>(&events[end_at].data).ok();
    let kind = data
        .as_ref()
        .and_then(|d| d.get("errorKind"))
        .and_then(|k| k.as_str());
    if kind == Some(CrashKind::RateLimit.as_str()) {
        return true;
    }
    if kind.is_some() {
        return false;
    }
    events[..end_at]
        .iter()
        .rev()
        .take_while(|e| e.kind != "agent-start")
        .find(|e| e.kind == "agent-text")
        .and_then(|e| serde_json::from_str::<serde_json::Value>(&e.data).ok())
        .and_then(|d| d.get("text").and_then(|t| t.as_str()).map(str::to_string))
        .is_some_and(|text| crate::provider::rate_limits::is_limit_stop(&text))
}

/// Unblock cards that were blocked automatically (crash guard or the
/// no-progress guard) when the failure behind the block was a usage limit.
/// A limit lifts by itself, so such a card must not wait for a human; the
/// orchestrator holds it while its model is limited and dispatches it at
/// the reset. Blocks a person set, and automatic blocks with any other
/// last failure, are left alone. Runs at boot: it heals cards an older
/// release blocked before limit notices were recognised.
pub async fn heal_limit_blocked_cards(state: &Arc<AppState>) {
    let Ok(projects) = state.db.list_projects().await else {
        return;
    };
    for project in projects {
        let Ok(cards) = state.db.list_cards_by_project(&project.id).await else {
            continue;
        };
        for card in cards.iter().filter(|c| c.blocked) {
            let Some(session_id) = card.last_worker_session_id.as_deref() else {
                continue;
            };
            let Ok(events) = state
                .db
                .list_events_by_session_before(session_id, None, 40)
                .await
            else {
                continue;
            };
            if last_turn_hit_limit(&events)
                && crate::worker::orchestrator::clear_automatic_block(state, card).await
            {
                tracing::info!(
                    card_id = %card.id,
                    "Unblocked a card that had been blocked over a usage limit"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, data: &str) -> Event {
        Event {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: "s".into(),
            seq: 0,
            ts: 0,
            kind: kind.into(),
            data: data.into(),
        }
    }

    #[test]
    fn a_limit_stop_is_recognised_stamped_or_not() {
        // Stamped by the current host.
        assert!(last_turn_hit_limit(&[
            event("agent-start", "{}"),
            event(
                "agent-end",
                r#"{"status":"complete","error":"x","errorKind":"rate_limit"}"#
            ),
        ]));
        // Recorded by an older release: a clean completion after the notice.
        assert!(last_turn_hit_limit(&[
            event("agent-start", "{}"),
            event(
                "agent-text",
                r#"{"text":"You've hit your weekly limit · resets 8am (UTC)"}"#
            ),
            event("agent-end", r#"{"status":"complete"}"#),
            event("worker-no-progress", "{}"),
        ]));
        // A real answer, and a different failure, are not limit stops.
        assert!(!last_turn_hit_limit(&[
            event("agent-start", "{}"),
            event("agent-text", r#"{"text":"Done."}"#),
            event("agent-end", r#"{"status":"complete"}"#),
        ]));
        assert!(!last_turn_hit_limit(&[
            event(
                "agent-text",
                r#"{"text":"You've hit your weekly limit · resets 8am (UTC)"}"#
            ),
            event(
                "agent-end",
                r#"{"status":"crashed","errorKind":"auth_expired"}"#
            ),
        ]));
        // The notice belongs to an earlier turn, not the last one.
        assert!(!last_turn_hit_limit(&[
            event(
                "agent-text",
                r#"{"text":"You've hit your weekly limit · resets 8am (UTC)"}"#
            ),
            event("agent-end", r#"{"status":"complete"}"#),
            event("agent-start", "{}"),
            event("agent-text", r#"{"text":"Back at work."}"#),
            event("agent-end", r#"{"status":"complete"}"#),
        ]));
    }
}

#[cfg(test)]
mod failover_tests {
    use super::*;
    use crate::provider::availability::AvailabilitySettings;

    #[tokio::test]
    async fn a_failed_turn_switches_with_context_only_before_tool_activity() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        state
            .provider_registry
            .register(
                Arc::new(crate::provider::test_double::NoopProvider::new()),
                crate::provider::registry::ProviderInfo {
                    id: "mock".into(),
                    display_name: "Mock".into(),
                    models: ["echo@a", "echo@b"]
                        .into_iter()
                        .map(|id| crate::provider::stream::ModelInfo {
                            id: id.into(),
                            display_name: id.into(),
                            capabilities: vec!["tools".into()],
                            tier: 1,
                        })
                        .collect(),
                    effort_levels: vec![],
                    capabilities: Default::default(),
                },
            )
            .await;
        AvailabilitySettings {
            automatic_failover: true,
            ..Default::default()
        }
        .save(&state.db)
        .await
        .unwrap();
        let stamp = Utc::now().to_rfc3339();
        state
            .db
            .create_folder(crate::db::models::NewFolder {
                id: "f".into(),
                name: "f".into(),
                path: dir.path().to_string_lossy().into_owned(),
                created_at: stamp.clone(),
            })
            .await
            .unwrap();
        state.provider_registry.rate_limits.note(
            Some("mock:echo@a"),
            "quota exhausted",
            Utc::now(),
        );
        for (id, tools, attempts, review) in [
            ("safe", false, 0, false),
            ("unsafe", true, 0, false),
            ("bounded", false, MAX_FAILOVER_ATTEMPTS, false),
            ("review", false, 0, true),
        ] {
            state
                .db
                .create_session(crate::db::models::NewSession {
                    id: id.into(),
                    name: id.into(),
                    folder_id: "f".into(),
                    model: Some("mock:echo@a".into()),
                    expert_kind: review
                        .then(|| crate::service::doc_reviews::EXPERT_KIND.to_owned()),
                    created_at: stamp.clone(),
                    last_activity: stamp.clone(),
                    ..Default::default()
                })
                .await
                .unwrap();
            state
                .db
                .append_event(
                    id,
                    "agent-text",
                    serde_json::json!({"text":"Prior context"}),
                )
                .await
                .unwrap();
            state
                .db
                .append_event(id, "user", serde_json::json!({"text":"continue"}))
                .await
                .unwrap();
            // Earlier successful turns have their own retry budgets.
            for _ in 0..4 {
                state
                    .db
                    .append_event(id, "model-failover", serde_json::json!({}))
                    .await
                    .unwrap();
            }
            let after_seq = state.db.latest_seq(id).await.unwrap().unwrap();
            if tools {
                state
                    .db
                    .append_event(
                        id,
                        "agent-tool-start",
                        serde_json::json!({"name":"run_command"}),
                    )
                    .await
                    .unwrap();
            }
            let turn = DispatchedTurn {
                text: "continue".into(),
                attachment_ids: vec![],
                model: "mock:echo@a".into(),
                effort: None,
                after_seq,
                run_id: 1,
                requires_tools: false,
                requires_images: false,
                failover_attempts: attempts,
                input_text: "continue".into(),
                pending_plan_review: false,
                pending_doc_review: None,
            };
            if review {
                AvailabilitySettings::default()
                    .save(&state.db)
                    .await
                    .unwrap();
            }
            let session = state.db.get_session(id).await.unwrap().unwrap();
            assert!(try_safe_failover(&state, &session, &turn).await.unwrap());
            let session = state.db.get_session(id).await.unwrap().unwrap();
            let queue = state.db.list_queued_messages(id).await.unwrap();
            if tools || attempts == MAX_FAILOVER_ATTEMPTS {
                assert_eq!(session.model.as_deref(), Some("mock:echo@a"));
                assert!(
                    queue.is_empty(),
                    "an effectful turn must not be replayed automatically"
                );
                assert!(
                    state
                        .db
                        .latest_event_of_kinds(id, &["model-unavailable"])
                        .await
                        .unwrap()
                        .is_some()
                );
            } else {
                assert_eq!(session.model.as_deref(), Some("mock:echo@b"));
                assert_eq!(queue.len(), 1);
                assert_eq!(queue[0].model.as_deref(), Some("mock:echo@b"));
                assert!(
                    session
                        .pending_handover_doc
                        .unwrap()
                        .contains("Prior context")
                );
            }
        }
    }

    #[tokio::test]
    async fn manual_recovery_retires_only_the_parked_retry_and_ignores_its_late_completion() {
        use crate::provider::{message::UserMessage, stream::SpawnConfig};

        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        let db = &state.db;
        let manager = &state.session_manager;
        crate::provider::test_double::register_mock_provider(&state.provider_registry).await;

        let stamp = Utc::now().to_rfc3339();
        let id = "recover";
        let old_model = "mock:echo@old";
        let new_model = "mock:echo@new";
        db.create_folder(crate::db::models::NewFolder {
            id: "f".into(),
            name: "f".into(),
            path: dir.path().to_string_lossy().into_owned(),
            created_at: stamp.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: id.into(),
            name: id.into(),
            folder_id: "f".into(),
            model: Some(old_model.into()),
            created_at: stamp.clone(),
            last_activity: stamp.clone(),
            ..Default::default()
        })
        .await
        .unwrap();

        let config = |model: &str| SpawnConfig {
            model: model.into(),
            effort: None,
            working_dir: String::new(),
            mcp_config_path: None,
            env: Default::default(),
            permission_mode: None,
            timeout_ms: None,
            metadata: serde_json::Value::Null,
            system_prompt_suffix: None,
            system_prompt_override: None,
            extra_allowed_tools: vec![],
            extra_disallowed_tools: vec![],
            is_worker: false,
            is_pre_hatcher: false,
        };
        let first = "Keep this context";
        db.append_event(id, "user", serde_json::json!({ "text": first }))
            .await
            .unwrap();
        let lock = manager.lock_session(id).await;
        manager
            .send_message_locked(
                &lock,
                UserMessage::from_text(first),
                db,
                &state.broadcaster,
                config(old_model),
            )
            .await
            .unwrap();
        let old = manager.last_dispatched_turn(id).await.unwrap();
        drop(lock);
        let unrelated = db
            .enqueue_message(NewQueuedMessage {
                session_id: id.into(),
                text: old.text.clone(),
                queued_at: stamp,
                model: Some(old_model.into()),
                effort: None,
                attachment_ids: None,
                user_event_appended: true,
            })
            .await
            .unwrap();
        let late = ProcessCompletion {
            session_id: id.into(),
            completed: false,
            error: Some("You've hit your weekly limit".into()),
            error_kind: Some(CrashKind::RateLimit),
            run_id: old.run_id,
            turn_end_only: false,
        };
        handle_completion(&state, &late).await;
        let queued = db.list_queued_messages(id).await.unwrap();
        assert_eq!(queued.len(), 2);
        assert_eq!(queued[0].id, unrelated.id);

        let recovery = crate::handover::begin_recovery(&state, id, new_model, None)
            .await
            .unwrap();
        assert!(recovery.pending_handover_doc.unwrap().contains(first));
        state.provider_registry.rate_limits.clear(Some(old_model));
        release_due(&state).await;
        assert!(
            !manager
                .drain_queued(id, db, &state.broadcaster, config(new_model), dir.path())
                .await
                .unwrap()
        );
        let remaining = db.list_queued_messages(id).await.unwrap();
        assert_eq!(
            remaining.iter().map(|row| row.id).collect::<Vec<_>>(),
            [unrelated.id]
        );

        let lock = manager.lock_session(id).await;
        manager
            .send_message_locked(
                &lock,
                UserMessage::from_text("Continue"),
                db,
                &state.broadcaster,
                config(new_model),
            )
            .await
            .unwrap();
        let current = manager.last_dispatched_turn(id).await.unwrap();
        assert!(current.text.contains(first));
        drop(lock);
        handle_completion(&state, &late).await;
        assert_eq!(
            manager.last_dispatched_turn(id).await.unwrap().run_id,
            current.run_id
        );
        assert_eq!(db.list_queued_messages(id).await.unwrap().len(), 1);
        assert!(
            !state
                .provider_registry
                .rate_limits
                .is_limited(Some(old_model), Utc::now())
        );
    }
}

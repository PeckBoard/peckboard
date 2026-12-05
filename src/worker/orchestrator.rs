use std::sync::Arc;

use crate::db::models::{Card, NewSession, Project, Session, UpdateCard};
use crate::provider::availability::{FailoverPolicy, ModelRequirements};
use crate::provider::stream::SpawnConfig;
use crate::service::mcp_server;
use crate::state::AppState;
use crate::worker::pipeline;
use crate::worker::scheduler::{self, WorkerIntent};
use crate::ws::broadcaster::WsEvent;

/// Broadcast a project update so the project page can re-render fields
/// like `status`, `pause_reason` and `budget_exhausted` without a full
/// reload.
fn broadcast_project_update(state: &AppState, project_id: &str) {
    let db = state.db.clone();
    let broadcaster = state.broadcaster.clone();
    let project_id = project_id.to_string();
    tokio::spawn(async move {
        if let Ok(Some(project)) = db.get_project(&project_id).await {
            let project = crate::worker::budget::project_json(&db, &project).await;
            broadcaster.broadcast(WsEvent {
                event_type: "project-update".into(),
                session_id: project_id,
                data: serde_json::json!({ "project": project }),
            });
        }
    });
}
/// Mark `card` as waiting for a usage limit to reset, and tell the board
/// once per wait rather than on every tick that defers it.
fn defer_for_limit(
    state: &AppState,
    project_id: &str,
    card: &Card,
    hold: &crate::provider::rate_limits::Hold,
) {
    if crate::provider::rate_limits::note_card_wait(
        &state.db,
        &card.id,
        project_id,
        hold,
        chrono::Utc::now(),
    ) {
        tracing::info!(
            card_id = %card.id,
            model = %hold.model,
            until = %hold.until,
            "Card is waiting for a usage limit to reset"
        );
        broadcast_project_update(state, project_id);
    }
}

/// What a resumed worker is told first when its previous turn was cut short
/// from outside: by a server restart, or by its account running out of
/// quota. `None` for an ordinary resume.
async fn resume_preamble(state: &AppState, session_id: &str) -> Option<&'static str> {
    let events = state.db.events_tail(session_id, 40).await.ok()?;
    let last_end = events.iter().rev().find(|e| e.kind == "agent-end")?;
    let data: serde_json::Value = serde_json::from_str(&last_end.data).ok()?;
    if data.get("reason").and_then(|r| r.as_str()) == Some("server-shutdown") {
        return Some(crate::restart_resume::CONTINUE_TEXT);
    }
    crate::provider::limit_recovery::last_turn_hit_limit(&events).then_some(
        "[system] Your last turn was stopped because the account's usage limit was reached. \
         The limit has reset. Continue where you left off; re-run any command that was \
         interrupted (its output was lost).",
    )
}
/// Project ids the orchestrator last saw at or over their spend cap.
/// In-memory on purpose: it only exists to broadcast a `project-update`
/// once per flip instead of every tick; after a restart the first tick
/// re-derives it (and re-broadcasts, which is harmless).
static BUDGET_EXHAUSTED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// Record the budget state the orchestrator just computed for
/// `project_id`. Returns true iff it differs from the last recorded one.
fn note_budget_state(project_id: &str, exhausted: bool) -> bool {
    let mut set = BUDGET_EXHAUSTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if exhausted {
        set.insert(project_id.to_string())
    } else {
        set.remove(project_id)
    }
}

/// Broadcast a card update via WebSocket so the project page gets live updates.
pub(crate) fn broadcast_card_update(state: &AppState, card_id: &str, project_id: &str) {
    let db = state.db.clone();
    let broadcaster = state.broadcaster.clone();
    let card_id = card_id.to_string();
    let project_id = project_id.to_string();
    tokio::spawn(async move {
        if let Ok(Some(card)) = db.get_card(&card_id).await {
            broadcaster.broadcast(WsEvent {
                event_type: "card-update".into(),
                session_id: project_id,
                data: serde_json::json!({
                    "card": {
                        "id": card.id,
                        "project_id": card.project_id,
                        "title": card.title,
                        "description": card.description,
                        "step": card.step,
                        "priority": card.priority,
                        "workflow": card.workflow,
                        "model": card.model,
                        "effort": card.effort,
                        "worker_session_id": card.worker_session_id,
                        "last_worker_session_id": card.last_worker_session_id,
                        "handoff_context": card.handoff_context,
                        "blocked": card.blocked,
                        "block_reason": card.block_reason,
                        "created_at": card.created_at,
                        "updated_at": card.updated_at,
                    }
                }),
            });
        }
    });
}

/// Clear the persisted todo snapshot for a worker session whose card
/// just landed on a terminal step. The todo panel is the agent's
/// in-flight scratchpad — once the card is `done` / `wont_do` the items
/// no longer represent live work, and leaving them showing in the chat
/// session view, the dedicated session-todos view, and the project
/// todos roll-up makes the board look like there's outstanding work
/// when there isn't.
///
/// Three writes, in order, so every read path agrees on "no todos":
///   1. Wipe the dedicated `todos` table for this session — the source
///      of truth the `/api/sessions/:id/todos` and
///      `/api/projects/:id/todos` endpoints read.
///   2. Append an empty `todo` event so any client live-subscribed via
///      the WS drops its in-memory snapshot through the normal
///      replace-all path (`latestTodoSnapshot` returns `[]` ⇒
///      `TodoPanel` hides itself).
///   3. Broadcast that event so the drop is immediate.
///
/// No-op when the session never reported any todos — we don't want to
/// pollute every just-completed worker's event log with an empty `todo`
/// event for sessions that wouldn't have shown anything anyway.
pub async fn clear_session_todos(
    db: &crate::db::Db,
    broadcaster: &crate::ws::broadcaster::Broadcaster,
    session_id: &str,
) {
    let existing = match db.list_session_todos(session_id).await {
        Ok(items) => items,
        Err(e) => {
            tracing::warn!(
                session_id = %session_id,
                "clear_session_todos: list_session_todos failed: {e}"
            );
            return;
        }
    };
    if existing.is_empty() {
        return;
    }

    if let Err(e) = db
        .replace_session_todos(session_id, crate::todo::TodoSnapshot::default())
        .await
    {
        tracing::warn!(
            session_id = %session_id,
            "clear_session_todos: replace_session_todos failed: {e}"
        );
        return;
    }

    match db
        .append_event(session_id, "todo", serde_json::json!({ "todos": [] }))
        .await
    {
        Ok(event) => {
            broadcaster.broadcast(WsEvent {
                event_type: "event".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({
                    "id": event.id,
                    "seq": event.seq,
                    "ts": event.ts,
                    "kind": "todo",
                    "data": { "todos": [] },
                }),
            });
        }
        Err(e) => {
            tracing::warn!(
                session_id = %session_id,
                "clear_session_todos: append_event failed: {e}"
            );
        }
    }
}

/// Scan all active projects, find cards that need workers, and spawn them.
///
/// For each active project:
/// 1. Count currently active workers (cards with a `worker_session_id` not in
///    a terminal state).
/// 2. If active workers < project.worker_count, find unassigned, unblocked
///    cards not in terminal states.
/// 3. Spawn a worker for each available slot.
/// Serializes orchestrator passes. The 5s interval loop and the
/// worker-completion listener both call `check_and_spawn_workers`; two
/// concurrent passes would read the same card/slot snapshot and spawn
/// past the project's worker_count. The per-card `claim_card_for_worker`
/// guard below prevents double-assigning a single card, but only this
/// gate keeps the slot arithmetic itself accurate.
static SPAWN_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Thin wrapper around [`check_and_spawn_workers_at`] using the real
/// clock. Tests inject a virtual `now` directly so the no-progress
/// backoff below can be exercised deterministically, without sleeping.
pub async fn check_and_spawn_workers(state: &Arc<AppState>) {
    check_and_spawn_workers_at(state, chrono::Utc::now()).await;
}

pub async fn check_and_spawn_workers_at(state: &Arc<AppState>, now: chrono::DateTime<chrono::Utc>) {
    let _gate = SPAWN_GATE.lock().await;
    // Forget handoff records that ended or expired, for every project
    // (paused and deleted ones too), before any slot is counted.
    crate::worker::handoff::prune(&state.session_manager).await;
    let projects = state.db.list_projects().await.unwrap_or_default();
    for project in &projects {
        if project.status != "active" {
            continue;
        }

        // Budget gate: while the project's spend in the current window is
        // at or over its cap, start no new workers. Running workers finish
        // their turn, and the project is never paused — pausing is
        // user-only. The UI learns about it through the derived
        // `budget_exhausted` flag on the project JSON.
        let exhausted = match crate::worker::budget::budget_exhausted(&state.db, project, now).await
        {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    project_id = %project.id,
                    "Failed to compute project window cost: {e}"
                );
                false
            }
        };
        if note_budget_state(&project.id, exhausted) {
            tracing::info!(
                project_id = %project.id,
                exhausted,
                "Project budget state changed"
            );
            broadcast_project_update(state, &project.id);
        }
        if exhausted {
            continue;
        }
        let cards = state
            .db
            .list_cards_by_project(&project.id)
            .await
            .unwrap_or_default();

        // Count currently active workers. A card handed on from inside its
        // implementer's live turn (`complete_step` / `finish_card` /
        // `wont_do_card`) has no `worker_session_id` for a moment while that
        // run winds down; its open handoff keeps it counted, once, so a
        // backlog card cannot take the slot before the reviewer does.
        let handed_off =
            crate::worker::handoff::live_card_ids(&state.session_manager, &project.id).await;
        let active_workers = cards
            .iter()
            .filter(|c| {
                (c.worker_session_id.is_some() && c.step != "done" && c.step != "wont_do")
                    || (c.worker_session_id.is_none() && handed_off.contains(&c.id))
            })
            .count();

        // `worker_count` is an i32; a negative value must not cast to a huge
        // usize (that would uncap spawning entirely).
        let cap = project.worker_count.max(0) as usize;
        if active_workers >= cap {
            continue;
        }

        // Dependency gate: a card can only be picked up once every card it
        // depends on has reached `done`. `wont_do` does NOT satisfy a
        // dependency — a dropped prerequisite keeps the dependent waiting
        // until the user edits the dependency list.
        let dep_edges = state
            .db
            .list_dependencies_by_project(&project.id)
            .await
            .unwrap_or_default();
        let mut deps_by_card: std::collections::HashMap<&str, Vec<&str>> =
            std::collections::HashMap::new();
        for (card_id, dep_id) in &dep_edges {
            deps_by_card
                .entry(card_id.as_str())
                .or_default()
                .push(dep_id.as_str());
        }
        let step_by_id: std::collections::HashMap<&str, &str> = cards
            .iter()
            .map(|c| (c.id.as_str(), c.step.as_str()))
            .collect();
        let deps_satisfied = |card_id: &str| -> bool {
            deps_by_card.get(card_id).is_none_or(|deps| {
                deps.iter()
                    .all(|dep| step_by_id.get(dep).copied() == Some("done"))
            })
        };

        // Find unassigned, unblocked cards not in terminal states whose
        // dependencies are all satisfied.
        let mut available: Vec<&Card> = cards
            .iter()
            .filter(|c| {
                c.worker_session_id.is_none()
                    && !c.blocked
                    && c.step != "done"
                    && c.step != "wont_do"
                    && deps_satisfied(&c.id)
            })
            .collect();

        // No-progress backoff: a card that just had a clean-but-unproductive
        // completion (worker exited without calling complete_step /
        // finish_card / wont_do_card -- see `pipeline::NO_PROGRESS_KIND` /
        // `handle_worker_done`) waits an increasing interval before the next
        // respawn attempt instead of being redispatched on the very next
        // tick. Only cards with prior worker history can have a no-progress
        // streak, so this only costs a query for cards that already passed
        // every other filter above.
        let mut backing_off: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for card in &available {
            if card.last_worker_session_id.is_none() {
                continue;
            }
            // Never resume a card whose last worker is still waiting on an
            // unanswered `ask_user` question: that respawn re-asks the same
            // question on a fresh billed run every tick. Normally the card
            // is still assigned and blocked and never reaches this filter —
            // this is the backstop for a card that lost either signal.
            // Only a worker that would be resumed counts: once the card has
            // moved to another step (e.g. `review`), a question its previous
            // worker left open must not keep the next session from starting.
            if let Some(sid) = card.last_worker_session_id.as_deref()
                && state
                    .db
                    .get_session(sid)
                    .await
                    .ok()
                    .flatten()
                    .is_none_or(|s| crate::service::questions::question_parks_card(&s, card))
                && crate::service::questions::session_has_pending_question(&state.db, sid).await
            {
                backing_off.insert(card.id.as_str());
                continue;
            }
            let events = state
                .db
                .card_lifecycle_events(&card.id, 256)
                .await
                .unwrap_or_default();
            let count = pipeline::count_consecutive_no_progress(&events);
            if count == 0 {
                continue;
            }
            let Some(last_ts) = events
                .iter()
                .rev()
                .find(|e| e.kind == pipeline::NO_PROGRESS_KIND)
                .map(|e| e.ts)
            else {
                continue;
            };
            let elapsed_secs = (now.timestamp_millis() - last_ts) / 1000;
            if elapsed_secs < pipeline::no_progress_backoff_secs(count) {
                backing_off.insert(card.id.as_str());
            }
        }
        available.retain(|c| !backing_off.contains(c.id.as_str()));
        // Finish before starting: a card waiting on its independent review
        // takes a free slot ahead of new backlog work. Ordering by priority
        // alone let a steady backlog starve every review, so finished work
        // sat in `review` with no reviewer ever spawned. Stable sort, so
        // priority order still holds within each group.
        available.sort_by_key(|c| c.step != crate::workflow::REVIEW_STEP);

        let slots = cap.saturating_sub(active_workers);
        tracing::debug!(
            project_id = %project.id,
            project_name = %project.name,
            active_workers = active_workers,
            available_cards = available.len(),
            slots = slots,
            "Orchestrator check: project \"{}\"",
            project.name
        );
        // A slot is used only by a worker that actually started. A card
        // that defers (its account is on a usage-limit hold, its previous
        // run is still winding down, …) must not take the slot every tick:
        // with review cards sorted first, one card waiting days for a
        // weekly reset otherwise kept every other card from starting.
        let mut started = 0usize;
        for card in &available {
            if started >= slots {
                break;
            }
            // A card whose handoff was counted in `active_workers` already
            // holds a slot. Starting its next worker (the reviewer, once the
            // old run is gone) hands that slot over instead of taking the
            // spare one a second time; this stays correct if the old run
            // exited after the occupancy snapshot above.
            let holds_slot = handed_off.contains(&card.id);
            match spawn_worker_for_card(state, project, card).await {
                Ok(true) => {
                    if holds_slot {
                        crate::worker::handoff::release(
                            state.session_manager.handoff_scope(),
                            &card.id,
                        );
                    } else {
                        started += 1;
                    }
                }
                Ok(false) => {}
                // A failed dispatch still used the slot for this tick: it
                // made a session and counts toward the crash block, and
                // moving on would do the same for every other card at once.
                Err(e) => {
                    if holds_slot {
                        crate::worker::handoff::release(
                            state.session_manager.handoff_scope(),
                            &card.id,
                        );
                    } else {
                        started += 1;
                    }
                    tracing::error!(
                        project_id = %project.id,
                        card_id = %card.id,
                        "Failed to spawn worker for card: {e}"
                    );
                }
            }
        }

        // Check for worker sessions with pending inter-worker messages
        // that finished but weren't re-spawned. The per-session lock makes
        // this idempotent: if a parallel tick or completion handler is
        // already mid-respawn, our check-and-act sees is_running == true
        // and skips. This is the SINGLE respawn path for inter-worker
        // messages — handle_worker_done deliberately does not duplicate it.
        if project.worker_communication {
            let worker_sessions = state
                .db
                .list_worker_sessions_by_project(&project.id)
                .await
                .unwrap_or_default();
            for ws in &worker_sessions {
                // A sealed session can never run again: `send_message_locked`
                // refuses it, but only after a token, a config file and a
                // prompt event had already been written for it.
                if ws.sealed_at.is_some() {
                    continue;
                }
                let lock = state.session_manager.lock_session(&ws.id).await;
                if state.session_manager.is_running(&ws.id).await {
                    continue;
                }
                let events = state.db.events_tail(&ws.id, 20).await.unwrap_or_default();
                if events.is_empty() {
                    continue;
                }

                // Bookkeeping markers appended after the message (a resume
                // writes `auto-pause-cleared` to every card's last worker
                // session, a limit stop writes its own) say nothing about
                // whether the agent answered: look past them to the last
                // event that is part of the conversation.
                let Some(last) = events.iter().rev().find(|e| {
                    e.kind == "user" || e.kind == "interrupt" || e.kind.starts_with("agent-")
                }) else {
                    continue;
                };
                // If that is a worker-communication user message, the agent
                // never got a chance to respond — re-spawn it
                if last.kind != "user" {
                    continue;
                }
                let data = match serde_json::from_str::<serde_json::Value>(&last.data) {
                    Ok(d) => d,
                    Err(_) => continue,
                };
                let source = data.get("source").and_then(|v| v.as_str()).unwrap_or("");
                if !matches!(
                    source,
                    "worker-communication"
                        | "worker-finding"
                        | "worker-message"
                        | "worker-notification"
                ) {
                    continue;
                }
                let text = data
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                tracing::info!(
                    session_id = %ws.id,
                    "Orchestrator: found pending worker message, resuming session"
                );

                let session_project_id = ws.project_id.clone();
                let mcp_token = state
                    .mcp_tokens
                    .issue_token(ws.id.clone(), session_project_id)
                    .await;
                let folder_path = state
                    .db
                    .get_folder(&ws.folder_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|f| f.path)
                    .unwrap_or_default();
                // Reuse the card's existing worktree if isolation is on.
                let working_dir =
                    if let (Some(proj_id), Some(card_id)) = (&ws.project_id, &ws.card_id) {
                        let isolation = state
                            .db
                            .get_project(proj_id)
                            .await
                            .ok()
                            .flatten()
                            .map(|p| p.worktree_isolation)
                            .unwrap_or(false);
                        crate::worker::worktree::ensure_worktree(
                            &folder_path,
                            card_id,
                            isolation,
                            &ws.id,
                            &state.db,
                        )
                        .await
                    } else {
                        folder_path
                    };
                let mcp_config_path = mcp_server::write_mcp_config(
                    &state.config.data_dir,
                    &ws.id,
                    state.config.port,
                    &mcp_token,
                )
                .ok()
                .map(|p| p.to_string_lossy().to_string());

                let prompt = format!(
                    "IMPORTANT: You have a message from another worker that requires your response. \
                     You MUST acknowledge and respond:\n\n{}",
                    text
                );
                let _ = state
                    .db
                    .append_event(&ws.id, "user", serde_json::json!({ "text": prompt }))
                    .await;

                let config = SpawnConfig {
                    model: "default".into(),
                    effort: None,
                    working_dir,
                    mcp_config_path,
                    env: Default::default(),
                    permission_mode: None, // host default: enforced unless the bypass setting is on
                    timeout_ms: None,
                    metadata: serde_json::json!({ "worker": true, "inter_worker_followup": true }),
                    system_prompt_suffix: None,
                    system_prompt_override: None,
                    // Populated in SessionManager::final_config from the plugin registry.
                    extra_allowed_tools: Vec::new(),
                    extra_disallowed_tools: Vec::new(),
                    // Set from the session row in SessionManager::final_config.
                    is_worker: false,
                    is_pre_hatcher: false,
                };

                if let Err(e) = state
                    .session_manager
                    .send_message_locked(
                        &lock,
                        crate::provider::message::UserMessage::from_text(prompt),
                        &state.db,
                        &state.broadcaster,
                        config,
                    )
                    .await
                {
                    tracing::error!(session_id = %ws.id, "Failed to resume for pending message: {e}");
                    // No run was started: take back the token and config
                    // issued for it above.
                    mcp_server::delete_mcp_config(&state.config.data_dir, &ws.id);
                    state.mcp_tokens.revoke_by_session(&ws.id).await;
                }
            }
        }
    }
}

/// The session whose work a reviewer verifies: the one that most recently
/// handed the card INTO review (its `step-change` event, which stays in that
/// session's log even after the card moves on and `sever_worker_resume_link`
/// nulls its `worker_step`). `reviewer` excludes the reviewer's own session.
async fn reviewed_session_id(
    state: &Arc<AppState>,
    card_id: &str,
    reviewer: Option<&str>,
) -> Option<String> {
    state
        .db
        .card_lifecycle_events(card_id, 256)
        .await
        .unwrap_or_default()
        .into_iter()
        .rev()
        .find(|e| {
            e.kind == "step-change"
                && Some(e.session_id.as_str()) != reviewer
                && serde_json::from_str::<serde_json::Value>(&e.data)
                    .ok()
                    .and_then(|d| d.get("to").and_then(|t| t.as_str()).map(str::to_owned))
                    .as_deref()
                    == Some(crate::workflow::REVIEW_STEP)
        })
        .map(|e| e.session_id)
}

/// Preferred review model before availability is checked: card, project
/// reviewer, project model, then the implementer's most recent model.
async fn preferred_reviewer_model(
    state: &Arc<AppState>,
    project: &Project,
    card: &Card,
) -> anyhow::Result<Option<String>> {
    let not_auto = |m: &String| !crate::provider::is_auto_model(m);
    let configured = card
        .model
        .clone()
        .filter(not_auto)
        .or_else(|| project.review_model.clone().filter(not_auto))
        .or_else(|| project.model.clone().filter(not_auto));
    if configured.is_some() {
        return Ok(configured);
    }
    if let Some(reviewed) = reviewed_session_id(state, &card.id, None).await
        && let Some(session) = state.db.get_session(&reviewed).await?
        && let Some(model) = session.model.filter(not_auto)
    {
        return Ok(Some(model));
    }
    effective_worker_model(
        state,
        None,
        project
            .review_effort
            .as_deref()
            .or(project.effort.as_deref())
            .or(Some("medium")),
    )
    .await
}

/// Resolve inherited defaults before creating a worker, so availability
/// decisions apply to the concrete model the manager will receive.
async fn effective_worker_model(
    state: &Arc<AppState>,
    model: Option<String>,
    effort: Option<&str>,
) -> anyhow::Result<Option<String>> {
    if let Some(model) = model.filter(|m| !crate::provider::is_auto_model(m)) {
        return Ok(Some(model));
    }
    if let Some(model) = crate::routes::settings::default_model_setting(state).await {
        return Ok(Some(model));
    }
    let candidates = state
        .provider_registry
        .auto_model_candidates_for_db(&state.db)
        .await?;
    Ok(crate::provider::resolve_auto_model(&candidates, effort, true).ok())
}

/// Reviews must never run on an unavailable default, even when the card's
/// cost-based auto-switch is off. The shared resolver preserves capability.
#[cfg(test)]
async fn reviewer_model(state: &Arc<AppState>, project: &Project, card: &Card) -> Option<String> {
    let model = preferred_reviewer_model(state, project, card)
        .await
        .unwrap()?;
    state
        .provider_registry
        .resolve_available_model(
            &state.db,
            &model,
            crate::provider::availability::FailoverPolicy::Review,
        )
        .await
        .ok()
}

/// Spawn or resume one worker after availability preflight.
/// 1. Resolve the project folder.
/// 2. Create a worker session (is_worker=true, project_id, card_id).
/// 3. Issue an MCP bearer token scoped to the session/project.
/// 4. Write the per-session MCP config file.
/// 5. Build the worker prompt from `pipeline::build_worker_prompt`.
/// 6. Acquire the per-session lock and call `send_message_locked` with
///    the prompt. The lock is uncontested for a fresh uuid but routes us
///    through the single, proof-token-protected dispatch entry point.
/// 7. Update `card.worker_session_id` to point at the new session.
///
/// Returns `Ok(true)` when a worker was dispatched and `Ok(false)` when the
/// card was left for a later tick (nothing claimed, no slot used).
async fn spawn_worker_for_card(
    state: &Arc<AppState>,
    project: &Project,
    card: &Card,
) -> anyhow::Result<bool> {
    // 1. Get folder
    let folder = state
        .db
        .get_folder(&project.folder_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("folder not found: {}", project.folder_id))?;

    // 1.5 INVARIANT: at most one live agent run per card.
    //
    // The card row cannot answer this on its own. `worker_session_id` names
    // the current claim, but the terminal MCP tools (`complete_step`,
    // `finish_card`, `wont_do_card`) release the claim from *inside* a live
    // turn and lean on `AgentProvider::shutdown_after_turn` to wind the agent
    // down. Between that release and the run actually ending, the card looks
    // unassigned while an agent is still streaming — and because those tools
    // also advance the step, the resume filter below no longer matches that
    // session, so we would mint a brand-new one and end up with two
    // concurrent agents on one card.
    //
    // Checked here, before any session is created or claimed, so bailing out
    // costs nothing and leaves `last_worker_session_id` pointing at the run
    // that is actually still going. Serialisation comes from `SPAWN_GATE`,
    // which `check_and_spawn_workers_at` — the sole caller — holds for the
    // whole pass, so no other spawn path can slip in between this check and
    // the dispatch below.
    for sibling in state
        .db
        .list_worker_sessions_by_card(&card.id)
        .await
        .unwrap_or_default()
    {
        if state.session_manager.is_running(&sibling.id).await {
            tracing::debug!(
                card_id = %card.id,
                running_session_id = %sibling.id,
                "Card already has a running worker; deferring spawn to a later tick"
            );
            return Ok(false);
        }
    }

    let now = chrono::Utc::now().to_rfc3339();

    // The step the worker will actually run. Cards picked up from the
    // intake step are advanced to the workflow's second step (the first
    // one a worker performs) as part of the claim below.
    let workflow_steps =
        crate::workflow::steps_for_card(&card.workflow, &card.step, project.review_enabled);
    let new_step = if card.step == "backlog" || card.step == "todo" {
        workflow_steps.get(1).cloned()
    } else {
        None
    };
    let effective_step = new_step.clone().unwrap_or_else(|| card.step.clone());

    let is_review = effective_step == crate::workflow::REVIEW_STEP;
    let previous = match card.last_worker_session_id.as_deref() {
        Some(id) => state.db.get_session(id).await?.filter(|session| {
            session.is_worker
                && session.card_id.as_deref() == Some(card.id.as_str())
                && session.worker_step.as_deref() == Some(effective_step.as_str())
                && session.sealed_at.is_none()
        }),
        None => None,
    };
    let configured_effort = if is_review {
        project.review_effort.as_deref()
    } else {
        card.effort.as_deref()
    }
    .or(project.effort.as_deref());

    // Final dispatch checks eligibility again under the session lock.
    let availability = state
        .provider_registry
        .availability_snapshot(&state.db)
        .await?;
    let policy = if is_review {
        FailoverPolicy::Review
    } else if mcp_server::autoswitch_enabled(card.model_autoswitch, true) {
        FailoverPolicy::EquivalentProviders
    } else {
        availability.settings.policy()
    };
    let preferred = if is_review {
        preferred_reviewer_model(state, project, card).await?
    } else {
        effective_worker_model(
            state,
            previous
                .as_ref()
                .and_then(|session| session.model.clone())
                .or_else(|| card.model.clone())
                .or_else(|| project.model.clone()),
            previous
                .as_ref()
                .and_then(|session| session.effort.as_deref())
                .or(configured_effort)
                .or(Some("medium")),
        )
        .await?
    };
    let resolved = preferred.as_deref().map(|model| {
        availability.resolve_with_requirements(
            &state.provider_registry,
            model,
            policy,
            ModelRequirements {
                tools: true,
                reasoning: configured_effort.is_some()
                    || previous
                        .as_ref()
                        .is_some_and(|session| session.effort.is_some()),
                ..Default::default()
            },
        )
    });
    let resolved_model = match resolved {
        Some(Ok(model)) => model,
        unavailable => {
            let reason = match unavailable {
                Some(Err(error)) if error.retry_at.is_some() => {
                    if let Some(hold) = state
                        .provider_registry
                        .rate_limits
                        .hold_for(Some(&error.model), chrono::Utc::now())
                    {
                        defer_for_limit(state, &project.id, card, &hold);
                    }
                    return Ok(false);
                }
                Some(Err(error)) => error.message,
                _ => "No available model is configured.".into(),
            };
            let role = if is_review { "review" } else { "worker" };
            state
                .db
                .update_card(
                    &card.id,
                    UpdateCard {
                        blocked: Some(true),
                        block_reason: Some(Some(format!(
                            "No available equivalent {role} model. {reason} Enable an account or choose an available model, then unblock this card."
                        ))),
                        updated_at: Some(now.clone()),
                        ..Default::default()
                    },
                )
                .await?;
            broadcast_card_update(state, &card.id, &project.id);
            return Ok(false);
        }
    };

    // 2. Reuse a same-step worker even if it never got a conversation.
    // Ordinary worker failover starts a fresh session when its pinned model
    // becomes unavailable. A reviewer can reuse its session and switch to
    // the current preferred model while preserving the card's review history.
    let previous = previous.filter(|session| {
        is_review
            || session
                .model
                .as_deref()
                .filter(|model| !crate::provider::is_auto_model(model))
                .is_none_or(|model| {
                    crate::provider::availability::canonical(model) == resolved_model
                })
    });
    let (session, is_resume, created_now) = match previous {
        Some(previous) => {
            // A pending handover also carries context for a resumed worker.
            let is_resume =
                previous.conversation_id.is_some() || previous.pending_handover_doc.is_some();
            tracing::debug!(session_id = %previous.id, card_id = %card.id, is_resume,
                "Reusing previous worker session for card");
            (previous, is_resume, false)
        }
        None => {
            // A review gets its own session when the card first enters the step.
            // Resolve the card's selected library prompt (if any) into a body
            // and stamp both the body and the reference onto the fresh worker
            // session. Card selection is applied here, at spawn. A stale name
            // (prompt since deleted) shouldn't block the whole card, so log
            // and fall through with no prompt rather than erroring out.
            let prompt_name = if is_review {
                match state
                    .db
                    .get_system_prompt_by_name(crate::workflow::REVIEW_STEP)
                    .await
                {
                    Ok(Some(p)) => Some(p.name),
                    _ => None,
                }
            } else {
                card.system_prompt_name.clone()
            };
            let (worker_system_prompt, worker_system_prompt_name) = match state
                .db
                .resolve_system_prompt(prompt_name.as_deref())
                .await
            {
                Ok(Some((name, body))) => (Some(body), Some(name)),
                Ok(None) => (None, None),
                Err(e) => {
                    tracing::warn!(
                        card_id = %card.id,
                        "Card system prompt could not be resolved, spawning worker without it: {e}"
                    );
                    (None, None)
                }
            };
            let role = if is_review { "review" } else { "worker" };
            let session = state
                .db
                .create_session(NewSession {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: format!("{role}: {}", card.title),
                    folder_id: project.folder_id.clone(),
                    model: Some(resolved_model.clone()),
                    // Default to medium effort when neither the card nor the
                    // project sets one -- unset effort otherwise falls through
                    // to the provider's own default (high thinking on capable
                    // models), which measurably doubles worker output tokens.
                    effort: Some(configured_effort.unwrap_or("medium").into()),
                    is_worker: true,
                    project_id: Some(project.id.clone()),
                    card_id: Some(card.id.clone()),
                    conversation_id: None,
                    created_at: now.clone(),
                    last_activity: now.clone(),
                    worker_step: Some(effective_step.clone()),
                    // Owner: workers have no authed user in scope; inherit the
                    // sole-user fallback (multi-user installs stay NULL).
                    // Carry the card's explicit auto-switch choice onto the
                    // worker row. NULL inherits the worker default (ON), so we
                    // only need to propagate a card-level override.
                    model_autoswitch: card.model_autoswitch,
                    system_prompt: worker_system_prompt,
                    system_prompt_name: worker_system_prompt_name,
                    user_id: state.db.resolve_spawned_session_owner(None).await,
                    ..Default::default()
                })
                .await?;
            tracing::info!(
                session_id = %session.id,
                card_id = %card.id,
                project_id = %project.id,
                "Created worker session for card \"{}\"",
                card.title
            );
            (session, false, true)
        }
    };
    // Review retries follow the current preference. Older worker rows may
    // also have an unresolved model. Persist the concrete selection in both
    // cases so the assignment and actual dispatch agree.
    let (model_update, is_resume) = if session.model.as_deref() != Some(resolved_model.as_str()) {
        let account_of = |model: &str| {
            let (provider, rest) =
                crate::provider::registry::ProviderRegistry::parse_model_id(model, "claude");
            let (_, account) = crate::provider::registry::split_model_account(&rest);
            (provider, account.map(str::to_owned))
        };
        let new_account = session.model.as_deref().is_none_or(|model| {
            crate::provider::is_auto_model(model)
                || account_of(model) != account_of(&resolved_model)
        });
        let update = crate::db::models::UpdateSession {
            model: Some(Some(resolved_model.clone())),
            conversation_id: new_account.then_some(None),
            ..Default::default()
        };
        (Some(update), is_resume && !new_account)
    } else {
        (None, is_resume)
    };
    let session_id = session.id.clone();

    // Claim the card BEFORE dispatching the agent. The conditional claim
    // (WHERE worker_session_id IS NULL) is what makes concurrent spawn
    // paths safe: whoever loses the claim must not start an agent. If it's
    // the card's intake step, advance it to the workflow's second step (the
    // first one a worker actually performs).
    let claimed = state
        .db
        .claim_card_for_worker(&card.id, &session_id, Some(&card.step), new_step, &now)
        .await?;
    if !claimed {
        tracing::info!(
            card_id = %card.id,
            session_id = %session_id,
            "Card already claimed by another worker; skipping spawn"
        );
        // Only a freshly-minted session is ours to discard; a resumed one
        // predates this spawn attempt and keeps its history.
        if created_now {
            let _ = state.db.delete_session(&session_id).await;
        }
        return Ok(false);
    }
    // The card is being dispatched: whatever limit it was waiting on is over.
    if crate::provider::rate_limits::clear_card_wait(&state.db, &card.id) {
        broadcast_project_update(state, &project.id);
    }
    // Any exit between here and a successful dispatch must release the
    // claim, or the card points at a session that never ran an agent and
    // is skipped by every future tick.
    let release_claim = |reason: &'static str| {
        let db = state.db.clone();
        let card_id = card.id.to_string();
        let session_id = session_id.clone();
        async move {
            // Only our own claim: never wipe one another path has taken.
            let released = db.clear_card_worker_if_matches(&card_id, &session_id).await;
            if let Err(e) = released {
                tracing::error!(card_id = %card_id, "Failed to release claim after {reason}: {e}");
            }
        }
    };

    // Repeated worker crashes are caught at completion time, not here:
    // `maybe_block_card_after_crash` in server.rs's completion listener
    // blocks the card once its lifecycle events show
    // `BLOCK_AFTER_CRASHES` consecutive non-excluded crashes. The
    // `!c.blocked` filter in `check_and_spawn_workers` then skips the
    // spawn next tick.

    // 3. Hook: mcp.token.issue.before
    let token_hook = state.plugins.dispatch(
        "mcp.token.issue.before",
        serde_json::json!({ "sessionId": &session_id, "projectId": &project.id, "role": "worker" }),
    ).await;
    if token_hook.is_cancelled() {
        tracing::info!(session_id = %session_id, "mcp.token.issue.before cancelled by plugin");
        release_claim("token hook cancel").await;
        return Ok(false);
    }

    let mcp_token = state
        .mcp_tokens
        .issue_token(session_id.clone(), Some(project.id.clone()))
        .await;

    // Hook: mcp.token.issue.after
    state
        .plugins
        .dispatch(
            "mcp.token.issue.after",
            serde_json::json!({ "sessionId": &session_id, "projectId": &project.id }),
        )
        .await;

    // 4. Hook: mcp.config.write.before
    let config_hook = state
        .plugins
        .dispatch(
            "mcp.config.write.before",
            serde_json::json!({ "sessionId": &session_id, "port": state.config.port }),
        )
        .await;
    if config_hook.is_cancelled() {
        tracing::info!(session_id = %session_id, "mcp.config.write.before cancelled by plugin");
        release_claim("config hook cancel").await;
        return Ok(false);
    }

    let mcp_config_path = match mcp_server::write_mcp_config(
        &state.config.data_dir,
        &session_id,
        state.config.port,
        &mcp_token,
    ) {
        Ok(path) => path,
        Err(e) => {
            release_claim("mcp config write failure").await;
            return Err(e);
        }
    };

    // Hook: mcp.config.write.after
    state
        .plugins
        .dispatch(
            "mcp.config.write.after",
            serde_json::json!({ "sessionId": &session_id }),
        )
        .await;

    // 5. Build worker prompt. The card's workflow is baked in at create
    // time, so it always carries a concrete id and the per-step prompt
    // doesn't need to consult the project as a fallback. `workflow_steps`
    // was computed above, before the claim.
    //
    // A resumed session gets a short "pick up where you left off" prompt
    // instead — the full assignment prompt is already in its restored
    // conversation, so we skip the instruction lookup + codebase scan too.
    let prompt = if is_resume {
        let base = pipeline::build_worker_resume_prompt(card, &effective_step);
        // Tell the agent why its last turn ended when it was not its own
        // doing: commands it had running are gone and it cannot know.
        match resume_preamble(state, &session_id).await {
            Some(preamble) => format!("{preamble}\n\n{base}"),
            None => base,
        }
    } else {
        // Per-project additional step instructions, if the user set any in
        // the edit-project modal. A lookup failure must not block the spawn;
        // we fall back to no extras. Keyed by the step the worker actually
        // runs: `card` is the pre-claim snapshot, still on `backlog` for a
        // freshly picked-up card.
        let extra_step_instructions = state
            .db
            .get_project_workflow_instruction(&project.id, &card.workflow, &effective_step)
            .await
            .unwrap_or_else(|err| {
                tracing::warn!(error = %err, "failed to load project workflow instructions");
                None
            });
        // Scan the project folder once to give the worker a compact codebase map
        // (top-level layout + likely-relevant files + their symbol outlines) up
        // front, so it doesn't burn its opening turns — each of which re-reads
        // the whole context — re-discovering the repo. Best-effort: an
        // unreadable folder just yields no map.
        let codebase_context = {
            let root = std::path::Path::new(&folder.path);
            let files = pipeline::scan_project_files(root);
            let mut ctx = pipeline::build_codebase_context(&files, card);
            if let Some(outlines) = pipeline::build_relevant_outlines(root, &files, card) {
                ctx = Some(match ctx {
                    Some(map) => format!("{map}\n{outlines}"),
                    None => outlines,
                });
            }
            ctx
        };
        // A reviewer is pointed at the session whose work it verifies.
        let reviewed_session_id = if effective_step == crate::workflow::REVIEW_STEP {
            reviewed_session_id(state, &card.id, Some(session_id.as_str())).await
        } else {
            None
        };
        pipeline::build_worker_prompt(
            project,
            card,
            &effective_step,
            &workflow_steps,
            card.handoff_context.as_deref(),
            reviewed_session_id.as_deref(),
            extra_step_instructions.as_deref(),
            codebase_context.as_deref(),
        )
    };

    // 6. Build spawn config and send message
    let config = SpawnConfig {
        model: resolved_model,
        effort: session.effort.clone(),
        working_dir: crate::worker::worktree::ensure_worktree(
            &folder.path,
            &card.id,
            project.worktree_isolation,
            &session_id,
            &state.db,
        )
        .await,
        mcp_config_path: Some(mcp_config_path.to_string_lossy().to_string()),
        env: Default::default(),
        permission_mode: None, // host default: enforced unless the bypass setting is on
        timeout_ms: None,
        metadata: serde_json::json!({
            "worker": true,
            "project_id": project.id,
            "card_id": card.id,
        }),
        system_prompt_suffix: None,
        system_prompt_override: None,
        // Populated in SessionManager::final_config from the plugin registry.
        extra_allowed_tools: Vec::new(),
        extra_disallowed_tools: Vec::new(),
        // Set from the session row in SessionManager::final_config.
        is_worker: false,
        is_pre_hatcher: false,
    };

    // The lock is uncontested for a brand-new uuid; we acquire it anyway
    // so `send_message_locked` is the single dispatch entry point. For a
    // RESUMED session the lock is real: the session may be mid-run on an
    // inter-worker follow-up, in which case we must not inject a resume
    // turn into the live agent — release the claim and let a later tick
    // retry once it winds down.
    let lock = state.session_manager.lock_session(&session_id).await;
    if !created_now && state.session_manager.is_running(&session_id).await {
        drop(lock);
        tracing::info!(
            session_id = %session_id,
            card_id = %card.id,
            "Resume target is mid-run; releasing claim until it finishes"
        );
        release_claim("resume target still running").await;
        return Ok(false);
    }
    // A worker that ended its turn waiting on its own background task isn't
    // stalled: the task's exit report wakes it. Resuming it now would only
    // re-prompt an agent with nothing to do yet.
    if !created_now && state.background.has_running_for_session(&session_id) {
        drop(lock);
        tracing::debug!(
            session_id = %session_id,
            card_id = %card.id,
            "Resume target is waiting on a background task; releasing claim"
        );
        release_claim("resume target has a running background task").await;
        return Ok(false);
    }
    if let Some(update) = model_update {
        let updated = state
            .db
            .update_session(&session_id, update)
            .await
            .and_then(|session| {
                session.ok_or_else(|| anyhow::anyhow!("worker session disappeared: {session_id}"))
            });
        if let Err(error) = updated {
            drop(lock);
            release_claim("worker model update failed").await;
            return Err(error);
        }
    }
    // Record this run in the card's history. Opened only now — every
    // early return above released the claim without running anything —
    // and closed by whatever ends the run (terminal MCP tool, completion
    // listener, user stop/move). Opening also closes any run on the card
    // whose end was never observed, as `superseded`.
    let role = if effective_step == crate::workflow::REVIEW_STEP {
        "review"
    } else {
        "work"
    };
    if let Err(e) = state
        .db
        .open_card_run(
            &card.id,
            &session_id,
            crate::db::crud::CardRunStart {
                step: effective_step.clone(),
                role: role.to_string(),
                model: Some(config.model.clone()),
            },
            &now,
        )
        .await
    {
        tracing::warn!(card_id = %card.id, session_id = %session_id, "Failed to record card run: {e}");
    }
    let dispatched = crate::worker::handoff::launching(
        &card.project_id,
        &card.id,
        state.session_manager.send_message_locked(
            &lock,
            crate::provider::message::UserMessage::from_text(prompt),
            &state.db,
            &state.broadcaster,
            config,
        ),
    )
    .await;
    drop(lock);
    if let Err(e) = dispatched {
        // No agent is running — release the claim so the next tick can
        // retry the card instead of treating it as actively worked. A
        // dispatch failure (dead model, deleted account, uninstalled
        // provider) never produces a real agent run, so nothing else
        // records it as a crash. Without a synthetic `agent-end` here,
        // `count_consecutive_crashes` never sees it, `maybe_block_card_
        // after_crash` never fires, and the card silently respawns
        // forever instead of getting blocked once it keeps failing.
        let crash_data = serde_json::json!({
            "status": "crashed",
            "reason": "dispatch-failure",
            "stderr": e.to_string(),
        });
        if let Ok(ev) = state
            .db
            .append_event(&session_id, "agent-end", crash_data.clone())
            .await
        {
            state.broadcaster.broadcast(WsEvent {
                event_type: "event".into(),
                session_id: session_id.clone(),
                data: serde_json::json!({
                    "id": ev.id,
                    "seq": ev.seq,
                    "ts": ev.ts,
                    "kind": ev.kind,
                    "data": crash_data,
                }),
            });
        }
        let _ = state
            .db
            .close_card_run(&card.id, &session_id, "crashed", Some(e.to_string()))
            .await;
        release_claim("dispatch failure").await;
        maybe_block_card_after_crash(state, &card.id, Some(&e.to_string())).await;
        broadcast_card_update(state, &card.id, &project.id);
        return Err(e);
    }

    tracing::info!(
        session_id = %session_id,
        card_id = %card.id,
        "Worker spawned and card assigned"
    );

    // The card's previous worker session worked a different step (or was
    // otherwise not resumable — a resumable one would BE this session), so
    // nothing can ever run in it for this card again: seal it. Background
    // task: sealing waits for that session's lock, which its completion
    // handler may still hold.
    if let Some(prev) = card.last_worker_session_id.clone()
        && prev != session_id
    {
        let state = state.clone();
        let card_id = card.id.clone();
        let step = effective_step.clone();
        tokio::spawn(async move {
            let Ok(Some(prev_session)) = state.db.get_session(&prev).await else {
                return;
            };
            if prev_session.is_worker
                && prev_session.sealed_at.is_none()
                && prev_session.card_id.as_deref() == Some(card_id.as_str())
                && prev_session.worker_step.as_deref() != Some(step.as_str())
            {
                seal_worker_session(&state, &prev, None).await;
            }
        });
    }

    // Broadcast card update to project page
    broadcast_card_update(state, &card.id, &project.id);

    Ok(true)
}

/// Hard-cancel the worker assigned to `card_id`, if any, because an
/// external action (drag-drop, MCP `move_card_to_*`, etc.) made its
/// current task obsolete.
///
/// The atomic card update is the caller's job; this helper only:
/// 1. fires a cancel through every registered provider, then
/// 2. waits for the streaming task to actually wind down so the
///    synthetic `Crashed { reason: "interrupted" }` event lands before
///    we return.
///
/// Why wait: without it, the cancel's completion listener fires later
/// and runs `clear_card_worker_if_matches(card_id, session_id)`. With
/// the caller having already cleared the ref in the same atomic update,
/// the conditional-clear becomes a no-op (the values no longer match),
/// so the orchestrator's next 5s tick is free to spawn a replacement
/// for the new step without the listener clobbering its assignment.
///
/// Auto-pause is also skipped: the synthetic Crashed event carries
/// `reason: "interrupted"`, which `pipeline::count_consecutive_crashes`
/// explicitly excludes.
pub async fn cancel_worker_for_card_move(state: &Arc<AppState>, session_id: &str) {
    state.session_manager.cancel_and_wait(session_id).await;
    // Also drop any persisted queued messages — the worker is going away
    // because the card moved, not because the user wants their last input
    // delivered to a fresh run.
    let _ = state.db.clear_queued_messages(session_id).await;
    // And any question it was waiting on: the run that asked is gone, and an
    // unanswered question would keep the card parked (`ask_user` block +
    // the orchestrator's pending-question backstop) so it never got a
    // worker again.
    crate::service::questions::dismiss_pending_questions(
        &state.db,
        &state.broadcaster,
        session_id,
        "card moved",
    )
    .await;
}

/// Seal a worker session whose card has moved on: terminate its agent, then
/// — under its per-session lock, so no dispatcher can be mid-decision —
/// stamp `sealed_at`, drop its queued messages and close its open run (see
/// `Db::seal_session`). From then on `send_message_locked` refuses every
/// dispatch into it. Broadcasts `session-updated` so open tabs show it.
/// `reason = None` derives it from the session's last run (see
/// `Db::seal_session`). A sealed session can never take an answer, so its
/// pending questions are dismissed too.
pub async fn seal_worker_session(state: &Arc<AppState>, session_id: &str, reason: Option<&str>) {
    state.session_manager.cancel_and_wait(session_id).await;
    let lock = state.session_manager.lock_session(session_id).await;
    let outcome = state.db.seal_session(session_id, reason).await;
    drop(lock);
    // A run that slipped in between the cancel and the seal is the last
    // one this session will ever have; end it too.
    if state.session_manager.is_running(session_id).await {
        state.session_manager.cancel_and_wait(session_id).await;
    }
    crate::service::questions::dismiss_pending_questions(
        &state.db,
        &state.broadcaster,
        session_id,
        "session sealed",
    )
    .await;
    match outcome {
        Ok(crate::db::crud::SealOutcome::Sealed { dropped_queued }) => {
            tracing::info!(
                session_id = %session_id,
                reason = ?reason,
                dropped_queued,
                "Sealed worker session (its card moved on)"
            );
            if let Ok(Some(s)) = state.db.get_session(session_id).await {
                state.broadcaster.broadcast(WsEvent {
                    event_type: "session-updated".into(),
                    session_id: session_id.to_string(),
                    data: serde_json::to_value(&s).unwrap_or(serde_json::Value::Null),
                });
            }
        }
        Ok(_) => {}
        Err(e) => tracing::error!(session_id = %session_id, "Failed to seal session: {e}"),
    }
}

/// Handle a worker session completing (called after `stream_events` finishes
/// with a Completed status).
///
/// Derives the worker intent from the event log and takes the appropriate
/// action: advance the step, finish the card, mark it won't-do, or leave it
/// as-is for user questions / continuation.
pub async fn handle_worker_done(state: &Arc<AppState>, session_id: &str) {
    // 1. Get session, find card_id
    let session = match state.db.get_session(session_id).await {
        Ok(Some(s)) => s,
        Ok(None) => {
            tracing::warn!(session_id = %session_id, "handle_worker_done: session not found");
            return;
        }
        Err(e) => {
            tracing::error!(session_id = %session_id, "handle_worker_done: db error: {e}");
            return;
        }
    };

    let card_id = match &session.card_id {
        Some(id) => id.clone(),
        None => {
            tracing::warn!(session_id = %session_id, "handle_worker_done: no card_id on session");
            return;
        }
    };

    let card = match state.db.get_card(&card_id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            tracing::warn!(card_id = %card_id, "handle_worker_done: card not found");
            return;
        }
        Err(e) => {
            tracing::error!(card_id = %card_id, "handle_worker_done: db error: {e}");
            return;
        }
    };

    let project_id = match &session.project_id {
        Some(id) => id.clone(),
        None => {
            tracing::warn!(session_id = %session_id, "handle_worker_done: no project_id");
            return;
        }
    };

    // Stale-completion guard: if the card no longer references THIS
    // session (the user moved the card, called move_card_to_done, or the
    // orchestrator already reassigned after a cancel), our intent is
    // obsolete. Acting on it would clobber a fresh assignment or
    // re-advance from a now-incorrect step. Skip the entire intent +
    // step-update block; the MCP-config / token cleanup below still
    // runs so we don't leak per-session resources.
    if card.worker_session_id.as_deref() != Some(session_id) {
        tracing::info!(
            session_id = %session_id,
            card_id = %card_id,
            current_worker = ?card.worker_session_id,
            "handle_worker_done: card reassigned, skipping intent + step update"
        );
        // Still run the resource-cleanup tail block below.
        mcp_server::delete_mcp_config(&state.config.data_dir, session_id);
        state
            .plugins
            .dispatch(
                "mcp.config.delete.after",
                serde_json::json!({ "sessionId": session_id }),
            )
            .await;
        state.mcp_tokens.revoke_by_session(session_id).await;
        state
            .plugins
            .dispatch(
                "mcp.token.revoke.after",
                serde_json::json!({ "sessionId": session_id }),
            )
            .await;
        return;
    }

    // 2. Get events, derive intent
    let events = match state.db.list_events_by_session(session_id, None).await {
        Ok(evts) => evts,
        Err(e) => {
            tracing::error!(session_id = %session_id, "handle_worker_done: failed to list events: {e}");
            return;
        }
    };

    let mut intent = scheduler::derive_worker_intent(&events);

    // `derive_worker_intent` only bounds its scan by the latest `step-change`,
    // so an `ask-user-requested` from a question the user has ALREADY answered
    // is still returned on every later turn that ends without a step change.
    // Acting on it would re-block the card with no question left to answer and
    // no path to clear it, so downgrade a stale AskUser to Continue.
    if matches!(intent, Some(WorkerIntent::AskUser { .. }))
        && !crate::service::questions::session_has_pending_question(&state.db, session_id).await
    {
        tracing::debug!(
            session_id = %session_id,
            card_id = %card_id,
            "handle_worker_done: ask-user intent already answered, treating as Continue"
        );
        intent = Some(WorkerIntent::Continue);
    }
    let now = chrono::Utc::now().to_rfc3339();
    // Projects can turn off the shared review step; advancing past the step
    // before it then lands on `done` directly.
    let review_enabled = state
        .db
        .get_project(&project_id)
        .await
        .ok()
        .flatten()
        .map(|p| p.review_enabled)
        .unwrap_or(true);

    // 3. Act on intent
    match intent {
        Some(WorkerIntent::CompleteStep { handoff_context }) => {
            // `complete_step` is a true partial handoff: advance EXACTLY ONE
            // step. We deliberately do NOT auto-jump to `done` when a worker
            // signals "step complete" — doing so would silently skip a genuine
            // intermediate stage (e.g. `review`). A worker that has finished
            // the whole card is instead steered to call `finish_card` (which
            // lands on `done` from any step) via the prompt + tool-description
            // disambiguation in build_worker_prompt / schemas.rs.
            //
            // The card's workflow is baked in at create time, so we read
            // it directly to walk the configured steps — minus the review
            // step when the project turned review off. Without this,
            // `complete_step` would skip e.g. research's
            // `research`/`summarize` stages.
            let workflow_steps =
                crate::workflow::steps_for_card(&card.workflow, &card.step, review_enabled);

            if let Some(next_step) = pipeline::find_next_step(&card.step, &workflow_steps) {
                // Advance step
                let _ = state
                    .db
                    .update_card(
                        &card_id,
                        UpdateCard {
                            step: Some(next_step.clone()),
                            handoff_context: Some(handoff_context.clone()),
                            worker_session_id: Some(None), // Clear to allow re-spawn
                            updated_at: Some(now.clone()),
                            ..Default::default()
                        },
                    )
                    .await;

                // Append step-change event
                let _ = state
                    .db
                    .append_event(
                        session_id,
                        "step-change",
                        serde_json::json!({
                            "from": card.step,
                            "to": next_step,
                            "cardId": card_id,
                        }),
                    )
                    .await;

                tracing::info!(
                    card_id = %card_id,
                    from = %card.step,
                    to = %next_step,
                    "Worker completed step, advancing"
                );
                let _ = state
                    .db
                    .close_card_run(&card_id, session_id, "advanced", handoff_context.clone())
                    .await;
            } else if !workflow_steps.iter().any(|s| s == &card.step) {
                // The card's step isn't in its workflow at all — the
                // workflow was edited underneath it (see the guard in
                // `routes::workflows::update_workflow`). Stamping `done`
                // here would skip every remaining gate and prematurely
                // unblock dependents, so leave the card exactly where it
                // is and surface the inconsistency.
                tracing::error!(
                    card_id = %card_id,
                    step = %card.step,
                    workflow = %card.workflow,
                    "Worker completed a step that is not part of the card's workflow; \
                     leaving the card in place instead of advancing it to done"
                );
            } else {
                // Last step in the workflow means the card is done
                let _ = state
                    .db
                    .update_card(
                        &card_id,
                        UpdateCard {
                            step: Some("done".into()),
                            handoff_context: Some(handoff_context.clone()),
                            worker_session_id: Some(None),
                            updated_at: Some(now),
                            ..Default::default()
                        },
                    )
                    .await;
                clear_session_todos(&state.db, &state.broadcaster, session_id).await;
                let _ = state
                    .db
                    .close_card_run(&card_id, session_id, "finished", handoff_context)
                    .await;

                tracing::info!(card_id = %card_id, "Worker completed final step, card done");
            }
        }

        Some(WorkerIntent::Finish { summary }) => {
            // Same landing rule as the `finish_card` MCP handler: a working
            // step goes to the shared review step (unless the project turned
            // review off), the review step goes to `done`.
            let target = crate::workflow::finish_target(
                &card.step,
                &crate::workflow::steps_for_card(&card.workflow, &card.step, review_enabled),
            );
            let outcome = if card.step == crate::workflow::REVIEW_STEP {
                "reviewed"
            } else {
                "finished"
            };
            let _ = state
                .db
                .close_card_run(&card_id, session_id, outcome, summary.clone())
                .await;
            // A finished review is a dead end. The completion listener holds
            // this session's lock around us, so seal directly.
            if card.step == crate::workflow::REVIEW_STEP {
                let _ = state.db.seal_session(session_id, Some("reviewed")).await;
            }
            let _ = state
                .db
                .update_card(
                    &card_id,
                    UpdateCard {
                        step: Some(target.clone()),
                        handoff_context: Some(summary.or_else(|| Some(String::new()))),
                        worker_session_id: Some(None),
                        last_worker_session_id: Some(Some(session_id.to_string())),
                        updated_at: Some(now),
                        ..Default::default()
                    },
                )
                .await;
            clear_session_todos(&state.db, &state.broadcaster, session_id).await;

            tracing::info!(card_id = %card_id, to = %target, "Worker finished card");
        }

        Some(WorkerIntent::WontDo { reason }) => {
            let _ = state
                .db
                .update_card(
                    &card_id,
                    UpdateCard {
                        step: Some("wont_do".into()),
                        block_reason: Some(Some(reason.clone())),
                        worker_session_id: Some(None),
                        updated_at: Some(now),
                        ..Default::default()
                    },
                )
                .await;
            let _ = state
                .db
                .close_card_run(&card_id, session_id, "wont_do", Some(reason.clone()))
                .await;
            clear_session_todos(&state.db, &state.broadcaster, session_id).await;

            tracing::info!(card_id = %card_id, reason = %reason, "Worker marked card as won't-do");
        }

        Some(WorkerIntent::AskUser { question }) => {
            // Leave the card assigned; the ask-user-requested event is
            // already in the log and will surface to the user through the
            // normal event stream. Block it too (idempotent with the
            // `ask_user` handler's own block) so the orchestrator's
            // `available` filter skips the card even if the watchdog does
            // clear the assignment.
            crate::service::questions::block_card_for_question(
                &state.db,
                &state.broadcaster,
                &card_id,
            )
            .await;
            tracing::info!(
                card_id = %card_id,
                "Worker asked user a question, leaving card assigned and blocked"
            );
            let _ = question; // already recorded via MCP tool
        }

        Some(WorkerIntent::Continue) | None
            if state.background.has_running_for_session(session_id) =>
        {
            // The worker ended its turn to wait on its own background task
            // (e.g. a long test run). It hasn't stalled — the task's exit
            // report resumes it — so keep the assignment and don't count
            // this turn toward the no-progress block.
            tracing::debug!(
                card_id = %card_id,
                session_id = %session_id,
                "Worker waiting on a running background task; keeping assignment"
            );
        }
        Some(WorkerIntent::Continue) | None => {
            // No special intent detected. Clear worker_session_id so the
            // orchestrator can re-spawn if needed, but stamp
            // last_worker_session_id: the card is still on the step this
            // session was working, so the re-spawn resumes this session's
            // conversation instead of starting a fresh agent.
            let _ = state
                .db
                .update_card(
                    &card_id,
                    UpdateCard {
                        worker_session_id: Some(None),
                        last_worker_session_id: Some(Some(session_id.to_string())),
                        updated_at: Some(now.clone()),
                        ..Default::default()
                    },
                )
                .await;
            // This run is over; a re-spawn resumes the session as a new run.
            let _ = state
                .db
                .close_card_run(&card_id, session_id, "stopped", None)
                .await;

            tracing::debug!(
                card_id = %card_id,
                "Worker completed with no special intent, clearing assignment"
            );

            // Money-loop defense for turns that neither crash nor advance
            // the card: without this, a worker that ends its turn without
            // calling complete_step/finish_card/wont_do_card gets resumed
            // by the very next orchestrator tick, forever, with no backoff
            // and no cap. The crash counter above never sees these —
            // the process exits cleanly — so this is a separate counter
            // (see `pipeline::count_consecutive_no_progress`).
            let _ = state
                .db
                .append_event(
                    session_id,
                    pipeline::NO_PROGRESS_KIND,
                    serde_json::json!({ "cardId": card_id, "step": card.step }),
                )
                .await;

            let no_progress_count = match state.db.card_lifecycle_events(&card_id, 256).await {
                Ok(events) => pipeline::count_consecutive_no_progress(&events),
                Err(e) => {
                    tracing::warn!(
                        card_id = %card_id,
                        "handle_worker_done: failed to load lifecycle events for no-progress check: {e}"
                    );
                    0
                }
            };

            if no_progress_count >= pipeline::BLOCK_AFTER_NO_PROGRESS {
                let reason = format!(
                    "Worker for \"{}\" ended {} turns in a row without advancing the card (no complete_step/finish_card/wont_do_card call).",
                    card.title, no_progress_count
                );
                tracing::warn!(
                    card_id = %card_id,
                    no_progress_count,
                    "Blocking card after repeated no-progress completions"
                );
                let _ = state
                    .db
                    .update_card(
                        &card_id,
                        UpdateCard {
                            blocked: Some(true),
                            block_reason: Some(Some(reason.clone())),
                            updated_at: Some(now),
                            ..Default::default()
                        },
                    )
                    .await;

                let project_name = state
                    .db
                    .get_project(&project_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.name)
                    .unwrap_or_default();
                crate::plugin::manager::notify(
                    crate::plugin::hooks::WORKER_BLOCKED_HOOK,
                    crate::plugin::notify::worker_blocked_payload(
                        &card_id,
                        &card.title,
                        &project_id,
                        &project_name,
                        &reason,
                    ),
                );
            }
        }
    }

    // Broadcast card update to project page
    broadcast_card_update(state, &card_id, &project_id);

    // Frugal-mode accountability: if this worker used a top-tier model,
    // leave a report documenting the cost, the switches, and the plan usage.
    maybe_write_expensive_model_report(state, &session, &card).await;

    // Clean up MCP config and revoke tokens
    mcp_server::delete_mcp_config(&state.config.data_dir, session_id);
    state
        .plugins
        .dispatch(
            "mcp.config.delete.after",
            serde_json::json!({ "sessionId": session_id }),
        )
        .await;

    state.mcp_tokens.revoke_by_session(session_id).await;
    state
        .plugins
        .dispatch(
            "mcp.token.revoke.after",
            serde_json::json!({ "sessionId": session_id }),
        )
        .await;

    // Inter-worker message resumption is handled by `check_and_spawn_workers`
    // (called from the completion listener after we return). Keeping it in
    // one place ensures the is_running + per-session-lock gate is the
    // single source of truth for "should this session be respawned?" —
    // otherwise the 5s orchestrator tick and this handler could both fire
    // and double-spawn.

    let _ = project_id;
}

/// Drain any persistent queued message for `session_id` and dispatch it as
/// a fresh agent run. Idempotent and lock-protected:
///
/// * If no message is queued, this is a no-op.
/// * If an agent is currently running on this session, this is a no-op —
///   the next completion will drain instead.
/// * If draining fails (e.g. spawn error), the queued message is left in
///   the queue — `drain_queued` only deletes the row once delivery
///   succeeded — so the next drain (or a manual force-send) retries it.
///
/// Called by the completion listener for every session on every completion
/// path (success, crash, interrupt) so a `send while busy` reliably
/// delivers regardless of how the in-flight run ended.
pub async fn drain_queue_for_session(
    state: &Arc<AppState>,
    session_id: &str,
) -> anyhow::Result<()> {
    let lock = state.session_manager.lock_session(session_id).await;
    let session = match state.db.get_session(session_id).await? {
        Some(s) => s,
        None => return Ok(()),
    };

    // Pause-aware: if this is a worker session whose owning project is
    // paused, do NOT drain. Pause means "stop the work"; draining here
    // would spawn a fresh agent run for a paused project the moment the
    // cancel's completion listener fires. We also drop the row so a
    // later resume doesn't re-trigger this branch with a stale message.
    if session.is_worker
        && let Some(project_id) = session.project_id.as_deref()
        && let Ok(Some(project)) = state.db.get_project(project_id).await
        && project.status != "active"
    {
        if let Ok(n) = state.db.clear_queued_messages(session_id).await
            && n > 0
        {
            tracing::info!(
                session_id = %session_id,
                project_id = %project_id,
                "drain_queue_for_session: dropping queued messages for paused project"
            );
        }
        return Ok(());
    }

    // Auth-parked: the session's last turn failed to authenticate and the
    // message is being held until a working credential shows up. Delivering
    // it now would spawn a run that 401s within seconds, re-park, and drain
    // again — a tight loop against a dead token. The row stays queued (the
    // user can still see, force or delete it) and
    // `provider::auth_recovery` drains it once the park lifts.
    if crate::provider::auth_recovery::is_parked(&state.db, session_id).await {
        tracing::debug!(
            session_id = %session_id,
            "drain_queue_for_session: holding a turn parked on an expired credential"
        );
        return Ok(());
    }

    // Limit-parked: the session's last turn ran out of quota and its
    // message is held until the provider's reset. `is_holding` lifts the
    // park itself once the hold has ended, so this drain then delivers.
    if crate::provider::limit_recovery::is_holding(state, session_id).await {
        tracing::debug!(
            session_id = %session_id,
            "drain_queue_for_session: holding a turn parked on a usage limit"
        );
        return Ok(());
    }

    // Peek at the queue so we can use the model/effort the user picked
    // when they enqueued, if any. The whole backlog drains as one turn,
    // so the newest row that set a model (and, separately, the newest
    // that set an effort) wins. Falls back to the session → card →
    // project chain. Keep the lock from this peek through dispatch so the
    // selected config and the delivered queue refer to the same state.
    let queued_peek = state
        .db
        .list_queued_messages(session_id)
        .await
        .unwrap_or_default();
    // Nothing to deliver: stop before `queued_resume_config` issues an MCP
    // token and writes a config file. This runs after every completion, right
    // behind `handle_worker_done`'s cleanup, and used to undo it each time.
    if queued_peek.is_empty() {
        return Ok(());
    }
    let config = queued_resume_config(
        state,
        &session,
        queued_peek.iter().rev().find_map(|q| q.model.clone()),
        queued_peek.iter().rev().find_map(|q| q.effort.clone()),
    )
    .await;

    state
        .session_manager
        .drain_queued_locked(
            &lock,
            &state.db,
            &state.broadcaster,
            config,
            &state.config.data_dir,
        )
        .await?;
    Ok(())
}

/// Build the `SpawnConfig` for delivering a queued message: model/effort
/// from the queue row when the user picked one at enqueue time, else the
/// session → card → project chain; plus a fresh MCP token + config.
/// Shared by the completion-listener drain and the per-message "send
/// now" force route.
pub async fn queued_resume_config(
    state: &Arc<AppState>,
    session: &crate::db::models::Session,
    queued_model: Option<String>,
    queued_effort: Option<String>,
) -> SpawnConfig {
    let session_id = session.id.as_str();
    let mut model: Option<String> = queued_model.or_else(|| session.model.clone());
    let mut effort: Option<String> = queued_effort.or_else(|| session.effort.clone());
    if model.is_none() || effort.is_none() {
        if let Some(ref card_id) = session.card_id {
            if let Ok(Some(card)) = state.db.get_card(card_id).await {
                if model.is_none() {
                    model = card.model.clone();
                }
                if effort.is_none() {
                    effort = card.effort.clone();
                }
                if model.is_none() || effort.is_none() {
                    if let Ok(Some(project)) = state.db.get_project(&card.project_id).await {
                        if model.is_none() {
                            model = project.model.clone();
                        }
                        if effort.is_none() {
                            effort = project.effort.clone();
                        }
                    }
                }
            }
        }
    }

    let folder_path = state
        .db
        .get_folder(&session.folder_id)
        .await
        .ok()
        .flatten()
        .map(|f| f.path)
        .unwrap_or_default();
    // Reuse the card's existing worktree if isolation is on — mirrors the
    // pending-worker-message resume path above.
    let working_dir =
        if let (Some(project_id), Some(card_id)) = (&session.project_id, &session.card_id) {
            let isolation = state
                .db
                .get_project(project_id)
                .await
                .ok()
                .flatten()
                .map(|p| p.worktree_isolation)
                .unwrap_or(false);
            crate::worker::worktree::ensure_worktree(
                &folder_path,
                card_id,
                isolation,
                session_id,
                &state.db,
            )
            .await
        } else {
            folder_path
        };

    let mcp_token = state
        .mcp_tokens
        .issue_token(session_id.to_string(), session.project_id.clone())
        .await;
    let mcp_config_path = mcp_server::write_mcp_config(
        &state.config.data_dir,
        session_id,
        state.config.port,
        &mcp_token,
    )
    .ok()
    .map(|p| p.to_string_lossy().to_string());

    SpawnConfig {
        model: model.unwrap_or_else(|| "default".into()),
        effort,
        working_dir,
        mcp_config_path,
        env: Default::default(),
        permission_mode: None, // host default: enforced unless the bypass setting is on
        timeout_ms: None,
        metadata: serde_json::Value::Null,
        system_prompt_suffix: None,
        system_prompt_override: None,
        // Populated in SessionManager::final_config from the plugin registry.
        extra_allowed_tools: Vec::new(),
        extra_disallowed_tools: Vec::new(),
        // Set from the session row in SessionManager::final_config.
        is_worker: false,
        is_pre_hatcher: false,
    }
}

/// After a worker crash, count consecutive crashes for the owning card
/// (across every session it has ever had) and block the CARD once we hit
/// [`pipeline::BLOCK_AFTER_CRASHES`]. The project is never touched:
/// pausing a project is user-only, and one broken card must not stall the
/// rest of the board.
///
/// This is the load-bearing defense against the 5-second
/// spawn-respawn-crash loop when something durable is broken (rate limit,
/// invalid credentials, malformed system prompt): `check_and_spawn_workers`
/// skips blocked cards. We never count crashes whose `reason` is excluded
/// by `pipeline::count_consecutive_crashes` (e.g. `"interrupted"`,
/// `"server-shutdown"`) — those aren't the agent's fault and shouldn't
/// poison the counter. Unblocking the card (`mark_card_unblocked`) resets
/// the counter.
pub async fn maybe_block_card_after_crash(
    state: &Arc<AppState>,
    card_id: &str,
    last_stderr: Option<&str>,
) {
    // Only broadcast on the transition (unblocked → blocked). `None`
    // means threshold not reached, already blocked, or card missing.
    let Some((card, reason)) = block_card_after_crash(&state.db, card_id, last_stderr).await else {
        return;
    };
    broadcast_card_update(state, &card.id, &card.project_id);
    let project_name = state
        .db
        .get_project(&card.project_id)
        .await
        .ok()
        .flatten()
        .map(|p| p.name)
        .unwrap_or_default();
    crate::plugin::manager::notify(
        crate::plugin::hooks::WORKER_BLOCKED_HOOK,
        crate::plugin::notify::worker_blocked_payload(
            &card.id,
            &card.title,
            &card.project_id,
            &project_name,
            &reason,
        ),
    );
}

/// Db-only crash-block kernel. Returns the card and its new block reason
/// iff this call just flipped the card from unblocked to blocked; the
/// wrapper above broadcasts on that transition. Factored out so the
/// integration test can drive it without standing up an `AppState`.
async fn block_card_after_crash(
    db: &crate::db::Db,
    card_id: &str,
    last_stderr: Option<&str>,
) -> Option<(Card, String)> {
    let card = db.get_card(card_id).await.ok().flatten()?;
    if card.blocked {
        // Already blocked (by a human, a pending question, or an earlier
        // crash block). Don't overwrite the reason that was set first.
        return None;
    }

    let events = match db.card_lifecycle_events(card_id, 256).await {
        Ok(e) => e,
        Err(err) => {
            tracing::warn!(card_id = %card_id, error = %err, "crash block: card_lifecycle_events failed");
            return None;
        }
    };
    let crash_count = pipeline::count_consecutive_crashes(&events);
    if crash_count < pipeline::BLOCK_AFTER_CRASHES {
        return None;
    }

    let reason = format_crash_block_reason(&card.title, crash_count, last_stderr);
    tracing::warn!(
        project_id = %card.project_id,
        card_id = %card.id,
        crash_count,
        "Blocking card after repeated worker crashes"
    );
    db.update_card(
        card_id,
        UpdateCard {
            blocked: Some(true),
            block_reason: Some(Some(reason.clone())),
            updated_at: Some(chrono::Utc::now().to_rfc3339()),
            ..Default::default()
        },
    )
    .await
    .ok()?;
    Some((card, reason))
}

/// Append a [`pipeline::PAUSE_CLEARED_KIND`] sentinel event to the most
/// recent worker session of every card in the project that has one. The
/// crash counter treats this kind as a reset marker, so the user's
/// next retry-on-resume gets a fresh [`pipeline::BLOCK_AFTER_CRASHES`]
/// attempt budget rather than failing on the first crash. Cards that
/// have never had a worker assigned have no session to anchor against
/// and are skipped — they had no crashes to count anyway.
pub async fn mark_project_resumed(db: &crate::db::Db, project_id: &str) -> anyhow::Result<()> {
    let cards = db.list_cards_by_project(project_id).await?;
    for card in cards {
        let Some(session_id) = card.last_worker_session_id.as_ref() else {
            continue;
        };
        db.append_event(
            session_id,
            pipeline::PAUSE_CLEARED_KIND,
            serde_json::json!({ "card_id": card.id }),
        )
        .await?;
    }
    Ok(())
}

/// Append a [`pipeline::PAUSE_CLEARED_KIND`] sentinel event to a single
/// card's last worker session. Both [`pipeline::count_consecutive_crashes`]
/// and [`pipeline::count_consecutive_no_progress`] treat this as a reset
/// marker, so a card a human unblocks (`restart_card_worker`, or an
/// explicit `blocked: false` PATCH) gets a fresh attempt budget instead of
/// immediately re-tripping on the very next crash or no-progress
/// completion. Cards that never had a worker assigned have no session to
/// anchor against and are skipped -- they had nothing to reset anyway.
pub async fn mark_card_unblocked(db: &crate::db::Db, card_id: &str) -> anyhow::Result<()> {
    let Some(card) = db.get_card(card_id).await? else {
        return Ok(());
    };
    let Some(session_id) = card.last_worker_session_id.as_ref() else {
        return Ok(());
    };
    db.append_event(
        session_id,
        pipeline::PAUSE_CLEARED_KIND,
        serde_json::json!({ "card_id": card.id }),
    )
    .await?;
    Ok(())
}

/// Lift a crash block without a human in the loop: clear `blocked` /
/// `block_reason` iff the card is still blocked by the crash guard (see
/// [`is_crash_block_reason`]), reset its attempt budget via
/// [`mark_card_unblocked`], and broadcast. Used by auth recovery once a
/// fresh login lands for the account the card's worker failed on. Returns
/// true iff the card was unblocked.
pub async fn clear_crash_block(state: &Arc<AppState>, card: &Card) -> bool {
    if !card.blocked
        || !card
            .block_reason
            .as_deref()
            .is_some_and(is_crash_block_reason)
    {
        return false;
    }
    let updated = state
        .db
        .update_card(
            &card.id,
            UpdateCard {
                blocked: Some(false),
                block_reason: Some(None),
                updated_at: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            },
        )
        .await;
    if let Err(e) = updated {
        tracing::warn!(card_id = %card.id, "Failed to clear crash block: {e}");
        return false;
    }
    if let Err(e) = mark_card_unblocked(&state.db, &card.id).await {
        tracing::warn!(card_id = %card.id, "Failed to reset crash counter on unblock: {e}");
    }
    broadcast_card_update(state, &card.id, &card.project_id);
    true
}

/// Whether `reason` is the one the no-progress guard writes when a worker
/// ends turn after turn without advancing its card.
pub(crate) fn is_no_progress_block_reason(reason: &str) -> bool {
    reason.starts_with("Worker for \"")
        && reason.contains(" turns in a row without advancing the card")
}

/// [`clear_crash_block`] for either automatic block: the crash guard's or
/// the no-progress guard's. Used when the failure behind the block turns
/// out to be one that lifts by itself (a usage limit). A block a person
/// set is never touched. Returns true iff the card was unblocked.
pub async fn clear_automatic_block(state: &Arc<AppState>, card: &Card) -> bool {
    let automatic = card
        .block_reason
        .as_deref()
        .is_some_and(|r| is_crash_block_reason(r) || is_no_progress_block_reason(r));
    if !card.blocked || !automatic {
        return false;
    }
    let updated = state
        .db
        .update_card(
            &card.id,
            UpdateCard {
                blocked: Some(false),
                block_reason: Some(None),
                updated_at: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            },
        )
        .await;
    if let Err(e) = updated {
        tracing::warn!(card_id = %card.id, "Failed to clear an automatic block: {e}");
        return false;
    }
    if let Err(e) = mark_card_unblocked(&state.db, &card.id).await {
        tracing::warn!(card_id = %card.id, "Failed to reset counters on unblock: {e}");
    }
    broadcast_card_update(state, &card.id, &card.project_id);
    true
}

/// Human-readable block reason shown on the card. Includes the card title
/// and a short snippet of the last crash's stderr so the user has a
/// starting point for what went wrong.
fn format_crash_block_reason(card_title: &str, crash_count: u32, stderr: Option<&str>) -> String {
    let stderr_snippet = stderr.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        // Cap at ~240 chars to keep the banner readable; rate-limit
        // notices and panic backtraces can be much longer.
        const MAX: usize = 240;
        if s.len() <= MAX {
            s.to_string()
        } else {
            let mut cut = MAX;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            format!("{}…", &s[..cut])
        }
    });
    match stderr_snippet {
        Some(snippet) => format!(
            "Worker for \"{card_title}\" crashed {crash_count} times in a row. Last error: {snippet}"
        ),
        None => format!("Worker for \"{card_title}\" crashed {crash_count} times in a row."),
    }
}

/// Whether `reason` is one [`format_crash_block_reason`] produced — i.e.
/// the card was blocked by the crash guard, not by a human or a pending
/// question.
pub(crate) fn is_crash_block_reason(reason: &str) -> bool {
    reason.starts_with("Worker for \"")
        && reason.contains("\" crashed ")
        && reason.contains(" times in a row.")
}

/// Frugal-mode accountability report. When a worker used a **top-tier**
/// model (the highest tier its provider offers, e.g. Fable for Claude), write
/// a deterministic, zero-extra-token report documenting: which models were
/// used with per-model tokens + estimated cost, every `model-switch` event's
/// rationale and chosen system prompt, and the account's plan usage. No-op
/// when only lower-tier models were used, so ordinary runs stay quiet.
async fn maybe_write_expensive_model_report(state: &Arc<AppState>, session: &Session, card: &Card) {
    use crate::provider::registry::{ProviderRegistry, split_model_account};
    use crate::routes::usage::cost::usage_cost;

    let catalog = state.provider_registry.list_all_models().await;
    // provider -> its highest advertised tier (0 = single-tier provider).
    let mut max_tier: std::collections::HashMap<String, i32> = std::collections::HashMap::new();
    for (id, m) in &catalog {
        let (prov, _) = ProviderRegistry::parse_model_id(id, "claude");
        let e = max_tier.entry(prov).or_insert(0);
        if m.tier > *e {
            *e = m.tier;
        }
    }
    // Base full id (provider:model, account stripped) -> tier, for lookups.
    let tier_of = |model: &str| -> Option<i32> {
        let (prov, rest) = ProviderRegistry::parse_model_id(model, "claude");
        let (base, _) = split_model_account(&rest);
        let base_full = format!("{prov}:{base}");
        catalog.iter().find_map(|(id, m)| {
            let (p, r) = ProviderRegistry::parse_model_id(id, "claude");
            let (b, _) = split_model_account(&r);
            (format!("{p}:{b}") == base_full).then_some(m.tier)
        })
    };

    let rows = state
        .db
        .usage_rollup_for_session(&session.id)
        .await
        .unwrap_or_default();
    if rows.is_empty() {
        return;
    }

    // Did any used model sit at its provider's top tier?
    let used_top = rows.iter().any(|r| {
        let Some(model) = r.model.as_deref() else {
            return false;
        };
        let (prov, _) = ProviderRegistry::parse_model_id(model, "claude");
        let maxt = max_tier.get(&prov).copied().unwrap_or(0);
        maxt > 0 && tier_of(model) == Some(maxt)
    });
    if !used_top {
        return;
    }

    // ── Build the report body ──────────────────────────────────────────
    let mut body = String::new();
    body.push_str(&format!(
        "Worker session `{}` used a top-tier model on this card.\n\n",
        session.id
    ));

    body.push_str("## Models Used\n\n");
    body.push_str("| Model | Tier | Input | Output | Cache rd | Cache wr | Total | Est. cost |\n");
    body.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    let mut total_cost = 0.0_f64;
    for r in &rows {
        let model = r.model.as_deref().unwrap_or("(unknown)");
        let cost = usage_cost(
            r.model.as_deref(),
            r.input_tokens,
            r.output_tokens,
            r.cache_read_tokens,
            r.cache_creation_tokens,
        );
        total_cost += cost;
        body.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | ${:.4} |\n",
            model,
            tier_of(model).map(|t| t.to_string()).unwrap_or_default(),
            r.input_tokens,
            r.output_tokens,
            r.cache_read_tokens,
            r.cache_creation_tokens,
            r.total_tokens,
            cost,
        ));
    }
    body.push_str(&format!("\n**Estimated total cost:** ${total_cost:.4}\n\n"));

    // ── Model switches ────────────────────────────────────────────────
    let events = state
        .db
        .list_events_by_session(&session.id, None)
        .await
        .unwrap_or_default();
    let switches: Vec<&crate::db::models::Event> =
        events.iter().filter(|e| e.kind == "model-switch").collect();
    body.push_str("## Model Switches\n\n");
    if switches.is_empty() {
        body.push_str("_None — the worker stayed on its starting model._\n\n");
    } else {
        for e in &switches {
            let d: serde_json::Value = serde_json::from_str(&e.data).unwrap_or_default();
            let from = d.get("from").and_then(|v| v.as_str()).unwrap_or("?");
            let to = d.get("to").and_then(|v| v.as_str()).unwrap_or("?");
            let rationale = d.get("rationale").and_then(|v| v.as_str()).unwrap_or("");
            let prompt = d
                .get("system_prompt_name")
                .and_then(|v| v.as_str())
                .map(|p| format!(" [prompt: {p}]"))
                .unwrap_or_default();
            body.push_str(&format!("- `{from}` → `{to}`{prompt}: {rationale}\n"));
        }
        body.push('\n');
    }

    // ── Plan usage (Claude only) ──────────────────────────────────────
    if let Some(model) = session.model.as_deref() {
        let (prov, rest) = ProviderRegistry::parse_model_id(model, "claude");
        if prov == "claude" {
            let (_, acct) = split_model_account(&rest);
            let key = acct
                .map(str::to_string)
                .unwrap_or_else(|| crate::accounts::claude_plan_usage::DEFAULT_KEY.to_string());
            if let Some(entry) = crate::accounts::claude_plan_usage::snapshot().get(&key)
                && let Some(usage) = &entry.usage
            {
                body.push_str("## Plan Usage at Report Time\n\n");
                let mut push_bucket =
                    |label: &str, b: &Option<crate::accounts::claude_plan_usage::PlanBucket>| {
                        if let Some(b) = b {
                            body.push_str(&format!("- {label}: {:.0}%\n", b.utilization));
                        }
                    };
                push_bucket("5-hour", &usage.five_hour);
                push_bucket("7-day (all)", &usage.seven_day);
                push_bucket("7-day Sonnet", &usage.seven_day_sonnet);
                push_bucket("7-day Opus", &usage.seven_day_opus);
                body.push('\n');
            }
        }
    }

    // ── Write the report file (same shape as write_report) ────────────
    let now = chrono::Utc::now();
    let date_folder = now.format("%Y-%m-%d").to_string();
    let reports_dir = state.config.data_dir.join("reports").join(&date_folder);
    if let Err(e) = std::fs::create_dir_all(&reports_dir) {
        tracing::warn!("expensive-model report: mkdir failed: {e}");
        return;
    }
    let title = format!("Top-Tier Model Usage — {}", card.title);
    let sanitized: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .replace(' ', "-")
        .to_lowercase();
    let sanitized = if sanitized.is_empty() {
        "top-tier-model-usage".to_string()
    } else {
        sanitized
    };
    let mut filename = format!("{sanitized}.md");
    let mut path = reports_dir.join(&filename);
    let mut counter = 1;
    while path.exists() {
        filename = format!("{sanitized}-{counter}.md");
        path = reports_dir.join(&filename);
        counter += 1;
    }
    let project_name = match &session.project_id {
        Some(pid) => state
            .db
            .get_project(pid)
            .await
            .ok()
            .flatten()
            .map(|p| p.name),
        None => None,
    };
    let mut content = format!(
        "---\ntitle: \"{title}\"\ndate: \"{}\"\nsessionId: \"{}\"",
        now.to_rfc3339(),
        session.id
    );
    if let Some(pn) = &project_name {
        content.push_str(&format!("\nprojectName: \"{pn}\""));
    }
    content.push_str(&format!("\ncardId: \"{}\"", card.id));
    content.push_str("\n---\n\n");
    content.push_str(&body);
    if let Err(e) = std::fs::write(&path, &content) {
        tracing::warn!("expensive-model report: write failed: {e}");
        return;
    }

    // Surface it in the session stream and refresh the card's report list.
    let _ = state
        .db
        .append_event(
            &session.id,
            "system",
            serde_json::json!({
                "text": format!("Report written: {title}"),
                "reportFolder": date_folder,
                "reportFile": filename,
                "cardId": card.id,
            }),
        )
        .await;
    // Re-read the card: `card` is the snapshot from the start of
    // `handle_worker_done`, before the step advance / assignment clear, and
    // sending it would put the board back on the old step.
    broadcast_card_update(state, &card.id, &card.project_id);
}

#[cfg(test)]
mod crash_block_tests {
    use super::*;
    use crate::db::Db;
    use crate::db::models::{NewCard, NewFolder, NewProject, NewSession, NewUsageEvent};

    #[test]
    fn format_crash_block_reason_includes_title_and_count() {
        let msg = format_crash_block_reason("Ship the thing", 2, None);
        assert!(msg.contains("Ship the thing"));
        assert!(msg.contains("2 times"));
        assert!(is_crash_block_reason(&msg));
        assert!(!is_crash_block_reason("Waiting on design sign-off"));
    }

    #[test]
    fn format_crash_block_reason_truncates_long_stderr() {
        let long = "x".repeat(1000);
        let msg = format_crash_block_reason("Card", 2, Some(&long));
        // The "…" marker indicates truncation occurred.
        assert!(msg.contains('…'));
        assert!(msg.len() < long.len());
        assert!(is_crash_block_reason(&msg));
    }

    #[test]
    fn format_crash_block_reason_omits_blank_stderr() {
        let msg = format_crash_block_reason("Card", 2, Some("   "));
        assert!(!msg.contains("Last error"));
    }

    /// Seed a folder, an active project `p1` (optionally with a daily
    /// spend cap), and an unblocked card `c1` in `db`.
    async fn seed_project(db: &Db, budget_usd_cents: Option<i32>) {
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp".into(),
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
            workflow: "task".into(),
            model: Some("mock:echo".into()),
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts.clone(),
            budget_usd_cents,
            budget_period: budget_usd_cents.map(|_| "daily".into()),
            worktree_isolation: false,
        })
        .await
        .unwrap();
        db.create_card(NewCard {
            id: "c1".into(),
            project_id: "p1".into(),
            title: "Add auth".into(),
            description: "".into(),
            step: "in_progress".into(),
            priority: 1,
            workflow: "task".into(),
            model: None,
            effort: None,
            blocked: false,
            block_reason: None,
            created_at: ts.clone(),
            updated_at: ts,
            system_prompt_name: None,
        })
        .await
        .unwrap();
    }

    /// Build the minimal DB state the crash-block kernel walks: the seeded
    /// project + card, and one worker session per entry in `crashes`, each
    /// with an `agent-end` crash event carrying the given `reason`/stderr.
    async fn setup_card_with_crashes(crashes: &[(&str, &str)]) -> (Db, String, String) {
        let db = Db::in_memory().unwrap();
        seed_project(&db, None).await;
        let ts = chrono::Utc::now().to_rfc3339();

        // Each crash gets its own session so the test mirrors production
        // (every spawn allocates a fresh UUID). card_id links them all to
        // c1 so `card_lifecycle_events` can join them back.
        for (i, (reason, stderr)) in crashes.iter().enumerate() {
            let sid = format!("ws{i}");
            db.create_session(NewSession {
                id: sid.clone(),
                name: format!("worker-{i}"),
                folder_id: "f1".into(),
                model: Some("mock:crash".into()),
                effort: None,
                is_worker: true,
                project_id: Some("p1".into()),
                card_id: Some("c1".into()),
                conversation_id: None,
                created_at: ts.clone(),
                last_activity: ts.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
            db.update_card(
                "c1",
                UpdateCard {
                    last_worker_session_id: Some(Some(sid.clone())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            db.append_event(
                &sid,
                "agent-end",
                serde_json::json!({
                    "status": "crashed",
                    "reason": reason,
                    "stderr": stderr,
                }),
            )
            .await
            .unwrap();
        }

        (db, "c1".into(), "p1".into())
    }

    /// The crash guard blocks the CARD and never touches the project:
    /// pausing is user-only.
    #[tokio::test]
    async fn blocks_card_not_project_after_two_process_crashes() {
        let (db, card_id, project_id) = setup_card_with_crashes(&[
            ("process exited mid-turn (code 1)", "rate limit"),
            ("process exited mid-turn (code 1)", "rate limit"),
        ])
        .await;

        let blocked = block_card_after_crash(&db, &card_id, Some("rate limit")).await;
        assert!(
            blocked.is_some(),
            "kernel should report it blocked the card"
        );

        let card = db.get_card(&card_id).await.unwrap().unwrap();
        assert!(card.blocked);
        let reason = card.block_reason.expect("block_reason set");
        assert!(
            reason.contains("Add auth"),
            "card title in reason: {reason}"
        );
        assert!(
            reason.contains("2 times"),
            "crash count in reason: {reason}"
        );
        assert!(
            reason.contains("rate limit"),
            "stderr snippet in reason: {reason}"
        );

        let project = db.get_project(&project_id).await.unwrap().unwrap();
        assert_eq!(project.status, "active", "project must never auto-pause");
        assert!(project.pause_reason.is_none());
    }

    #[tokio::test]
    async fn does_not_block_after_one_crash() {
        let (db, card_id, project_id) =
            setup_card_with_crashes(&[("process exited mid-turn (code 1)", "boom")]).await;
        assert!(block_card_after_crash(&db, &card_id, None).await.is_none());
        let card = db.get_card(&card_id).await.unwrap().unwrap();
        assert!(!card.blocked);
        let project = db.get_project(&project_id).await.unwrap().unwrap();
        assert_eq!(project.status, "active");
    }

    /// User cancellation and the startup repair both surface as crash
    /// events but MUST NOT count — they aren't agent failures. Two
    /// excluded crashes followed by one real crash must NOT block,
    /// because the consecutive count is 1.
    #[tokio::test]
    async fn does_not_block_on_excluded_reasons() {
        let (db, card_id, _) = setup_card_with_crashes(&[
            ("interrupted", ""),
            ("server-shutdown", ""),
            ("process exited mid-turn (code 1)", "boom"),
        ])
        .await;
        assert!(block_card_after_crash(&db, &card_id, None).await.is_none());
        assert!(!db.get_card(&card_id).await.unwrap().unwrap().blocked);
    }

    /// Two real crashes with an "interrupted" between them still hit the
    /// threshold — the interrupted one is skipped.
    #[tokio::test]
    async fn blocks_when_excluded_reason_is_interleaved() {
        let (db, card_id, _) = setup_card_with_crashes(&[
            ("process exited mid-turn (code 1)", "boom"),
            ("interrupted", ""),
            ("process exited mid-turn (code 1)", "boom"),
        ])
        .await;
        assert!(
            block_card_after_crash(&db, &card_id, Some("boom"))
                .await
                .is_some()
        );
    }

    /// A card that is already blocked (by a human, a pending question, or
    /// an earlier crash block) keeps its original reason.
    #[tokio::test]
    async fn does_not_overwrite_existing_block_reason() {
        let (db, card_id, _) = setup_card_with_crashes(&[
            ("process exited mid-turn (code 1)", "boom"),
            ("process exited mid-turn (code 1)", "boom"),
        ])
        .await;
        db.update_card(
            &card_id,
            UpdateCard {
                blocked: Some(true),
                block_reason: Some(Some("manual".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert!(
            block_card_after_crash(&db, &card_id, Some("boom"))
                .await
                .is_none()
        );
        let card = db.get_card(&card_id).await.unwrap().unwrap();
        assert_eq!(card.block_reason.as_deref(), Some("manual"));
    }

    /// Unblocking resets the attempt budget: the next single crash must not
    /// immediately re-block the card.
    #[tokio::test]
    async fn unblock_resets_crash_budget() {
        let (db, card_id, _) = setup_card_with_crashes(&[
            ("process exited mid-turn (code 1)", "boom"),
            ("process exited mid-turn (code 1)", "boom"),
        ])
        .await;
        assert!(block_card_after_crash(&db, &card_id, None).await.is_some());
        db.update_card(
            &card_id,
            UpdateCard {
                blocked: Some(false),
                block_reason: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        mark_card_unblocked(&db, &card_id).await.unwrap();
        db.append_event(
            "ws1",
            "agent-end",
            serde_json::json!({ "status": "crashed", "reason": "boom" }),
        )
        .await
        .unwrap();
        assert!(block_card_after_crash(&db, &card_id, None).await.is_none());
    }

    /// An over-budget project is never paused: it stays `active`, starts no
    /// new worker, and reports `budget_exhausted` in its JSON.
    #[tokio::test]
    async fn over_budget_project_stays_active_and_spawns_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        // 1-cent daily cap.
        seed_project(&state.db, Some(1)).await;
        let ts = chrono::Utc::now().to_rfc3339();
        // A chat session in the project carries the spend so the only
        // worker session afterwards would be one the orchestrator spawned.
        state
            .db
            .create_session(NewSession {
                id: "chat1".into(),
                name: "chat".into(),
                folder_id: "f1".into(),
                project_id: Some("p1".into()),
                created_at: ts.clone(),
                last_activity: ts,
                ..Default::default()
            })
            .await
            .unwrap();
        state
            .db
            .record_usage_event(NewUsageEvent {
                id: "u1".into(),
                session_id: "chat1".into(),
                ts: chrono::Utc::now().timestamp_millis(),
                input_tokens: 10_000_000,
                ..Default::default()
            })
            .await
            .unwrap();

        check_and_spawn_workers_at(&state, chrono::Utc::now()).await;

        let project = state.db.get_project("p1").await.unwrap().unwrap();
        assert_eq!(project.status, "active", "budget must never pause");
        assert!(project.pause_reason.is_none());
        let card = state.db.get_card("c1").await.unwrap().unwrap();
        assert!(card.worker_session_id.is_none(), "no worker assigned");
        assert!(
            state
                .db
                .list_worker_sessions_by_project("p1")
                .await
                .unwrap()
                .is_empty(),
            "no worker session spawned"
        );
        let json = crate::worker::budget::project_json(&state.db, &project).await;
        assert_eq!(json["budget_exhausted"], true);
        assert_eq!(json["status"], "active");
    }

    /// A reviewer that ends its turn to wait on its own background task (a
    /// multi-minute test run) is not "no progress": it keeps the card through
    /// both the turn end and a later watchdog sweep, and the turn doesn't
    /// count toward the no-progress block.
    #[tokio::test]
    async fn worker_waiting_on_background_task_keeps_card() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        seed_project(&state.db, None).await;
        let long_ago = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        state
            .db
            .create_session(NewSession {
                id: "ws1".into(),
                name: "worker".into(),
                folder_id: "f1".into(),
                is_worker: true,
                project_id: Some("p1".into()),
                card_id: Some("c1".into()),
                created_at: long_ago.clone(),
                last_activity: long_ago,
                ..Default::default()
            })
            .await
            .unwrap();
        state
            .db
            .update_card(
                "c1",
                UpdateCard {
                    worker_session_id: Some(Some("ws1".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        state.background.insert_running_for_test("ws1");

        handle_worker_done(&state, "ws1").await;
        crate::worker::watchdog::sweep_stale_card_refs(
            &state.db,
            &state.session_manager,
            &state.background,
        )
        .await;

        let card = state.db.get_card("c1").await.unwrap().unwrap();
        assert_eq!(card.worker_session_id.as_deref(), Some("ws1"));
        assert!(!card.blocked);
        let events = state.db.list_events_by_session("ws1", None).await.unwrap();
        assert!(
            !events.iter().any(|e| e.kind == pipeline::NO_PROGRESS_KIND),
            "waiting on a background task is not a no-progress turn"
        );
    }

    /// A finished card waiting in `review` takes the only free slot ahead
    /// of a higher-priority card that has not started: reviews must not
    /// starve behind a backlog, and the reviewer is a fresh `review:` session.
    #[tokio::test]
    async fn review_card_gets_the_free_slot_before_new_work() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        seed_project(&state.db, None).await;
        crate::provider::test_double::register_mock_provider(&state.provider_registry).await;
        let ts = chrono::Utc::now().to_rfc3339();
        state
            .db
            .create_card(NewCard {
                id: "c2".into(),
                project_id: "p1".into(),
                title: "Finished work".into(),
                description: "".into(),
                step: crate::workflow::REVIEW_STEP.into(),
                priority: 9,
                workflow: "task".into(),
                model: None,
                effort: None,
                blocked: false,
                block_reason: None,
                created_at: ts.clone(),
                updated_at: ts.clone(),
                system_prompt_name: None,
            })
            .await
            .unwrap();
        // The implementer that handed c2 into review.
        state
            .db
            .create_session(NewSession {
                id: "impl".into(),
                name: "worker: Finished work".into(),
                folder_id: "f1".into(),
                is_worker: true,
                project_id: Some("p1".into()),
                card_id: Some("c2".into()),
                created_at: ts.clone(),
                last_activity: ts,
                ..Default::default()
            })
            .await
            .unwrap();
        state
            .db
            .append_event(
                "impl",
                "step-change",
                serde_json::json!({ "cardId": "c2", "from": "in_progress", "to": "review" }),
            )
            .await
            .unwrap();

        check_and_spawn_workers_at(&state, chrono::Utc::now()).await;

        let spawned: Vec<_> = state
            .db
            .list_worker_sessions_by_project("p1")
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.id != "impl")
            .collect();
        assert_eq!(spawned.len(), 1, "one slot, one spawn");
        assert_eq!(spawned[0].card_id.as_deref(), Some("c2"));
        assert_eq!(spawned[0].name, "review: Finished work");
        assert_eq!(spawned[0].worker_step.as_deref(), Some("review"));
    }

    /// A card handed into `review` while its implementer still has an open
    /// question gets its reviewer anyway: the question belongs to a session
    /// that will never run this card again, so it must not hold the card.
    #[tokio::test]
    async fn review_starts_despite_the_implementers_open_question() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        seed_project(&state.db, None).await;
        crate::provider::test_double::register_mock_provider(&state.provider_registry).await;
        let ts = chrono::Utc::now().to_rfc3339();
        state
            .db
            .create_card(NewCard {
                id: "c2".into(),
                project_id: "p1".into(),
                title: "Finished work".into(),
                description: "".into(),
                step: "in_progress".into(),
                priority: 9,
                workflow: "task".into(),
                model: None,
                effort: None,
                blocked: false,
                block_reason: None,
                created_at: ts.clone(),
                updated_at: ts.clone(),
                system_prompt_name: None,
            })
            .await
            .unwrap();
        state
            .db
            .create_session(NewSession {
                id: "impl".into(),
                name: "worker: Finished work".into(),
                folder_id: "f1".into(),
                is_worker: true,
                project_id: Some("p1".into()),
                card_id: Some("c2".into()),
                worker_step: Some("in_progress".into()),
                created_at: ts.clone(),
                last_activity: ts,
                ..Default::default()
            })
            .await
            .unwrap();
        // The hand-over into review, as `finish_card` writes it: the step
        // change severs the implementer's resume link (`worker_step` NULL).
        state
            .db
            .update_card(
                "c2",
                UpdateCard {
                    step: Some(crate::workflow::REVIEW_STEP.into()),
                    last_worker_session_id: Some(Some("impl".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let implementer = state.db.get_session("impl").await.unwrap().unwrap();
        assert_eq!(implementer.worker_step, None);
        state
            .db
            .append_event(
                "impl",
                "question",
                serde_json::json!({ "questions": [{ "question": "Which way?" }] }),
            )
            .await
            .unwrap();
        assert!(crate::service::questions::session_has_pending_question(&state.db, "impl").await);

        check_and_spawn_workers_at(&state, chrono::Utc::now()).await;

        let reviewers: Vec<_> = state
            .db
            .list_worker_sessions_by_project("p1")
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.card_id.as_deref() == Some("c2") && s.id != "impl")
            .collect();
        assert_eq!(
            reviewers.len(),
            1,
            "the open question must not hold the review"
        );
        assert_eq!(reviewers[0].worker_step.as_deref(), Some("review"));
    }

    /// A worker that handed its card into review cannot move it again: a
    /// second `finish_card` used to push the card under review to `done`.
    /// The refused call also leaves no `finish-requested` intent behind.
    #[tokio::test]
    async fn a_worker_that_handed_its_card_on_cannot_finish_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        seed_project(&state.db, None).await;
        let ts = chrono::Utc::now().to_rfc3339();
        state
            .db
            .create_session(NewSession {
                id: "impl".into(),
                name: "worker: Add auth".into(),
                folder_id: "f1".into(),
                is_worker: true,
                project_id: Some("p1".into()),
                card_id: Some("c1".into()),
                worker_step: Some("in_progress".into()),
                created_at: ts.clone(),
                last_activity: ts,
                ..Default::default()
            })
            .await
            .unwrap();
        state
            .db
            .update_card(
                "c1",
                UpdateCard {
                    worker_session_id: Some(Some("impl".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let registry = crate::service::mcp_server::McpToolRegistry::new();
        let ctx = crate::service::mcp_server::ToolCallContext {
            session_id: "impl".into(),
            project_id: Some("p1".into()),
            card_id: Some("c1".into()),
            db: Arc::new(state.db.clone()),
            broadcaster: state.broadcaster.clone(),
            provider_registry: None,
            data_dir: None,
            folder_id: "f1".into(),
            device_registry: None,
            background: None,
        };

        registry
            .handle_finish_card(serde_json::json!({ "summary": "done" }), &ctx)
            .await
            .unwrap();
        let card = state.db.get_card("c1").await.unwrap().unwrap();
        assert_eq!(card.step, crate::workflow::REVIEW_STEP);

        let again = registry
            .handle_finish_card(serde_json::json!({ "summary": "again" }), &ctx)
            .await;
        assert!(again.unwrap_err().to_string().contains("card-owner-policy"));
        let card = state.db.get_card("c1").await.unwrap().unwrap();
        assert_eq!(
            card.step,
            crate::workflow::REVIEW_STEP,
            "review not skipped"
        );
        let events = state.db.list_events_by_session("impl", None).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "finish-requested")
                .count(),
            1
        );
    }

    /// Catalog for the model-selection tests: codex on two accounts, claude
    /// on one. Registered with the no-op double (every turn completes).
    async fn register_codex_and_claude(state: &AppState) {
        use crate::provider::registry::ProviderInfo;
        use crate::provider::stream::ModelInfo;
        let model = |id: &str, tier: i32| ModelInfo {
            id: id.into(),
            display_name: id.into(),
            capabilities: vec!["tools".into(), "reasoning".into()],
            tier,
        };
        for (id, models) in [
            (
                "codex",
                vec![model("gpt-5.6-sol@c1", 2), model("gpt-5.6-sol@c2", 2)],
            ),
            (
                "claude",
                vec![
                    model("claude-opus-5-5@a1", 2),
                    model("claude-fable-5-1@a1", 3),
                ],
            ),
        ] {
            state
                .provider_registry
                .register(
                    Arc::new(crate::provider::test_double::NoopProvider::new()),
                    ProviderInfo {
                        id: id.into(),
                        display_name: id.into(),
                        models,
                        effort_levels: vec![],
                        capabilities: Default::default(),
                    },
                )
                .await;
        }
        crate::provider::availability::AvailabilitySettings {
            equivalence_groups: vec![vec![
                "codex:gpt-5.6-sol".into(),
                "claude:claude-opus-5-5".into(),
            ]],
            ..Default::default()
        }
        .save(&state.db)
        .await
        .unwrap();
    }

    async fn set_card_model(state: &AppState, model: &str, autoswitch: Option<bool>) {
        state
            .db
            .update_card(
                "c1",
                UpdateCard {
                    model: Some(Some(model.into())),
                    model_autoswitch: Some(autoswitch),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    /// Reviews try another account for the same model, then an equivalent,
    /// regardless of the card's auto-switch preference.
    #[tokio::test]
    async fn review_replaces_unavailable_models_even_when_autoswitch_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        seed_project(&state.db, None).await;
        register_codex_and_claude(&state).await;
        let sol_c1 = "codex:gpt-5.6-sol@c1";
        let project = state.db.get_project("p1").await.unwrap().unwrap();
        let pick = |state: Arc<AppState>| async move {
            let card = state.db.get_card("c1").await.unwrap().unwrap();
            let project = state.db.get_project("p1").await.unwrap().unwrap();
            reviewer_model(&state, &project, &card).await.unwrap()
        };
        assert_eq!(project.model.as_deref(), Some("mock:echo"));

        set_card_model(&state, sol_c1, Some(false)).await;
        assert_eq!(pick(state.clone()).await, sol_c1);

        let now = chrono::Utc::now();
        let limits = &state.provider_registry.rate_limits;
        limits.note(Some(sol_c1), "You've hit your weekly limit", now);
        assert_eq!(
            pick(state.clone()).await,
            "codex:gpt-5.6-sol@c2",
            "reviews replace an unavailable model even with auto-switch off"
        );

        set_card_model(&state, sol_c1, None).await;
        assert_eq!(pick(state.clone()).await, "codex:gpt-5.6-sol@c2");

        set_card_model(&state, sol_c1, Some(true)).await;
        assert_eq!(
            pick(state.clone()).await,
            "codex:gpt-5.6-sol@c2",
            "same provider, other account first"
        );

        limits.note(Some("codex:gpt-5.6-sol@c2"), "usage limit", now);
        assert_eq!(pick(state.clone()).await, "claude:claude-opus-5-5@a1");

        // No available equivalent must not turn into an automatic/default run.
        state.provider_registry.unregister("codex").await;
        state.provider_registry.unregister("claude").await;
        limits.clear(None);
        state
            .db
            .update_card(
                "c1",
                UpdateCard {
                    step: Some(crate::workflow::REVIEW_STEP.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let card = state.db.get_card("c1").await.unwrap().unwrap();
        assert!(reviewer_model(&state, &project, &card).await.is_none());
        assert!(
            !spawn_worker_for_card(&state, &project, &card)
                .await
                .unwrap()
        );
        let blocked = state.db.get_card("c1").await.unwrap().unwrap();
        assert!(blocked.blocked);
        assert!(
            blocked
                .block_reason
                .as_deref()
                .unwrap()
                .contains("No available equivalent")
        );
        assert!(
            state
                .db
                .list_worker_sessions_by_project("p1")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn worker_resolves_an_unavailable_inherited_default_before_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        seed_project(&state.db, None).await;
        register_codex_and_claude(&state).await;
        set_card_model(&state, "auto", Some(false)).await;
        state
            .db
            .plugin_store_put_blocking(
                crate::routes::settings::SETTINGS_NS,
                crate::routes::settings::SETTINGS_COLLECTION,
                crate::routes::settings::DEFAULT_MODEL_KEY,
                r#"{"model":"codex:gpt-5.6-sol@c1"}"#,
            )
            .unwrap();
        crate::provider::availability::AvailabilitySettings {
            automatic_failover: true,
            disabled_accounts: vec!["codex@c1".into()],
            ..Default::default()
        }
        .save(&state.db)
        .await
        .unwrap();

        let project = state.db.get_project("p1").await.unwrap().unwrap();
        let card = state.db.get_card("c1").await.unwrap().unwrap();
        assert!(
            spawn_worker_for_card(&state, &project, &card)
                .await
                .unwrap()
        );
        let workers = state
            .db
            .list_worker_sessions_by_project("p1")
            .await
            .unwrap();
        assert_eq!(workers.len(), 1);
        assert_eq!(workers[0].model.as_deref(), Some("codex:gpt-5.6-sol@c2"));
    }

    #[tokio::test]
    async fn worker_resume_checks_the_pinned_model_before_claiming() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        seed_project(&state.db, None).await;
        register_codex_and_claude(&state).await;
        set_card_model(&state, "codex:gpt-5.6-sol@c2", Some(false)).await;
        let ts = chrono::Utc::now().to_rfc3339();
        state
            .db
            .create_session(NewSession {
                id: "paused-worker".into(),
                name: "worker: Add auth".into(),
                folder_id: "f1".into(),
                model: Some("codex:gpt-5.6-sol@c1".into()),
                is_worker: true,
                project_id: Some("p1".into()),
                card_id: Some("c1".into()),
                conversation_id: Some("previous-account-thread".into()),
                worker_step: Some("in_progress".into()),
                created_at: ts.clone(),
                last_activity: ts,
                ..Default::default()
            })
            .await
            .unwrap();
        state
            .db
            .update_card(
                "c1",
                UpdateCard {
                    last_worker_session_id: Some(Some("paused-worker".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        crate::provider::availability::AvailabilitySettings {
            hidden_models: vec!["codex:gpt-5.6-sol@c1".into()],
            ..Default::default()
        }
        .save(&state.db)
        .await
        .unwrap();

        let project = state.db.get_project("p1").await.unwrap().unwrap();
        let card = state.db.get_card("c1").await.unwrap().unwrap();
        assert!(
            !spawn_worker_for_card(&state, &project, &card)
                .await
                .unwrap()
        );
        let blocked = state.db.get_card("c1").await.unwrap().unwrap();
        assert!(blocked.blocked);
        assert!(blocked.worker_session_id.is_none());
        assert!(blocked.block_reason.unwrap().contains("model is hidden"));
        let workers = state
            .db
            .list_worker_sessions_by_project("p1")
            .await
            .unwrap();
        assert_eq!(workers.len(), 1);
        assert_eq!(
            workers[0].conversation_id.as_deref(),
            Some("previous-account-thread")
        );
    }

    /// A worker whose session crashed on an out-of-quota account is not
    /// resumed on that dead model: with auto-switch ON a fresh session
    /// starts on an available account; with it OFF nothing spawns until the
    /// reset.
    #[tokio::test]
    async fn crash_retry_starts_fresh_on_an_available_account() {
        let dir = tempfile::tempdir().unwrap();
        let state = crate::auth::middleware::tests::test_state(dir.path());
        seed_project(&state.db, None).await;
        register_codex_and_claude(&state).await;
        let sol_c1 = "codex:gpt-5.6-sol@c1";
        set_card_model(&state, sol_c1, Some(false)).await;
        let ts = chrono::Utc::now().to_rfc3339();
        state
            .db
            .create_session(NewSession {
                id: "dead".into(),
                name: "worker: Add auth".into(),
                folder_id: "f1".into(),
                model: Some(sol_c1.into()),
                is_worker: true,
                project_id: Some("p1".into()),
                card_id: Some("c1".into()),
                conversation_id: Some("conv-dead".into()),
                worker_step: Some("in_progress".into()),
                created_at: ts.clone(),
                last_activity: ts,
                ..Default::default()
            })
            .await
            .unwrap();
        state
            .db
            .update_card(
                "c1",
                UpdateCard {
                    last_worker_session_id: Some(Some("dead".into())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        state.provider_registry.rate_limits.note(
            Some(sol_c1),
            "You've hit your weekly limit",
            chrono::Utc::now(),
        );
        let workers = |state: Arc<AppState>| async move {
            state
                .db
                .list_worker_sessions_by_project("p1")
                .await
                .unwrap()
        };

        // Auto-switch OFF: hold — no spawn, no new session.
        check_and_spawn_workers_at(&state, chrono::Utc::now()).await;
        assert_eq!(workers(state.clone()).await.len(), 1);
        let card = state.db.get_card("c1").await.unwrap().unwrap();
        assert!(card.worker_session_id.is_none());
        // The wait is visible: the project names the card, its model and
        // when the limit resets, so the board can say why nothing runs.
        let project = state.db.get_project("p1").await.unwrap().unwrap();
        let json = crate::worker::budget::project_json(&state.db, &project).await;
        assert_eq!(json["limit_waits"][0]["card_id"], "c1", "{json}");
        assert_eq!(json["limit_waits"][0]["model"], sol_c1);
        assert!(json["limit_waits"][0]["until"].is_string());

        // Auto-switch ON: a fresh session on the other codex account.
        set_card_model(&state, sol_c1, Some(true)).await;
        check_and_spawn_workers_at(&state, chrono::Utc::now()).await;
        let fresh: Vec<_> = workers(state.clone())
            .await
            .into_iter()
            .filter(|s| s.id != "dead")
            .collect();
        assert_eq!(fresh.len(), 1, "dead session not reused");
        assert_eq!(fresh[0].model.as_deref(), Some("codex:gpt-5.6-sol@c2"));
        // Dispatched: it waits no more.
        let project = state.db.get_project("p1").await.unwrap().unwrap();
        let json = crate::worker::budget::project_json(&state.db, &project).await;
        assert_eq!(json["limit_waits"], serde_json::json!([]));
    }
}

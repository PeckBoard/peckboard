use serde_json::Value;

use super::super::{McpToolRegistry, build_dependency_tree};
use crate::db::models::{Card, NewCard, UpdateCard};
use crate::service::card_deps::{ProjectDeps, collect_transitive_deps};
use crate::service::mcp_server::context::ToolCallContext;

/// First non-empty line of a card description, capped, for the slim
/// `list_cards` payload. The full description is intentionally omitted from
/// list output — re-reading it on every agent step is what bloated the
/// cached context — so callers fetch a single card for the full text.
fn card_summary(description: &str) -> String {
    const MAX: usize = 200;
    let first = description
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if first.chars().count() <= MAX {
        first.to_string()
    } else {
        let truncated: String = first.chars().take(MAX).collect();
        format!("{truncated}…")
    }
}

/// Append a sentinel `step-change` event for `session_id` so any later
/// `handle_worker_done` invocation reads it as the upper boundary in
/// `derive_worker_intent` and ignores the `*-requested` event we already
/// acted on. Without this, a process that eventually exits gracefully
/// would have its intent re-derived and the card would advance (or be
/// re-finished) a second time.
async fn append_step_change(
    ctx: &ToolCallContext,
    card_id: &str,
    from: &str,
    to: &str,
) -> anyhow::Result<()> {
    ctx.db
        .append_event(
            &ctx.session_id,
            "step-change",
            serde_json::json!({
                "from": from,
                "to": to,
                "cardId": card_id,
            }),
        )
        .await?;
    Ok(())
}

/// Broadcast a card-update event for the live kanban. Mirrors the shape
/// produced elsewhere in this module (e.g. `handle_update_card`).
fn broadcast_card_update(ctx: &ToolCallContext, card: &Card) {
    ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
        event_type: "card-update".into(),
        session_id: card.project_id.clone(),
        data: serde_json::json!({ "card": card }),
    });
}

/// Capture the caller's live run as a slot handoff BEFORE a terminal tool
/// clears the card's `worker_session_id`, so the orchestrator keeps counting
/// the card until that run ends (see `worker::handoff`). Only a session that
/// holds the claim opens one. The guard cancels itself when the write fails;
/// call `keep()` once it went through.
async fn open_handoff(
    ctx: &ToolCallContext,
    card_id: &str,
) -> crate::worker::handoff::HandoffGuard {
    // The provider registry names the orchestrator instance the run belongs to.
    let Some(registry) = ctx.provider_registry.as_ref() else {
        return crate::worker::handoff::HandoffGuard::none();
    };
    match ctx.db.get_card(card_id).await {
        Ok(Some(card)) if card.worker_session_id.as_deref() == Some(ctx.session_id.as_str()) => {
            crate::worker::handoff::open(
                crate::worker::handoff::scope_of(registry),
                &card.project_id,
                card_id,
                &ctx.session_id,
            )
        }
        _ => crate::worker::handoff::HandoffGuard::none(),
    }
}

/// Fire-and-forget request to tear down the current worker's underlying
/// process *after* its in-flight turn finishes. The card has already
/// been transitioned by the time we get here, so the worker has no more
/// useful work — but a hard cancel would race the tool response we're
/// about to return: the agent never sees its result, the CLI is killed
/// mid-turn, and the stream loop appends a synthetic
/// `Crashed { reason: "interrupted" }` event that surfaces to the user
/// as "the worker crashed" even though the transition itself succeeded.
///
/// Using the graceful path routes through each provider's
/// `shutdown_after_turn` (see `AgentProvider::shutdown_after_turn`),
/// which lets the agent finish acknowledging the tool result before
/// the run exits — no Crashed event, no race. The `complete_step` case
/// still frees the worker slot via the DB write that precedes this
/// call, so the next orchestrator tick spawns a fresh worker for the
/// next step with a clean context window.
///
/// Also dismisses any question this session still has open. The three
/// terminal tools are the only callers, and each has just handed the card
/// on: a question left open (answered by a plain message instead of the
/// form, or simply overtaken) would otherwise keep the card blocked and
/// keep the next session — e.g. the reviewer — from ever starting.
async fn shutdown_worker_after_turn(ctx: &ToolCallContext) {
    crate::service::questions::dismiss_pending_questions(
        &ctx.db,
        &ctx.broadcaster,
        &ctx.session_id,
        "card handed on",
    )
    .await;
    if let Some(registry) = ctx.provider_registry.as_ref() {
        crate::provider::manager::finish_after_turn_via_registry(registry, &ctx.session_id).await;
    }
}

/// Refuse a terminal tool (`complete_step` / `finish_card` / `wont_do_card`)
/// from a session that no longer has the card. A worker stays chattable
/// after it hands its card on, and its MCP context keeps the card id for
/// life; without this check a second `finish_card` from the implementer
/// moved a card under review straight to `done` (review skipped, the
/// reviewer left running), and a stale `complete_step` advanced a step some
/// other session was working.
///
/// The caller has the card when it holds the claim, or when nobody does and
/// it is the session that would be resumed on the card's current step (its
/// turn ended and it was woken again by a message). `own_step` is the
/// session's `worker_step` read BEFORE the update (a step change clears
/// it); `None` means no session row, which only tests have.
fn ensure_caller_has_card(
    card: &crate::db::models::Card,
    session_id: &str,
    own_step: Option<&Option<String>>,
) -> anyhow::Result<()> {
    let Some(own_step) = own_step else {
        return Ok(());
    };
    let has_card = match card.worker_session_id.as_deref() {
        Some(holder) => holder == session_id,
        None => own_step.as_deref() == Some(card.step.as_str()),
    };
    if !has_card {
        anyhow::bail!(
            "card-owner-policy: this session no longer has the card (it is on step '{}'{}). \
             Your part is done; do not move the card again.",
            card.step,
            match card.worker_session_id.as_deref() {
                Some(_) => ", worked by another session",
                None => ", waiting for another session",
            }
        );
    }
    Ok(())
}

/// The calling session's `worker_step`, for [`ensure_caller_has_card`].
async fn caller_step(ctx: &ToolCallContext) -> Option<Option<String>> {
    ctx.db
        .get_session(&ctx.session_id)
        .await
        .ok()
        .flatten()
        .map(|s| s.worker_step)
}
/// Hard-cancel a worker that just lost its task because the calling
/// MCP tool moved its card out from under it (e.g. `move_card_to_done`
/// from a non-worker session, or `update_card` with a step change).
///
/// Distinct from `shutdown_worker_after_turn`, which is for the worker
/// gracefully completing its own card and waits for the in-flight turn
/// to finish — that's appropriate only when the same agent owns the
/// transition. Here the worker is unrelated to the caller, so a hard
/// cancel is the right tool: a graceful shutdown would let the worker
/// keep advancing the (now stale) step until its current turn finishes.
///
/// Spawned in the background so the MCP tool can return immediately.
/// The conditional clear in the completion listener
/// (`Db::clear_card_worker_if_matches`) makes the cancel race-safe even
/// if the orchestrator spawns a replacement before the listener fires.
///
/// The cancelled worker's open questions are dismissed too: the run that
/// asked is gone, and an unanswered question would keep the card blocked
/// with nothing left to answer it (same as `cancel_worker_for_card_move`).
fn cancel_stale_worker(ctx: &ToolCallContext, session_id: &str) {
    let registry = ctx.provider_registry.clone();
    let db = ctx.db.clone();
    let broadcaster = ctx.broadcaster.clone();
    let session_id = session_id.to_string();
    tracing::info!(session_id = %session_id, "MCP: cancelling worker after card move");
    tokio::spawn(async move {
        if let Some(registry) = registry {
            crate::provider::manager::cancel_via_registry(&registry, &session_id).await;
        }
        let _ = db.clear_queued_messages(&session_id).await;
        crate::service::questions::dismiss_pending_questions(
            &db,
            &broadcaster,
            &session_id,
            "card moved",
        )
        .await;
    });
}

/// Seal the worker of a card an MCP tool just moved back to an intake step
/// (backlog or todo; `reason` is the matching `intake_outcome`): hard-
/// cancel its agent, then seal it (`Db::seal_session`), so the next pickup
/// mints a fresh session. The card update already ended its run and severed
/// its resume link, so even if this loses a race with a dispatch (the MCP
/// context carries no `SessionManager`, hence no session lock) the
/// orchestrator never resumes it and seals it at the next pickup. Spawned
/// in the background so the MCP tool returns immediately.
fn seal_restarted_worker(ctx: &ToolCallContext, session_id: &str, reason: &'static str) {
    let registry = ctx.provider_registry.clone();
    let db = ctx.db.clone();
    let broadcaster = ctx.broadcaster.clone();
    let session_id = session_id.to_string();
    tracing::info!(session_id = %session_id, reason, "MCP: sealing worker after card moved back");
    tokio::spawn(async move {
        if let Some(registry) = registry {
            crate::provider::manager::cancel_via_registry(&registry, &session_id).await;
        }
        let sealed = db.seal_session(&session_id, Some(reason)).await;
        if let Ok(crate::db::crud::SealOutcome::Sealed { .. }) = sealed
            && let Ok(Some(s)) = db.get_session(&session_id).await
        {
            broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
                event_type: "session-updated".into(),
                session_id: session_id.clone(),
                data: serde_json::to_value(&s).unwrap_or(serde_json::Value::Null),
            });
        }
        crate::service::questions::dismiss_pending_questions(
            &db,
            &broadcaster,
            &session_id,
            "card moved",
        )
        .await;
    });
}

/// Parse a nullable string-override field (e.g. `model`, `effort`) from tool
/// args into the `Option<Option<String>>` an [`UpdateCard`] expects: `None`
/// when the key is absent (leave the field unchanged), `Some(None)` for an
/// explicit null or empty string (clear the override back to the default),
/// and `Some(Some(v))` for a trimmed value.
fn parse_nullable_override(args: &Value, key: &str) -> Option<Option<String>> {
    let v = args.get(key)?;
    match v.as_str().map(str::trim) {
        Some(s) if !s.is_empty() => Some(Some(s.to_string())),
        _ => Some(None),
    }
}

/// Validate an effort id against the app's canonical levels
/// (`standard_effort_levels`): low|medium|high|xhigh|max. Junk like
/// "very high" used to be stored verbatim and silently shaped the
/// `--effort` flag of every worker spawned for the card.
fn validate_effort(effort: Option<&str>) -> anyhow::Result<()> {
    let Some(e) = effort else { return Ok(()) };
    let ok = crate::provider::registry::standard_effort_levels()
        .iter()
        .any(|l| l.id == e);
    anyhow::ensure!(
        ok,
        "invalid effort `{e}` — use one of low|medium|high|xhigh|max (or omit it)"
    );
    Ok(())
}

/// Normalize and validate a replacement dependency set for `card_id`: drop
/// self-references and duplicates, reject ids that aren't cards in the same
/// project, and reject any set that would close a dependency cycle. Returns
/// the cleaned set ready for `set_card_dependencies`. Mirrors the REST
/// route's `apply_dependencies` (and reuses its cycle check) so both entry
/// points enforce the same invariants.
async fn validate_dependency_set(
    ctx: &ToolCallContext,
    project_id: &str,
    card_id: &str,
    depends_on: Vec<String>,
) -> anyhow::Result<Vec<String>> {
    let mut deps: Vec<String> = Vec::new();
    for d in depends_on {
        if d != card_id && !deps.contains(&d) {
            deps.push(d);
        }
    }
    if deps.is_empty() {
        return Ok(deps);
    }

    let project_cards = ctx.db.list_cards_by_project(project_id).await?;
    let valid: std::collections::HashSet<&str> =
        project_cards.iter().map(|c| c.id.as_str()).collect();
    for d in &deps {
        if !valid.contains(d.as_str()) {
            anyhow::bail!("dependency {d} is not a card in this project");
        }
    }

    let existing = ctx.db.list_dependencies_by_project(project_id).await?;
    let mut edges: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for (c, dep) in existing {
        edges.entry(c).or_default().push(dep);
    }
    if crate::routes::projects::would_create_cycle(&edges, card_id, &deps) {
        anyhow::bail!("dependency cycle detected — a card cannot transitively depend on itself");
    }

    Ok(deps)
}

/// Whether the project owning `card_id` runs the shared review step.
/// Defaults to on when the card or project can't be read — skipping a
/// review by accident is worse than running one.
async fn card_review_enabled(ctx: &ToolCallContext, card_id: &str) -> bool {
    let Ok(Some(card)) = ctx.db.get_card(card_id).await else {
        return true;
    };
    match ctx.db.get_project(&card.project_id).await {
        Ok(Some(project)) => project.review_enabled,
        _ => true,
    }
}
impl McpToolRegistry {
    pub(crate) async fn handle_complete_step(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = ctx
            .card_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("complete_step requires card context"))?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: complete_step");
        // Checked here so a refused call leaves no `*-requested` event behind,
        // and again inside the atomic update, where it is authoritative.
        let own_step = caller_step(ctx).await;
        if let Some(card) = ctx.db.get_card(card_id).await? {
            ensure_caller_has_card(&card, &ctx.session_id, own_step.as_ref())?;
        }

        let handoff_context = args
            .get("handoff_context")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        // Atomic read-then-advance: the closure runs while the DB
        // connection mutex is held, so two concurrent `complete_step`
        // calls on the same card can't both see the same pre-state and
        // both advance. The pre-step is captured for the step-change
        // event we append after the write.
        let review_enabled = card_review_enabled(ctx, card_id).await;
        let session_id = ctx.session_id.clone();
        let handoff_for_update = handoff_context.clone();
        let prev_step_cell = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let prev_step_writer = prev_step_cell.clone();
        let handoff = open_handoff(ctx, card_id).await;
        let updated = ctx
            .db
            .update_card_atomic(card_id, move |card| {
                ensure_caller_has_card(card, &session_id, own_step.as_ref())?;
                // Refuse if the card is already terminal — the agent
                // raced a manual user action or another worker. Idempotent
                // re-calls on `done` / `wont_do` are intentionally a
                // no-op rather than a re-advance.
                if card.step == "done" || card.step == "wont_do" {
                    anyhow::bail!(
                        "complete-step-policy: card already terminal ({})",
                        card.step
                    );
                }
                let workflow_steps =
                    crate::workflow::steps_for_card(&card.workflow, &card.step, review_enabled);
                // Belt-and-braces for the workflow-edit guard in
                // `routes::workflows::update_workflow`: if the card's step
                // isn't in its workflow at all, refuse rather than fall back
                // to `done` — that fallback would skip every remaining gate
                // and prematurely unblock dependents.
                use crate::worker::pipeline::NextStep;
                let new_step =
                    match crate::worker::pipeline::resolve_next_step(&card.step, &workflow_steps) {
                        NextStep::Advance(next) => next,
                        NextStep::Terminal => "done".to_string(),
                        NextStep::UnknownStep => anyhow::bail!(
                            "complete-step-policy: step '{}' is not part of workflow '{}' — \
                         the workflow was edited underneath this card; move it to a valid \
                         step before completing",
                            card.step,
                            card.workflow
                        ),
                    };
                *prev_step_writer.lock().unwrap() = Some(card.step.clone());

                Ok(UpdateCard {
                    step: Some(new_step),
                    handoff_context: Some(handoff_for_update.clone()),
                    // Free the slot so the orchestrator can spawn the next
                    // step's worker with a fresh prompt + clean context.
                    worker_session_id: Some(None),
                    last_worker_session_id: Some(Some(session_id.clone())),
                    updated_at: Some(chrono::Utc::now().to_rfc3339()),
                    ..Default::default()
                })
            })
            .await?;

        let card = updated.ok_or_else(|| anyhow::anyhow!("card not found: {card_id}"))?;
        handoff.keep();

        // Audit/replay event, written only once the move went through: a
        // refused call must leave no intent behind, or `handle_worker_done`
        // would act on it at the end of every later turn. Bounded by the
        // step-change appended below.
        ctx.db
            .append_event(
                &ctx.session_id,
                "complete-step-requested",
                serde_json::json!({
                    "cardId": card_id,
                    "handoffContext": handoff_context,
                }),
            )
            .await?;
        let prev_step = prev_step_cell.lock().unwrap().clone().unwrap_or_default();

        let outcome = if card.step == "done" {
            "finished"
        } else {
            "advanced"
        };
        let _ = ctx
            .db
            .close_card_run(card_id, &ctx.session_id, outcome, handoff_context.clone())
            .await;
        append_step_change(ctx, card_id, &prev_step, &card.step).await?;
        crate::plugin::notify::fire_card_step_after(
            &ctx.db,
            card_id,
            &card.title,
            &card.project_id,
            &prev_step,
            &card.step,
        )
        .await;
        broadcast_card_update(ctx, &card);
        // Reaching a terminal step from `complete_step` (no next step
        // in the workflow) makes the todo snapshot stale the same way
        // `finish_card` does; clear it so the panel doesn't linger.
        if card.step == "done" || card.step == "wont_do" {
            crate::worker::orchestrator::clear_session_todos(
                &ctx.db,
                &ctx.broadcaster,
                &ctx.session_id,
            )
            .await;
            if let Some(ref cid) = ctx.card_id {
                if let Ok(Some(folder)) = ctx.db.get_folder(&ctx.folder_id).await {
                    crate::worker::worktree::finalize_worktree(
                        &folder.path,
                        cid,
                        &ctx.session_id,
                        &ctx.db,
                    )
                    .await;
                }
            }
        }
        shutdown_worker_after_turn(ctx).await;

        Ok(serde_json::json!({
            "status": "ok",
            "message": "Step advanced",
            "from": prev_step,
            "to": card.step,
        }))
    }

    pub(crate) async fn handle_finish_card(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = ctx
            .card_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("finish_card requires card context"))?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: finish_card");
        // Checked here so a refused call leaves no `*-requested` event behind,
        // and again inside the atomic update, where it is authoritative.
        let own_step = caller_step(ctx).await;
        if let Some(card) = ctx.db.get_card(card_id).await? {
            ensure_caller_has_card(&card, &ctx.session_id, own_step.as_ref())?;
        }

        let summary = args
            .get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        // Reviewer's verdict (review step only): `pass` | `changes_requested`.
        let explicit_verdict = match args.get("verdict").and_then(|v| v.as_str()).map(str::trim) {
            None | Some("") => None,
            Some(v @ ("pass" | "changes_requested")) => Some(v.to_string()),
            Some(other) => anyhow::bail!(
                "invalid verdict `{other}` — use `pass` or `changes_requested` (or omit it)"
            ),
        };

        // From the review step, record the review apart from the handoff:
        // the verdict defaults to `pass`, or `changes_requested` when this
        // review run filed gap cards for the origin card.
        let pre = ctx.db.get_card(card_id).await?;
        let verdict = match pre {
            Some(ref c) if c.step == crate::workflow::REVIEW_STEP => match explicit_verdict {
                Some(v) => Some(v),
                None => {
                    let gaps = match ctx.db.latest_card_run(card_id, &ctx.session_id).await {
                        Ok(Some(run)) => ctx
                            .db
                            .count_gap_cards_since(&c.project_id, card_id, &run.started_at)
                            .await
                            .unwrap_or(0),
                        _ => 0,
                    };
                    Some(
                        if gaps > 0 {
                            "changes_requested"
                        } else {
                            "pass"
                        }
                        .to_string(),
                    )
                }
            },
            _ => None,
        };
        let verdict_for_update = verdict.clone();

        // `finish_card` from a working step lands on the shared review step
        // (a fresh session verifies the work) unless the project turned
        // review off or the card is already being reviewed — see
        // `workflow::finish_target`.
        let review_enabled = card_review_enabled(ctx, card_id).await;
        let session_id = ctx.session_id.clone();
        let summary_for_update = summary.clone();
        let prev_step_cell = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let prev_step_writer = prev_step_cell.clone();
        let target_cell = std::sync::Arc::new(std::sync::Mutex::new("done".to_string()));
        let target_writer = target_cell.clone();
        let handoff = open_handoff(ctx, card_id).await;
        let updated = ctx
            .db
            .update_card_atomic(card_id, move |card| {
                ensure_caller_has_card(card, &session_id, own_step.as_ref())?;
                *prev_step_writer.lock().unwrap() = Some(card.step.clone());
                // Already `done` → leave handoff context alone but treat
                // as idempotent. Already `wont_do` → the agent is
                // contradicting an explicit terminal state; refuse rather
                // than silently flipping to `done`.
                if card.step == "wont_do" {
                    anyhow::bail!("finish-card-policy: card is wont_do, cannot finish");
                }
                let steps =
                    crate::workflow::steps_for_card(&card.workflow, &card.step, review_enabled);
                let target = crate::workflow::finish_target(&card.step, &steps);
                *target_writer.lock().unwrap() = target.clone();
                let review = if card.step == crate::workflow::REVIEW_STEP {
                    verdict_for_update.clone()
                } else {
                    None
                };
                let now = chrono::Utc::now().to_rfc3339();
                Ok(UpdateCard {
                    step: Some(target),
                    handoff_context: Some(if summary_for_update.is_empty() {
                        None
                    } else {
                        Some(summary_for_update.clone())
                    }),
                    worker_session_id: Some(None),
                    last_worker_session_id: Some(Some(session_id.clone())),
                    updated_at: Some(now.clone()),
                    review_summary: review.as_ref().map(|_| {
                        (!summary_for_update.is_empty()).then(|| summary_for_update.clone())
                    }),
                    review_verdict: review.clone().map(Some),
                    reviewed_at: review.as_ref().map(|_| Some(now)),
                    ..Default::default()
                })
            })
            .await?;

        let card = updated.ok_or_else(|| anyhow::anyhow!("card not found: {card_id}"))?;
        handoff.keep();

        // Written only once the move went through (see `complete_step`).
        ctx.db
            .append_event(
                &ctx.session_id,
                "finish-requested",
                serde_json::json!({
                    "cardId": card_id,
                    "summary": summary,
                }),
            )
            .await?;
        let prev_step = prev_step_cell.lock().unwrap().clone().unwrap_or_default();
        let target = target_cell.lock().unwrap().clone();

        append_step_change(ctx, card_id, &prev_step, &target).await?;
        let outcome = match (
            prev_step == crate::workflow::REVIEW_STEP,
            verdict.as_deref(),
        ) {
            (true, Some("changes_requested")) => "changes_requested",
            (true, _) => "reviewed",
            (false, _) => "finished",
        };
        let _ = ctx
            .db
            .close_card_run(card_id, &ctx.session_id, outcome, Some(summary.clone()))
            .await;
        // A finished review is a dead end: seal the reviewer now. Its current
        // turn still ends normally (only NEW dispatches are refused), and
        // `shutdown_worker_after_turn` below winds it down.
        if prev_step == crate::workflow::REVIEW_STEP
            && let Ok(crate::db::crud::SealOutcome::Sealed { .. }) =
                ctx.db.seal_session(&ctx.session_id, Some("reviewed")).await
            && let Ok(Some(s)) = ctx.db.get_session(&ctx.session_id).await
        {
            ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
                event_type: "session-updated".into(),
                session_id: ctx.session_id.clone(),
                data: serde_json::to_value(&s).unwrap_or(serde_json::Value::Null),
            });
        }
        crate::plugin::notify::fire_card_step_after(
            &ctx.db,
            card_id,
            &card.title,
            &card.project_id,
            &prev_step,
            &target,
        )
        .await;
        broadcast_card_update(ctx, &card);
        crate::worker::orchestrator::clear_session_todos(
            &ctx.db,
            &ctx.broadcaster,
            &ctx.session_id,
        )
        .await;
        // Only a terminal card merges its worktree; on the way to review the
        // reviewer reuses the card's worktree (`ensure_worktree` is keyed by
        // card) to inspect the delivered branch.
        if target == "done"
            && let Some(ref cid) = ctx.card_id
            && let Ok(Some(folder)) = ctx.db.get_folder(&ctx.folder_id).await
        {
            crate::worker::worktree::finalize_worktree(&folder.path, cid, &ctx.session_id, &ctx.db)
                .await;
        }
        shutdown_worker_after_turn(ctx).await;

        if target == crate::workflow::REVIEW_STEP {
            return Ok(serde_json::json!({
                "status": "ok",
                "message": "Card moved to review: a different session will independently \
                            verify the work before it is done. Stop here.",
                "from": prev_step,
                "to": target,
            }));
        }
        Ok(serde_json::json!({
            "status": "ok",
            "message": "Card finished",
            "from": prev_step,
            "to": "done",
            "verdict": verdict,
        }))
    }

    pub(crate) async fn handle_wont_do_card(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = ctx
            .card_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("wont_do_card requires card context"))?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: wont_do_card");
        // Checked here so a refused call leaves no `*-requested` event behind,
        // and again inside the atomic update, where it is authoritative.
        let own_step = caller_step(ctx).await;
        if let Some(card) = ctx.db.get_card(card_id).await? {
            ensure_caller_has_card(&card, &ctx.session_id, own_step.as_ref())?;
        }

        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("no reason given")
            .to_string();

        let session_id = ctx.session_id.clone();
        let reason_for_update = reason.clone();
        let prev_step_cell = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let prev_step_writer = prev_step_cell.clone();
        let handoff = open_handoff(ctx, card_id).await;
        let updated = ctx
            .db
            .update_card_atomic(card_id, move |card| {
                ensure_caller_has_card(card, &session_id, own_step.as_ref())?;
                *prev_step_writer.lock().unwrap() = Some(card.step.clone());
                if card.step == "done" {
                    anyhow::bail!("wont-do-card-policy: card is already done, cannot mark wont_do");
                }
                Ok(UpdateCard {
                    step: Some("wont_do".into()),
                    block_reason: Some(Some(reason_for_update.clone())),
                    worker_session_id: Some(None),
                    last_worker_session_id: Some(Some(session_id.clone())),
                    updated_at: Some(chrono::Utc::now().to_rfc3339()),
                    ..Default::default()
                })
            })
            .await?;

        let card = updated.ok_or_else(|| anyhow::anyhow!("card not found: {card_id}"))?;
        handoff.keep();

        // Written only once the move went through (see `complete_step`).
        ctx.db
            .append_event(
                &ctx.session_id,
                "wont-do-requested",
                serde_json::json!({
                    "cardId": card_id,
                    "reason": reason,
                }),
            )
            .await?;
        let prev_step = prev_step_cell.lock().unwrap().clone().unwrap_or_default();

        append_step_change(ctx, card_id, &prev_step, "wont_do").await?;
        let _ = ctx
            .db
            .close_card_run(card_id, &ctx.session_id, "wont_do", Some(reason.clone()))
            .await;
        crate::plugin::notify::fire_card_step_after(
            &ctx.db,
            card_id,
            &card.title,
            &card.project_id,
            &prev_step,
            "wont_do",
        )
        .await;
        broadcast_card_update(ctx, &card);
        crate::worker::orchestrator::clear_session_todos(
            &ctx.db,
            &ctx.broadcaster,
            &ctx.session_id,
        )
        .await;
        if let Some(ref cid) = ctx.card_id {
            if let Ok(Some(folder)) = ctx.db.get_folder(&ctx.folder_id).await {
                crate::worker::worktree::finalize_worktree(
                    &folder.path,
                    cid,
                    &ctx.session_id,
                    &ctx.db,
                )
                .await;
            }
        }
        shutdown_worker_after_turn(ctx).await;

        Ok(serde_json::json!({
            "status": "ok",
            "message": "Card marked wont_do",
            "from": prev_step,
            "to": "wont_do",
        }))
    }
    pub(crate) async fn handle_create_card(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let scope = ctx
            .scope_project(args.get("project_id").and_then(|v| v.as_str()))
            .await?;
        let project_id = scope.as_str();

        tracing::info!(session_id = %ctx.session_id, project_id = %project_id, "MCP tool: create_card");

        let title = args
            .get("title")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("create_card requires 'title'"))?;

        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("create_card requires 'description'"))?;

        let priority = args.get("priority").and_then(|v| v.as_i64()).unwrap_or(3) as i32;

        // A card's workflow is baked in at create time. If the caller
        // names one we validate it; otherwise we copy the project's
        // workflow into the card so the schema's NOT NULL constraint is
        // always satisfied and the card doesn't shift if the project's
        // workflow is changed later.
        let project = ctx
            .db
            .get_project(project_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("project not found: {project_id}"))?;
        let workflow = match args.get("workflow").and_then(|v| v.as_str()).map(str::trim) {
            Some(w) if !w.is_empty() => {
                if crate::workflow::workflow_by_id(w).is_none() {
                    anyhow::bail!("unknown workflow id '{w}'");
                }
                w.to_string()
            }
            _ => project.workflow.clone(),
        };
        let model = args
            .get("model")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        crate::provider::registry::check_model(model.as_deref()).map_err(anyhow::Error::msg)?;
        let effort = args
            .get("effort")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        validate_effort(effort.as_deref())?;

        // Optional dependency ids: only keep those that are real cards in
        // the same project (a new card can't form a cycle since nothing
        // points back to it yet).
        let depends_on: Vec<String> = args
            .get("depends_on")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        // Optional blocked flag + reason — lets the caller file a card in
        // a blocked state (e.g. a code-review follow-up that needs human
        // triage first) in a single round-trip rather than create + update.
        // A non-empty `block_reason` without an explicit `blocked` implies
        // blocked=true so callers don't have to set both.
        let block_reason = args
            .get("block_reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let blocked = args
            .get("blocked")
            .and_then(|v| v.as_bool())
            .unwrap_or(block_reason.is_some());

        // Optional cost-aware auto-switch opt-in. Omitted leaves the column
        // NULL (inherit the worker default, ON) and is applied as a
        // follow-up update so the create path keeps one `NewCard` shape.
        let model_autoswitch = args.get("model_autoswitch").and_then(|v| v.as_bool());

        // Optional named library system prompt. Cards store only the name
        // (resolved to a body when a worker spawns). Non-empty is validated
        // to exist; empty string / omitted = none; unknown name errors.
        let system_prompt_name = ctx
            .db
            .resolve_system_prompt(args.get("system_prompt_name").and_then(|v| v.as_str()))
            .await?
            .map(|(name, _body)| name);

        let now = chrono::Utc::now().to_rfc3339();
        let card_id = uuid::Uuid::new_v4().to_string();
        let card = ctx
            .db
            .create_card(NewCard {
                id: card_id.clone(),
                project_id: project_id.to_string(),
                title: title.to_string(),
                description: description.to_string(),
                step: "backlog".to_string(),
                priority,
                workflow,
                model,
                effort,
                blocked,
                block_reason,
                created_at: now.clone(),
                updated_at: now,
                system_prompt_name,
            })
            .await?;
        let card = match model_autoswitch {
            Some(v) => ctx
                .db
                .update_card(
                    &card_id,
                    crate::db::models::UpdateCard {
                        model_autoswitch: Some(Some(v)),
                        ..Default::default()
                    },
                )
                .await?
                .unwrap_or(card),
            None => card,
        };

        if !depends_on.is_empty() {
            let project_cards = ctx.db.list_cards_by_project(project_id).await?;
            let valid: std::collections::HashSet<&str> =
                project_cards.iter().map(|c| c.id.as_str()).collect();
            let deps: Vec<String> = depends_on
                .into_iter()
                .filter(|d| d != &card_id && valid.contains(d.as_str()))
                .collect();
            ctx.db.set_card_dependencies(&card_id, deps).await?;
        }

        let deps = ctx
            .db
            .list_card_dependencies(&card_id)
            .await
            .unwrap_or_default();
        let mut card_value = serde_json::to_value(&card).unwrap_or_else(|_| serde_json::json!({}));
        if let Some(obj) = card_value.as_object_mut() {
            obj.insert("depends_on".into(), serde_json::json!(deps));
        }

        // Broadcast for live kanban
        ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "card-update".into(),
            session_id: project_id.to_string(),
            data: serde_json::json!({ "card": card_value }),
        });

        Ok(serde_json::json!({
            "status": "ok",
            "card": {
                "id": card.id,
                "title": card.title,
                "step": card.step,
                "priority": card.priority,
                "blocked": card.blocked,
                "block_reason": card.block_reason,
                "depends_on": deps,
            }
        }))
    }

    pub(crate) async fn handle_list_cards(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        tracing::info!(session_id = %ctx.session_id, "MCP tool: list_cards");

        let target = args.get("project_id").and_then(|v| v.as_str());

        // Default to nothing when there is no project in play (no explicit
        // project_id and no session project context), rather than returning
        // every card across PeckBoard. Keeps results small and scoped.
        if target.is_none() && ctx.project_id.is_none() {
            return Ok(serde_json::json!({
                "cards": [],
                "count": 0,
                "project_id": null,
                "note": "Provide a project_id to list cards; PeckBoard-wide listing is disabled.",
            }));
        }

        let scope = ctx.scope_project(target).await?;
        let project_id = scope.as_str();
        let status_filter = args.get("status").and_then(|v| v.as_str());

        let cards = ctx.db.list_cards_by_project(project_id).await?;

        // Dependency edges + per-card step, so each card can report what it
        // depends on and whether those dependencies are all `done`.
        let edges = ctx
            .db
            .list_dependencies_by_project(project_id)
            .await
            .unwrap_or_default();
        let mut deps_by_card: std::collections::HashMap<&str, Vec<&str>> =
            std::collections::HashMap::new();
        for (card_id, dep_id) in &edges {
            deps_by_card
                .entry(card_id.as_str())
                .or_default()
                .push(dep_id.as_str());
        }
        let step_by_id: std::collections::HashMap<&str, &str> = cards
            .iter()
            .map(|c| (c.id.as_str(), c.step.as_str()))
            .collect();

        let items: Vec<Value> = cards
            .iter()
            .filter(|c| status_filter.is_none_or(|s| c.step == s))
            .map(|c| {
                let deps = deps_by_card.get(c.id.as_str()).cloned().unwrap_or_default();
                let dependencies_met = deps
                    .iter()
                    .all(|dep| step_by_id.get(dep).copied() == Some("done"));
                serde_json::json!({
                    "id": c.id,
                    "title": c.title,
                    // Short summary, not the full description, to keep the
                    // payload small; fetch a single card for the full text.
                    "summary": card_summary(&c.description),
                    "step": c.step,
                    "priority": c.priority,
                    "blocked": c.blocked,
                    "block_reason": c.block_reason,
                    "workflow": c.workflow,
                    "model": c.model,
                    "effort": c.effort,
                    "worker_session_id": c.worker_session_id,
                    "has_worker": c.worker_session_id.is_some(),
                    // Set while the orchestrator holds the card back
                    // because its model's account is out of quota:
                    // `{model, until, reason}`. No worker will start before
                    // `until`; moving the card or re-queuing it won't help.
                    "waiting_on_limit": crate::provider::rate_limits::card_wait(
                        &ctx.db,
                        &c.id,
                        chrono::Utc::now(),
                    ),
                    "depends_on": deps,
                    "dependencies_met": dependencies_met,
                })
            })
            .collect();

        Ok(serde_json::json!({
            "cards": items,
            "count": items.len(),
            "project_id": project_id,
            "status": status_filter,
        }))
    }

    pub(crate) async fn handle_list_card_dependencies(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = args
            .get("card_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("list_card_dependencies requires 'card_id'"))?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: list_card_dependencies");

        let scope = ctx.scope_card(card_id).await?;

        // Resolve dependency ids against the card's own project so we can
        // report each prerequisite's title and step.
        let project_cards = ctx.db.list_cards_by_project(scope.as_str()).await?;
        let info_by_id: std::collections::HashMap<&str, &Card> =
            project_cards.iter().map(|c| (c.id.as_str(), c)).collect();

        let dep_ids = ctx.db.list_card_dependencies(card_id).await?;
        let dependencies: Vec<Value> = dep_ids
            .iter()
            .map(|id| match info_by_id.get(id.as_str()) {
                Some(c) => serde_json::json!({
                    "id": c.id,
                    "title": c.title,
                    "step": c.step,
                    "met": c.step == "done",
                }),
                None => serde_json::json!({ "id": id, "met": false }),
            })
            .collect();

        let all_met = dep_ids
            .iter()
            .all(|id| info_by_id.get(id.as_str()).map(|c| c.step.as_str()) == Some("done"));

        Ok(serde_json::json!({
            "card_id": card_id,
            "dependencies": dependencies,
            "count": dependencies.len(),
            "all_met": all_met,
        }))
    }

    pub(crate) async fn handle_get_card_dependency_tree(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = args
            .get("card_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("get_card_dependency_tree requires 'card_id'"))?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: get_card_dependency_tree");

        let scope = ctx.scope_card(card_id).await?;

        let graph = ProjectDeps::load(&ctx.db, scope.as_str()).await?;
        let deps_by_card = graph.deps_by_card();
        let info_by_id = graph.info_by_id();

        let mut path = std::collections::HashSet::new();
        let tree = build_dependency_tree(card_id, &deps_by_card, &info_by_id, &mut path);

        // Every transitive prerequisite (excluding the card itself) must be
        // `done` for the card to be dispatchable.
        let mut transitive = std::collections::HashSet::new();
        collect_transitive_deps(card_id, &deps_by_card, &mut transitive);
        let all_dependencies_met = transitive
            .iter()
            .all(|id| info_by_id.get(id.as_str()).map(|c| c.step.as_str()) == Some("done"));

        Ok(serde_json::json!({
            "card_id": card_id,
            "tree": tree,
            "dependency_count": transitive.len(),
            "all_dependencies_met": all_dependencies_met,
        }))
    }

    pub(crate) async fn handle_update_card(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = args
            .get("card_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("update_card requires 'card_id'"))?;
        let _scope = ctx.scope_card(card_id).await?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: update_card");

        let title = args
            .get("title")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let description = args
            .get("description")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let priority = args
            .get("priority")
            .and_then(|v| v.as_i64())
            .map(|n| n as i32);
        let new_step = args
            .get("step")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let blocked = args.get("blocked").and_then(|v| v.as_bool());
        let block_reason = args
            .get("block_reason")
            .map(|v| v.as_str().map(|s| s.to_string()));

        // A card's workflow can be re-pointed; validate the id like create_card
        // does. `step` is left to the caller — pass it alongside if the current
        // step doesn't exist in the new workflow.
        let workflow = match args.get("workflow").and_then(|v| v.as_str()).map(str::trim) {
            Some(w) if !w.is_empty() => {
                if crate::workflow::workflow_by_id(w).is_none() {
                    anyhow::bail!("unknown workflow id '{w}'");
                }
                Some(w.to_string())
            }
            _ => None,
        };
        // model/effort are nullable overrides: a string sets it, an explicit
        // null (or empty string) clears it back to the default, and omitting
        // the key leaves it untouched.
        let model = parse_nullable_override(&args, "model");
        crate::provider::registry::check_model(model.as_ref().and_then(|m| m.as_deref()))
            .map_err(anyhow::Error::msg)?;
        let effort = parse_nullable_override(&args, "effort");
        if let Some(Some(e)) = &effort {
            validate_effort(Some(e))?;
        }
        // Cost-aware auto-switch: a bool sets it, an explicit null clears it
        // back to inherit, and omitting the key leaves it untouched.
        let model_autoswitch: Option<Option<bool>> = if args.get("model_autoswitch").is_some() {
            Some(args.get("model_autoswitch").and_then(|v| v.as_bool()))
        } else {
            None
        };

        // A present `depends_on` array replaces the card's dependency set
        // (empty clears it); omitting the key leaves dependencies alone.
        // Resolve and validate it up front so a bad set fails before any field
        // is mutated.
        let requested_deps: Option<Vec<String>> = args
            .get("depends_on")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            });
        let validated_deps = match requested_deps {
            Some(deps) => {
                let project_id = ctx
                    .db
                    .get_card(card_id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("card not found: {card_id}"))?
                    .project_id;
                Some(validate_dependency_set(ctx, &project_id, card_id, deps).await?)
            }
            None => None,
        };

        let updated_at = Some(chrono::Utc::now().to_rfc3339());

        // Named library system prompt: present in args => touch the column.
        // Some(name) validates+canonicalizes and sets it, empty string clears
        // it; omitting the key leaves it untouched. Resolve before the sync
        // closure since it's an async DB lookup; unknown name errors.
        let system_prompt_name: Option<Option<String>> =
            if let Some(v) = args.get("system_prompt_name") {
                Some(
                    ctx.db
                        .resolve_system_prompt(v.as_str())
                        .await?
                        .map(|(name, _body)| name),
                )
            } else {
                None
            };

        // Same terminal-state + backlog-freeze policy the HTTP route applies.
        // Without it, MCP callers could re-point `workflow` on an in-flight
        // card, stranding it on a step the new workflow doesn't contain — the
        // next `complete_step` finds no successor and jumps it to `done`.
        let policy_intent = crate::card_policy::CardUpdateIntent {
            step: new_step.is_some(),
            title: title.is_some(),
            description: description.is_some(),
            priority: priority.is_some(),
            workflow: workflow.is_some(),
            model: model.is_some(),
            effort: effort.is_some(),
            blocked: blocked.is_some(),
            block_reason: block_reason.is_some(),
            depends_on: validated_deps.is_some(),
        };
        // Capture the previously assigned worker if this update is going
        // to change the step out from under it. The cancel runs after the
        // DB write succeeds so a failed update doesn't kill a worker for
        // no reason.
        let stale_worker_cell = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
        let stale_worker_writer = stale_worker_cell.clone();
        let to_intake_cell = std::sync::Arc::new(std::sync::Mutex::new(None::<&'static str>));
        let to_intake_writer = to_intake_cell.clone();
        let card = ctx
            .db
            .update_card_atomic(card_id, move |existing| {
                crate::card_policy::enforce_card_update_policy(&existing.step, &policy_intent)?;
                let step_changing = new_step.as_deref().is_some_and(|s| s != existing.step);
                *to_intake_writer.lock().unwrap() = new_step
                    .as_deref()
                    .filter(|_| step_changing)
                    .and_then(crate::db::crud::intake_outcome);
                let (worker_session_id, last_worker_session_id) =
                    if step_changing && let Some(sid) = existing.worker_session_id.clone() {
                        *stale_worker_writer.lock().unwrap() = Some(sid.clone());
                        (Some(None), Some(Some(sid)))
                    } else {
                        (None, None)
                    };
                Ok(UpdateCard {
                    title,
                    description,
                    priority,
                    step: new_step,
                    workflow,
                    model,
                    effort,
                    blocked,
                    block_reason,
                    worker_session_id,
                    last_worker_session_id,
                    updated_at,
                    model_autoswitch,
                    system_prompt_name,
                    ..Default::default()
                })
            })
            .await?
            .ok_or_else(|| anyhow::anyhow!("card not found: {card_id}"))?;

        // Unblocking is a fresh start, as it is through the UI: reset the
        // card's crash / no-progress counters, or the very next stumble
        // blocks it again.
        if blocked == Some(false)
            && let Err(e) = crate::worker::orchestrator::mark_card_unblocked(&ctx.db, card_id).await
        {
            tracing::warn!(card_id = %card_id, "Failed to reset counters on unblock: {e}");
        }

        // Persist the already-validated dependency replacement, if one was
        // requested. Validation ran before the field update, so this can't
        // fail on a bad set.
        if let Some(deps) = validated_deps {
            ctx.db.set_card_dependencies(card_id, deps).await?;
        }

        let deps = ctx
            .db
            .list_card_dependencies(card_id)
            .await
            .unwrap_or_default();
        let mut card_value = serde_json::to_value(&card).unwrap_or_else(|_| serde_json::json!({}));
        if let Some(obj) = card_value.as_object_mut() {
            obj.insert("depends_on".into(), serde_json::json!(deps));
        }

        ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "card-update".into(),
            session_id: card.project_id.clone(),
            data: serde_json::json!({ "card": card_value }),
        });

        let stale_sid = stale_worker_cell.lock().unwrap().take();
        let intake = *to_intake_cell.lock().unwrap();
        if let Some(reason) = intake {
            // Back to backlog/todo: the update already ended the run and
            // severed the resume link; seal the worker so the next pickup is
            // fresh.
            if let Some(sid) = stale_sid.or_else(|| card.last_worker_session_id.clone()) {
                seal_restarted_worker(ctx, &sid, reason);
            }
        } else if let Some(sid) = stale_sid {
            let _ = ctx.db.close_card_run(card_id, &sid, "moved", None).await;
            cancel_stale_worker(ctx, &sid);
        }

        Ok(serde_json::json!({
            "status": "ok",
            "card": {
                "id": card.id,
                "title": card.title,
                "step": card.step,
                "priority": card.priority,
                "workflow": card.workflow,
                "model": card.model,
                "effort": card.effort,
                "blocked": card.blocked,
                "block_reason": card.block_reason,
                "depends_on": deps,
            }
        }))
    }

    pub(crate) async fn handle_delete_card(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = args
            .get("card_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("delete_card requires 'card_id'"))?;
        let _scope = ctx.scope_card(card_id).await?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: delete_card");

        // Look up the project_id before cascade so we can broadcast a
        // card-delete event with it after the row is gone.
        let project_id = ctx
            .db
            .get_card(card_id)
            .await?
            .map(|c| c.project_id)
            .ok_or_else(|| anyhow::anyhow!("card not found: {card_id}"))?;

        // Atomic cascade.
        let _ = ctx.db.delete_card_cascade(card_id).await?;

        ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
            event_type: "card-delete".into(),
            session_id: project_id.clone(),
            data: serde_json::json!({ "cardId": card_id, "projectId": project_id }),
        });

        Ok(serde_json::json!({
            "status": "ok",
            "message": format!("Card {card_id} deleted"),
        }))
    }

    pub(crate) async fn handle_move_card_to_done(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = args
            .get("card_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("move_card_to_done requires 'card_id'"))?;
        let _scope = ctx.scope_card(card_id).await?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: move_card_to_done");
        move_card_to_terminal_step(ctx, card_id, "done", None).await
    }

    pub(crate) async fn handle_move_card_to_wont_do(
        &self,
        args: Value,
        ctx: &ToolCallContext,
    ) -> anyhow::Result<Value> {
        let card_id = args
            .get("card_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("move_card_to_wont_do requires 'card_id'"))?;
        let _scope = ctx.scope_card(card_id).await?;

        tracing::info!(session_id = %ctx.session_id, card_id = %card_id, "MCP tool: move_card_to_wont_do");

        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        move_card_to_terminal_step(ctx, card_id, "wont_do", reason).await
    }
}

/// Shared implementation for `move_card_to_done` / `move_card_to_wont_do`.
/// Both terminal moves need to (a) atomically advance the step, (b) capture
/// any worker that was previously assigned, and (c) cancel that worker so
/// it can't keep advancing a now-obsolete step. The path is identical apart
/// from the target step + optional `wont_do` reason.
async fn move_card_to_terminal_step(
    ctx: &ToolCallContext,
    card_id: &str,
    target_step: &str,
    block_reason: Option<String>,
) -> anyhow::Result<Value> {
    let stale_worker_cell = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let stale_worker_writer = stale_worker_cell.clone();
    let prev_step_cell = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let prev_step_writer = prev_step_cell.clone();
    let target_step_owned = target_step.to_string();
    let target_for_closure = target_step_owned.clone();

    let card = ctx
        .db
        .update_card_atomic(card_id, move |existing| {
            // Idempotent re-move is a no-op; the closure's UpdateCard
            // returned below still applies, but we skip the cancel.
            let step_changing = existing.step != target_for_closure;
            if step_changing {
                *prev_step_writer.lock().unwrap() = Some(existing.step.clone());
            }
            let (worker_session_id, last_worker_session_id) =
                if step_changing && let Some(sid) = existing.worker_session_id.clone() {
                    *stale_worker_writer.lock().unwrap() = Some(sid.clone());
                    (Some(None), Some(Some(sid)))
                } else {
                    (None, None)
                };
            Ok(UpdateCard {
                step: Some(target_for_closure.clone()),
                block_reason: block_reason.clone().map(Some),
                worker_session_id,
                last_worker_session_id,
                updated_at: Some(chrono::Utc::now().to_rfc3339()),
                ..Default::default()
            })
        })
        .await?
        .ok_or_else(|| anyhow::anyhow!("card not found: {card_id}"))?;

    ctx.broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
        event_type: "card-update".into(),
        session_id: card.project_id.clone(),
        data: serde_json::json!({ "card": card }),
    });

    // Capture the prior worker session for cleanup, then also clear its
    // todos before the cancel kicks in. We use `last_worker_session_id`
    // as a fallback when the card was already unassigned (a previously
    // finished worker still leaves a snapshot behind), so the panel
    // disappears even when the move just reaffirms an idle terminal state.
    let stale_sid = stale_worker_cell.lock().unwrap().take();
    let cleanup_sid = stale_sid
        .clone()
        .or_else(|| card.last_worker_session_id.clone());
    if let Some(ref sid) = cleanup_sid {
        crate::worker::orchestrator::clear_session_todos(&ctx.db, &ctx.broadcaster, sid).await;
        // Resolve the card's own project folder, not the caller's: the
        // voice assistant moves cards in folders other than its own.
        if let Ok(Some(project)) = ctx.db.get_project(&card.project_id).await
            && let Ok(Some(folder)) = ctx.db.get_folder(&project.folder_id).await
        {
            crate::worker::worktree::finalize_worktree(&folder.path, card_id, sid, &ctx.db).await;
        }
    }
    if let Some(sid) = stale_sid {
        let _ = ctx.db.close_card_run(card_id, &sid, "moved", None).await;
        cancel_stale_worker(ctx, &sid);
    }

    let prev_step = prev_step_cell.lock().unwrap().take();
    if let Some(old_step) = prev_step {
        crate::plugin::notify::fire_card_step_after(
            &ctx.db,
            card_id,
            &card.title,
            &card.project_id,
            &old_step,
            &card.step,
        )
        .await;
    }

    Ok(serde_json::json!({
        "status": "ok",
        "card": {
            "id": card.id,
            "title": card.title,
            "step": card.step,
        }
    }))
}

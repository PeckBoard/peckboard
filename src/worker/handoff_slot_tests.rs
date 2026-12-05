//! Regression tests for worker-slot accounting across an assigned-step
//! handoff (plan v143).
//!
//! `complete_step` / `finish_card` / `wont_do_card` clear the card's
//! `worker_session_id` from INSIDE the live turn, so the old worker is still
//! running while the card looks unassigned. The orchestrator then counted a
//! free slot and started the next backlog card past `worker_count`. The
//! original AUTOMATIC foreground turn (the one the scheduler launched) must
//! keep counting once, until it exits or 60 seconds (monotonic) after the
//! closure. Manual turns, follow-ups, replacement runs and usage-limit waits
//! must neither open, renew nor hold the slot.
//!
//! Worker A is started through the real scheduler pass
//! (`check_and_spawn_workers_at`, project model `mock:block`), so it is a
//! genuine automatic launch. `mock:block` is a `NoopProvider` turn that stays
//! "running" until cancelled, so no sleeps are involved. Backlog card B is
//! created only after A runs. Manual launches are sent straight to the
//! session with `send_message_locked`. The deadline test drives
//! `tokio::time::Instant` with `pause` / `advance`.
//!
//! The handoff registry is process-wide, so card ids are unique per test and
//! a dedicated test runs two distinct `AppState`s side by side.

use std::sync::Arc;
use std::time::Duration;

use crate::db::models::{NewCard, NewFolder, NewProject, Session};
use crate::provider::message::UserMessage;
use crate::provider::stream::SpawnConfig;
use crate::service::mcp_server::{McpToolRegistry, ToolCallContext};
use crate::state::AppState;
use crate::worker::orchestrator::check_and_spawn_workers_at;

struct Fx {
    state: Arc<AppState>,
    _dir: tempfile::TempDir,
    /// The automatically launched (closing) worker session of card A.
    old: String,
    /// The card the old worker holds.
    a: String,
    /// Backlog card waiting for a slot.
    b: String,
}

async fn new_card(state: &AppState, id: &str, step: &str, priority: i32) {
    let ts = chrono::Utc::now().to_rfc3339();
    state
        .db
        .create_card(NewCard {
            id: id.into(),
            project_id: "p1".into(),
            title: format!("Card {id}"),
            description: "".into(),
            step: step.into(),
            priority,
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

/// A project at `worker_count` whose card A is picked up by the real
/// scheduler and runs a `mock:block` turn; B enters the backlog afterwards.
async fn fixture(worker_count: i32) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let state = crate::auth::middleware::tests::test_state(dir.path());
    crate::provider::test_double::register_mock_provider(&state.provider_registry).await;
    let uid = uuid::Uuid::new_v4().to_string();
    let (a, b) = (format!("ca-{uid}"), format!("cb-{uid}"));
    let ts = chrono::Utc::now().to_rfc3339();
    state
        .db
        .create_folder(NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: dir.path().to_string_lossy().into_owned(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
    state
        .db
        .create_project(NewProject {
            id: "p1".into(),
            name: "P".into(),
            context: "".into(),
            folder_id: "f1".into(),
            worker_count,
            status: "active".into(),
            workflow: "task".into(),
            model: Some("mock:block".into()),
            effort: None,
            parallel_instructions: false,
            auto_notify_changes: true,
            worker_communication: false,
            created_at: ts.clone(),
            last_accessed_at: ts,
            budget_usd_cents: None,
            budget_period: None,
            worktree_isolation: false,
        })
        .await
        .unwrap();
    new_card(&state, &a, "in_progress", 1).await;
    check_and_spawn_workers_at(&state, chrono::Utc::now()).await;
    let launched = state.db.list_worker_sessions_by_card(&a).await.unwrap();
    assert_eq!(launched.len(), 1, "the scheduler launched A");
    let old = launched[0].id.clone();
    assert!(
        state.session_manager.is_running(&old).await,
        "A's turn is live"
    );
    assert_eq!(
        state
            .db
            .get_card(&a)
            .await
            .unwrap()
            .unwrap()
            .worker_session_id,
        Some(old.clone())
    );
    new_card(&state, &b, "backlog", 9).await;
    Fx {
        state,
        _dir: dir,
        old,
        a,
        b,
    }
}

impl Fx {
    /// A MANUAL turn straight into the old session (not the scheduler),
    /// dispatched with `model`.
    async fn manual_turn_with(&self, model: &str) {
        let m = &self.state.session_manager;
        let lock = m.lock_session(&self.old).await;
        m.send_message_locked(
            &lock,
            UserMessage::from_text("follow up"),
            &self.state.db,
            &self.state.broadcaster,
            SpawnConfig {
                model: model.into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        drop(lock);
        assert!(m.is_running(&self.old).await, "manual turn is live");
    }

    /// A manual turn that stays running until cancelled.
    async fn manual_turn(&self) {
        self.manual_turn_with("mock:block").await;
    }

    /// Call a terminal card tool as the old worker, from inside its live turn.
    async fn close_step(&self, tool: &str) {
        let ctx = ToolCallContext {
            session_id: self.old.clone(),
            project_id: Some("p1".into()),
            card_id: Some(self.a.clone()),
            folder_id: "f1".into(),
            db: Arc::new(self.state.db.clone()),
            broadcaster: self.state.broadcaster.clone(),
            provider_registry: Some(self.state.provider_registry.clone()),
            data_dir: None,
            device_registry: None,
            background: None,
        };
        McpToolRegistry::new()
            .handle_tool_call(tool, serde_json::json!({ "handoff_context": "done" }), &ctx)
            .await
            .unwrap();
        assert!(
            self.state.session_manager.is_running(&self.old).await,
            "the closing turn is still running right after {tool}"
        );
        let card = self.state.db.get_card(&self.a).await.unwrap().unwrap();
        assert!(
            card.worker_session_id.is_none(),
            "{tool} released the claim"
        );
    }

    /// Worker sessions on `card` other than the old worker.
    async fn sessions_on(&self, card: &str) -> Vec<Session> {
        self.state
            .db
            .list_worker_sessions_by_card(card)
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.id != self.old)
            .collect()
    }

    async fn tick(&self) {
        check_and_spawn_workers_at(&self.state, chrono::Utc::now()).await;
    }

    async fn exit_old_turn(&self) {
        self.state.session_manager.cancel_and_wait(&self.old).await;
        assert!(!self.state.session_manager.is_running(&self.old).await);
    }
}

/// Cap 1: backlog B must not start while A's closing turn still runs; once
/// that turn exits, A's next step gets the free slot, not B. Red before the
/// fix: B started on the first pass after the handoff.
async fn closing_turn_holds_the_only_slot(tool: &str) {
    let fx = fixture(1).await;
    fx.close_step(tool).await;

    fx.tick().await;
    assert!(
        fx.sessions_on(&fx.b).await.is_empty(),
        "{tool}: backlog started past worker_count while the old turn runs"
    );
    assert_eq!(
        fx.state.db.get_card(&fx.b).await.unwrap().unwrap().step,
        "backlog",
        "{tool}: B stays in backlog"
    );

    // The original turn exits: the slot is released exactly once.
    fx.exit_old_turn().await;
    fx.tick().await;
    if tool == "wont_do_card" {
        // Nothing follows a dropped card, so backlog takes the slot.
        assert_eq!(fx.sessions_on(&fx.b).await.len(), 1);
    } else {
        assert_eq!(
            fx.sessions_on(&fx.a).await.len(),
            1,
            "{tool}: the card's next step (review) is picked up first"
        );
        assert!(
            fx.sessions_on(&fx.b).await.is_empty(),
            "{tool}: the next step goes before new backlog work"
        );
    }
}

#[tokio::test]
async fn complete_step_keeps_the_slot_until_the_turn_exits() {
    closing_turn_holds_the_only_slot("complete_step").await;
}

#[tokio::test]
async fn finish_card_keeps_the_slot_until_the_turn_exits() {
    closing_turn_holds_the_only_slot("finish_card").await;
}

#[tokio::test]
async fn wont_do_card_keeps_the_slot_until_the_turn_exits() {
    closing_turn_holds_the_only_slot("wont_do_card").await;
}

/// Cap 2: the second slot is genuinely free, so B starts straight away while
/// A is counted once (not twice) and gets no duplicate worker.
#[tokio::test]
async fn second_slot_stays_available_while_the_closing_turn_runs() {
    let fx = fixture(2).await;
    fx.close_step("complete_step").await;

    fx.tick().await;
    assert_eq!(fx.sessions_on(&fx.b).await.len(), 1, "B uses the free slot");
    assert!(
        fx.sessions_on(&fx.a).await.is_empty(),
        "same-card guard: no second agent on A while the old turn runs"
    );
}

/// A hung closing turn cannot pin the slot forever: `HANDOFF_TTL` after the
/// closure backlog may start. One nanosecond earlier it may not.
///
/// Driven by the handoff module's frozen per-scope test clock, NOT by
/// `tokio::time::pause`: a paused runtime auto-advances whenever it is idle
/// (every DB/gate await, plus the `mock:block` run's own 20 ms sleep loop),
/// which under parallel load crossed the deadline before the assertion.
#[tokio::test]
async fn a_hung_closing_turn_releases_the_slot_after_sixty_seconds() {
    use crate::worker::handoff::{HANDOFF_TTL, advance_clock_for_tests, scope_of};
    let fx = fixture(1).await;
    let scope = scope_of(&fx.state.provider_registry);
    fx.close_step("complete_step").await;

    advance_clock_for_tests(scope, HANDOFF_TTL - Duration::from_nanos(1));
    fx.tick().await;
    assert!(
        fx.sessions_on(&fx.b).await.is_empty(),
        "1 ns before the deadline the slot is still held"
    );
    assert!(
        fx.state.session_manager.is_running(&fx.old).await,
        "the old turn is still the hung original run"
    );

    advance_clock_for_tests(scope, Duration::from_nanos(1));
    fx.tick().await;
    assert_eq!(
        fx.sessions_on(&fx.b).await.len(),
        1,
        "exactly at the deadline: backlog starts although the old worker is hung"
    );
    // The same-card guard still holds for the hung worker's own card.
    assert!(fx.sessions_on(&fx.a).await.is_empty());
}

/// A manual follow-up turn on the old worker (a user message after the
/// automatic turn exited) is not the original turn: it holds no slot.
#[tokio::test]
async fn a_manual_followup_turn_does_not_hold_the_slot() {
    let fx = fixture(1).await;
    fx.close_step("complete_step").await;
    fx.exit_old_turn().await;

    fx.manual_turn().await;
    fx.tick().await;

    assert!(
        fx.sessions_on(&fx.a).await.is_empty(),
        "the same-card guard still defers A's next step while a run is live"
    );
    assert_eq!(
        fx.sessions_on(&fx.b).await.len(),
        1,
        "the manual run holds no slot, so backlog starts"
    );
}

/// A manual dispatch that REPLACES the closing run while the handoff is open
/// forgets the automatic launch: the replacement holds no slot.
///
/// The replacement is a quick `mock:echo` turn, not a second `mock:block`
/// run: `NoopProvider` keeps one blocked run per session, so a second block
/// dispatch would drop the first run's stop handle, end BOTH runs and let the
/// card's reviewer take the slot for a reason that has nothing to do with the
/// handoff. The original block run stays live throughout, so the release can
/// only come from the replaced launch.
#[tokio::test]
async fn a_replacement_run_drops_the_handoff() {
    let fx = fixture(1).await;
    fx.close_step("complete_step").await;
    fx.manual_turn_with("mock:echo").await;
    assert!(
        fx.state.session_manager.is_running(&fx.old).await,
        "the original run is still live: only the replacement ended the handoff"
    );

    fx.tick().await;
    assert_eq!(
        fx.sessions_on(&fx.b).await.len(),
        1,
        "only the original automatic run holds the slot"
    );
    assert!(
        fx.sessions_on(&fx.a).await.is_empty(),
        "same-card guard: no second agent on A while its run is live"
    );
}

/// Once the original turn has exited, the slot is free at once, long before
/// the 60 s window ends.
#[tokio::test]
async fn an_exited_turn_releases_the_slot_without_waiting() {
    let fx = fixture(1).await;
    fx.close_step("complete_step").await;
    fx.exit_old_turn().await;

    fx.tick().await;
    assert_eq!(
        fx.sessions_on(&fx.a).await.len(),
        1,
        "exit released the slot: the next step started"
    );
}

/// The registry is process-wide; pruning on behalf of ANOTHER `AppState`
/// (its own manager, where this session is not running) must not drop this
/// project's open handoff.
#[tokio::test]
async fn another_states_pass_does_not_prune_this_handoff() {
    let fx = fixture(1).await;
    fx.close_step("complete_step").await;

    let other_dir = tempfile::tempdir().unwrap();
    let other = crate::auth::middleware::tests::test_state(other_dir.path());
    check_and_spawn_workers_at(&other, chrono::Utc::now()).await;

    fx.tick().await;
    assert!(
        fx.sessions_on(&fx.b).await.is_empty(),
        "an unrelated state's pass released this project's slot"
    );
}

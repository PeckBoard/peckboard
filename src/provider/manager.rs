use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::Mutex;
use tokio::sync::OwnedMutexGuard;
use tokio::sync::mpsc;

use crate::db::Db;
use crate::db::models::{NewQueuedMessage, QueuedMessage};
use crate::plugin::manager::PluginManager;
use crate::provider::agent::{ProcessCompletion, SendMessageContext};
use crate::provider::message::UserMessage;
use crate::provider::registry::{AnswerTransport, ProviderRegistry};
use crate::provider::resume::ResumeHandle;
use crate::provider::stream::SpawnConfig;
use crate::ws::broadcaster::{Broadcaster, WsEvent};

/// Default provider id used when a model string has no `provider:` prefix.
pub const DEFAULT_PROVIDER: &str = "claude";
async fn broadcast_unavailable(
    db: &Db,
    broadcaster: &Broadcaster,
    session_id: &str,
    error: &crate::provider::availability::ModelUnavailable,
    manual_switch_required: bool,
) {
    if let Ok(event) = db
        .append_event(
            session_id,
            "model-unavailable",
            serde_json::json!({
                "model": error.model,
                "reason": error.reason,
                "message": error.message,
                "retry_at": error.retry_at,
                "manual_switch_required": manual_switch_required,
            }),
        )
        .await
    {
        crate::provider::limit_recovery::broadcast_event(broadcaster, &event);
    }
}
/// User-facing explanation for a refused dispatch into a sealed session.
pub const SESSION_SEALED_MESSAGE: &str =
    "This session is sealed (its card moved on). Start a new session.";

/// Dispatch refused: the session is sealed (`sessions.sealed_at` is set).
///
/// INVARIANT: no agent ever runs in a sealed session. A sealed session is a
/// dead end — its transcript stays readable, but every agent call (HTTP
/// send, MCP `send_message`, the queue drain, worker dispatch, boot resume,
/// background-task wakes, keepalive, handover) is refused. Enforced at the
/// single dispatch chokepoint, [`SessionManager::send_message_locked`] — the
/// only place a `SendMessageContext` is built and `AgentProvider::
/// send_message` called — by re-reading the row under the per-session
/// [`SessionLock`]. Sealing (`Db::seal_session`) writes under that same
/// lock, so a dispatcher either sees the seal or finished spawning before it
/// (and the sealer terminates that run). `send_or_queue` also refuses before
/// it can park a message in the queue. Callers downcast to this type to map
/// it (HTTP returns 409 `session_sealed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSealed {
    pub session_id: String,
}

impl std::fmt::Display for SessionSealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "session {} is sealed: {SESSION_SEALED_MESSAGE}",
            self.session_id
        )
    }
}

impl std::error::Error for SessionSealed {}

/// `Err(SessionSealed)` when `session_id` is sealed. Lets callers that do
/// work before dispatching (clear, model switch, appending the user event)
/// refuse up front; the authoritative check is in `send_message_locked`.
pub async fn ensure_not_sealed(db: &Db, session_id: &str) -> anyhow::Result<()> {
    match db.get_session(session_id).await? {
        Some(s) if s.sealed_at.is_some() => Err(SessionSealed {
            session_id: session_id.to_string(),
        }
        .into()),
        _ => Ok(()),
    }
}

/// True when `err` is (or wraps) a [`SessionSealed`] refusal.
pub fn is_session_sealed(err: &anyhow::Error) -> bool {
    err.downcast_ref::<SessionSealed>().is_some()
}

/// Outcome of `SessionManager::send_or_queue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    /// The message was dispatched to the provider; an agent run started.
    Started,
    /// The session was already running an agent; the message was written to
    /// the persistent `queued_messages` queue and will be delivered when
    /// the current run completes.
    Queued,
}

/// What `send_or_queue` does with a message that arrives while the
/// session is already mid-turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MidTurnPolicy {
    /// Persist in `queued_messages` and deliver when the current run
    /// completes. The default everywhere a human or another agent sends
    /// into a busy session: the working agent is never interrupted.
    Queue,
    /// Hand the message to the live turn when the provider can take it
    /// mid-run: mid-stream injection (Claude stdin envelopes) or
    /// `answer_transport: stdin` (mock:ask / a plugin reading
    /// `peckboard_provider_read_stdin`). Falls back to the queue when the
    /// provider can do neither. Reserved for flows that must reach the
    /// running agent now: ask_user answers and the explicit per-message
    /// "send now" force path.
    Inject,
}

/// Proof token: the bearer holds the per-session lock for `session_id`.
///
/// The only way to construct one is via `SessionManager::lock_session` or
/// `try_lock_session`, so a `&SessionLock` parameter on
/// `send_message_locked` is a compile-time guarantee that the caller has
/// serialised against every other `is_running → dispatch` decision for
/// this session. Pre-merge, four code paths were dispatching without the
/// lock and double-spawning agents; this type makes that bug a type error.
pub struct SessionLock {
    _guard: OwnedMutexGuard<()>,
    session_id: String,
}

impl SessionLock {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

/// A user turn handed to a provider, kept only until that turn settles.
///
/// Auth recovery replays it: by the time a 401 comes back the CLI has
/// already consumed the message, so nothing else in the system knows what
/// to re-send. Bytes are deliberately NOT kept — only the attachment ids,
/// re-resolved from the attachments dir at delivery, exactly as the
/// durable queue does.
#[derive(Debug, Clone)]
pub struct DispatchedTurn {
    pub text: String,
    pub attachment_ids: Vec<String>,
    /// Full model id, provider prefix and `@account` suffix intact — a
    /// replay must land on the same account the turn was billed to.
    pub model: String,
    pub effort: Option<String>,
    /// Last event before dispatch, used to prove a failed turn had no output/tools.
    pub after_seq: i32,
    pub run_id: u64,
    pub requires_tools: bool,
    pub requires_images: bool,
    pub failover_attempts: u8,
    pub input_text: String,
    pub pending_plan_review: bool,
    pub pending_doc_review: Option<String>,
}

/// Provider-agnostic dispatcher that owns the registry and routes session
/// operations to the right `AgentProvider` based on the model id.
///
/// Holds a per-session lock used by `send_or_queue` and `drain_queued`
/// so that the "is running? → spawn or enqueue" decision is atomic, and
/// the watchdog can detect in-flight handler work via `try_lock_session`.
pub struct SessionManager {
    registry: Arc<ProviderRegistry>,
    completion_tx: mpsc::Sender<ProcessCompletion>,
    completion_rx: Arc<Mutex<Option<mpsc::Receiver<ProcessCompletion>>>>,
    session_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    /// Plugin host handed to each provider via `SendMessageContext` (crate
    /// providers run MCP tools during a turn through it, and its plugin MCP
    /// tool names are pre-approved at dispatch). Defaults to an empty
    /// (no-op) manager; the real one is wired in main via `with_plugins`.
    plugins: Arc<PluginManager>,
    /// Sudo-askpass wiring (helper script path, endpoint URL, token
    /// registry). `None` (tests, or the helper failed to write) means
    /// sessions get no `SUDO_ASKPASS` env and `sudo -A` stays unavailable.
    askpass: Option<crate::service::askpass::AskpassEnv>,
    /// Encrypted-env-var unlock registry — the SAME `Arc` as
    /// `AppState.env_unlock`. `None` in tests (custom env injection skipped).
    /// Wired from `main` via [`Self::with_env_unlock`].
    env_unlock: Option<Arc<crate::service::env_vars::EnvUnlockRegistry>>,
    /// Session ids whose in-flight handover has an actually-dispatched
    /// doc-generation turn. Set by `crate::handover` right after the doc
    /// turn's `send_message_locked` call returns `Ok`; cleared once the
    /// handover finalizes or aborts. In-memory (not persisted): a
    /// `handover_run_id` watermark alone only bounds runs dispatched
    /// BEFORE the park, not ones dispatched after, so a completion whose
    /// `run_id` clears that bar is not proof it's the doc turn's — e.g. the
    /// orchestrator resuming an ordinary worker chunk into a session whose
    /// handover hasn't been cleared yet. This set is the actual proof.
    /// Resets empty on restart, which is safe: `reconcile_parked_handovers`
    /// aborts every still-parked handover at startup before any completion
    /// is processed.
    handover_doc_dispatched: Arc<Mutex<HashSet<String>>>,
    /// The user turn most recently dispatched into each session, dropped
    /// once that turn settles. Read by [`crate::provider::auth_recovery`]
    /// to rebuild a turn the provider consumed before failing to
    /// authenticate. In-memory: it only has to survive from dispatch to
    /// completion, and anything that must outlive a restart is written to
    /// `queued_messages` by the recovery path itself.
    last_dispatched: Arc<Mutex<HashMap<String, DispatchedTurn>>>,
}

impl SessionManager {
    pub fn new(registry: Arc<ProviderRegistry>) -> Self {
        let (completion_tx, completion_rx) = mpsc::channel(64);
        SessionManager {
            registry,
            completion_tx,
            completion_rx: Arc::new(Mutex::new(Some(completion_rx))),
            session_locks: Arc::new(Mutex::new(HashMap::new())),
            plugins: Arc::new(PluginManager::empty()),
            askpass: None,
            env_unlock: None,
            handover_doc_dispatched: Arc::new(Mutex::new(HashSet::new())),
            last_dispatched: Arc::new(Mutex::new(HashMap::new())),
        }
    }
    /// A second handle onto `other`'s **per-session lock map**, for observers
    /// that must be able to tell whether a dispatcher is mid-flight on a
    /// session.
    ///
    /// The lock map and the provider registry are the only shared state: the
    /// clone gets its own (unused) completion channel because it dispatches
    /// nothing, and no plugin/askpass/env-unlock wiring.
    ///
    /// Built for the worker watchdog. Handing it a plain
    /// [`SessionManager::new`] makes its `try_lock_session` guard inert — a
    /// fresh manager starts with an empty map, so every try-lock trivially
    /// succeeds and the sweeps can clear a card's claim out from under a live
    /// dispatch.
    pub fn sharing_locks_with(other: &SessionManager) -> Self {
        let (completion_tx, completion_rx) = mpsc::channel(1);
        SessionManager {
            registry: other.registry.clone(),
            completion_tx,
            completion_rx: Arc::new(Mutex::new(Some(completion_rx))),
            session_locks: other.session_locks.clone(),
            plugins: Arc::new(PluginManager::empty()),
            askpass: None,
            env_unlock: None,
            handover_doc_dispatched: Arc::new(Mutex::new(HashSet::new())),
            last_dispatched: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The `worker::handoff` scope of this manager: its provider registry,
    /// shared with `AppState`, the MCP tool context and the watchdog's copy.
    pub(crate) fn handoff_scope(&self) -> crate::worker::handoff::Scope {
        crate::worker::handoff::scope_of(&self.registry)
    }

    /// Wire the sudo-askpass bridge so dispatched sessions can run
    /// `sudo -A` (masked password dialog in the UI, see `service::askpass`).
    pub fn with_askpass(mut self, askpass: Option<crate::service::askpass::AskpassEnv>) -> Self {
        self.askpass = askpass;
        self
    }

    /// Wire the encrypted-env-var unlock registry (same `Arc` as
    /// `AppState.env_unlock`) so dispatched interactive sessions can merge
    /// custom env vars and prompt to unlock encrypted ones over WS.
    pub fn with_env_unlock(
        mut self,
        registry: Option<Arc<crate::service::env_vars::EnvUnlockRegistry>>,
    ) -> Self {
        self.env_unlock = registry;
        self
    }

    /// The askpass registry wired via [`Self::with_askpass`], if any — the
    /// `/api/askpass` routes resolve tokens and pending requests through it.
    pub fn askpass_registry(&self) -> Option<&crate::service::askpass::AskpassRegistry> {
        self.askpass.as_ref().map(|a| &a.registry)
    }

    /// Attach the application's plugin host so providers dispatched by this
    /// manager can run plugin MCP tools during a turn. Without this,
    /// `SendMessageContext::plugins` is an empty manager with no plugins.
    pub fn with_plugins(mut self, plugins: Arc<PluginManager>) -> Self {
        self.plugins = plugins;
        self
    }

    /// Mark that a handover doc-generation turn was actually dispatched
    /// for `session_id` — called by `crate::handover` right after the doc
    /// turn's `send_message_locked` returns `Ok`. `handle_completion` uses
    /// this to tell that turn's completion from a later, unrelated
    /// dispatch into the same still-parked session.
    pub async fn mark_handover_doc_dispatched(&self, session_id: &str) {
        self.handover_doc_dispatched
            .lock()
            .await
            .insert(session_id.to_string());
    }

    /// Clear the mark — called once the handover finalizes or aborts, so a
    /// later handover on the same session starts with a clean slate.
    pub async fn clear_handover_doc_dispatched(&self, session_id: &str) {
        self.handover_doc_dispatched.lock().await.remove(session_id);
    }

    /// Whether a doc-generation turn was actually dispatched for the
    /// in-flight handover on `session_id`.
    pub async fn is_handover_doc_dispatched(&self, session_id: &str) -> bool {
        self.handover_doc_dispatched
            .lock()
            .await
            .contains(session_id)
    }
    /// The user turn last dispatched into `session_id`, if it hasn't been
    /// forgotten yet. See [`DispatchedTurn`].
    pub async fn last_dispatched_turn(&self, session_id: &str) -> Option<DispatchedTurn> {
        self.last_dispatched.lock().await.get(session_id).cloned()
    }

    /// Read the replay only if this completion belongs to the locked session's current turn.
    pub(crate) async fn dispatched_turn_for_completion(
        &self,
        lock: &SessionLock,
        run_id: u64,
    ) -> Option<DispatchedTurn> {
        self.last_dispatched
            .lock()
            .await
            .get(lock.session_id())
            .filter(|turn| turn.run_id == run_id)
            .cloned()
    }

    /// Claim a completion's replay once, without dropping a newer turn's snapshot.
    pub(crate) async fn take_dispatched_turn_for_completion(
        &self,
        lock: &SessionLock,
        run_id: u64,
    ) -> Option<DispatchedTurn> {
        let mut turns = self.last_dispatched.lock().await;
        let id = lock.session_id();
        if turns.get(id).is_some_and(|turn| turn.run_id == run_id) {
            turns.remove(id)
        } else {
            None
        }
    }
    /// Drop the replay snapshot for `session_id`. Called for every
    /// settled turn that isn't being replayed, so the map holds at most
    /// one entry per session with a turn in flight.
    pub async fn forget_dispatched_turn(&self, session_id: &str) {
        self.last_dispatched.lock().await.remove(session_id);
    }

    /// Take the completion receiver. Called once at startup to set up the
    /// worker-done listener loop.
    pub async fn take_completion_rx(&self) -> Option<mpsc::Receiver<ProcessCompletion>> {
        self.completion_rx.lock().await.take()
    }

    /// Acquire the per-session lock. All paths that mutate a session's run
    /// state (`send_or_queue`, `drain_queued`, the orchestrator spawn loop)
    /// MUST hold this lock to keep the "is_running → spawn or enqueue"
    /// decision atomic. The watchdog uses `try_lock_session` to skip
    /// sessions whose handler is mid-flight.
    ///
    /// The returned `SessionLock` is the proof token required to call
    /// `send_message_locked`.
    pub async fn lock_session(&self, session_id: &str) -> SessionLock {
        let lock = {
            let mut map = self.session_locks.lock().await;
            map.entry(session_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        SessionLock {
            _guard: lock.lock_owned().await,
            session_id: session_id.to_string(),
        }
    }

    /// Best-effort try-lock used by the watchdog. Returns None if the lock
    /// is currently held (i.e. a handler is mid-flight on this session).
    pub async fn try_lock_session(&self, session_id: &str) -> Option<SessionLock> {
        let lock = {
            let mut map = self.session_locks.lock().await;
            map.entry(session_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        lock.try_lock_owned().ok().map(|g| SessionLock {
            _guard: g,
            session_id: session_id.to_string(),
        })
    }

    /// Drop lock entries that nobody else holds a reference to.
    ///
    /// `lock_session` / `try_lock_session` clone the `Arc<Mutex<()>>`
    /// into the returned `SessionLock`'s guard, so a strong count > 1
    /// means a guard is live (or about to be live — see the race
    /// note below). A strong count of exactly 1 means only the map
    /// holds the `Arc` and the entry is provably unused; we can drop
    /// it and the next `lock_session` will re-create it transparently.
    ///
    /// The race: a caller about to call `lock_session` is racing
    /// against this sweep. Both paths take `self.session_locks.lock()`
    /// first, so we serialise on the outer map mutex. If the sweep
    /// wins, the caller just inserts a fresh entry on its next access
    /// — that's a no-op visible to callers since the `Arc<Mutex<()>>`
    /// for a session id has no persistent state.
    ///
    /// Returns the number of entries removed (for tests + tracing).
    /// Cost is O(N) over the map; intended for a low-frequency
    /// background sweep, not the hot path.
    pub async fn evict_idle_locks(&self) -> usize {
        let mut map = self.session_locks.lock().await;
        let before = map.len();
        map.retain(|_, lock| Arc::strong_count(lock) > 1);
        before - map.len()
    }

    /// Spawn a background task that periodically evicts idle lock-map
    /// entries. Returns the join handle so the caller (`main`) can hold
    /// it without leaking. Clones only the inner `Arc<Mutex<HashMap>>`
    /// — keeping the manager itself ownable-by-value lets `AppState`
    /// stay non-Arc, which matters because the hot paths (route
    /// handlers, orchestrator) already access it through `&AppState`.
    ///
    /// The sweep cadence is generous because the per-entry overhead is
    /// tiny (a HashMap bucket + an `Arc`) and we don't want this
    /// competing for the outer map mutex with hot-path dispatchers.
    pub fn spawn_lock_sweeper(&self) -> tokio::task::JoinHandle<()> {
        let locks = self.session_locks.clone();
        tokio::spawn(async move {
            const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);
            loop {
                tokio::time::sleep(SWEEP_INTERVAL).await;
                let mut map = locks.lock().await;
                let before = map.len();
                map.retain(|_, lock| Arc::strong_count(lock) > 1);
                let evicted = before - map.len();
                drop(map);
                if evicted > 0 {
                    tracing::debug!("Session lock sweep: evicted {evicted} idle entries");
                }
            }
        })
    }

    /// Dispatch a new agent run for `lock.session_id()`.
    ///
    /// The `&SessionLock` parameter is the compile-time proof that the
    /// per-session lock is held — every dispatch site must obtain one via
    /// `lock_session` (or `try_lock_session`) first, which serialises this
    /// call against every other `is_running → dispatch` decision for the
    /// same session. External callers should prefer the higher-level
    /// `send_or_queue` / `drain_queued`, which acquire the lock for you;
    /// reach for this directly only when you've already locked because
    /// you needed a custom check (e.g. the route handler that appends a
    /// user event before dispatching).
    ///
    /// Refuses with [`SessionSealed`] when the session is sealed — the
    /// enforcement point of the sealed-session invariant (see there).
    pub async fn send_message_locked(
        &self,
        lock: &SessionLock,
        message: UserMessage,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
        config: SpawnConfig,
    ) -> anyhow::Result<()> {
        self.send_message_locked_with_attempts(lock, message, db, broadcaster, config, 0)
            .await
    }

    async fn send_message_locked_with_attempts(
        &self,
        lock: &SessionLock,
        message: UserMessage,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
        config: SpawnConfig,
        failover_attempts: u8,
    ) -> anyhow::Result<()> {
        let session_id = lock.session_id();
        let mut session = db
            .get_session(session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("session not found: {}", session_id))?;
        if session.sealed_at.is_some() {
            tracing::warn!(session_id = %session_id, "Refusing dispatch into a sealed session");
            return Err(SessionSealed {
                session_id: session_id.to_string(),
            }
            .into());
        }

        let input_text = message.text.clone();
        let requires_images = !message.attachment_ids.is_empty()
            || message
                .attachments
                .iter()
                .any(|a| a.mime_type.starts_with("image/"));
        let folder = db
            .get_folder(&session.folder_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("folder not found: {}", session.folder_id))?;

        // A blank `working_dir` means "caller didn't care" — but for a
        // worker on a worktree-isolated card that must still be the card's
        // worktree, not the shared checkout. Every resume path that builds a
        // SpawnConfig without the orchestrator (the chat route, question
        // answers, keepalive, handover) passes blank, and dispatching those
        // into the shared folder would drop edits outside the branch that
        // gets merged back.
        let working_dir = if config.working_dir.is_empty() {
            card_worktree_or_folder(db, &session, &folder.path).await
        } else {
            resolve_working_dir(&config.working_dir, &folder.path)
        };

        // Resume resolution is deliberately BELOW `final_model` — the
        // handle has to be checked against the model this dispatch will
        // actually spawn, not the one the session row happened to name.
        // See the block after `final_model`.

        // Precedence: request body > session > card > project > "default"
        // (see routes/sessions/dispatch.rs). `config.model` is the caller's
        // already-resolved value; it wins unless it's an unresolved
        // auto-placeholder, in which case the session's own model — set by
        // e.g. a prior in-session model switch — fills in.
        let requested_model = resolve_requested_model(&config.model, session.model.as_deref());

        // Resolve effort once — it rides the spawn config AND drives the
        // auto-model routing below.
        let resolved_effort = session.effort.clone().or_else(|| config.effort.clone());

        // Unset model (legacy "default"/"auto" included): the app-wide
        // default-model setting wins; with none configured, fall back to
        // effort-based routing so a fresh install still dispatches sensibly.
        let final_model = if crate::provider::is_auto_model(&requested_model) {
            let db2 = db.clone();
            let configured = tokio::task::spawn_blocking(move || {
                db2.plugin_store_get_blocking(
                    crate::routes::settings::SETTINGS_NS,
                    crate::routes::settings::SETTINGS_COLLECTION,
                    crate::routes::settings::DEFAULT_MODEL_KEY,
                )
            })
            .await
            .ok()
            .and_then(|r| r.ok())
            .flatten()
            .and_then(|raw| {
                serde_json::from_str::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
            })
            .filter(|m| !crate::provider::is_auto_model(m));
            match configured {
                Some(m) => m,
                None => {
                    let candidates = self.registry.auto_model_candidates_for_db(db).await?;
                    crate::provider::resolve_auto_model(
                        &candidates,
                        resolved_effort.as_deref(),
                        session.is_worker,
                    )?
                }
            }
        } else {
            requested_model
        };
        // Every flow reaches this gate, including pinned models and resumes.
        use crate::provider::availability::{FailoverPolicy, ModelRequirements};
        let prior = db
            .latest_event_of_kinds(
                session_id,
                &["agent-start", "agent-tool-start", "agent-text"],
            )
            .await?;
        let snapshot = match self.registry.availability_snapshot(db).await {
            Ok(snapshot) => snapshot,
            Err(err) => {
                let error = crate::provider::availability::ModelUnavailable::settings_error(
                    &final_model,
                    err,
                );
                broadcast_unavailable(db, broadcaster, session_id, &error, prior.is_some()).await;
                return Err(error.into());
            }
        };
        let review =
            session.expert_kind.as_deref() == Some(crate::service::doc_reviews::EXPERT_KIND);
        let policy = if session.handover_to_model.is_some() {
            FailoverPolicy::Disabled
        } else if review
            && (!self.is_running(session_id).await || self.is_lingering(session_id).await)
        {
            FailoverPolicy::Review
        } else if !session.is_worker && prior.is_none() && session.conversation_id.is_none() {
            snapshot.settings.policy()
        } else {
            FailoverPolicy::Disabled
        };
        // Interactive sends prepare an MCP config even for text-only turns.
        // Require tools for workflows that depend on them. The resolver also
        // preserves tools when the requested model advertises them.
        let requires_tools = session.is_worker
            || review
            || matches!(
                session.expert_kind.as_deref(),
                Some(
                    crate::service::mcp_server::PRE_HATCHER_EXPERT_KIND
                        | crate::service::voice_relay::VOICE_EXPERT_KIND
                )
            );
        let selected = snapshot.resolve_with_requirements(
            &self.registry,
            &final_model,
            policy,
            ModelRequirements {
                tools: requires_tools,
                images: requires_images,
                reasoning: resolved_effort.is_some(),
            },
        );
        let selected = match selected {
            Ok(model) => model,
            Err(error) => {
                broadcast_unavailable(db, broadcaster, session_id, &error, prior.is_some()).await;
                return Err(error.into());
            }
        };
        if selected != crate::provider::availability::canonical(&final_model) {
            if crate::handover::needs_handover(&final_model, &selected) {
                self.cancel_and_wait(session_id).await;
            }
            session = crate::handover::apply_dispatch_failover(
                db,
                broadcaster,
                lock,
                &final_model,
                &selected,
                &input_text,
            )
            .await?;
        }
        // If a finalized handover/compaction left a doc waiting, or a review
        // switch / doc-review pass armed an injection, prepend it so the turn
        // opens with that context. Done here — the single dispatch chokepoint
        // — so the HTTP route, the queue drain, and the worker/repeating
        // paths all inject consistently.
        //
        // PEEK, not take: everything below here can still fail (folder
        // lookup, provider resolution, account env injection, spawn), and the
        // handover doc is the only surviving copy of the pre-reset
        // conversation. The columns are cleared at the very bottom, only once
        // `provider.send_message` returned Ok — so a failed dispatch leaves
        // them parked for the retry.
        //
        // The guard is a pure read of the already-loaded session row: skip
        // the extra DB round-trip when nothing at all is armed.
        let mut pending_used = crate::handover::PendingUsed::default();
        let message = if session.pending_handover_doc.is_some()
            || session.pending_plan_review
            || session.pending_doc_review.is_some()
        {
            let (text, used) =
                crate::handover::peek_pending_injection(db, session_id, &message.text).await;
            pending_used = used;
            UserMessage {
                text,
                attachments: message.attachments,
                attachment_ids: message.attachment_ids,
                audio_output_id: message.audio_output_id,
            }
        } else {
            message
        };
        let final_model = selected;
        // Resume only a conversation owned by the selected provider/account.
        let resume = self
            .resolve_resume_handle(db, session_id, &session, &final_model)
            .await;

        let (provider_id, _model_id) =
            ProviderRegistry::parse_model_id(&final_model, DEFAULT_PROVIDER);

        // Interactive caveman mode: the global `caveman_mode` app setting
        // appends a terse output-style block to every non-worker session's
        // system prompt (workers carry their own copy in the worker prompt).
        // The voice assistant is excluded too: its prompt defines how it
        // speaks, and a terse text style makes spoken replies clipped.
        let skip_output_style =
            session.is_worker || session.expert_kind.as_deref() == Some("voice");
        let system_prompt_suffix = if skip_output_style {
            config.system_prompt_suffix
        } else {
            let db2 = db.clone();
            let level = tokio::task::spawn_blocking(move || {
                db2.plugin_store_get_blocking(
                    crate::routes::settings::SETTINGS_NS,
                    crate::routes::settings::SETTINGS_COLLECTION,
                    "caveman_mode",
                )
            })
            .await
            .ok()
            .and_then(|r| r.ok())
            .flatten()
            .and_then(|raw| {
                serde_json::from_str::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("level").and_then(|l| l.as_str()).map(str::to_string))
            })
            .unwrap_or_default();
            match crate::provider::caveman_style(&level) {
                Some(style) => Some(match config.system_prompt_suffix {
                    Some(s) => format!("{s}\n{style}"),
                    None => style.to_string(),
                }),
                None => config.system_prompt_suffix,
            }
        };
        // Memory: the rules for long- and short-term notes, the folder's
        // long-term notes and the session's own notes ride the per-spawn
        // suffix, which the shared prompt composer hands to every provider.
        // Read on every dispatch (two indexed queries) but only reaching
        // the model when a child is actually spawned — a live child keeps
        // its original system prompt, and already saw its own memory_* tool
        // results. So the section is fresh exactly when it matters (after a
        // clear, a resume, a compaction, a model switch) and never re-sent
        // per turn. A failed lookup drops only the notes, not the dispatch.
        let system_prompt_suffix =
            {
                let long_term = db
                .list_folder_memories(&session.folder_id)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(session_id = %session_id, "folder memory lookup failed: {e}");
                    Vec::new()
                });
                let notes = db.list_session_memories(session_id).await.unwrap_or_else(|e| {
                tracing::warn!(session_id = %session_id, "session memory lookup failed: {e}");
                Vec::new()
            });
                let hours = crate::routes::settings::short_term_memory_hours(db).await;
                let section = crate::db::crud::render_memory_prompt(
                    &long_term,
                    &notes,
                    hours,
                    chrono::Utc::now(),
                );
                Some(match system_prompt_suffix {
                    Some(s) => format!("{s}\n{section}"),
                    None => section,
                })
            };
        // Skills assigned to the session (direct + via groups, at pinned
        // versions): every provider gets a short index in the prompt plus the
        // `skill_read` tool; Claude also gets them as native skills. Read per
        // spawn like memory, so a change applies from the next spawn. The
        // pre-hatcher's read-only research prompt stays untouched.
        let (system_prompt_suffix, skills_plugin_dir) = if session.expert_kind.as_deref()
            == Some(crate::service::mcp_server::PRE_HATCHER_EXPERT_KIND)
        {
            (system_prompt_suffix, None)
        } else {
            let spawn_skills = crate::service::skills::session::for_spawn(
                db,
                session_id,
                &provider_id,
                &final_model,
            )
            .await;
            let suffix = match spawn_skills.prompt {
                Some(section) => Some(match system_prompt_suffix {
                    Some(s) => format!("{s}\n{section}"),
                    None => section,
                }),
                None => system_prompt_suffix,
            };
            (suffix, spawn_skills.claude_plugin_dir)
        };
        let mut final_config = SpawnConfig {
            working_dir,
            model: final_model,
            effort: resolved_effort,
            mcp_config_path: config.mcp_config_path,
            env: config.env,
            permission_mode: config.permission_mode,
            timeout_ms: config.timeout_ms,
            metadata: config.metadata,
            system_prompt_suffix,
            // A session's custom prompt is read here, once, so every dispatch
            // path (chat, worker, repeating task) honours it without each
            // caller having to thread it through SpawnConfig.
            system_prompt_override: session.system_prompt.clone(),
            // Resolve active-plugin tool names once here — the single dispatch
            // chokepoint — so the Claude provider can pre-approve the
            // common-tools file tools it now routes file access through.
            extra_allowed_tools: self
                .plugins
                .mcp_tools()
                .await
                .into_iter()
                .map(|t| t.name)
                .collect(),
            // Filled below, after this literal — the user's per-tool MCP
            // switches need the resolved provider id.
            extra_disallowed_tools: Vec::new(),
            // The authoritative worker flag — every dispatch path funnels
            // through here, so providers can trust it over whatever the
            // construction sites filled in.
            is_worker: session.is_worker,
            // Hard tool gate for pre-hatcher research sessions (see the
            // field docs on SpawnConfig).
            is_pre_hatcher: session.expert_kind.as_deref()
                == Some(crate::service::mcp_server::PRE_HATCHER_EXPERT_KIND),
        };
        // Permission-mode resolution, at the same dispatch chokepoint:
        // construction sites leave `permission_mode` unset (host default =
        // enforced — the Claude provider answers `can_use_tool` control
        // requests through its sandbox gate). The app-level escape hatch
        // (Settings → Agent Tool Permissions) restores the legacy
        // `--dangerously-skip-permissions` behavior host-wide. Explicitly
        // set modes pass through untouched.
        //
        // The mode only reaches providers that front a CLI with its own
        // permission gate (Claude today); the same setting is read again by
        // the `run_command` MCP tool, which every provider shares, so the
        // escape hatch applies host-wide regardless of backend.
        // The voice assistant gets no forced bypass: it is a router, so the
        // CLI's native shell / file / agent tools are denied outright
        // (`voice_lockdown`, read by the Claude provider's argv builder);
        // every Peckboard MCP tool stays available to it
        // (`service::voice_actions`). The host-wide escape hatch still
        // applies to it like any other session.
        let is_voice =
            session.expert_kind.as_deref() == Some(crate::service::voice_relay::VOICE_EXPERT_KIND);
        if is_voice {
            if !final_config.metadata.is_object() {
                final_config.metadata = serde_json::json!({});
            }
            final_config.metadata["voice_lockdown"] = serde_json::Value::Bool(true);
        }
        // Skills: Claude loads them natively from a per-session plugin dir
        // (`--plugin-dir`, read by the Claude provider's argv builder).
        if let Some(dir) = skills_plugin_dir {
            if !final_config.metadata.is_object() {
                final_config.metadata = serde_json::json!({});
            }
            final_config.metadata[crate::service::skills::session::PLUGIN_DIR_METADATA_KEY] =
                serde_json::Value::String(dir);
        }
        if final_config.permission_mode.is_none()
            && crate::routes::settings::bypass_permissions_for_db(db.clone()).await
        {
            final_config.permission_mode = Some("bypass".into());
        }
        // User-defined MCP servers (Settings → MCP Servers) merge into the
        // per-session config file here — the one spot every dispatch path
        // crosses AFTER the model (hence provider) is resolved; the
        // construction sites often only know `model: "default"`. Pre-hatcher
        // research sessions stay locked to the built-in read-only toolset.
        if !final_config.is_pre_hatcher {
            if let Some(path) = &final_config.mcp_config_path {
                crate::service::mcp_server::user_servers::append_user_mcp_servers(
                    path,
                    db,
                    &provider_id,
                )
                .await;
            }
            // Per-tool switches ride the same dispatch point: tools the user
            // disabled on applicable servers become hard-denied names for the
            // providers that can enforce them (Claude, Ollama).
            final_config.extra_disallowed_tools =
                crate::service::mcp_server::user_servers::disallowed_tool_names(
                    &crate::service::mcp_server::user_servers::load(db).await,
                    &provider_id,
                );
        }

        // Custom environment variables (Settings → Environment Variables) are
        // deliberately NOT injected into the agent process: an agent must not
        // be able to pull secret values out of its own environment. Commands
        // the agent runs receive them instead (see `plugin::api::exec::exec_impl`,
        // which also masks secret values out of console output). Dispatch
        // still warms the encrypted-var unlock cache — the one moment an
        // interactive user is present to type the password.
        self.warm_env_unlock_cache(
            &final_config,
            db,
            broadcaster,
            session_id,
            &session.folder_id,
            session.repeating_task_id.is_some(),
        )
        .await;

        // Sudo askpass: interactive (non-worker) sessions get the helper +
        // a per-session secret so `sudo -A` inside the CLI child raises a
        // masked password dialog in the UI. Workers are headless (nobody is
        // watching a tab to type the password) and pre-hatchers are locked
        // read-only — both excluded.
        if !final_config.is_worker
            && !final_config.is_pre_hatcher
            && let Some(ap) = &self.askpass
        {
            let token = ap.registry.issue_token(session_id).await;
            final_config
                .env
                .insert("SUDO_ASKPASS".into(), ap.script_path.clone());
            final_config
                .env
                .insert("PECKBOARD_ASKPASS_URL".into(), ap.url.clone());
            final_config
                .env
                .insert("PECKBOARD_ASKPASS_TOKEN".into(), token);
        }

        // Snapshot for auth-failure replay, taken before `message` and
        // `final_config` are consumed below. See [`DispatchedTurn`].
        // Recheck immediately before the provider call: discovery, prompt
        // preparation and account setup above may have taken time.
        let eligible = match self.registry.eligible_model(db, &final_config.model).await {
            Ok(eligible) => eligible,
            Err(error) => {
                broadcast_unavailable(db, broadcaster, session_id, &error, prior.is_some()).await;
                return Err(error.into());
            }
        };
        let run_id = crate::provider::agent::next_run_id();
        crate::worker::handoff::on_dispatch(self.handoff_scope(), session_id, run_id);
        let replay = DispatchedTurn {
            text: message.text.clone(),
            attachment_ids: message.attachment_ids.clone(),
            model: final_config.model.clone(),
            effort: final_config.effort.clone(),
            after_seq: db.latest_seq(session_id).await?.unwrap_or(0),
            run_id,
            requires_tools,
            requires_images,
            failover_attempts,
            input_text,
            pending_plan_review: session.pending_plan_review,
            pending_doc_review: session.pending_doc_review.clone(),
        };
        let ctx = SendMessageContext {
            session_id: session_id.to_string(),
            message,
            db: db.clone(),
            broadcaster: broadcaster.clone(),
            config: final_config,
            conversation_id: resume,
            completion_tx: self.completion_tx.clone(),
            // Stamp for this dispatch. The provider copies it into the
            // `ProcessCompletion` it emits, which is how the completion
            // listener tells a handover's doc turn from a completion left
            // over from an older run (see `handover::begin_handover`).
            run_id,
            plugins: self.plugins.clone(),
        };

        // A fresh turn answers on the speaker that heard it, anything else
        // in the browser; a message folded into a running turn leaves that
        // turn's route alone. Before the send, like the gate below.
        if !self.is_running(session_id).await || self.is_lingering(session_id).await {
            crate::service::audio_outputs::routing::begin_turn(
                session_id,
                ctx.message.audio_output_id.as_deref(),
            );
        }
        // Before the send: a fast turn may end before it returns.
        let relays = crate::service::voice_gate::note_dispatch(session_id, &replay.text);
        self.last_dispatched
            .lock()
            .await
            .insert(session_id.to_string(), replay.clone());
        if let Err(error) = self.send_eligible(eligible, ctx).await {
            crate::service::voice_gate::note_dispatch_failed(session_id, &relays);
            self.last_dispatched.lock().await.remove(session_id);
            crate::worker::handoff::on_dispatch_failed(self.handoff_scope(), session_id, run_id);
            let message = error.to_string();
            let capacity = crate::provider::rate_limits::is_capacity_failure(&message);
            if capacity
                || crate::provider::stream::CrashKind::classify(&message)
                    == crate::provider::stream::CrashKind::RateLimit
            {
                use crate::provider::availability::{ModelUnavailable, UnavailableReason};
                let until = self
                    .registry
                    .rate_limits
                    .note_failure(
                        db,
                        session_id,
                        Some(&replay.model),
                        &message,
                        chrono::Utc::now(),
                    )
                    .await;
                let unavailable = ModelUnavailable {
                    model: replay.model,
                    reason: if capacity {
                        UnavailableReason::Capacity
                    } else {
                        UnavailableReason::RateLimit
                    },
                    message,
                    retry_at: Some(until),
                };
                let has_history = prior.is_some()
                    || db
                        .latest_event_of_kinds(
                            session_id,
                            &["agent-start", "agent-tool-start", "agent-text"],
                        )
                        .await
                        .ok()
                        .flatten()
                        .is_some();
                broadcast_unavailable(db, broadcaster, session_id, &unavailable, has_history).await;
                return Err(unavailable.into());
            }
            return Err(error);
        }
        // The turn is away: only now is it safe to drop the one-shot
        // injection columns. Every `?` above returns without clearing, so a
        // dispatch that failed (missing folder, unknown provider, deleted
        // account, spawn error) leaves the handover doc, the plan review and
        // the doc review parked for the user's retry.
        crate::handover::clear_pending_injections(db, session_id, &pending_used).await;
        Ok(())
    }

    /// Only provider invocation in the dispatcher; its model comes from
    /// the eligibility witness, never a caller-supplied unchecked string.
    async fn send_eligible(
        &self,
        eligible: crate::provider::availability::EligibleModel,
        mut ctx: SendMessageContext,
    ) -> anyhow::Result<()> {
        ctx.config.model = eligible.into_model();
        let (provider_id, _) =
            ProviderRegistry::parse_model_id(&ctx.config.model, DEFAULT_PROVIDER);
        let provider = self
            .registry
            .get_provider(&provider_id)
            .await
            .ok_or_else(|| {
                anyhow::anyhow!("provider was removed before dispatch: {provider_id}")
            })?;
        provider.send_message(ctx).await
    }

    /// Warm the encrypted env var unlock cache at the dispatch chokepoint.
    ///
    /// Custom env vars (Settings → Environment Variables) are NOT merged into
    /// the agent's environment — agents must not be able to read secret
    /// values; commands they run receive the vars instead (see
    /// `plugin::api::exec::exec_impl`). Dispatch only ensures encrypted values are
    /// unlockable by the time a command needs them: a cache hit needs
    /// nothing, a miss on an interactive session prompts the owner over WS
    /// (the unlock route decrypts and fills the cache), and a miss on a
    /// headless (worker / repeating / pre-hatcher) session is skipped
    /// silently. Never fails or delays the spawn: any db error logs a warn
    /// and skips. Decrypted values are never logged, broadcast, or persisted.
    /// Only vars visible to the session's folder (global + its own) are
    /// considered — no prompting for other folders' secrets.
    async fn warm_env_unlock_cache(
        &self,
        final_config: &SpawnConfig,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
        session_id: &str,
        folder_id: &str,
        is_repeating: bool,
    ) {
        let Some(registry) = &self.env_unlock else {
            return;
        };
        let rows = match db.list_env_vars().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!("env vars: list failed ({e}) — skipping unlock warm-up");
                return;
            }
        };

        // Encrypted vars, grouped by the owner who can unlock them:
        // (names for the prompt, ids for the cache-hit check).
        let mut owners: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
        for row in &rows {
            let visible = row.folder_id.is_none() || row.folder_id.as_deref() == Some(folder_id);
            if row.encrypted
                && visible
                && let Some(owner) = &row.encrypted_by
            {
                let (names, ids) = owners.entry(owner.clone()).or_default();
                names.push(row.name.clone());
                ids.push(row.id.clone());
            }
        }
        if owners.is_empty() {
            return;
        }

        let interactive = !final_config.is_worker && !final_config.is_pre_hatcher && !is_repeating;
        for (owner, (var_names, var_ids)) in owners {
            // Cache hit: the owner's live window holds EVERY visible var —
            // commands can already draw the values from the cache. A window
            // missing one (a var sealed by another path since the unlock)
            // is a miss, so the owner is prompted rather than the command
            // silently running without it.
            if registry
                .cache_get(&owner)
                .await
                .is_some_and(|cached| var_ids.iter().all(|id| cached.contains_key(id)))
            {
                continue;
            }
            // Headless sessions never prompt and never block.
            if !interactive {
                continue;
            }

            let (request_id, rx) = registry.begin_request(&owner, var_names.clone()).await;
            let username = db
                .get_user(&owner)
                .await
                .ok()
                .flatten()
                .map(|u| u.username)
                .unwrap_or_default();
            broadcaster.broadcast(WsEvent {
                event_type: "env-unlock-request".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({
                    "request_id": request_id,
                    "session_id": session_id,
                    "user_id": owner,
                    "username": username,
                    "var_names": var_names,
                }),
            });

            let reason = match tokio::time::timeout(
                std::time::Duration::from_secs(
                    crate::service::env_vars::UNLOCK_ANSWER_TIMEOUT_SECS,
                ),
                rx,
            )
            .await
            {
                // The unlock route decrypts and caches the values before
                // resolving; the payload here only signals the outcome.
                Ok(Ok(Some(_))) => "answered",
                Ok(Ok(None)) => "cancelled",
                Ok(Err(_)) => "dropped",
                Err(_) => {
                    registry.drop_request(&request_id).await;
                    "timeout"
                }
            };
            // Always resolve so stale dialogs on other tabs close (mirror
            // routes/askpass.rs).
            broadcaster.broadcast(WsEvent {
                event_type: "env-unlock-resolved".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({
                    "request_id": request_id,
                    "reason": reason,
                }),
            });
        }
    }

    /// Atomic check-and-act for the message dispatch path.
    ///
    /// Idle session: dispatches through `send_message_locked` (spawn or
    /// resume). Busy session: behaviour is decided by `policy` —
    ///
    /// - [`MidTurnPolicy::Queue`] (the default for user sends, agent-to-
    ///   agent messages, repeating tasks): persist the message in the
    ///   `queued_messages` FIFO and broadcast a queue event. The
    ///   completion listener calls `drain_queued` on agent-end, so the
    ///   running agent finishes its work untouched and queued messages
    ///   are delivered afterwards, oldest first, one turn each.
    ///
    /// - [`MidTurnPolicy::Inject`]: when the provider supports mid-stream
    ///   injection (Claude in stream-json mode) the user envelope is
    ///   written to the live child's stdin — the CLI folds it into the
    ///   running turn, which steers/interrupts the agent's current work.
    ///   Providers without that capability fall back to the queue.
    ///
    /// `user_event_appended`: true when the caller already appended the
    /// `user` event for this message (the /message route does, before
    /// calling here). Recorded on the queue row so the drain doesn't
    /// append a duplicate; when false the drain appends one at delivery.
    ///
    /// Callers MUST use this from any external trigger (HTTP route,
    /// orchestrator respawn). The per-session lock is held across
    /// the is_running check AND the dispatch so two concurrent
    /// sends never both decide to spawn.
    pub async fn send_or_queue(
        &self,
        session_id: &str,
        message: UserMessage,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
        config: SpawnConfig,
        policy: MidTurnPolicy,
        user_event_appended: bool,
    ) -> anyhow::Result<SendOutcome> {
        let lock = self.lock_session(session_id).await;
        // A sealed session takes no new turn — not even into the queue,
        // where the message would only sit until it was dropped.
        ensure_not_sealed(db, session_id).await?;
        let was_running = self.is_running(session_id).await;
        let supports_mid_stream = was_running
            && self
                .supports_mid_stream_for_session(session_id, &config.model)
                .await;
        // A settled turn whose child only lingers for background work is
        // idle for dispatch purposes: inject the message as the child's next
        // turn rather than parking it until the background work ends.
        let lingering = supports_mid_stream && self.is_lingering(session_id).await;
        let stdin_answers = was_running
            && policy == MidTurnPolicy::Inject
            && self.answer_transport_for_session(session_id).await == AnswerTransport::Stdin;

        if was_running && policy == MidTurnPolicy::Inject && stdin_answers {
            if self.write_stdin(session_id, &message.text).await {
                tracing::info!(
                    session_id = %session_id,
                    "Mid-turn answer delivered to provider stdin"
                );
                return Ok(SendOutcome::Queued);
            }
            tracing::warn!(
                session_id = %session_id,
                "stdin answer transport failed; falling back to the queue"
            );
        }

        if was_running && !lingering && (policy == MidTurnPolicy::Queue || !supports_mid_stream) {
            // Attachment ids ride along so a queued send keeps its images —
            // bytes are re-resolved from the attachments dir at delivery.
            let now = chrono::Utc::now().to_rfc3339();
            let attachment_ids = if message.attachment_ids.is_empty() {
                if !message.attachments.is_empty() {
                    // Byte-only attachments have no durable backing — the
                    // queue row only stores ids, so these bytes are about
                    // to be silently dropped. Callers that build a
                    // `UserMessage` with bytes must persist them first and
                    // populate `attachment_ids` (see
                    // `routes::attachments::store_attachment_payload`).
                    tracing::warn!(
                        session_id = %session_id,
                        count = message.attachments.len(),
                        "Queuing mid-turn message with byte-only attachments and no attachment_ids; these will be dropped"
                    );
                }
                None
            } else {
                serde_json::to_string(&message.attachment_ids).ok()
            };
            let queued = db
                .enqueue_message(NewQueuedMessage {
                    session_id: session_id.to_string(),
                    text: message.text.clone(),
                    queued_at: now,
                    model: Some(config.model.clone()),
                    effort: config.effort.clone(),
                    attachment_ids,
                    user_event_appended,
                })
                .await?;
            if let Some(output) = message.audio_output_id.as_deref() {
                crate::service::audio_outputs::routing::note_queued(session_id, queued.id, output);
            }
            broadcaster.broadcast(WsEvent {
                event_type: "queue".into(),
                session_id: session_id.to_string(),
                // No `text`: subscribers refetch `/api/sessions/:id/queue`
                // (which re-checks access) rather than trusting the frame.
                data: serde_json::json!({
                    "action": "set",
                    "id": queued.id,
                }),
            });
            tracing::info!(
                session_id = %session_id,
                queued_id = queued.id,
                "Agent mid-turn; message persisted in queue until it finishes"
            );
            return Ok(SendOutcome::Queued);
        }

        self.send_message_locked(&lock, message, db, broadcaster, config)
            .await?;

        if was_running && !lingering {
            // Mid-turn inject: tell the session's subscribers the queue
            // changed. No text — they refetch the durable list.
            broadcaster.broadcast(WsEvent {
                event_type: "queue".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({ "action": "set" }),
            });
            tracing::info!(
                session_id = %session_id,
                "Mid-turn message delivered to provider stdin"
            );
            Ok(SendOutcome::Queued)
        } else {
            Ok(SendOutcome::Started)
        }
    }

    /// Whether a mid-turn message for `session_id` can be injected into
    /// the live turn.
    ///
    /// Asks the provider that actually owns the run — callers may pass an
    /// unresolved model (`"default"`/`"auto"`, as the ask_user answer path
    /// does), which `parse_model_id` maps to [`DEFAULT_PROVIDER`] and would
    /// wrongly report Claude's mid-stream support for an Ollama/Grok/
    /// Cursor/Mock session — dispatching a second concurrent run. Falls
    /// back to the model string only when no run is tracked, where the
    /// answer doesn't gate anything.
    pub(crate) async fn supports_mid_stream_for_session(
        &self,
        session_id: &str,
        model: &str,
    ) -> bool {
        match self.running_provider(session_id).await {
            Some(p) => p.supports_mid_stream_injection(),
            None => self.provider_for_model_supports_mid_stream(model).await,
        }
    }

    async fn provider_for_model_supports_mid_stream(&self, model: &str) -> bool {
        let (provider_id, _) = ProviderRegistry::parse_model_id(model, DEFAULT_PROVIDER);
        match self.registry.get_provider(&provider_id).await {
            Some(p) => p.supports_mid_stream_injection(),
            None => false,
        }
    }

    async fn answer_transport_for_session(&self, session_id: &str) -> AnswerTransport {
        let Some(p) = self.running_provider(session_id).await else {
            return AnswerTransport::NewTurn;
        };
        self.registry
            .get_info(p.id())
            .await
            .map(|i| i.capabilities.answer_transport)
            .unwrap_or(AnswerTransport::NewTurn)
    }

    /// Drain every queued message for `session_id` and dispatch them as
    /// ONE fresh agent run. Idempotent: if the queue is empty or an agent
    /// is already running, it returns `Ok(false)` and does nothing. A
    /// backlog of N messages becomes a single turn whose text is the
    /// messages joined with a blank line in FIFO order (attachments
    /// concatenated likewise); the transcript still shows one `user`
    /// event per message.
    ///
    /// The rows are deleted only AFTER delivery succeeded. Dispatch fails
    /// for reasons that have nothing to do with the message (folder
    /// gone, provider/account deleted, spawn error) and the completion
    /// listener only logs the error — popping the rows first meant the
    /// messages vanished with no transcript trace. A failed drain leaves
    /// every row queued where the user can see it, force it, or delete
    /// it; it starts no run, so nothing re-fires the drain in a loop.
    ///
    /// Holds the per-session lock so it can't race with `send_or_queue`,
    /// the orchestrator, or another completion handler.
    pub async fn drain_queued(
        &self,
        session_id: &str,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
        config: SpawnConfig,
        data_dir: &std::path::Path,
    ) -> anyhow::Result<bool> {
        let lock = self.lock_session(session_id).await;
        self.drain_queued_locked(&lock, db, broadcaster, config, data_dir)
            .await
    }

    pub(crate) async fn drain_queued_locked(
        &self,
        lock: &SessionLock,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
        config: SpawnConfig,
        data_dir: &std::path::Path,
    ) -> anyhow::Result<bool> {
        let session_id = lock.session_id();
        if let Ok(Some(s)) = db.get_session(session_id).await
            && s.sealed_at.is_some()
        {
            let dropped = db.clear_queued_messages(session_id).await.unwrap_or(0);
            if dropped > 0 {
                tracing::info!(
                    session_id = %session_id,
                    dropped,
                    "Dropped queued messages for a sealed session"
                );
            }
            return Ok(false);
        }

        // A manual recovery waits for the user's explicit next message.
        if crate::handover::awaiting_recovery_continuation(db, session_id).await? {
            return Ok(false);
        }
        // A lingering run (settled turn, child kept alive for background
        // work) takes the message as its next turn via injection.
        if self.is_running(session_id).await && !self.is_lingering(session_id).await {
            return Ok(false);
        }

        let mut queued = db.list_queued_messages(session_id).await?;
        // A turn a speaker heard goes out on its own, so its reply goes back
        // to that speaker; the rows behind it wait for the next drain (the
        // completion listener drains again when this turn ends).
        let speakers: Vec<Option<String>> = queued
            .iter()
            .map(|q| crate::service::audio_outputs::routing::queued_output(session_id, q.id))
            .collect();
        queued.truncate(crate::service::audio_outputs::routing::next_batch_len(
            &speakers,
        ));
        if queued.is_empty() {
            return Ok(false);
        }

        let queued_ids: Vec<i64> = queued.iter().map(|q| q.id).collect();
        tracing::info!(
            session_id = %session_id,
            queued_ids = ?queued_ids,
            "Draining queued messages as one agent run"
        );
        self.deliver_queued_rows(lock, queued, db, broadcaster, config, data_dir)
            .await?;
        // Delivered — only now drop exactly the delivered rows (anything
        // enqueued meanwhile stays) and announce each drain. A failed
        // dispatch returns above and leaves the rows queued.
        for queued_id in queued_ids {
            let _ = db.delete_queued_message_by_id(session_id, queued_id).await;
            crate::service::audio_outputs::routing::forget_queued(session_id, queued_id);
            broadcaster.broadcast(WsEvent {
                event_type: "queue".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({ "action": "drained", "id": queued_id }),
            });
        }
        Ok(true)
    }

    /// Force one queued message through immediately — the per-message
    /// "send now" button. The row must already be removed from the queue
    /// by the caller (so a racing drain can't deliver it twice).
    ///
    /// Under the per-session lock:
    /// - agent running, provider supports mid-stream injection (Claude):
    ///   the message is written into the live turn, which steers/
    ///   interrupts the agent's current work;
    /// - agent running, per-turn provider: the run is cancelled and the
    ///   message dispatched as a fresh run once termination completes;
    /// - agent idle: plain dispatch.
    ///
    /// The lock is held across cancel + wait + dispatch, so the
    /// completion listener's drain (triggered by the cancel's synthetic
    /// agent-end) blocks until the forced run is registered and then
    /// no-ops — the forced message can't be overtaken by the queue head.
    pub async fn force_queued(
        &self,
        session_id: &str,
        queued: QueuedMessage,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
        config: SpawnConfig,
        data_dir: &std::path::Path,
    ) -> anyhow::Result<()> {
        let lock = self.lock_session(session_id).await;

        if self.is_running(session_id).await
            && !self
                .supports_mid_stream_for_session(session_id, &config.model)
                .await
        {
            tracing::info!(
                session_id = %session_id,
                queued_id = queued.id,
                "Force-send: cancelling current run to deliver queued message"
            );
            self.cancel_and_wait(session_id).await;
        }

        let queued_id = queued.id;
        self.deliver_queued_rows(&lock, vec![queued], db, broadcaster, config, data_dir)
            .await?;
        crate::service::audio_outputs::routing::forget_queued(session_id, queued_id);
        // The caller already removed the row; announce the drain now that
        // dispatch actually succeeded.
        broadcaster.broadcast(WsEvent {
            event_type: "queue".into(),
            session_id: session_id.to_string(),
            data: serde_json::json!({ "action": "drained", "id": queued_id }),
        });
        Ok(())
    }

    /// Hand the queue to a busy per-turn run through the Peckboard tool
    /// result it is waiting on, and return the delivered texts (FIFO).
    ///
    /// A provider without mid-stream injection (Codex, Antigravity, …)
    /// can't take input once a turn has started, so a message sent while it
    /// works would otherwise wait for the whole turn — and an agent that
    /// keeps polling its subagents can keep one turn going for many
    /// minutes. Its Peckboard tool calls are the one channel that reaches
    /// it mid-turn, so the caller appends these texts to the tool result.
    ///
    /// Delivers nothing — leaving the rows for the turn-end drain — when
    /// the session lock is busy, no non-injecting run is live, or any row
    /// carries attachments or a model this run isn't using (only a fresh
    /// turn can honour those, and skipping one row would break FIFO).
    /// Each row is deleted before it counts as delivered, so a racing
    /// "send now" or drain can't deliver it twice.
    pub async fn take_queued_for_tool_result(
        &self,
        session_id: &str,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
    ) -> Vec<String> {
        let Some(_lock) = self.try_lock_session(session_id).await else {
            return Vec::new();
        };
        let Some(provider) = self.running_provider(session_id).await else {
            return Vec::new();
        };
        if provider.supports_mid_stream_injection() || self.is_lingering(session_id).await {
            return Vec::new();
        }
        let queued = match db.list_queued_messages(session_id).await {
            Ok(rows) if !rows.is_empty() => rows,
            _ => return Vec::new(),
        };
        let run_model = self.last_dispatched_turn(session_id).await.map(|t| t.model);
        let deliverable = queued.iter().all(|row| {
            let no_attachments = row
                .attachment_ids
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                .is_none_or(|ids| ids.is_empty());
            no_attachments
                && row
                    .model
                    .as_deref()
                    .is_none_or(|m| model_fits_run(m, run_model.as_deref(), provider.id()))
                // A speaker's turn needs a turn of its own: its reply
                // plays on that speaker.
                && crate::service::audio_outputs::routing::queued_output(session_id, row.id)
                    .is_none()
        });
        if !deliverable {
            return Vec::new();
        }

        let mut texts = Vec::with_capacity(queued.len());
        for row in queued {
            match db.delete_queued_message_by_id(session_id, row.id).await {
                Ok(true) => {}
                // Gone already: a "send now" claimed it first.
                Ok(false) => continue,
                Err(e) => {
                    tracing::warn!(
                        session_id = %session_id,
                        queued_id = row.id,
                        "mid-turn delivery: failed to claim queued row: {e}"
                    );
                    continue;
                }
            }
            // Same transcript rule as the drain: machine-queued rows get
            // their `user` event at delivery.
            if !row.user_event_appended {
                let user_data = serde_json::json!({ "text": row.text });
                match db.append_event(session_id, "user", user_data.clone()).await {
                    Ok(ev) => broadcaster.broadcast(WsEvent {
                        event_type: "event".into(),
                        session_id: session_id.to_string(),
                        data: serde_json::json!({
                            "id": ev.id,
                            "seq": ev.seq,
                            "ts": ev.ts,
                            "kind": ev.kind,
                            "data": user_data,
                        }),
                    }),
                    Err(e) => tracing::error!(
                        session_id = %session_id,
                        "mid-turn delivery: failed to append user event: {e}"
                    ),
                }
            }
            broadcaster.broadcast(WsEvent {
                event_type: "queue".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({ "action": "drained", "id": row.id }),
            });
            tracing::info!(
                session_id = %session_id,
                queued_id = row.id,
                "Delivered queued message mid-turn through a tool result"
            );
            texts.push(row.text);
        }
        texts
    }

    /// Shared delivery tail for `drain_queued` / `force_queued`: append
    /// the `user` event for each row the enqueuer didn't record, merge
    /// the rows (FIFO) into one message, rebuild attachments from their
    /// ids, and dispatch once. Callers announce the drain themselves,
    /// once the rows are actually gone.
    async fn deliver_queued_rows(
        &self,
        lock: &SessionLock,
        queued: Vec<QueuedMessage>,
        db: &Db,
        broadcaster: &Arc<Broadcaster>,
        config: SpawnConfig,
        data_dir: &std::path::Path,
    ) -> anyhow::Result<()> {
        let session_id = lock.session_id().to_string();

        let failover_attempts =
            crate::provider::limit_recovery::queued_failover_attempts(db, &session_id, &queued)
                .await?;
        // Drains hand a speaker row over alone (see `drain_queued_locked`).
        let audio_output_id = match queued.as_slice() {
            [row] => crate::service::audio_outputs::routing::queued_output(&session_id, row.id),
            _ => None,
        };
        let mut texts = Vec::with_capacity(queued.len());
        let mut attachment_ids: Vec<String> = Vec::new();
        for row in queued {
            // The /message route appends the `user` event at enqueue time
            // so the transcript shows the message where the user typed it;
            // rows queued by machine paths (POST /queue, agent-to-agent
            // sends) haven't been recorded yet, so the drain writes the
            // event at delivery. Exactly one of the two happens per message.
            if !row.user_event_appended {
                let user_data = serde_json::json!({ "text": row.text });
                match db
                    .append_event(&session_id, "user", user_data.clone())
                    .await
                {
                    Ok(ev) => {
                        broadcaster.broadcast(WsEvent {
                            event_type: "event".into(),
                            session_id: session_id.clone(),
                            data: serde_json::json!({
                                "id": ev.id,
                                "seq": ev.seq,
                                "ts": ev.ts,
                                "kind": ev.kind,
                                "data": user_data,
                            }),
                        });
                        // The event is durable now. Persist that fact so a
                        // retry of this row (dispatch below can still fail,
                        // and the drain leaves a failed row queued) doesn't
                        // append a second copy of the same user message.
                        if let Err(e) = db
                            .mark_queued_message_user_event_appended(&session_id, row.id)
                            .await
                        {
                            tracing::warn!(
                                session_id = %session_id,
                                queued_id = row.id,
                                "deliver_queued_rows: failed to mark user event appended: {e}"
                            );
                        }
                    }
                    Err(e) => {
                        tracing::error!(
                            session_id = %session_id,
                            "deliver_queued_rows: failed to append user event: {e}"
                        );
                    }
                }
            }

            attachment_ids.extend(
                row.attachment_ids
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                    .unwrap_or_default(),
            );
            texts.push(row.text);
        }

        let mut attachments = Vec::with_capacity(attachment_ids.len());
        for aid in &attachment_ids {
            match crate::routes::attachments::load_attachment_payload(data_dir, &session_id, aid)
                .await
            {
                Some(p) => attachments.push(crate::provider::message::UserAttachment {
                    filename: p.filename,
                    mime_type: p.mime_type,
                    data: p.data,
                }),
                None => tracing::warn!(
                    session_id = %session_id,
                    attachment_id = %aid,
                    "Skipping attachment that vanished while queued"
                ),
            }
        }

        self.send_message_locked_with_attempts(
            lock,
            UserMessage {
                text: texts.join("\n\n"),
                attachments,
                attachment_ids,
                audio_output_id,
            },
            db,
            broadcaster,
            config,
            failover_attempts,
        )
        .await
    }

    /// Cancel the run for `session_id` across every registered provider.
    /// Each provider's `cancel` is a no-op if it isn't running that session,
    /// so fan-out is cheap and avoids needing a session→provider map.
    pub async fn cancel(&self, session_id: &str) {
        cancel_via_registry(&self.registry, session_id).await
    }

    /// Cancel the run for `session_id` and block until the background
    /// streaming task has actually wound down (including emitting any
    /// synthetic `agent-end` event from the cancel path).
    ///
    /// Required for any caller that wipes persistent state immediately
    /// after cancelling — e.g. `/sessions/:id/clear`. Without the wait,
    /// the synthetic Crashed event from the dying process lands AFTER
    /// the wipe and persists a stale "Agent crashed (interrupted)" line.
    pub async fn cancel_and_wait(&self, session_id: &str) {
        self.cancel(session_id).await;
        // Wait only on the provider that still owns the run. Every plugin
        // adapter shares one runtime, so waiting on each listed provider
        // would re-check the same `is_active` map N times — and a stuck
        // turn must not pin the HTTP handler forever.
        if let Some(p) = self.running_provider(session_id).await {
            p.wait_for_termination(session_id).await;
        }
    }

    pub async fn interrupt(&self, session_id: &str) {
        for info in self.registry.list_providers().await {
            if let Some(p) = self.registry.get_provider(&info.id).await {
                p.interrupt(session_id).await;
            }
        }
    }

    pub async fn write_stdin(&self, session_id: &str, text: &str) -> bool {
        for info in self.registry.list_providers().await {
            if let Some(p) = self.registry.get_provider(&info.id).await {
                if p.write_stdin(session_id, text).await {
                    return true;
                }
            }
        }
        false
    }

    /// The provider that currently owns a run for `session_id`, if any.
    ///
    /// The single source of truth for "which provider is this session
    /// actually on right now" — model strings can't answer that (they may
    /// be unresolved, and the session may have been switched since).
    pub async fn running_provider(
        &self,
        session_id: &str,
    ) -> Option<Arc<dyn crate::provider::agent::AgentProvider>> {
        for info in self.registry.list_providers().await {
            if let Some(p) = self.registry.get_provider(&info.id).await {
                if p.is_running(session_id).await {
                    return Some(p);
                }
            }
        }
        None
    }

    pub async fn is_running(&self, session_id: &str) -> bool {
        self.running_provider(session_id).await.is_some()
    }

    /// Whether `session_id`'s run has settled and is only lingering for
    /// background work, so a new message can be injected as its next turn.
    /// See [`AgentProvider::is_lingering`].
    pub async fn is_lingering(&self, session_id: &str) -> bool {
        match self.running_provider(session_id).await {
            Some(p) => p.supports_mid_stream_injection() && p.is_lingering(session_id).await,
            None => false,
        }
    }

    pub async fn cleanup(&self) {
        for info in self.registry.list_providers().await {
            if let Some(p) = self.registry.get_provider(&info.id).await {
                p.cleanup().await;
            }
        }
    }

    pub async fn shutdown(&self) {
        for info in self.registry.list_providers().await {
            if let Some(p) = self.registry.get_provider(&info.id).await {
                p.shutdown().await;
            }
        }
    }

    /// Resolve the conversation `final_model` may resume, or `None` for a
    /// cold start.
    ///
    /// Two sources, in order:
    ///
    /// 1. `sessions.conversation_id` — written by whichever model the
    ///    session ran last, so its owner is `session.model`.
    /// 2. The event tail, when the column is empty: a run can die between
    ///    establishing a conversation and persisting the id, and the
    ///    `agent-start` / `agent-end` events still carry it.
    ///
    /// Both go through [`ResumeHandle::for_model`], so a handle only comes
    /// back when the id's owner shares `final_model`'s provider+account.
    /// That check is what the second source needs most: the column is
    /// cleared on every continuity break (handover, force switch, clear),
    /// but the events of the *outgoing* provider's runs stay in the log, and
    /// an ungated scan happily serves one of those ids to whatever provider
    /// dispatches next.
    async fn resolve_resume_handle(
        &self,
        db: &Db,
        session_id: &str,
        session: &crate::db::models::Session,
        final_model: &str,
    ) -> Option<ResumeHandle> {
        if let Some(cid) = session.conversation_id.as_deref() {
            let owner = session.model.as_deref().unwrap_or(final_model);
            return ResumeHandle::for_model(cid, owner, final_model);
        }
        let tail = db
            .events_tail(session_id, EVENT_TAIL_FOR_RESUME)
            .await
            .ok()?;
        let (cid, owner) = resume_conversation_id_from_tail(&tail)?;
        ResumeHandle::for_model(cid, &owner, final_model)
    }
}

/// How many trailing events the resume scan reads. Only the newest run's
/// `agent-start` / `agent-end` can win (see
/// [`resume_conversation_id_from_tail`]), but a busy turn puts hundreds of
/// tool events after them, so the window has to clear one turn's worth.
const EVENT_TAIL_FOR_RESUME: i64 = 400;
/// Default working directory for a dispatch whose caller left `working_dir`
/// blank: the card's existing worktree when the session belongs to a card on
/// a `worktree_isolation` project, otherwise the shared folder.
///
/// Never creates a worktree — that stays with the orchestrator's spawn path
/// (`ensure_worktree`). A missing directory (isolation turned on after the
/// card started, or the worktree already merged away) means the shared
/// folder is the right answer.
async fn card_worktree_or_folder(
    db: &Db,
    session: &crate::db::models::Session,
    folder_path: &str,
) -> String {
    let (Some(project_id), Some(card_id)) = (&session.project_id, &session.card_id) else {
        return folder_path.to_string();
    };
    let isolation = db
        .get_project(project_id)
        .await
        .ok()
        .flatten()
        .map(|p| p.worktree_isolation)
        .unwrap_or(false);
    if !isolation {
        return folder_path.to_string();
    }
    let id8 = crate::worker::worktree::card_id8(card_id);
    let wt = crate::worker::worktree::worktree_path(folder_path, &id8);
    if wt.is_dir() {
        wt.to_string_lossy().to_string()
    } else {
        folder_path.to_string()
    }
}

/// Resolves the working directory a dispatch should run in: an explicit,
/// contained `requested` dir (e.g. a card's worktree from `ensure_worktree`)
/// if valid, otherwise the session's shared folder.
///
/// Falls back to `folder_path` whenever `requested` is blank, doesn't exist,
/// or — even after canonicalization — doesn't live inside `folder_path`. A
/// spawn must never be pointed outside the project folder, even if some
/// future caller computes a bad path.
pub(crate) fn resolve_working_dir(requested: &str, folder_path: &str) -> String {
    if requested.is_empty() || requested == folder_path {
        return folder_path.to_string();
    }
    let (Ok(canon_requested), Ok(canon_folder)) = (
        std::fs::canonicalize(requested),
        std::fs::canonicalize(folder_path),
    ) else {
        tracing::warn!(
            requested,
            folder_path,
            "resolve_working_dir: requested dir doesn't exist; using folder"
        );
        return folder_path.to_string();
    };
    if canon_requested.starts_with(&canon_folder) {
        canon_requested.to_string_lossy().to_string()
    } else {
        tracing::warn!(
            requested,
            folder_path,
            "resolve_working_dir: requested dir escapes the project folder; using folder"
        );
        folder_path.to_string()
    }
}

/// Newest-first scan of an event tail for a resumable conversationId and
/// the id of the model that produced it.
///
/// The owner is half the answer, not a bonus: a conversationId is an opaque
/// uuid that says nothing about which CLI's store it lives in, so a caller
/// cannot decide whether resuming it is safe without knowing who wrote it.
/// `ownerModel` — the session's full model id, stamped onto every
/// `agent-start` / `agent-end` by [`crate::provider::agent::emit_event`] —
/// is that attribution. `model` on `agent-start` is NOT: providers fill it
/// with whatever their CLI reported (Claude writes the resolved model name,
/// `claude-opus-4-7`), which carries no account and no provider prefix.
///
/// An event with no `ownerModel` (written before the field existed) yields
/// nothing: an unattributed id is exactly the one that must not be
/// dispatched. The cost is a cold start in the rare window this fallback
/// covers at all — `emit_event` writes `sessions.conversation_id` from the
/// same event, so the column is the normal path.
///
/// Two event kinds stop the scan, because both mark a conversation reset —
/// anything older belongs to a conversation this session has abandoned:
///
/// - `handover` (model switch or compaction). The doc-generation turn right
///   before it carries the OLD conversationId; resuming that would silently
///   restore the entire pre-compaction history.
/// - `conversation-reset`, written by [`crate::provider::resume_recovery`]
///   when a provider rejected a resume. Without the stop, the scan would
///   keep re-serving the very id the CLI just refused.
pub(crate) fn resume_conversation_id_from_tail(
    events: &[crate::db::models::Event],
) -> Option<(String, String)> {
    for event in events.iter().rev() {
        if event.kind == "handover" || event.kind == "conversation-reset" {
            return None;
        }
        if event.kind != "agent-start" && event.kind != "agent-end" {
            continue;
        }
        let Ok(data) = serde_json::from_str::<serde_json::Value>(&event.data) else {
            continue;
        };
        let field = |k: &str| {
            data.get(k)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        if let (Some(cid), Some(owner)) = (field("conversationId"), field("ownerModel")) {
            return Some((cid, owner));
        }
    }

    None
}

/// Cancel `session_id` on every registered provider, identical fan-out to
/// [`SessionManager::cancel`], but reachable from places that only carry an
/// [`Arc<ProviderRegistry>`] (e.g. the MCP tool handlers, which receive the
/// registry through `ToolCallContext` rather than the full manager). Cheap:
/// each provider's `cancel` is a no-op when it isn't running the session.
pub async fn cancel_via_registry(registry: &ProviderRegistry, session_id: &str) {
    for info in registry.list_providers().await {
        if let Some(p) = registry.get_provider(&info.id).await {
            p.cancel(session_id).await;
        }
    }
}

/// Drop any queued follow-up message for `session_id` and tell the UI.
///
/// Call this from the **hard-stop** paths (the `/cancel` and `/terminate`
/// routes and their MCP equivalents) BEFORE cancelling the run. The
/// completion listener drains the queue on every completion — including the
/// synthetic one a cancel produces — so a queued message would otherwise
/// immediately respawn a fresh run. For per-turn providers (Ollama) a "send
/// while busy" follow-up always lands in the queue, so without this a
/// Terminate looks like it did nothing: the model just keeps streaming the
/// queued turn.
///
/// `/interrupt` deliberately does NOT call this — it is the "release the
/// current turn so my queued follow-up runs" affordance, and draining the
/// queue afterwards is its intended behaviour.
///
/// This is deliberately NOT folded into `SessionManager::cancel/interrupt`
/// or `drain_queued`: an *involuntary* termination (a crash) must still
/// drain so the user's queued message isn't stranded — only an explicit
/// hard stop discards it.
pub async fn clear_queued_message(db: &Db, broadcaster: &Arc<Broadcaster>, session_id: &str) {
    match db.clear_queued_messages(session_id).await {
        Ok(0) => {}
        Ok(_) => {
            // An assistant's relays that waited in this queue go back to
            // its relay gate.
            crate::service::voice_gate::note_queue_dropped(session_id);
            broadcaster.broadcast(WsEvent {
                event_type: "queue".into(),
                session_id: session_id.to_string(),
                data: serde_json::json!({ "action": "deleted" }),
            });
        }
        Err(e) => {
            tracing::warn!(
                session_id = %session_id,
                "clear_queued_message: failed to drop queued messages on stop: {e}"
            );
        }
    }
}

/// Request a graceful shutdown of `session_id` on every registered provider.
/// Fan-out mirrors [`cancel_via_registry`] but routes through each
/// provider's `shutdown_after_turn` so the in-flight turn (including any
/// outstanding tool response) is allowed to finish before the run is torn
/// down. Reach for this from the MCP terminal-step handlers
/// (`finish_card`, `complete_step`, `wont_do_card`) where a hard cancel
/// would race the tool response and surface as a worker crash even
/// though the card transition itself succeeded.
pub async fn shutdown_after_turn_via_registry(registry: &ProviderRegistry, session_id: &str) {
    for info in registry.list_providers().await {
        if let Some(p) = registry.get_provider(&info.id).await {
            p.shutdown_after_turn(session_id).await;
        }
    }
}

/// [`shutdown_after_turn_via_registry`] for the MCP terminal-step handlers
/// (`finish_card`, `complete_step`, `wont_do_card`): the run also skips any
/// background linger once its turn settles (see
/// `AgentProvider::finish_after_turn`), so the card's next worker — its
/// reviewer — is not held back by the finished one.
pub async fn finish_after_turn_via_registry(registry: &ProviderRegistry, session_id: &str) {
    for info in registry.list_providers().await {
        if let Some(p) = registry.get_provider(&info.id).await {
            p.finish_after_turn(session_id).await;
        }
    }
}

/// Wind `session_id`'s child down and wait for it to actually be gone.
///
/// Graceful (`shutdown_after_turn`) rather than [`cancel_via_registry`]:
/// callers use this once a turn has already settled, and closing stdin lets
/// the CLI exit on EOF with no synthetic crash event — the path the idle
/// reaper takes. A `cancel` here would post an "agent crashed" row into the
/// transcript and feed the worker crash-loop counter for a child that isn't
/// running anything.
///
/// The wait is the point: the reason to terminate is that the NEXT dispatch
/// must spawn a fresh process (a new credential is only read at spawn).
/// `wait_for_termination` returns once the run has left the provider's map,
/// so the next `send_message` can no longer reuse it.
pub async fn terminate_after_turn_via_registry(registry: &ProviderRegistry, session_id: &str) {
    for info in registry.list_providers().await {
        if let Some(p) = registry.get_provider(&info.id).await {
            p.shutdown_after_turn(session_id).await;
            p.wait_for_termination(session_id).await;
        }
    }
}

/// Whether a queued row's model can ride along in the live run: no model
/// preference, a placeholder, the run's exact model, or — when the run's
/// model isn't recorded — the same provider.
fn model_fits_run(row_model: &str, run_model: Option<&str>, running_provider: &str) -> bool {
    if crate::provider::is_auto_model(row_model) {
        return true;
    }
    match run_model {
        Some(run) => run == row_model,
        None => {
            let (provider, _) = ProviderRegistry::parse_model_id(row_model, DEFAULT_PROVIDER);
            provider == running_provider
        }
    }
}

/// Resolve the model precedence for a dispatch: request body > session >
/// card > project > "default" (routes/sessions/dispatch.rs already folds
/// body/card/project into `config_model`, resolving to the auto-placeholder
/// only when none of them set a concrete model). A concrete `config_model`
/// wins outright; an auto-placeholder (`"default"`/`"auto"`/empty) falls
/// back to the session's own model — e.g. set by a prior in-session model
/// switch — or passes the placeholder through unchanged with no session
/// model set.
fn resolve_requested_model(config_model: &str, session_model: Option<&str>) -> String {
    if crate::provider::is_auto_model(config_model) {
        session_model
            .map(str::to_string)
            .unwrap_or_else(|| config_model.to_string())
    } else {
        config_model.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::registry::ProviderRegistry;

    #[test]
    fn resolve_requested_model_prefers_concrete_config_over_session() {
        assert_eq!(
            resolve_requested_model("claude:opus", Some("claude:sonnet")),
            "claude:opus"
        );
    }

    #[test]
    fn resolve_requested_model_falls_back_to_session_when_config_is_placeholder() {
        assert_eq!(
            resolve_requested_model("default", Some("claude:sonnet")),
            "claude:sonnet"
        );
        assert_eq!(
            resolve_requested_model("auto", Some("claude:sonnet")),
            "claude:sonnet"
        );
        assert_eq!(
            resolve_requested_model("", Some("claude:sonnet")),
            "claude:sonnet"
        );
    }

    #[test]
    fn resolve_requested_model_passes_placeholder_through_with_no_session_model() {
        assert_eq!(resolve_requested_model("default", None), "default");
    }

    fn manager() -> SessionManager {
        SessionManager::new(Arc::new(ProviderRegistry::new()))
    }
    /// The watchdog's `try_lock_session` guard is only worth anything if its
    /// manager shares the dispatchers' lock map. Built with a plain `new` it
    /// gets an empty map of its own, every try-lock trivially succeeds, and
    /// the sweeps are free to clear a card's claim out from under a live
    /// dispatch.
    #[tokio::test]
    async fn sharing_locks_with_sees_a_lock_the_other_manager_holds() {
        let registry = Arc::new(ProviderRegistry::new());
        let primary = SessionManager::new(registry.clone());
        let observer = SessionManager::sharing_locks_with(&primary);

        assert!(
            observer.try_lock_session("s1").await.is_some(),
            "nothing held: the observer can take the lock"
        );

        let held = primary.lock_session("s1").await;
        assert!(
            observer.try_lock_session("s1").await.is_none(),
            "a shared-lock observer must see a dispatcher mid-flight"
        );
        // The regression this constructor exists to prevent.
        let detached = SessionManager::new(registry);
        assert!(
            detached.try_lock_session("s1").await.is_some(),
            "a detached manager is blind to it — which is exactly the bug"
        );
        drop(held);

        assert!(
            observer.try_lock_session("s1").await.is_some(),
            "and it must be takeable again once the dispatcher lets go"
        );
    }

    #[test]
    fn resolve_working_dir_blank_uses_folder() {
        assert_eq!(resolve_working_dir("", "/some/folder"), "/some/folder");
    }

    #[test]
    fn resolve_working_dir_keeps_subdir_inside_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let folder_dir = tmp.path().join("folder");
        let sub_dir = folder_dir
            .join(".peckboard")
            .join("worktrees")
            .join("abcd1234");
        std::fs::create_dir_all(&sub_dir).unwrap();

        let resolved = resolve_working_dir(sub_dir.to_str().unwrap(), folder_dir.to_str().unwrap());
        assert_eq!(
            std::fs::canonicalize(resolved).unwrap(),
            std::fs::canonicalize(&sub_dir).unwrap()
        );
    }

    #[test]
    fn resolve_working_dir_rejects_escape_outside_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let folder_dir = tmp.path().join("folder");
        let outside_dir = tmp.path().join("outside");
        std::fs::create_dir_all(&folder_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let resolved =
            resolve_working_dir(outside_dir.to_str().unwrap(), folder_dir.to_str().unwrap());
        assert_eq!(resolved, folder_dir.to_str().unwrap());
    }

    #[test]
    fn resolve_working_dir_falls_back_when_requested_missing() {
        let resolved = resolve_working_dir("/definitely/does/not/exist", "/some/folder");
        assert_eq!(resolved, "/some/folder");
    }

    #[tokio::test]
    async fn evict_idle_locks_removes_unheld_entries() {
        let m = manager();
        // Materialise three lock entries by acquiring + immediately
        // dropping each — after the drop the entry's Arc is held
        // only by the inner map, which is the precondition for
        // eviction.
        for id in ["s1", "s2", "s3"] {
            drop(m.lock_session(id).await);
        }
        assert_eq!(m.session_locks.lock().await.len(), 3);

        let evicted = m.evict_idle_locks().await;
        assert_eq!(evicted, 3);
        assert_eq!(m.session_locks.lock().await.len(), 0);
    }

    #[tokio::test]
    async fn evict_idle_locks_preserves_held_entries() {
        let m = manager();
        let held = m.lock_session("hot").await;
        drop(m.lock_session("cold").await);
        assert_eq!(m.session_locks.lock().await.len(), 2);

        // The hot lock is still live (we own its guard), so its
        // Arc has strong_count > 1; the cold one's only reference
        // is the map. Sweep must drop the cold one and leave the
        // hot one untouched.
        let evicted = m.evict_idle_locks().await;
        assert_eq!(evicted, 1);
        let remaining = m.session_locks.lock().await;
        assert_eq!(remaining.len(), 1);
        assert!(remaining.contains_key("hot"));
        drop(held);
    }

    #[tokio::test]
    async fn evict_idle_locks_is_no_op_on_empty_map() {
        let m = manager();
        assert_eq!(m.evict_idle_locks().await, 0);
    }

    #[tokio::test]
    async fn lock_session_after_eviction_works() {
        // Regression check: a sweep that just dropped an entry must
        // not break a subsequent lock_session for the same id —
        // it should transparently re-create the entry.
        let m = manager();
        drop(m.lock_session("s1").await);
        m.evict_idle_locks().await;

        // Re-acquire — must succeed and yield a fresh, working lock.
        let lock = m.lock_session("s1").await;
        assert_eq!(lock.session_id(), "s1");
    }

    fn make_event(kind: &str, data: &str) -> crate::db::models::Event {
        crate::db::models::Event {
            id: uuid::Uuid::new_v4().to_string(),
            session_id: "s1".into(),
            seq: 0,
            ts: 0,
            kind: kind.into(),
            data: data.into(),
        }
    }

    #[test]
    fn resume_scan_finds_latest_conversation_id() {
        let events = vec![
            make_event(
                "agent-start",
                r#"{"conversationId":"conv-old","ownerModel":"claude:opus"}"#,
            ),
            make_event(
                "agent-end",
                r#"{"conversationId":"conv-new","ownerModel":"claude:opus"}"#,
            ),
        ];
        assert_eq!(
            resume_conversation_id_from_tail(&events),
            Some(("conv-new".into(), "claude:opus".into()))
        );
    }

    #[test]
    fn resume_scan_ignores_unattributed_ids() {
        // An id with no `ownerModel` (written before the field existed)
        // names a conversation we cannot place in any CLI's store. Handing
        // it to the wrong one wedges the session for good, so it is worth
        // less than a cold start.
        let events = vec![make_event("agent-end", r#"{"conversationId":"conv-old"}"#)];
        assert_eq!(resume_conversation_id_from_tail(&events), None);
    }

    #[test]
    fn resume_scan_stops_at_handover() {
        // Regression: after a compaction, the doc-generation turn's
        // agent-start/agent-end still carry the pre-reset conversationId.
        // The `handover` event that follows them must act as a barrier —
        // resuming past it restores the entire pre-compaction history.
        let events = vec![
            make_event(
                "agent-start",
                r#"{"conversationId":"conv-old","ownerModel":"claude:opus"}"#,
            ),
            make_event(
                "agent-end",
                r#"{"conversationId":"conv-old","ownerModel":"claude:opus"}"#,
            ),
            make_event("handover-start", r#"{"compaction":true}"#),
            make_event(
                "agent-start",
                r#"{"conversationId":"conv-old","ownerModel":"claude:opus"}"#,
            ),
            make_event(
                "agent-end",
                r#"{"conversationId":"conv-old","ownerModel":"claude:opus"}"#,
            ),
            make_event("handover", r#"{"compaction":true}"#),
        ];
        assert_eq!(resume_conversation_id_from_tail(&events), None);
    }

    #[test]
    fn resume_scan_stops_at_conversation_reset() {
        // The id a provider just refused must not come back off the log —
        // that is the loop `resume_recovery` exists to break.
        let events = vec![
            make_event(
                "agent-end",
                r#"{"conversationId":"conv-dead","ownerModel":"codex:gpt-6"}"#,
            ),
            make_event(
                crate::provider::resume_recovery::CONVERSATION_RESET_KIND,
                r#"{"model":"codex:gpt-6"}"#,
            ),
        ];
        assert_eq!(resume_conversation_id_from_tail(&events), None);
    }

    #[test]
    fn resume_scan_finds_post_handover_conversation() {
        let events = vec![
            make_event(
                "agent-end",
                r#"{"conversationId":"conv-old","ownerModel":"claude:opus"}"#,
            ),
            make_event("handover", r#"{"compaction":true}"#),
            make_event(
                "agent-start",
                r#"{"conversationId":"conv-fresh","ownerModel":"claude:opus"}"#,
            ),
        ];
        assert_eq!(
            resume_conversation_id_from_tail(&events),
            Some(("conv-fresh".into(), "claude:opus".into()))
        );
    }

    /// Stand-in provider with a scriptable run state and mid-stream
    /// capability, so the dispatch decision can be tested without a real
    /// CLI behind it.
    struct StubProvider {
        id: &'static str,
        running: bool,
        mid_stream: bool,
    }

    #[async_trait::async_trait]
    impl crate::provider::agent::AgentProvider for StubProvider {
        fn id(&self) -> &str {
            self.id
        }
        async fn send_message(
            &self,
            _ctx: crate::provider::agent::SendMessageContext,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        async fn cancel(&self, _session_id: &str) {}
        async fn interrupt(&self, _session_id: &str) {}
        async fn write_stdin(&self, _session_id: &str, _text: &str) -> bool {
            true
        }
        async fn is_running(&self, _session_id: &str) -> bool {
            self.running
        }
        fn supports_mid_stream_injection(&self) -> bool {
            self.mid_stream
        }
        async fn cleanup(&self) {}
        async fn shutdown(&self) {}
    }

    async fn manager_with(stubs: Vec<StubProvider>) -> SessionManager {
        let registry = Arc::new(ProviderRegistry::new());
        for stub in stubs {
            let info = crate::provider::registry::ProviderInfo {
                id: stub.id.to_string(),
                display_name: stub.id.to_string(),
                models: if stub.id == "mock" {
                    crate::provider::test_double::mock_model_infos()
                } else {
                    vec![crate::provider::stream::ModelInfo {
                        id: "sonnet".into(),
                        display_name: "Sonnet".into(),
                        capabilities: vec![],
                        tier: 2,
                    }]
                },
                effort_levels: Vec::new(),
                capabilities: Default::default(),
            };
            registry.register(Arc::new(stub), info).await;
        }
        SessionManager::new(registry)
    }

    fn claude_stub(running: bool) -> StubProvider {
        StubProvider {
            id: DEFAULT_PROVIDER,
            running,
            mid_stream: true,
        }
    }

    fn mock_stub(running: bool) -> StubProvider {
        StubProvider {
            id: "mock",
            running,
            mid_stream: false,
        }
    }

    #[tokio::test]
    async fn unresolved_model_uses_the_running_providers_capability() {
        // Regression: `"default"` has no provider prefix, so parsing it
        // yields `claude` — which DOES support mid-stream injection — even
        // though the live run belongs to the mock provider, which does not.
        let m = manager_with(vec![claude_stub(false), mock_stub(true)]).await;
        assert!(m.provider_for_model_supports_mid_stream("default").await);
        assert!(!m.supports_mid_stream_for_session("s1", "default").await);
    }

    #[tokio::test]
    async fn running_mid_stream_provider_still_injects() {
        let m = manager_with(vec![claude_stub(true), mock_stub(false)]).await;
        assert!(m.supports_mid_stream_for_session("s1", "default").await);
        // A stale model string from another provider doesn't demote the
        // live run either.
        assert!(m.supports_mid_stream_for_session("s1", "mock:echo").await);
    }

    #[tokio::test]
    async fn falls_back_to_the_model_string_when_nothing_runs() {
        let m = manager_with(vec![claude_stub(false), mock_stub(false)]).await;
        assert!(m.supports_mid_stream_for_session("s1", "default").await);
        assert!(!m.supports_mid_stream_for_session("s1", "mock:echo").await);
    }

    #[tokio::test]
    async fn inject_with_unresolved_model_queues_on_non_mid_stream_provider() {
        // The ask_user answer path hardcodes model `"default"` + Inject.
        // With the mock provider mid-turn, that answer MUST land in the
        // queue — dispatching it would spawn a second concurrent run on
        // the same session.
        let m = manager_with(vec![claude_stub(false), mock_stub(true)]).await;
        let db = crate::db::Db::in_memory().unwrap();
        let broadcaster = crate::ws::broadcaster::Broadcaster::new();
        let now = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            created_at: now.clone(),
            last_activity: now,
            ..Default::default()
        })
        .await
        .unwrap();

        let outcome = m
            .send_or_queue(
                "s1",
                crate::provider::message::UserMessage::from_text("answer"),
                &db,
                &broadcaster,
                SpawnConfig {
                    model: "default".into(),
                    ..Default::default()
                },
                MidTurnPolicy::Inject,
                true,
            )
            .await
            .unwrap();

        assert!(matches!(outcome, SendOutcome::Queued));
        let queued = db.next_queued_message("s1").await.unwrap();
        assert_eq!(queued.map(|q| q.text).as_deref(), Some("answer"));
    }

    #[tokio::test]
    async fn busy_send_with_attachment_ids_persists_them_on_the_queue_row() {
        // Regression for the send_image drop bug: a caller that resolves
        // attachment bytes to durable ids BEFORE calling send_or_queue (as
        // `send_message_with_attachments` now does via
        // `store_attachment_payload`) must see those ids survive on the
        // queued row so the drain can rebuild the image later.
        let m = manager_with(vec![claude_stub(true)]).await;
        let db = crate::db::Db::in_memory().unwrap();
        let broadcaster = crate::ws::broadcaster::Broadcaster::new();
        let now = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            created_at: now.clone(),
            last_activity: now,
            ..Default::default()
        })
        .await
        .unwrap();

        let mut message = crate::provider::message::UserMessage::from_text("here's a pic");
        message.attachment_ids = vec!["att-42".into()];

        let outcome = m
            .send_or_queue(
                "s1",
                message,
                &db,
                &broadcaster,
                SpawnConfig {
                    model: "default".into(),
                    ..Default::default()
                },
                MidTurnPolicy::Queue,
                false,
            )
            .await
            .unwrap();

        assert!(matches!(outcome, SendOutcome::Queued));
        let queued = db.next_queued_message("s1").await.unwrap().unwrap();
        assert_eq!(queued.attachment_ids.as_deref(), Some("[\"att-42\"]"));
    }

    #[tokio::test]
    async fn drain_delivers_the_whole_backlog_as_one_turn() {
        let m = manager_with(vec![claude_stub(false), mock_stub(false)]).await;
        let db = crate::db::Db::in_memory().unwrap();
        let broadcaster = crate::ws::broadcaster::Broadcaster::new();
        let now = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            created_at: now.clone(),
            last_activity: now.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        // "a" was recorded by the /message route at enqueue time; "b" came
        // from a machine path, so the drain must append its user event.
        for (text, appended) in [("a", true), ("b", false)] {
            db.enqueue_message(crate::db::models::NewQueuedMessage {
                session_id: "s1".into(),
                text: text.into(),
                queued_at: now.clone(),
                user_event_appended: appended,
                ..Default::default()
            })
            .await
            .unwrap();
        }

        let drained = m
            .drain_queued(
                "s1",
                &db,
                &broadcaster,
                SpawnConfig {
                    model: "mock:echo".into(),
                    ..Default::default()
                },
                std::path::Path::new("/tmp"),
            )
            .await
            .unwrap();

        assert!(drained);
        assert!(db.list_queued_messages("s1").await.unwrap().is_empty());
        let turn = m.last_dispatched_turn("s1").await.unwrap();
        assert_eq!(turn.text, "a\n\nb");
        let user_events: Vec<_> = db
            .list_events_by_session("s1", None)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "user")
            .collect();
        assert_eq!(user_events.len(), 1, "only the unrecorded row appends");
    }

    /// A sealed session is a dead end: direct dispatch, send-or-queue and
    /// the queue drain all refuse it, and nothing is left parked in the queue.
    #[tokio::test]
    async fn sealed_session_refuses_every_dispatch_path() {
        let m = manager_with(vec![claude_stub(false), mock_stub(false)]).await;
        let db = crate::db::Db::in_memory().unwrap();
        let broadcaster = crate::ws::broadcaster::Broadcaster::new();
        let now = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            is_worker: true,
            created_at: now.clone(),
            last_activity: now.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        db.enqueue_message(crate::db::models::NewQueuedMessage {
            session_id: "s1".into(),
            text: "parked".into(),
            queued_at: now.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let sealed = db.seal_session("s1", Some("superseded")).await.unwrap();
        assert_eq!(
            sealed,
            crate::db::crud::SealOutcome::Sealed { dropped_queued: 1 }
        );
        let config = || SpawnConfig {
            model: "mock:echo".into(),
            ..Default::default()
        };

        let lock = m.lock_session("s1").await;
        let err = m
            .send_message_locked(
                &lock,
                UserMessage::from_text("hi"),
                &db,
                &broadcaster,
                config(),
            )
            .await
            .unwrap_err();
        assert!(is_session_sealed(&err), "{err}");
        drop(lock);

        let err = m
            .send_or_queue(
                "s1",
                UserMessage::from_text("hi"),
                &db,
                &broadcaster,
                config(),
                MidTurnPolicy::Queue,
                false,
            )
            .await
            .unwrap_err();
        assert!(is_session_sealed(&err), "{err}");

        // A row that slipped into the queue anyway is dropped, not delivered.
        db.enqueue_message(crate::db::models::NewQueuedMessage {
            session_id: "s1".into(),
            text: "late".into(),
            queued_at: now.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        let drained = m
            .drain_queued(
                "s1",
                &db,
                &broadcaster,
                config(),
                std::path::Path::new("/tmp"),
            )
            .await
            .unwrap();
        assert!(!drained);
        assert!(db.list_queued_messages("s1").await.unwrap().is_empty());
        assert!(m.last_dispatched_turn("s1").await.is_none());
    }

    /// The incident this guard exists for: a handover from Claude to Codex
    /// failed at dispatch, the route applied the target model anyway and
    /// cleared `conversation_id`, and the event-log fallback then handed
    /// Codex the Claude session uuid still sitting in the transcript. Codex
    /// answered `no rollout found for thread id …` on every turn after,
    /// including every retry, because the scan re-derived the same id.
    #[tokio::test]
    async fn resume_is_refused_after_an_aborted_handover_switched_providers() {
        let m = manager_with(vec![claude_stub(true), mock_stub(true)]).await;
        let db = crate::db::Db::in_memory().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            // Where the session ended up: the target model, applied by the
            // route's fallback when the doc turn failed to dispatch.
            model: Some("codex:gpt-6-astra@cacc_1".into()),
            created_at: now.clone(),
            last_activity: now,
            ..Default::default()
        })
        .await
        .unwrap();
        // The Claude conversation, still in the transcript, and the aborted
        // handover that did NOT reset it (an abort deliberately leaves the
        // conversation alone — it just didn't stay on Claude here).
        db.append_event(
            "s1",
            "agent-end",
            serde_json::json!({
                "conversationId": "365eac68-b3db-4b63-91d8-414674557d5a",
                "ownerModel": "claude:claude-opus-5@acc_1",
            }),
        )
        .await
        .unwrap();
        db.append_event(
            "s1",
            "handover-aborted",
            serde_json::json!({ "reason": "Refresh token expired" }),
        )
        .await
        .unwrap();

        let session = db.get_session("s1").await.unwrap().unwrap();
        assert!(
            m.resolve_resume_handle(&db, "s1", &session, "codex:gpt-6-astra@cacc_1")
                .await
                .is_none(),
            "a Claude conversation must never be dispatched to codex"
        );

        // Same log, same session — but dispatching the model that owns the
        // conversation resumes it, which is the behaviour the guard must not
        // cost us.
        assert_eq!(
            m.resolve_resume_handle(&db, "s1", &session, "claude:claude-opus-5@acc_1")
                .await
                .map(|h| h.id().to_string()),
            Some("365eac68-b3db-4b63-91d8-414674557d5a".into())
        );
    }

    #[tokio::test]
    async fn stored_conversation_id_is_refused_across_a_provider_change() {
        let m = manager_with(vec![claude_stub(true), mock_stub(true)]).await;
        let db = crate::db::Db::in_memory().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            model: Some("claude:claude-opus-5@acc_1".into()),
            conversation_id: Some("conv-1".into()),
            created_at: now.clone(),
            last_activity: now,
            ..Default::default()
        })
        .await
        .unwrap();
        let session = db.get_session("s1").await.unwrap().unwrap();

        assert!(
            m.resolve_resume_handle(&db, "s1", &session, "mock:echo")
                .await
                .is_none()
        );
        assert_eq!(
            m.resolve_resume_handle(&db, "s1", &session, "claude:claude-sonnet-5@acc_1")
                .await
                .map(|h| h.id().to_string()),
            Some("conv-1".into())
        );
    }

    /// A live unlock window counts as a hit only when it holds EVERY visible
    /// encrypted var: one opened before a var was sealed must still prompt,
    /// not let commands silently run without that var.
    #[tokio::test]
    async fn warm_env_unlock_prompts_when_cache_lacks_a_visible_var() {
        let reg = Arc::new(crate::service::env_vars::EnvUnlockRegistry::new());
        let m = manager().with_env_unlock(Some(reg.clone()));
        let db = Db::in_memory().unwrap();
        let broadcaster = Broadcaster::new();
        let ts = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f1".into(),
            name: "F".into(),
            path: "/tmp/f1".into(),
            created_at: ts.clone(),
        })
        .await
        .unwrap();
        let mut ids = Vec::new();
        for (name, folder) in [("PB_G", None), ("PB_F", Some("f1"))] {
            let row = db
                .upsert_env_var(crate::db::models::NewEnvVar {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: name.into(),
                    value: None,
                    ciphertext: Some("irrelevant".into()),
                    nonce: Some("irrelevant".into()),
                    kdf_salt: Some("irrelevant".into()),
                    encrypted: true,
                    encrypted_by: Some("u1".into()),
                    folder_id: folder.map(str::to_string),
                    created_at: ts.clone(),
                    updated_at: ts.clone(),
                })
                .await
                .unwrap();
            ids.push(row.id);
        }
        let config = SpawnConfig {
            model: "mock:echo".into(),
            ..Default::default()
        };
        let mut rx = broadcaster.subscribe_all();

        // Every visible var cached: a hit, no prompt.
        let all: HashMap<String, String> = ids.iter().map(|id| (id.clone(), "v".into())).collect();
        reg.cache_put("u1", all).await;
        m.warm_env_unlock_cache(&config, &db, &broadcaster, "s1", "f1", false)
            .await;
        assert!(rx.try_recv().is_err(), "full cache must not prompt");

        // Window predates the folder var: a miss, so the owner is prompted.
        let partial: HashMap<String, String> = [(ids[0].clone(), "v".to_string())].into();
        reg.cache_put("u1", partial).await;
        let warm = m.warm_env_unlock_cache(&config, &db, &broadcaster, "s1", "f1", false);
        let answer = async {
            let ev = rx.recv().await.unwrap();
            assert_eq!(ev.event_type, "env-unlock-request");
            reg.resolve_all_for_user("u1", &HashMap::new()).await;
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(warm, answer)
        })
        .await
        .expect("partial cache must prompt the owner");
    }

    /// A session `s1` with queued rows `(text, user_event_appended, attachment_ids)`.
    async fn session_with_queue(rows: &[(&str, bool, Option<&str>)]) -> crate::db::Db {
        let db = crate::db::Db::in_memory().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        db.create_folder(crate::db::models::NewFolder {
            id: "f1".into(),
            name: "f1".into(),
            path: "/tmp/f1".into(),
            created_at: now.clone(),
        })
        .await
        .unwrap();
        db.create_session(crate::db::models::NewSession {
            id: "s1".into(),
            name: "s1".into(),
            folder_id: "f1".into(),
            created_at: now.clone(),
            last_activity: now.clone(),
            ..Default::default()
        })
        .await
        .unwrap();
        for (text, appended, attachments) in rows {
            db.enqueue_message(crate::db::models::NewQueuedMessage {
                session_id: "s1".into(),
                text: (*text).into(),
                queued_at: now.clone(),
                user_event_appended: *appended,
                attachment_ids: attachments.map(str::to_string),
                ..Default::default()
            })
            .await
            .unwrap();
        }
        db
    }

    #[tokio::test]
    async fn busy_per_turn_run_takes_the_queue_through_a_tool_result() {
        let m = manager_with(vec![claude_stub(false), mock_stub(true)]).await;
        let db = session_with_queue(&[("a", true, None), ("b", false, None)]).await;
        let broadcaster = crate::ws::broadcaster::Broadcaster::new();

        let delivered = m.take_queued_for_tool_result("s1", &db, &broadcaster).await;

        assert_eq!(delivered, vec!["a".to_string(), "b".to_string()]);
        assert!(db.list_queued_messages("s1").await.unwrap().is_empty());
        let user_events = db
            .list_events_by_session("s1", None)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "user")
            .count();
        assert_eq!(user_events, 1, "only the unrecorded row appends");
        // Delivered once: a second tool call finds nothing left.
        assert!(
            m.take_queued_for_tool_result("s1", &db, &broadcaster)
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn tool_result_delivery_leaves_the_queue_when_it_cannot_apply() {
        let broadcaster = crate::ws::broadcaster::Broadcaster::new();
        // Claude takes messages mid-stream already.
        let claude = manager_with(vec![claude_stub(true)]).await;
        // An idle session gets the normal drain.
        let idle = manager_with(vec![claude_stub(false), mock_stub(false)]).await;
        // A busy per-turn run, but a row carries an image only a fresh turn can send.
        let busy = manager_with(vec![claude_stub(false), mock_stub(true)]).await;

        for (m, rows) in [
            (&claude, vec![("a", true, None)]),
            (&idle, vec![("a", true, None)]),
            (
                &busy,
                vec![("a", true, None), ("pic", true, Some("[\"att-1\"]"))],
            ),
        ] {
            let db = session_with_queue(&rows).await;
            assert!(
                m.take_queued_for_tool_result("s1", &db, &broadcaster)
                    .await
                    .is_empty()
            );
            assert_eq!(
                db.list_queued_messages("s1").await.unwrap().len(),
                rows.len()
            );
        }
    }

    #[test]
    fn queued_model_must_match_the_live_run() {
        assert!(model_fits_run("default", Some("codex:gpt@a"), "codex"));
        assert!(model_fits_run("codex:gpt@a", Some("codex:gpt@a"), "codex"));
        assert!(!model_fits_run(
            "codex:other@a",
            Some("codex:gpt@a"),
            "codex"
        ));
        assert!(model_fits_run("codex:gpt", None, "codex"));
        assert!(!model_fits_run("claude:opus", None, "codex"));
    }
}

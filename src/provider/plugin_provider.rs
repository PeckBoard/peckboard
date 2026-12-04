//! WASM-plugin-backed AI providers.
//!
//! A plugin that declares the `provider.register` hook (plus the
//! `register_provider` permission and the `provider.send` hook) can register
//! an AI provider: its models show up in `/api/models` and MCP `list_models`,
//! and sessions dispatch through the ordinary `ProviderRegistry` lookup.
//!
//! [`PluginProviderAdapter`] runs one **turn per WASM call**. The plugin
//! streams [`ProviderEvent`]s through `peckboard_emit_provider_event`.
//! CLI children: `peckboard_provider_spawn` / `_read_line` / `_write_stdin`
//! / `_kill` (cwd pinned to the session folder). HTTP: `peckboard_http_request`.
//! MCP tools: `peckboard_provider_get_mcp_config` (schemas) and
//! `peckboard_provider_invoke_mcp` (dispatch).

pub(crate) mod tool_permissions;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::time::{Duration, Instant};

use crate::db::Db;
use crate::plugin::manager::PluginManager;
use crate::provider::agent::{AgentProvider, ProcessCompletion, SendMessageContext, emit_event};
use crate::provider::generated_images;
use crate::provider::message::UserMessage;
#[cfg(test)]
use crate::provider::registry::{AnswerTransport, InterruptKind};
use crate::provider::registry::{EffortLevel, ProviderCapabilities, split_model_account};
use crate::provider::stream::{CrashKind, ModelInfo, ProviderEvent};
use crate::provider::turn::compose_system_prompt;
use crate::ws::broadcaster::Broadcaster;

/// What a plugin hands `peckboard_register_provider`: the provider identity
/// and model catalog core registers on its behalf. Deserialized straight from
/// the host-function input, then validated by [`validate_registration`].
#[derive(Debug, Clone, Deserialize)]
pub struct ProviderRegistration {
    /// Provider id — the prefix in `provider:model` ids. `[a-z0-9_-]`, and
    /// must not collide with an already-registered provider.
    pub id: String,
    pub display_name: String,
    pub models: Vec<ModelInfo>,
    #[serde(default)]
    pub effort_levels: Vec<EffortLevel>,
    /// Published prices per model id, in USD per million tokens. Backs the
    /// adapter's [`AgentProvider::model_price`]; models absent here price as
    /// unknown (never free).
    #[serde(default)]
    pub pricing: HashMap<String, ModelPricing>,
    /// Declared capabilities (optional — older plugins simply omit it and
    /// get [`ProviderCapabilities::plugin_defaults`]). Transport defaults
    /// stay conservative (cooperative interrupt, answers as a new turn);
    /// a plugin that actually implements stdin / hard-kill / a CLI child
    /// declares those and they are honored. Mid-stream injection is the
    /// one transport bit that cannot be turned on through a copied
    /// `capabilities` blob — it is read from the dedicated flag below.
    pub capabilities: Option<ProviderCapabilities>,
    /// The plugin's `provider.send` turn can absorb a SECOND user message
    /// while it is still running: core hands it over through
    /// `peckboard_provider_take_message` instead of persisting it in
    /// `queued_messages` (see `AgentProvider::supports_mid_stream_injection`).
    ///
    /// Defaults to `false`, which is what every plugin registered before this
    /// field existed gets — core keeps using the durable queue for them. Only
    /// declare `true` if the turn actually polls for injected messages;
    /// otherwise a mid-turn message is accepted and never acted on.
    #[serde(default)]
    pub supports_mid_stream_injection: bool,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ModelPricing {
    pub input_usd_per_mtok: f64,
    pub output_usd_per_mtok: f64,
}

/// The capabilities a plugin registration actually gets: declared values
/// (or conservative defaults when omitted). Mid-stream injection is the
/// one transport bit a plugin CANNOT claim via the `capabilities` blob —
/// it is read from the dedicated
/// [`ProviderRegistration::supports_mid_stream_injection`] flag so it can
/// never be turned on by accident. Stdin answers and interrupt kind ARE
/// honored: the host now has `peckboard_provider_write_stdin` / spawn-kill,
/// so a plugin that implements them (mock:ask, CLI children) must be able
/// to say so.
pub fn effective_capabilities(reg: &ProviderRegistration) -> ProviderCapabilities {
    let mut caps = reg
        .capabilities
        .clone()
        .unwrap_or_else(|| ProviderCapabilities::plugin_defaults(&reg.models));
    caps.supports_mid_stream_injection = reg.supports_mid_stream_injection;
    caps
}

/// Shape-validate a model catalog at REGISTRATION: non-empty, ids usable as
/// the suffix of a `provider:model` id, no duplicates, and no `@` — the
/// account-suffix convention owns that character, so seed ids must be bare.
pub fn validate_models(models: &[ModelInfo]) -> Result<(), String> {
    validate_models_inner(models, false)
}

/// Like [`validate_models`] but tolerating `base@account` scoped variants,
/// which the `provider.models` refresh path adds so each stored account gets
/// its own picker entries (`[Account] Model`). The deleted native providers
/// served these variants directly; the plugin refresh path must accept them
/// too or adding an account silently changes nothing in the catalog.
///
/// An EMPTY refresh catalog is valid: account-scoped providers list only
/// `model@acct` entries, so with no accounts configured they offer nothing.
/// Rejecting it would fall back to the bare registration seed and resurrect
/// the unscoped ids those providers no longer serve.
pub fn validate_refresh_models(models: &[ModelInfo]) -> Result<(), String> {
    validate_models_inner(models, true)
}

fn validate_models_inner(models: &[ModelInfo], allow_account_scoped: bool) -> Result<(), String> {
    if models.is_empty() && !allow_account_scoped {
        return Err("a provider must register at least one model".into());
    }
    let mut seen = std::collections::HashSet::new();
    for m in models {
        // Whitespace breaks everything downstream; `:` is tolerated
        // (model-id parsing splits on the FIRST colon, which the provider
        // prefix owns).
        let (base, suffix) = match m.id.split_once('@') {
            Some(parts) if allow_account_scoped => (parts.0, Some(parts.1)),
            Some(_) => {
                return Err(format!(
                    "model id '{}' is invalid: '@' is reserved for account-scoped variants",
                    m.id
                ));
            }
            None => (m.id.as_str(), None),
        };
        if base.is_empty() || base.chars().any(char::is_whitespace) {
            return Err(format!(
                "model id '{}' is invalid: must be non-empty with no whitespace",
                m.id
            ));
        }
        if let Some(acct) = suffix
            && (acct.is_empty() || acct.contains('@') || acct.chars().any(char::is_whitespace))
        {
            return Err(format!("model id '{}' has an invalid account suffix", m.id));
        }
        if !seen.insert(m.id.as_str()) {
            return Err(format!("duplicate model id '{}'", m.id));
        }
    }
    Ok(())
}

/// Shape-validate a registration payload. Collision with existing providers
/// is checked separately at apply time (`PluginManager::sync_plugin_providers`)
/// where the registry is available.
pub fn validate_registration(reg: &ProviderRegistration) -> Result<(), String> {
    if reg.id.is_empty() || reg.id.len() > 64 {
        return Err("provider id must be 1..=64 characters".into());
    }
    if !reg
        .id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(format!(
            "provider id '{}' is invalid: only [a-z0-9_-] allowed",
            reg.id
        ));
    }
    if reg.display_name.trim().is_empty() {
        return Err("display_name must not be blank".into());
    }
    validate_models(&reg.models)?;
    if reg.effort_levels.iter().any(|e| e.id.trim().is_empty()) {
        return Err("effort level ids must not be blank".into());
    }
    Ok(())
}

/// Terminal state a plugin turn reported through
/// `peckboard_emit_provider_event` before returning.
#[derive(Debug, Clone)]
pub enum Terminal {
    Completed,
    Crashed {
        reason: String,
        /// Whatever the plugin declared, or the classification sniffed
        /// from `reason` when it declared nothing (plugin providers
        /// default to `unknown` on the wire).
        kind: CrashKind,
    },
}

/// Native mock treated `Completed` with `result_meta.error` as a failed
/// turn (`last_turn_error`) so auth-recovery could fire. Same rule here:
/// the event still lands as `agent-end{status: complete}` (the plugin
/// asked for Completed), but the adapter's `ProcessCompletion` reports
/// `completed: false` with the classified kind.
fn terminal_from_completed(result_meta: &serde_json::Value) -> Terminal {
    let Some(err) = result_meta
        .get("error")
        .and_then(|e| e.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Terminal::Completed;
    };
    let kind = result_meta
        .get("errorKind")
        .cloned()
        .and_then(|v| serde_json::from_value::<CrashKind>(v).ok())
        .filter(|k| !matches!(k, CrashKind::Unknown))
        .unwrap_or_else(|| CrashKind::classify(err));
    Terminal::Crashed {
        reason: err.to_string(),
        kind,
    }
}

/// Trusted, host-side snapshot of the session a provider turn is running
/// for. Captured by the adapter at dispatch time from the resolved
/// `SendMessageContext` (never from plugin-supplied ids) and served back to
/// the plugin by `peckboard_provider_get_session` / `_get_mcp_config`.
#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub folder_path: String,
    pub folder_id: String,
    pub card_id: Option<String>,
    pub project_id: Option<String>,
    pub is_worker: bool,
    pub mcp_config_path: Option<String>,
}

/// One in-flight `provider.send` turn.
pub(crate) struct TurnState {
    /// The plugin executing this turn — the ONLY plugin allowed to emit
    /// events into the session while the turn is active.
    pub(crate) plugin_id: String,
    /// The interrupt frame supplied by the provider version that started this turn.
    pub(crate) interrupt_frame: Option<String>,
    pub(crate) stop: AtomicBool,
    pub(crate) tool_permissions: tokio::sync::Mutex<tool_permissions::ToolPermissions>,
    /// Set by [`PluginProviderRuntime::retire_turn`]: let the current turn
    /// settle naturally, but hand it no more injected messages, so the
    /// plugin's send returns at this turn's `result` instead of starting
    /// another turn on the same child.
    pub(crate) retire: AtomicBool,
    /// Set by [`PluginProviderRuntime::retire_turn_ending_linger`]: like
    /// `retire`, and once the turn settles it must NOT linger for background
    /// work — the run is stopped instead. A worker that finished its card
    /// has nothing left to wait for, and a lingering run still reports
    /// `is_running`, which holds back the card's reviewer for up to the
    /// plugin's linger cap (an hour for Claude).
    pub(crate) end_linger: AtomicBool,
    /// Set when the plugin reports (via a `System` event with subtype
    /// [`BACKGROUND_LINGER_SUBTYPE`]) that its turn has settled but the
    /// child stays alive for in-flight background work. Core treats such a
    /// turn as idle-but-injectable: new messages are handed to the live
    /// child instead of waiting in the durable queue until it exits.
    /// Cleared when the plugin takes the next injected message.
    pub(crate) lingering: AtomicBool,
    /// Drain-only completion fired when the turn starts lingering, so
    /// messages queued during the settled turn are delivered into the
    /// still-live child. `None` in unit tests.
    pub(crate) linger_signal: Option<LingerSignal>,
    pub(crate) terminal: std::sync::Mutex<Option<Terminal>>,
    pub(crate) db: Db,
    pub(crate) broadcaster: Arc<Broadcaster>,
    /// Runtime handle for `block_on` from the host function. Safe because a
    /// turn's host calls only ever run on the dedicated `spawn_blocking`
    /// thread driving the plugin's `provider.send` call (the per-plugin
    /// mutex serialises all other dispatches to that plugin for the whole
    /// turn), never on an async worker thread.
    pub(crate) rt: tokio::runtime::Handle,
    pub(crate) snapshot: SessionSnapshot,
    pub(crate) injected: std::sync::Mutex<std::collections::VecDeque<serde_json::Value>>,
    pub(crate) stdin_q: std::sync::Mutex<std::collections::VecDeque<String>>,
    /// Plugin manager for MCP tool dispatch during this turn. `None` in
    /// unit tests that only exercise spawn/read_line.
    pub(crate) plugins: Option<Arc<PluginManager>>,
}

/// `System` event subtype a plugin emits once its turn has settled but it
/// keeps the child alive for background work (Claude's in-process
/// background subagents). See [`TurnState::lingering`].
pub const BACKGROUND_LINGER_SUBTYPE: &str = "background-linger";

/// Where [`TurnState::linger_signal`] sends its drain-only completion.
pub(crate) struct LingerSignal {
    pub(crate) tx: tokio::sync::mpsc::Sender<ProcessCompletion>,
    pub(crate) run_id: u64,
}

/// What [`PluginProviderRuntime::end_turn_full`] hands back: the terminal
/// event the plugin emitted (if any) plus injected messages it never took —
/// e.g. one delivered in the instant between the plugin's last
/// `take_message` poll and its return, which would otherwise vanish.
/// `untaken` stays empty for a stopped turn: cancel/terminate clear the
/// queue on purpose and must not have a message revived behind them.
pub(crate) struct EndedTurn {
    pub(crate) terminal: Option<Terminal>,
    pub(crate) untaken: Vec<serde_json::Value>,
}

/// Host-side state shared between every [`PluginProviderAdapter`] and the
/// provider host functions in `src/plugin/host.rs`: which session has a turn
/// in flight, owned by which plugin, plus the stop flag, the trusted
/// session snapshot, and any CLI child the plugin spawned for that turn.
/// One instance per [`PluginManager`].
#[derive(Default)]
pub struct PluginProviderRuntime {
    turns: std::sync::Mutex<HashMap<String, Arc<TurnState>>>,
    /// CLI children keyed by session_id. At most one per in-flight turn;
    /// dropped (and killed) when the turn ends.
    children: std::sync::Mutex<HashMap<String, ProviderChild>>,
    /// session_id -> (MCP bearer token, config path) the in-flight turn's
    /// agent process started with; revoked when the turn ends.
    mcp_tokens: std::sync::Mutex<HashMap<String, (String, std::path::PathBuf)>>,
    /// session_id -> generated-image import state for an in-flight Codex /
    /// Grok turn (see [`generated_images`]).
    gen_images: std::sync::Mutex<HashMap<String, generated_images::Watch>>,
    /// session_id -> the assistant's top-level text since the last tool
    /// call of the turn in flight, capped. Read once, when the turn
    /// completes, to tell a usage-limit notice from a real answer (see
    /// [`PluginProviderRuntime::stamp_limit_stop`]).
    reply_tails: std::sync::Mutex<HashMap<String, String>>,
}

/// One host-owned CLI child a plugin spawned for an in-flight turn.
struct ProviderChild {
    child: Child,
    stdin: Option<ChildStdin>,
    /// Lines from the child's stdout. The stdout reader lives on a helper
    /// thread so `read_line_json` can wait with a timeout without holding
    /// the children lock (stdin writes must not block).
    lines_rx: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<StdOutMsg>>>,
    stderr: Arc<std::sync::Mutex<Vec<u8>>>,
    stderr_thread: Option<std::thread::JoinHandle<()>>,
}

enum StdOutMsg {
    Line(String),
    Eof,
}

fn error_json(msg: impl std::fmt::Display) -> String {
    serde_json::json!({ "error": msg.to_string() }).to_string()
}
/// `{exit_code, signal, stderr}` for a reaped CLI child. A child that died
/// to a signal (SIGKILL from the OOM killer, service shutdown) has no exit
/// code and usually no stderr; the signal lets the plugin name the real
/// cause instead of "exited without a result".
fn reaped_child_json(
    status: &std::io::Result<std::process::ExitStatus>,
    stderr: &std::sync::Mutex<Vec<u8>>,
) -> serde_json::Value {
    let exit_code = status.as_ref().ok().and_then(|s| s.code());
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        status.as_ref().ok().and_then(|s| s.signal())
    };
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    let stderr = stderr
        .lock()
        .ok()
        .map(|b| String::from_utf8_lossy(b.as_slice()).into_owned())
        .unwrap_or_default();
    serde_json::json!({
        "exit_code": exit_code,
        "stderr": stderr,
        "signal": signal,
    })
}

#[derive(Deserialize)]
struct SessionIdRequest {
    session_id: String,
}

impl PluginProviderRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    fn turn(&self, session_id: &str) -> Option<Arc<TurnState>> {
        self.turns
            .lock()
            .ok()
            .and_then(|m| m.get(session_id).cloned())
    }

    /// The active turn for `session_id`, only if `plugin_id` owns it.
    fn owned_turn(&self, plugin_id: &str, session_id: &str) -> Result<Arc<TurnState>, String> {
        match self.turn(session_id) {
            Some(t) if t.plugin_id == plugin_id => Ok(t),
            Some(_) => Err(format!(
                "session '{session_id}' is running a turn owned by another plugin"
            )),
            None => Err(format!(
                "no provider turn in flight for session '{session_id}'"
            )),
        }
    }

    pub(crate) fn begin_turn(&self, session_id: &str, turn: TurnState) -> Result<(), String> {
        let mut turns = self
            .turns
            .lock()
            .map_err(|_| "provider turn map poisoned".to_string())?;
        if turns.contains_key(session_id) {
            return Err(format!(
                "a provider turn is already in flight for session '{session_id}'"
            ));
        }
        if generated_images::supports(&turn.plugin_id)
            && let Ok(mut m) = self.gen_images.lock()
        {
            m.insert(session_id.to_string(), generated_images::Watch::new());
        }
        self.bind_mcp_token(session_id, &turn);
        turns.insert(session_id.to_string(), Arc::new(turn));
        Ok(())
    }

    /// The turn's agent process starts with the token in its MCP config:
    /// make it the session's only live token, remembered until turn end.
    fn bind_mcp_token(&self, session_id: &str, turn: &TurnState) {
        let Some(path) = turn.snapshot.mcp_config_path.as_deref() else {
            return;
        };
        let Some(token) = crate::service::mcp_server::read_mcp_config_token(Path::new(path)) else {
            return;
        };
        if let Some(live) = turn.plugins.as_ref().and_then(|p| p.live_host()) {
            live.mcp_token_bind(session_id, &token);
        }
        if let Ok(mut m) = self.mcp_tokens.lock() {
            m.insert(session_id.to_string(), (token, path.into()));
        }
    }

    /// The turn's process is gone: revoke its token, and delete the config
    /// file unless a newer dispatch already rewrote it for the next turn.
    fn release_mcp_token(&self, session_id: &str, turn: &TurnState) {
        let Some((token, path)) = self
            .mcp_tokens
            .lock()
            .ok()
            .and_then(|mut m| m.remove(session_id))
        else {
            return;
        };
        if let Some(live) = turn.plugins.as_ref().and_then(|p| p.live_host()) {
            live.mcp_token_release(session_id);
        }
        crate::service::mcp_server::delete_mcp_config_if_token(&path, &token);
    }

    /// Remove the turn and report the terminal event it emitted (if any).
    pub(crate) fn end_turn(&self, session_id: &str) -> Option<Terminal> {
        self.end_turn_full(session_id).terminal
    }

    /// [`Self::end_turn`], also handing back injected messages the plugin
    /// never took so the caller can re-queue them.
    pub(crate) fn end_turn_full(&self, session_id: &str) -> EndedTurn {
        self.kill_child(session_id);
        if let Ok(mut m) = self.gen_images.lock() {
            m.remove(session_id);
        }
        let turn = self
            .turns
            .lock()
            .ok()
            .and_then(|mut m| m.remove(session_id));
        let Some(turn) = turn else {
            return EndedTurn {
                terminal: None,
                untaken: Vec::new(),
            };
        };
        self.release_mcp_token(session_id, &turn);
        let untaken: Vec<serde_json::Value> = turn
            .injected
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        let stopped = turn.stop.load(Ordering::SeqCst);
        if stopped && !untaken.is_empty() {
            tracing::warn!(
                session_id,
                dropped = untaken.len(),
                "Stopped turn ended with untaken injected messages; dropping them"
            );
        }
        EndedTurn {
            terminal: turn.terminal.lock().ok().and_then(|t| t.clone()),
            untaken: if stopped { Vec::new() } else { untaken },
        }
    }

    pub fn is_active(&self, session_id: &str) -> bool {
        self.turn(session_id).is_some()
    }

    /// Whether `plugin_id` owns the in-flight turn for `session_id`. The
    /// runtime is shared by every provider adapter, so an adapter's
    /// `is_running` must use this rather than [`is_active`](Self::is_active):
    /// otherwise every provider claims every run, and
    /// `SessionManager::running_provider` returns whichever one the
    /// registry's HashMap yields first — e.g. Claude (mid-stream) for a
    /// mock/per-turn run, so a force-send skips the cancel and the
    /// dispatch fails against the still-live turn.
    pub fn is_active_for(&self, plugin_id: &str, session_id: &str) -> bool {
        self.turn(session_id)
            .is_some_and(|t| t.plugin_id == plugin_id)
    }

    /// Whether the turn for `session_id` has settled and is only keeping
    /// its child alive for background work. See [`TurnState::lingering`].
    /// A stopped or retired turn never takes another message, so it does
    /// not count — sends go to the durable queue and drain at its end.
    pub fn is_lingering(&self, session_id: &str) -> bool {
        self.turn(session_id).is_some_and(|t| {
            t.lingering.load(Ordering::SeqCst)
                && !t.stop.load(Ordering::SeqCst)
                && !t.retire.load(Ordering::SeqCst)
        })
    }

    /// Cooperative interrupt: flag the turn so the plugin's next
    /// `peckboard_provider_should_stop` poll returns true. Also kills any
    /// CLI child so a blocking `peckboard_provider_read_line` unblocks.
    pub fn request_stop(&self, session_id: &str) {
        if let Some(turn) = self.turn(session_id) {
            turn.stop.store(true, Ordering::SeqCst);
        }
        self.kill_child(session_id);
    }

    /// SessionManager broadcasts interrupts. Only the owner may signal the
    /// child, using the protocol of the provider version that started it.
    pub(crate) fn interrupt_owned(self: &Arc<Self>, plugin_id: &str, session_id: &str) -> bool {
        let Ok(mut children) = self.children.lock() else {
            return false;
        };
        let Ok(turn) = self.owned_turn(plugin_id, session_id) else {
            return false;
        };
        if let Some(frame) = &turn.interrupt_frame
            && let Some(stdin) = children.get_mut(session_id).and_then(|c| c.stdin.as_mut())
            && stdin
                .write_all(frame.as_bytes())
                .and_then(|_| stdin.flush())
                .is_ok()
        {
            drop(children);
            self.stop_turn_after(session_id, &turn, Duration::from_secs(10));
        } else {
            turn.stop.store(true, Ordering::SeqCst);
            let child = children.remove(session_id);
            drop(children);
            if let Some(child) = child {
                Self::reap_killed_child(child);
            }
        }
        true
    }

    /// Retire the turn currently running for `session_id`: it finishes
    /// naturally, but [`Self::take_message_json`] stops handing it injected
    /// follow-ups, so the send returns at the current turn's `result` and
    /// the provider delivers its completion then. Deliberately NO wall-clock
    /// bound — a handover/compaction doc turn legitimately runs for minutes,
    /// and the `AgentProvider::shutdown_after_turn` contract forbids
    /// truncating it (no `Crashed { reason: "interrupted" }` on the way
    /// out). A 30 s bound here is what killed every large compaction at
    /// 29–30 s.
    pub fn retire_turn(&self, session_id: &str) {
        if let Some(turn) = self.turn(session_id) {
            turn.retire.store(true, Ordering::SeqCst);
        }
    }

    /// [`Self::retire_turn`] for a worker whose card already moved on
    /// (`finish_card` / `complete_step` / `wont_do_card`): the turn still
    /// settles naturally, but the run then ends instead of lingering for
    /// background tasks (see [`TurnState::end_linger`]). A run already
    /// lingering is stopped now — its turn has settled, so this is a clean
    /// exit, not an interrupt.
    pub fn retire_turn_ending_linger(&self, session_id: &str) {
        let Some(turn) = self.turn(session_id) else {
            return;
        };
        turn.retire.store(true, Ordering::SeqCst);
        turn.end_linger.store(true, Ordering::SeqCst);
        if turn.lingering.load(Ordering::SeqCst) {
            self.request_stop(session_id);
        }
    }

    /// Hard-stop the turn currently running for `session_id` after `grace`,
    /// unless it already ended. Guarded by turn identity so a NEW turn that
    /// starts inside the grace window is never killed by a stale timer.
    fn stop_turn_after(self: &Arc<Self>, session_id: &str, turn: &Arc<TurnState>, grace: Duration) {
        let guard = Arc::downgrade(turn);
        let runtime = Arc::clone(self);
        let sid = session_id.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(grace);
            let Ok(mut children) = runtime.children.lock() else {
                return;
            };
            let Some(current) = runtime.turn(&sid) else {
                return;
            };
            if guard.upgrade().is_some_and(|g| Arc::ptr_eq(&g, &current)) {
                current.stop.store(true, Ordering::SeqCst);
                let child = children.remove(&sid);
                drop(children);
                if let Some(child) = child {
                    Self::reap_killed_child(child);
                }
            }
        });
    }

    /// Flag every in-flight turn owned by `plugin_id` — used when the plugin
    /// is unloaded/denied so orphaned turns wind down at their next poll.
    pub fn request_stop_for_plugin(&self, plugin_id: &str) {
        let mut ids = Vec::new();
        if let Ok(turns) = self.turns.lock() {
            for (session_id, turn) in turns.iter() {
                if turn.plugin_id == plugin_id {
                    turn.stop.store(true, Ordering::SeqCst);
                    ids.push(session_id.clone());
                }
            }
        }
        for id in ids {
            self.kill_child(&id);
        }
    }

    /// Kill and drop the CLI child for `session_id`, if any. Idempotent.
    /// Returns the reaped child's `{exit_code, signal, stderr}` (see
    /// [`reaped_child_json`]), `None` when no child was running.
    fn kill_child(&self, session_id: &str) -> Option<serde_json::Value> {
        let Ok(mut children) = self.children.lock() else {
            return None;
        };
        let child = children.remove(session_id)?;
        drop(children);
        Some(Self::reap_killed_child(child))
    }

    fn reap_killed_child(mut child: ProviderChild) -> serde_json::Value {
        let _ = child.child.kill();
        let status = child.child.wait();
        if let Some(handle) = child.stderr_thread.take() {
            let _ = handle.join();
        }
        reaped_child_json(&status, &child.stderr)
    }

    /// Write `text` to the CLI child's stdin for `session_id`. Used by both
    /// the host-fn (`peckboard_provider_write_stdin`) and the adapter's
    /// `write_stdin` (control-response / question answers).
    pub fn write_child_stdin(&self, session_id: &str, text: &str) -> bool {
        {
            let Ok(mut children) = self.children.lock() else {
                return false;
            };
            if let Some(child) = children.get_mut(session_id) {
                if let Some(stdin) = child.stdin.as_mut() {
                    return stdin.write_all(text.as_bytes()).is_ok() && stdin.flush().is_ok();
                }
            }
        }
        let Some(turn) = self.turn(session_id) else {
            return false;
        };
        let Ok(mut q) = turn.stdin_q.lock() else {
            return false;
        };
        q.push_back(text.to_string());
        true
    }
    /// Hand `message` to the turn `plugin_id` is running for `session_id`.
    /// `false` when there is no such turn (it ended between the caller's
    /// check and this call), in which case the caller must fall back to
    /// dispatching a fresh turn rather than dropping the message.
    pub fn queue_injection(
        &self,
        plugin_id: &str,
        session_id: &str,
        message: serde_json::Value,
    ) -> bool {
        let Ok(turn) = self.owned_turn(plugin_id, session_id) else {
            return false;
        };
        let Ok(mut queue) = turn.injected.lock() else {
            return false;
        };
        queue.push_back(message);
        true
    }

    // ── Host-function backends (JSON-string in/out, never panic) ──────

    /// `peckboard_provider_spawn {session_id, command, args?, env?, cwd?}`.
    /// Starts a host-owned CLI child for the in-flight turn. `cwd` must equal
    /// the trusted session folder (or be omitted, in which case that folder
    /// is used). One child per turn; a second spawn is refused until the
    /// current child exits.
    pub fn spawn_json(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct SpawnRequest {
            session_id: String,
            command: String,
            #[serde(default)]
            args: Vec<String>,
            #[serde(default)]
            env: HashMap<String, String>,
            /// Keys stripped from the inherited environment before `env` is
            /// applied. Account-scoped CLI spawns use this to drop a host
            /// `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` that would otherwise
            /// outrank the injected account credential.
            #[serde(default)]
            env_remove: Vec<String>,
            #[serde(default)]
            cwd: Option<String>,
            /// Give the child an empty, already-closed stdin instead of a
            /// pipe. A one-shot CLI that reads piped stdin to EOF before
            /// starting (`codex exec` appends it to the prompt) otherwise
            /// blocks forever on the pipe the host holds open.
            #[serde(default)]
            close_stdin: bool,
        }
        let req: SpawnRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid spawn request: {e}")),
        };
        if req.command.is_empty() || req.command.contains('\0') || req.command.contains('\n') {
            return error_json("command must be a non-empty path or bare name");
        }
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        if turn.stop.load(Ordering::SeqCst) {
            return error_json("turn is stopping");
        }
        let folder = turn.snapshot.folder_path.clone();
        let cwd = req.cwd.as_deref().unwrap_or(folder.as_str());
        if Path::new(cwd) != Path::new(&folder) {
            return error_json("cwd must equal the session folder");
        }
        {
            let children = match self.children.lock() {
                Ok(c) => c,
                Err(_) => return error_json("provider child map poisoned"),
            };
            if children.contains_key(&req.session_id) {
                return error_json("a CLI child is already running for this turn");
            }
        }
        let command = crate::provider::turn::resolve_cli_path(
            &req.command,
            crate::provider::turn::COMMON_CLI_FALLBACK_DIRS,
        );
        // Agent sandbox: the session folder and the account dir are
        // writable, this session's own MCP config is readable, the rest of
        // the data dir is off limits. Every tool the CLI runs inherits it.
        let mut scope = crate::sandbox::SpawnScope::folder(cwd).account_env(&req.env);
        if let Some(p) = turn.snapshot.mcp_config_path.as_deref() {
            scope = scope.mcp_config(p);
        }
        let mut cmd = crate::sandbox::SandboxedCommand::new(&command, &scope);
        cmd.args(&req.args)
            .current_dir(cwd)
            .stdin(if req.close_stdin {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for k in &req.env_remove {
            if !k.is_empty() && !k.contains('\0') {
                cmd.env_remove(k);
            }
        }
        for (k, v) in &req.env {
            cmd.env(k, v);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return error_json(format!("failed to spawn '{}': {e}", req.command)),
        };
        let stdin = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (lines_tx, lines_rx) = std::sync::mpsc::channel();
        if let Some(pipe) = stdout_pipe {
            std::thread::spawn(move || {
                let mut reader = BufReader::new(pipe);
                let mut buf = String::new();
                loop {
                    buf.clear();
                    match reader.read_line(&mut buf) {
                        Ok(0) | Err(_) => {
                            let _ = lines_tx.send(StdOutMsg::Eof);
                            break;
                        }
                        Ok(_) => {
                            if buf.ends_with('\n') {
                                buf.pop();
                                if buf.ends_with('\r') {
                                    buf.pop();
                                }
                            }
                            if lines_tx.send(StdOutMsg::Line(buf.clone())).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        } else {
            let _ = lines_tx.send(StdOutMsg::Eof);
        }
        let stderr_buf = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stderr_thread = stderr_pipe.map(|pipe| {
            let buf = stderr_buf.clone();
            std::thread::spawn(move || {
                let mut r = pipe;
                let mut chunk = [0u8; 8192];
                loop {
                    match r.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut b) = buf.lock() {
                                b.extend_from_slice(&chunk[..n]);
                                if b.len() > 16 * 1024 {
                                    // Keep the TAIL — a dying CLI's fatal
                                    // lines are the last ones written.
                                    let excess = b.len() - 16 * 1024;
                                    b.drain(..excess);
                                }
                            }
                        }
                    }
                }
            })
        });
        match self.children.lock() {
            Ok(mut children) => {
                children.insert(
                    req.session_id,
                    ProviderChild {
                        child,
                        stdin,
                        lines_rx: Arc::new(std::sync::Mutex::new(lines_rx)),
                        stderr: stderr_buf,
                        stderr_thread,
                    },
                );
            }
            Err(_) => {
                let _ = child.kill();
                return error_json("provider child map poisoned");
            }
        }
        serde_json::json!({ "ok": true }).to_string()
    }
    /// `peckboard_provider_read_line {session_id, timeout_ms?}` — one stdout
    /// line (without trailing newline), `{eof, exit_code, stderr}` on end, or
    /// `{timeout: true}` if `timeout_ms` elapsed with no line.
    pub fn read_line_json(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct ReadRequest {
            session_id: String,
            #[serde(default)]
            timeout_ms: Option<u64>,
        }
        let req: ReadRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid read_line request: {e}")),
        };
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        let timeout = req.timeout_ms.map(Duration::from_millis);
        let deadline = timeout.map(|d| Instant::now() + d);

        let lines_rx = {
            let children = match self.children.lock() {
                Ok(c) => c,
                Err(_) => return error_json("provider child map poisoned"),
            };
            match children.get(&req.session_id) {
                Some(child) => child.lines_rx.clone(),
                None => {
                    if turn.stop.load(Ordering::SeqCst) {
                        // Stop raced this read: the child was already
                        // reaped by `request_stop`. Report EOF so the
                        // plugin runs its normal wind-down path instead
                        // of erroring the whole turn.
                        return serde_json::json!({
                            "eof": true,
                            "exit_code": serde_json::Value::Null,
                            "stderr": "",
                        })
                        .to_string();
                    }
                    return error_json("no CLI child running for this turn");
                }
            }
        };

        loop {
            if turn.stop.load(Ordering::SeqCst) {
                return serde_json::json!({ "stopped": true }).to_string();
            }
            let wait = match deadline {
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return serde_json::json!({ "timeout": true }).to_string();
                    }
                    d.saturating_duration_since(now)
                        .min(Duration::from_millis(50))
                }
                None => Duration::from_millis(50),
            };
            let msg = {
                let rx = match lines_rx.lock() {
                    Ok(r) => r,
                    Err(_) => return error_json("stdout channel poisoned"),
                };
                rx.recv_timeout(wait)
            };
            match msg {
                Ok(StdOutMsg::Line(line)) => {
                    return serde_json::json!({ "line": line }).to_string();
                }
                Ok(StdOutMsg::Eof) => {
                    let mut children = match self.children.lock() {
                        Ok(c) => c,
                        Err(_) => return error_json("provider child map poisoned"),
                    };
                    let Some(mut child) = children.remove(&req.session_id) else {
                        return serde_json::json!({
                            "eof": true,
                            "exit_code": serde_json::Value::Null,
                            "stderr": "",
                        })
                        .to_string();
                    };
                    drop(children);
                    let status = child.child.wait();
                    if let Some(handle) = child.stderr_thread.take() {
                        let _ = handle.join();
                    }
                    let mut out = reaped_child_json(&status, &child.stderr);
                    out["eof"] = serde_json::json!(true);
                    return out.to_string();
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return serde_json::json!({
                        "eof": true,
                        "exit_code": serde_json::Value::Null,
                        "stderr": "",
                    })
                    .to_string();
                }
            }
        }
    }

    /// `peckboard_provider_write_stdin {session_id, text}`.
    pub fn write_stdin_json(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct WriteRequest {
            session_id: String,
            text: String,
        }
        let req: WriteRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid write_stdin request: {e}")),
        };
        if let Err(e) = self.owned_turn(plugin_id, &req.session_id) {
            return error_json(e);
        }
        if self.write_child_stdin(&req.session_id, &req.text) {
            serde_json::json!({ "ok": true }).to_string()
        } else {
            error_json("no CLI child stdin for this turn")
        }
    }

    /// `peckboard_provider_read_stdin {session_id, timeout_ms?}` — pop text
    /// `write_stdin` queued when there is no CLI child (mock ask/block).
    pub fn take_stdin_json(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct ReadStdinRequest {
            session_id: String,
            #[serde(default)]
            timeout_ms: Option<u64>,
        }
        let req: ReadStdinRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid read_stdin request: {e}")),
        };
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        let deadline = req
            .timeout_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        loop {
            if turn.stop.load(Ordering::SeqCst) {
                return serde_json::json!({ "stopped": true }).to_string();
            }
            {
                let Ok(mut q) = turn.stdin_q.lock() else {
                    return error_json("turn state poisoned");
                };
                if let Some(text) = q.pop_front() {
                    return serde_json::json!({ "text": text }).to_string();
                }
            }
            if let Some(d) = deadline {
                if Instant::now() >= d {
                    return serde_json::json!({ "timeout": true }).to_string();
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    /// `peckboard_provider_kill {session_id}` — `{ok, exit_code?, signal?,
    /// stderr?}`: the reaped child's status and stderr tail ride back so a
    /// plugin that kills a stalled CLI can still say why it stalled.
    pub fn kill_json(&self, plugin_id: &str, input: &str) -> String {
        let req: SessionIdRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid kill request: {e}")),
        };
        if let Err(e) = self.owned_turn(plugin_id, &req.session_id) {
            return error_json(e);
        }
        let mut out = self
            .kill_child(&req.session_id)
            .unwrap_or_else(|| serde_json::json!({}));
        out["ok"] = serde_json::json!(true);
        out.to_string()
    }

    /// Turn a usage-limit notice into a failed turn.
    ///
    /// A CLI whose account is out of quota does not fail: it answers with
    /// one line ("You've hit your weekly limit · resets 8am (UTC)") and
    /// reports a clean result. Left alone that is a completed turn, so a
    /// worker's card was counted as "finished without progress", backed off
    /// and blocked, and nothing ever waited for the reset. When the reply
    /// that closes a turn is such a notice, the `Completed` event gets
    /// `error` + `errorKind: rate_limit` here, before it is persisted and
    /// before the turn's terminal state is derived from it — the same shape
    /// as any other errored result, which every consumer (crash counter,
    /// account hold, recovery) already understands.
    fn stamp_limit_stop(&self, session_id: &str, event: &mut ProviderEvent) {
        /// A notice is one short line; stop collecting long before a real
        /// answer could be mistaken for one.
        const TAIL_CAP: usize = 400;
        let Ok(mut tails) = self.reply_tails.lock() else {
            return;
        };
        match event {
            ProviderEvent::Text {
                text,
                parent_tool_use_id: None,
            } => {
                let tail = tails.entry(session_id.to_string()).or_default();
                // The notice is its own message: when a chunk opens with
                // one, whatever the model said before it is not part of it.
                if crate::provider::rate_limits::is_limit_stop(text) {
                    tail.clear();
                }
                if tail.len() <= TAIL_CAP {
                    tail.push_str(text);
                }
            }
            ProviderEvent::ToolStart { .. }
            | ProviderEvent::ToolEnd { .. }
            | ProviderEvent::Crashed { .. } => {
                tails.remove(session_id);
            }
            ProviderEvent::Completed { result_meta, .. } => {
                let tail = tails.remove(session_id).unwrap_or_default();
                let errored = result_meta
                    .get("error")
                    .and_then(|e| e.as_str())
                    .is_some_and(|e| !e.trim().is_empty());
                if errored || !crate::provider::rate_limits::is_limit_stop(&tail) {
                    return;
                }
                if !result_meta.is_object() {
                    *result_meta = serde_json::json!({});
                }
                if let Some(meta) = result_meta.as_object_mut() {
                    meta.insert("error".into(), serde_json::json!(tail.trim()));
                    meta.insert(
                        "errorKind".into(),
                        serde_json::json!(CrashKind::RateLimit.as_str()),
                    );
                }
            }
            _ => {}
        }
    }
    /// `peckboard_emit_provider_event {session_id, event}` — validate the
    /// caller owns the session's active turn, then feed the event through the
    /// shared `emit_event` path (DB + usage + WS). Records Completed/Crashed
    /// as the turn's terminal (the latest one wins).
    ///
    /// Emits after a terminal are accepted: a settled turn can keep its
    /// child alive (Claude lingers for in-process background subagents and
    /// delivers injected follow-ups as further turns on the same child), and
    /// that later output must land. Refusing it here made the plugin's emit
    /// fail, its send return an error, and `end_turn` kill the child — and
    /// every background subagent in it — at the first post-result frame.
    pub fn emit_from_plugin(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct EmitRequest {
            session_id: String,
            event: serde_json::Value,
        }
        let req: EmitRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid emit request: {e}")),
        };
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        let mut event: ProviderEvent = match serde_json::from_value(req.event) {
            Ok(ev) => ev,
            Err(e) => return error_json(format!("invalid provider event: {e}")),
        };
        self.stamp_limit_stop(&req.session_id, &mut event);
        {
            let Ok(mut terminal) = turn.terminal.lock() else {
                return error_json("turn state poisoned");
            };
            match &event {
                ProviderEvent::Completed { result_meta, .. } => {
                    *terminal = Some(terminal_from_completed(result_meta));
                }
                ProviderEvent::Crashed {
                    reason, error_kind, ..
                } => {
                    *terminal = Some(Terminal::Crashed {
                        reason: reason.clone(),
                        kind: if matches!(error_kind, CrashKind::Unknown) {
                            CrashKind::classify(reason)
                        } else {
                            *error_kind
                        },
                    })
                }
                _ => {}
            }
        }
        let assistant_text = match &event {
            // A native subagent's text is not the assistant's own answer.
            ProviderEvent::Text {
                text,
                parent_tool_use_id: None,
            } => Some(text.clone()),
            _ => None,
        };
        let starts_linger = matches!(
            &event,
            ProviderEvent::System { subtype, .. } if subtype == BACKGROUND_LINGER_SUBTYPE
        );
        let import_images = generated_images::supports(plugin_id);
        let tool_ended = matches!(&event, ProviderEvent::ToolEnd { .. });
        if import_images {
            if let ProviderEvent::Started {
                conversation_id: Some(c),
                ..
            }
            | ProviderEvent::Completed {
                conversation_id: Some(c),
                ..
            } = &event
            {
                self.note_conversation_id(&req.session_id, c);
            }
            // Before the terminal event, so the images land ahead of
            // `agent-end` and are on disk when the turn reports done.
            if matches!(
                &event,
                ProviderEvent::Completed { .. } | ProviderEvent::Crashed { .. }
            ) {
                self.import_generated_images(plugin_id, &req.session_id, &turn);
            }
        }
        turn.rt.block_on(emit_event(
            &turn.db,
            &turn.broadcaster,
            &req.session_id,
            event,
        ));
        if import_images && tool_ended {
            self.import_generated_images(plugin_id, &req.session_id, &turn);
        }
        if starts_linger && turn.end_linger.load(Ordering::SeqCst) {
            // A finished worker: end the run rather than keep its child up
            // for background work (see `TurnState::end_linger`).
            self.request_stop(&req.session_id);
        } else if starts_linger {
            turn.lingering.store(true, Ordering::SeqCst);
            // Drain-only: the run is still alive and owns its child; the
            // listener just delivers anything queued during the settled
            // turn, which dispatch now injects into the lingering child.
            if let Some(signal) = &turn.linger_signal {
                let _ = signal.tx.try_send(ProcessCompletion {
                    session_id: req.session_id.clone(),
                    completed: true,
                    error: None,
                    run_id: signal.run_id,
                    error_kind: None,
                    turn_end_only: true,
                });
            }
        }
        // Feed plain assistant text to any `todo`-hook plugin — the same
        // seam the CLI stdout path runs (`provider/turn.rs`), so lifecycle
        // tracking works for plugin-emitted providers too.
        if let (Some(text), Some(plugins)) = (assistant_text, turn.plugins.clone()) {
            turn.rt
                .block_on(crate::plugin::todo_hook::emit_plugin_todos(
                    &plugins,
                    &turn.db,
                    &turn.broadcaster,
                    &req.session_id,
                    crate::plugin::todo_hook::assistant_text_payload(plugin_id, &text),
                ));
        }
        serde_json::json!({ "ok": true }).to_string()
    }

    /// `peckboard_provider_should_stop {session_id}` — the cooperative
    /// interrupt flag. Sessions without an owned active turn read as
    /// `stop: true` so an orphaned or confused plugin winds down.
    pub fn should_stop_json(&self, plugin_id: &str, input: &str) -> String {
        let req: SessionIdRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid request: {e}")),
        };
        let stop = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(turn) => turn.stop.load(Ordering::SeqCst),
            Err(_) => true,
        };
        serde_json::json!({ "stop": stop }).to_string()
    }

    /// `peckboard_provider_get_session {session_id}` — the trusted session
    /// snapshot captured at dispatch time.
    /// `peckboard_provider_take_message {session_id}` — pop the oldest user
    /// message core handed to this turn mid-flight, or `{"message": null}`
    /// when there is none. Poll it where the turn can act on more input (a
    /// plugin that never polls must not declare
    /// [`ProviderRegistration::supports_mid_stream_injection`], since core
    /// then skips the durable queue for it).
    pub fn take_message_json(&self, plugin_id: &str, input: &str) -> String {
        let req: SessionIdRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid request: {e}")),
        };
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        if turn.retire.load(Ordering::SeqCst) {
            // Retired: the current turn must settle and the send return —
            // never start another injected turn on this child.
            return serde_json::json!({ "message": serde_json::Value::Null }).to_string();
        }
        let Ok(mut queue) = turn.injected.lock() else {
            return error_json("turn state poisoned");
        };
        match queue.pop_front() {
            Some(message) => {
                // The child starts a fresh turn on this message: it is no
                // longer idle, so later sends go back to the normal rules
                // until the plugin reports lingering again.
                turn.lingering.store(false, Ordering::SeqCst);
                serde_json::json!({ "message": message }).to_string()
            }
            None => serde_json::json!({ "message": serde_json::Value::Null }).to_string(),
        }
    }

    pub fn get_session_json(&self, plugin_id: &str, input: &str) -> String {
        let req: SessionIdRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid request: {e}")),
        };
        match self.owned_turn(plugin_id, &req.session_id) {
            Ok(turn) => serde_json::json!({
                "session_id": req.session_id,
                "folder_path": turn.snapshot.folder_path,
                "folder_id": turn.snapshot.folder_id,
                "card_id": turn.snapshot.card_id,
                "project_id": turn.snapshot.project_id,
                "is_worker": turn.snapshot.is_worker,
            })
            .to_string(),
            Err(e) => error_json(e),
        }
    }

    /// `peckboard_provider_get_mcp_config {session_id}` — path of the
    /// per-session MCP config core already writes (`worker-mcp/<sid>.json`),
    /// as resolved on the dispatch's `SpawnConfig`. `null` when the session
    /// was dispatched without one.
    pub fn get_mcp_config_json(&self, plugin_id: &str, input: &str) -> String {
        let req: SessionIdRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid request: {e}")),
        };
        match self.owned_turn(plugin_id, &req.session_id) {
            Ok(turn) => {
                let path = turn.snapshot.mcp_config_path.clone();
                let contents = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
                let hidden: &[&str] = if turn.snapshot.is_worker {
                    crate::service::mcp_server::worker_hidden_tool_names()
                } else {
                    crate::service::mcp_server::chat_hidden_tool_names()
                };
                let registry = crate::service::mcp_server::McpToolRegistry::new();
                let mut tool_defs: Vec<serde_json::Value> = registry
                    .tool_definitions()
                    .iter()
                    .filter(|t| !hidden.contains(&t.name.as_str()))
                    .map(|t| {
                        serde_json::json!({
                            "name": t.name,
                            "description": t.description,
                            "input_schema": t.input_schema,
                        })
                    })
                    .collect();
                if let Some(plugins) = &turn.plugins {
                    for t in turn.rt.block_on(plugins.mcp_tools()) {
                        if turn.snapshot.is_worker && !t.worker_allowed {
                            continue;
                        }
                        if tool_defs.iter().any(|d| {
                            d.get("name").and_then(|n| n.as_str()) == Some(t.name.as_str())
                        }) {
                            continue;
                        }
                        tool_defs.push(serde_json::json!({
                            "name": t.name,
                            "description": t.description,
                            "input_schema": t.input_schema,
                        }));
                    }
                }
                serde_json::json!({
                    "path": path,
                    "contents": contents,
                    "core_tools": crate::service::mcp_server::tool_names(),
                    "pre_hatcher_tools": crate::service::mcp_server::pre_hatcher_allowed_tool_names(),
                    "tool_defs": tool_defs,
                })
                .to_string()
            }
            Err(e) => error_json(e),
        }
    }

    /// `peckboard_provider_account_env {session_id, model?}` — env the CLI
    /// child must inherit to authenticate as the session's stored account.
    /// Empty `env` when the model has no `@account` suffix (Default/host
    /// credentials). Missing account id is a hard error.
    pub fn account_env_json(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct AccountEnvRequest {
            session_id: String,
            #[serde(default)]
            model: Option<String>,
        }
        let req: AccountEnvRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid account_env request: {e}")),
        };
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        match turn.rt.block_on(account_env_for(
            &turn.db,
            plugin_id,
            &req.session_id,
            req.model.as_deref(),
        )) {
            Ok(v) => {
                self.note_account_home(plugin_id, &req.session_id, &v);
                v.to_string()
            }
            Err(e) => error_json(e),
        }
    }

    /// Remember the CLI home the turn's account points at, where its
    /// generated images land.
    fn note_account_home(&self, plugin_id: &str, session_id: &str, account: &serde_json::Value) {
        let Some(key) = generated_images::home_env_key(plugin_id) else {
            return;
        };
        let home = account
            .get("env")
            .and_then(|e| e.get(key))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        if let (Some(home), Ok(mut m)) = (home, self.gen_images.lock())
            && let Some(w) = m.get_mut(session_id)
        {
            w.home = Some(home.into());
        }
    }

    fn note_conversation_id(&self, session_id: &str, conversation_id: &str) {
        if let Ok(mut m) = self.gen_images.lock()
            && let Some(w) = m.get_mut(session_id)
        {
            w.conversation_id = Some(conversation_id.to_string());
        }
    }

    /// Copy images the turn's CLI generated into the session folder (its
    /// home is out of every sandbox's reach) and show each in the chat as a
    /// downloadable `file-shared` card (snapshotted into the shared-files
    /// store, `origin: "generated"`).
    fn import_generated_images(&self, plugin_id: &str, session_id: &str, turn: &TurnState) {
        let folder = Path::new(&turn.snapshot.folder_path);
        let imported = match self.gen_images.lock() {
            Ok(mut m) => match m.get_mut(session_id) {
                Some(w) => generated_images::import(plugin_id, w, folder),
                None => return,
            },
            Err(_) => return,
        };
        let Some(data_dir) = turn.db.data_dir().map(Path::to_path_buf) else {
            return;
        };
        for img in imported {
            let src = folder.join(&img.rel_path);
            if let Err(e) = turn.rt.block_on(crate::service::shared_files::share(
                &turn.db,
                &turn.broadcaster,
                &data_dir,
                session_id,
                &src,
                &img.rel_path,
                crate::service::shared_files::Origin::Generated,
                None,
            )) {
                tracing::warn!(session_id, path = %img.rel_path, "sharing generated image failed: {e}");
            }
        }
    }
    /// `peckboard_provider_invoke_mcp {session_id, name, arguments}` — run one
    /// MCP tool the same way the `/mcp` route does. Turn-gated: only the
    /// plugin owning this `provider.send` may call it. Result is `{ok, result}`
    /// or `{ok: false, error}` so the plugin can feed a tool error back to the
    /// model instead of aborting the turn.
    pub fn invoke_mcp_json(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct InvokeReq {
            session_id: String,
            name: String,
            #[serde(default)]
            arguments: serde_json::Value,
        }
        let req: InvokeReq = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid invoke_mcp request: {e}")),
        };
        if req.name.trim().is_empty() {
            return error_json("tool name must not be empty");
        }
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        let Some(plugins) = turn.plugins.clone() else {
            return error_json("no plugin manager on this turn");
        };
        // Hard gate, not advertisement: the same `ToolGate` `routes/mcp.rs`
        // applies on tools/call, so the in-process provider tool path can't
        // drift from the HTTP one. A refusal goes back to the model as a
        // tool error, not a transport failure.
        let session_row = match turn.rt.block_on(turn.db.get_session(&req.session_id)) {
            Ok(Some(s)) => s,
            _ => return error_json("session not found for tool call"),
        };
        let gate = crate::service::mcp_server::ToolGate::from_session(&session_row)
            .with_plugin_tools(&turn.rt.block_on(plugins.mcp_tools()));
        if let Some(reason) = gate.blocked(req.name.trim()) {
            return serde_json::json!({ "ok": false, "error": reason }).to_string();
        }
        let ctx = crate::service::mcp_server::ToolCallContext {
            session_id: req.session_id.clone(),
            project_id: turn.snapshot.project_id.clone(),
            card_id: turn.snapshot.card_id.clone(),
            folder_id: turn.snapshot.folder_id.clone(),
            db: Arc::new(turn.db.clone()),
            broadcaster: turn.broadcaster.clone(),
            provider_registry: plugins.bound_provider_registry(),
            data_dir: Some(plugins.data_dir()),
            device_registry: None,
            // No AppState on this path; the boot-registered global is the
            // same registry the `/mcp` route hands out.
            background: crate::background::global(),
        };
        let registry = crate::service::mcp_server::McpToolRegistry::new();
        match turn
            .rt
            .block_on(crate::service::mcp_server::dispatch_tool_call(
                &plugins,
                &registry,
                req.name.trim(),
                req.arguments,
                &ctx,
            )) {
            Ok(value) => serde_json::json!({ "ok": true, "result": value }).to_string(),
            Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
        }
    }

    /// `peckboard_provider_write_file {session_id, path, contents}` — write
    /// a file under the session folder. `contents` is UTF-8 text, capped at
    /// 1 MiB; `contents_base64` carries raw bytes (image attachments staged
    /// for `--image`), capped at the 20 MiB request-body limit so an image the
    /// server accepted can always be staged. Exactly one of the two must be
    /// present. `path` is relative; `..` and absolute paths are rejected. Used
    /// for workspace MCP config, image staging and the Claude subagent-context
    /// file. `project_root` resolves `.cursor/mcp.json` at the session's git
    /// root instead of the session folder; see [`project_config_base`].
    pub fn write_file_json(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct WriteFileRequest {
            session_id: String,
            path: String,
            #[serde(default)]
            contents: Option<String>,
            /// Raw bytes, standard base64. Mutually exclusive with `contents`.
            #[serde(default)]
            contents_base64: Option<String>,
            #[serde(default)]
            project_root: bool,
        }
        let req: WriteFileRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid write_file request: {e}")),
        };
        const MAX_TEXT_BYTES: usize = 1024 * 1024;
        const MAX_BINARY_BYTES: usize = 20 * 1024 * 1024;
        let (bytes, cap): (Vec<u8>, usize) = match (req.contents, req.contents_base64) {
            (Some(text), None) => (text.into_bytes(), MAX_TEXT_BYTES),
            (None, Some(b64)) => {
                use base64::Engine as _;
                match base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) {
                    Ok(b) => (b, MAX_BINARY_BYTES),
                    Err(e) => return error_json(format!("invalid contents_base64: {e}")),
                }
            }
            _ => return error_json("provide exactly one of contents or contents_base64"),
        };
        if bytes.len() > cap {
            return error_json(format!("file too large (max {} MiB)", cap / (1024 * 1024)));
        }
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        let folder = Path::new(&turn.snapshot.folder_path);
        let rel = Path::new(&req.path);
        if rel.is_absolute()
            || req.path.is_empty()
            || req.path.contains('\0')
            || rel.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::Prefix(_)
                )
            })
        {
            return error_json("path must be a relative file under the session folder");
        }
        let base = match project_config_base(folder, &req.path, req.project_root) {
            Ok(base) => base,
            Err(e) => return error_json(e),
        };
        let dest = base.join(rel);
        if let Some(parent) = dest.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return error_json(format!("create_dir: {e}"));
            }
        }
        match std::fs::write(&dest, &bytes) {
            Ok(()) => serde_json::json!({ "ok": true, "path": dest.to_string_lossy() }).to_string(),
            Err(e) => error_json(format!("write: {e}")),
        }
    }

    /// `peckboard_provider_read_file {session_id, path}` — read a UTF-8 file
    /// under the session folder (1 MiB cap), so a provider can MERGE into a
    /// config file it shares with the user (`.mcp.json`, `.cursor/mcp.json`)
    /// instead of clobbering it. `{"ok":true,"exists":false}` when absent.
    pub fn read_file_json(&self, plugin_id: &str, input: &str) -> String {
        #[derive(Deserialize)]
        struct ReadFileRequest {
            session_id: String,
            path: String,
            #[serde(default)]
            project_root: bool,
        }
        let req: ReadFileRequest = match serde_json::from_str(input) {
            Ok(r) => r,
            Err(e) => return error_json(format!("invalid read_file request: {e}")),
        };
        let turn = match self.owned_turn(plugin_id, &req.session_id) {
            Ok(t) => t,
            Err(e) => return error_json(e),
        };
        let folder = Path::new(&turn.snapshot.folder_path);
        let rel = Path::new(&req.path);
        if rel.is_absolute()
            || req.path.is_empty()
            || req.path.contains('\0')
            || rel.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir | std::path::Component::Prefix(_)
                )
            })
        {
            return error_json("path must be a relative file under the session folder");
        }
        let base = match project_config_base(folder, &req.path, req.project_root) {
            Ok(base) => base,
            Err(e) => return error_json(e),
        };
        let dest = base.join(rel);
        match std::fs::read(&dest) {
            Ok(bytes) if bytes.len() > 1024 * 1024 => error_json("file too large (max 1 MiB)"),
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(contents) => {
                    serde_json::json!({ "ok": true, "exists": true, "contents": contents })
                        .to_string()
                }
                Err(_) => error_json("file is not UTF-8"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                serde_json::json!({ "ok": true, "exists": false }).to_string()
            }
            Err(e) => error_json(format!("read: {e}")),
        }
    }
}

/// Stale-while-revalidate cache over one probe invocation, keyed by the raw
/// request (command + args + env). Success and failure are cached alike so a
/// broken or slow CLI stalls at most one catalog request — the same
/// discipline the deleted native providers applied to their discovery
/// probes. Settings and account merging happen in the plugin on every
/// `provider.models` call; only the CLI shell-out is memoised here, so a
/// settings or account change still shows up in the catalog immediately.
///
/// An entry older than [`PROBE_CACHE_TTL`] is still served — instantly — and
/// refreshed on a background thread; only a cold (or [`PROBE_CACHE_MAX_STALE`]
/// old) entry blocks. Catalog reads sit on latency-sensitive paths: a plugin
/// page calling `peckboard_list_models` runs under the plugin call budget,
/// and a blocking re-probe of every provider CLI blew through it (live
/// incident 2026-10: story-writer / session-control pages timing out and
/// rendering blank once the cache had expired).
const PROBE_CACHE_TTL: Duration = Duration::from_secs(60);
/// Past this age a stale entry is dropped instead of served, so a CLI that
/// changed long ago can't keep answering from memory.
const PROBE_CACHE_MAX_STALE: Duration = Duration::from_secs(60 * 60);
/// Most stdout a probe returns. Sized well above real catalog dumps; see
/// the truncate in [`probe_cli_uncached`].
const PROBE_STDOUT_CAP: usize = 8 * 1024 * 1024;

/// Where a provider's config path resolves from. Normally the session folder.
/// With `project_root`, the nearest ancestor holding a `.git` (or the folder
/// itself outside a repo), because cursor-agent reads `.cursor/mcp.json` only
/// from there: a file written in a session folder below a repo's root is never
/// found, and that session gets no MCP servers. Limited to that one file, so
/// this can't become a general way to write outside the session folder.
fn project_config_base(folder: &Path, path: &str, project_root: bool) -> Result<PathBuf, String> {
    if !project_root {
        return Ok(folder.to_path_buf());
    }
    if path != ".cursor/mcp.json" {
        return Err("project_root only applies to .cursor/mcp.json".into());
    }
    let root = folder.ancestors().find(|dir| dir.join(".git").exists());
    Ok(root.unwrap_or(folder).to_path_buf())
}
#[derive(Default)]
struct ProbeEntries {
    generation: u64,
    values: HashMap<String, (Instant, String)>,
}

/// Proof token: bearer captured the cache generation before starting a probe.
/// See ProbeCache::get; store rejects results superseded by sign-in.
#[derive(Clone, Copy)]
struct ProbeGeneration(u64);

struct ProbeCache {
    entries: std::sync::Mutex<ProbeEntries>,
    /// Keys with a background refresh in flight — at most one per key.
    refreshing: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl ProbeCache {
    fn new() -> Self {
        Self {
            entries: Default::default(),
            refreshing: Default::default(),
        }
    }

    fn store(&self, input: &str, out: &str, generation: ProbeGeneration) {
        if let Ok(mut cache) = self.entries.lock() {
            if cache.generation != generation.0 {
                return;
            }
            cache
                .values
                .retain(|_, (at, _)| at.elapsed() < PROBE_CACHE_MAX_STALE);
            cache
                .values
                .insert(input.to_string(), (Instant::now(), out.to_string()));
        }
    }

    fn invalidate_command(&self, command: &str) {
        if let Ok(mut cache) = self.entries.lock() {
            cache.generation = cache.generation.wrapping_add(1);
            cache.values.retain(|input, _| {
                let cached_command = serde_json::from_str::<serde_json::Value>(input)
                    .ok()
                    .and_then(|v| v.get("command")?.as_str().map(str::to_string));
                cached_command.is_none_or(|cached| {
                    cached != command
                        && crate::provider::turn::resolve_cli_path(
                            &cached,
                            crate::provider::turn::COMMON_CLI_FALLBACK_DIRS,
                        ) != command
                })
            });
        }
    }

    /// Serve from cache; only a cold miss blocks on the CLI.
    fn get(&'static self, input: &str, run: fn(&str) -> String) -> String {
        let (generation, cached) = self
            .entries
            .lock()
            .map(|cache| {
                (
                    ProbeGeneration(cache.generation),
                    cache.values.get(input).cloned(),
                )
            })
            .unwrap_or((ProbeGeneration(0), None));
        if let Some((at, out)) = cached {
            let age = at.elapsed();
            if age < PROBE_CACHE_TTL {
                return out;
            }
            if age < PROBE_CACHE_MAX_STALE {
                let first = self
                    .refreshing
                    .lock()
                    .map(|mut r| r.insert(input.to_string()))
                    .unwrap_or(false);
                if first {
                    let key = input.to_string();
                    std::thread::spawn(move || {
                        let fresh = run(&key);
                        self.store(&key, &fresh, generation);
                        if let Ok(mut r) = self.refreshing.lock() {
                            r.remove(&key);
                        }
                    });
                }
                return out;
            }
        }
        let out = run(input);
        self.store(input, &out, generation);
        out
    }
}

static PROBE_CACHE: std::sync::LazyLock<ProbeCache> = std::sync::LazyLock::new(ProbeCache::new);

/// `peckboard_provider_probe {command, args?, env?, cwd?, timeout_ms?}` — short-lived
/// CLI capture for `provider.models` discovery. Not tied to a turn.
pub fn probe_cli_json(input: &str) -> String {
    PROBE_CACHE.get(input, probe_cli_uncached)
}

/// A successful host login changes account-scoped model discovery immediately.
/// Accepts the resolved CLI path, including binaries installed outside PATH.
pub(crate) fn invalidate_cli_probe_cache(command: &str) {
    PROBE_CACHE.invalidate_command(command);
}

fn probe_cli_uncached(input: &str) -> String {
    #[derive(Deserialize)]
    struct ProbeRequest {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: HashMap<String, String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
        /// One-shot handshake input: written to the child's stdin, which is
        /// then closed so the CLI replies and exits (claude's initialize
        /// probe). Absent = stdin is null.
        #[serde(default)]
        stdin: Option<String>,
        #[serde(default)]
        env_remove: Vec<String>,
        /// Working directory for the probe. cursor's `mcp enable` approval
        /// is workspace-scoped, so it must run from the session folder.
        /// Absent = the server's own cwd.
        #[serde(default)]
        cwd: Option<String>,
    }
    let req: ProbeRequest = match serde_json::from_str(input) {
        Ok(r) => r,
        Err(e) => return error_json(format!("invalid probe request: {e}")),
    };
    if req.command.is_empty() || req.command.contains('\0') || req.command.contains('\n') {
        return error_json("command must be a non-empty path or bare name");
    }
    let command = crate::provider::turn::resolve_cli_path(
        &req.command,
        crate::provider::turn::COMMON_CLI_FALLBACK_DIRS,
    );
    let timeout = Duration::from_millis(req.timeout_ms.unwrap_or(15_000).clamp(1_000, 30_000));
    // Sandboxed like the turn spawn: the probe runs the same CLI binary,
    // possibly from the session folder, with the account's config dir.
    let mut scope = crate::sandbox::SpawnScope::none().account_env(&req.env);
    if let Some(cwd) = req.cwd.as_deref().filter(|c| !c.is_empty()) {
        scope = scope.rw(cwd);
    }
    let mut cmd = crate::sandbox::SandboxedCommand::new(&command, &scope);
    cmd.args(&req.args)
        .stdin(if req.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = req.cwd.as_deref().filter(|c| !c.is_empty()) {
        cmd.current_dir(cwd);
    }
    for k in &req.env_remove {
        if !k.is_empty() && !k.contains('\0') {
            cmd.env_remove(k);
        }
    }
    for (k, v) in &req.env {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return error_json(format!("failed to spawn '{command}': {e}")),
    };
    if let Some(payload) = req.stdin.as_deref() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(payload.as_bytes());
            // Dropping the handle closes stdin so the CLI terminates
            // after replying.
        }
    }
    // Drain both pipes concurrently with the wait: a child that writes more
    // than the pipe buffer (codex's bundled catalog is ~500 KB) blocks on
    // write until someone reads, so reading only after exit deadlocks the
    // probe into its timeout. The reader threads see EOF when the child
    // exits or is killed, so the joins below never hang.
    let stdout_reader = child.stdout.take().map(|mut p| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_reader = child.stderr.take().map(|mut p| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            buf
        })
    });
    let started = Instant::now();
    loop {
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return error_json("probe timed out");
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = stdout_reader
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                let mut stderr = stderr_reader
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                // Catalog dumps are large and grow with every model (codex's
                // is ~450 KB): a cap below that cuts the JSON mid-document,
                // the plugin can't parse it, and discovery silently falls
                // back to the compile-time seed.
                stdout.truncate(PROBE_STDOUT_CAP);
                stderr.truncate(16 * 1024);
                return serde_json::json!({
                    "ok": true,
                    "exit_code": status.code(),
                    "stdout": String::from_utf8_lossy(&stdout),
                    "stderr": String::from_utf8_lossy(&stderr),
                })
                .to_string();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return error_json(format!("wait: {e}")),
        }
    }
}

/// `peckboard_provider_list_accounts` — stored accounts for this plugin's
/// provider, used to stamp `@account` catalog variants.
pub fn list_accounts_json(db: &Db, plugin_id: &str) -> String {
    let plugin_id = plugin_id.to_string();
    let db = db.clone();
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async move {
            let accounts: Vec<serde_json::Value> = match plugin_id.as_str() {
                "claude" => db
                    .list_claude_accounts()
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|a| serde_json::json!({ "id": a.id, "name": a.name }))
                    .collect(),
                "grok" => db
                    .list_grok_accounts()
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|a| serde_json::json!({ "id": a.id, "name": a.name }))
                    .collect(),
                "kimi" => db
                    .list_kimi_accounts()
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|a| serde_json::json!({ "id": a.id, "name": a.name }))
                    .collect(),
                "codex" => db
                    .list_codex_accounts()
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|a| serde_json::json!({ "id": a.id, "name": a.name }))
                    .collect(),
                _ => Vec::new(),
            };
            Ok::<_, String>(serde_json::json!({ "accounts": accounts }).to_string())
        })
    });
    match handle.join() {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => error_json(e),
        Err(_) => error_json("account list thread panicked"),
    }
}

/// The `message` object a turn sees: the user's text plus base64 attachments.
/// Shared by the `provider.send` payload and the mid-stream injection queue so
/// an injected message is byte-for-byte the shape the plugin already parses.
pub(crate) fn message_payload(message: &UserMessage) -> serde_json::Value {
    use base64::Engine as _;
    let attachments: Vec<serde_json::Value> = message
        .attachments
        .iter()
        .map(|a| {
            serde_json::json!({
                "filename": a.filename,
                "mime_type": a.mime_type,
                "data_base64": base64::engine::general_purpose::STANDARD.encode(&a.data),
            })
        })
        .collect();
    serde_json::json!({ "text": message.text, "attachments": attachments })
}

/// Resolve CLI env for `plugin_id` + optional `@account` on `model`.
/// Proof token: caller holds an in-flight turn (see `account_env_json`).
async fn account_env_for(
    db: &Db,
    plugin_id: &str,
    session_id: &str,
    model: Option<&str>,
) -> Result<serde_json::Value, String> {
    let model = match model {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => db
            .get_session(session_id)
            .await
            .map_err(|e| e.to_string())?
            .and_then(|s| s.model)
            .unwrap_or_default(),
    };
    let (_base, account_id) = split_model_account(&model);
    let Some(account_id) = account_id else {
        return Ok(serde_json::json!({ "env": {}, "env_remove": [] }));
    };

    let mut env = HashMap::<String, String>::new();
    let mut env_remove: Vec<String> = Vec::new();

    match plugin_id {
        "claude" => {
            let account = db
                .get_claude_account(account_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("claude account not found: {account_id}"))?;
            env_remove.extend(["ANTHROPIC_API_KEY".into(), "CLAUDE_CODE_OAUTH_TOKEN".into()]);
            match account.kind.as_str() {
                "api_key" => {
                    env.insert("ANTHROPIC_API_KEY".into(), account.credential.clone());
                }
                "oauth_token" => {
                    let token =
                        crate::accounts::claude_token_refresh::fresh_credential(db, &account)
                            .await
                            .map_err(|e| e.to_string())?;
                    env.insert("CLAUDE_CODE_OAUTH_TOKEN".into(), token);
                }
                other => return Err(format!("unknown claude account kind: {other}")),
            }
            if let Some(dir) = &account.config_dir {
                std::fs::create_dir_all(dir).ok();
                env.insert("CLAUDE_CONFIG_DIR".into(), dir.clone());
            }
        }
        "grok" => {
            let account = db
                .get_grok_account(account_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("grok account not found: {account_id}"))?;
            if let Some(dir) = &account.config_dir {
                std::fs::create_dir_all(dir).ok();
                env.insert("GROK_HOME".into(), dir.clone());
            }
            if account.kind == "api_key" {
                env.insert("XAI_API_KEY".into(), account.credential.clone());
            }
        }
        "kimi" => {
            let account = db
                .get_kimi_account(account_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("kimi account not found: {account_id}"))?;
            if let Some(dir) = &account.config_dir {
                std::fs::create_dir_all(dir).ok();
                env.insert("KIMI_CODE_HOME".into(), dir.clone());
            }
            if account.kind == "api_key" {
                env.insert("KIMI_API_KEY".into(), account.credential.clone());
            }
        }
        "codex" => {
            let account = db
                .get_codex_account(account_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("codex account not found: {account_id}"))?;
            if let Some(dir) = &account.config_dir {
                std::fs::create_dir_all(dir).ok();
                env.insert("CODEX_HOME".into(), dir.clone());
            }
            env_remove.extend(["CODEX_API_KEY".into(), "OPENAI_API_KEY".into()]);
        }
        _ => {}
    }

    Ok(serde_json::json!({ "env": env, "env_remove": env_remove }))
}

/// [`AgentProvider`] registered on behalf of a WASM plugin. Bridges every
/// trait call to the plugin's `provider.send` hook / host-side turn state.
pub struct PluginProviderAdapter {
    provider_id: String,
    plugin_id: String,
    manager: Arc<PluginManager>,
    runtime: Arc<PluginProviderRuntime>,
    /// model id → (input, output) USD per million tokens.
    pricing: HashMap<String, (f64, f64)>,
    /// Whether the registration declared mid-stream injection — mirrored
    /// into [`AgentProvider::supports_mid_stream_injection`].
    mid_stream: bool,
}

impl PluginProviderAdapter {
    pub fn new(
        registration: &ProviderRegistration,
        plugin_id: String,
        manager: Arc<PluginManager>,
        runtime: Arc<PluginProviderRuntime>,
    ) -> Self {
        Self {
            provider_id: registration.id.clone(),
            plugin_id,
            manager,
            runtime,
            mid_stream: registration.supports_mid_stream_injection,
            pricing: registration
                .pricing
                .iter()
                .map(|(m, p)| (m.clone(), (p.input_usd_per_mtok, p.output_usd_per_mtok)))
                .collect(),
        }
    }

    /// The plugin this adapter dispatches to.
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }
}

#[async_trait]
impl AgentProvider for PluginProviderAdapter {
    fn id(&self) -> &str {
        &self.provider_id
    }

    fn model_price(&self, model_id: &str) -> Option<(f64, f64)> {
        self.pricing.get(model_id).copied()
    }

    async fn dynamic_models(&self) -> Option<Vec<ModelInfo>> {
        self.manager.dispatch_provider_models(&self.plugin_id).await
    }

    async fn send_message(&self, ctx: SendMessageContext) -> anyhow::Result<()> {
        // Mid-stream injection: this adapter promised the SessionManager it
        // would absorb a message sent while a turn is running, so core did
        // NOT persist it in `queued_messages`. Hand it to the live turn
        // instead of trying to begin a second one (which `begin_turn` would
        // refuse) — dropping it here would lose the user's message outright.
        if self.mid_stream
            && self.runtime.queue_injection(
                &self.plugin_id,
                &ctx.session_id,
                message_payload(&ctx.message),
            )
        {
            return Ok(());
        }

        let session = ctx
            .db
            .get_session(&ctx.session_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("session not found: {}", ctx.session_id))?;
        let snapshot = SessionSnapshot {
            folder_path: ctx.config.working_dir.clone(),
            folder_id: session.folder_id.clone(),
            card_id: session.card_id,
            project_id: session.project_id,
            is_worker: ctx.config.is_worker,
            mcp_config_path: ctx.config.mcp_config_path.clone(),
        };
        self.runtime
            .begin_turn(
                &ctx.session_id,
                TurnState {
                    plugin_id: self.plugin_id.clone(),
                    interrupt_frame: None,
                    stop: AtomicBool::new(false),
                    tool_permissions: Default::default(),
                    retire: AtomicBool::new(false),
                    end_linger: AtomicBool::new(false),
                    lingering: AtomicBool::new(false),
                    linger_signal: None,
                    terminal: std::sync::Mutex::new(None),
                    db: ctx.db.clone(),
                    broadcaster: ctx.broadcaster.clone(),
                    rt: tokio::runtime::Handle::current(),
                    snapshot,
                    injected: std::sync::Mutex::new(std::collections::VecDeque::new()),
                    stdin_q: Default::default(),
                    plugins: Some(self.manager.clone()),
                },
            )
            .map_err(|e| anyhow::anyhow!(e))?;

        let base_override =
            crate::provider::base_prompt::override_for(&ctx.db, &self.provider_id).await;
        let payload = serde_json::json!({
            "session_id": ctx.session_id,
            "provider_id": self.provider_id,
            "spawn_config": ctx.config,
            "message": message_payload(&ctx.message),
            "conversation_id": ctx.conversation_id.as_ref().map(|h| h.id()),
            "system_prompt": compose_system_prompt(&ctx.config, base_override.as_deref()),
            "base_prompt_overridden": base_override.is_some(),
        });

        let manager = self.manager.clone();
        let runtime = self.runtime.clone();
        let plugin_id = self.plugin_id.clone();
        let session_id = ctx.session_id.clone();
        let db = ctx.db.clone();
        let broadcaster = ctx.broadcaster.clone();
        let completion_tx = ctx.completion_tx.clone();
        let run_id = ctx.run_id;
        tokio::spawn(async move {
            let result = manager.dispatch_provider_send(&plugin_id, payload).await;
            let terminal = runtime.end_turn(&session_id);
            let (completed, error, error_kind) = match terminal {
                // The plugin already reported how the turn ended; a trap
                // AFTER a terminal event doesn't retroactively fail it.
                Some(Terminal::Completed) => (true, None, None),
                Some(Terminal::Crashed { reason, kind }) => {
                    // A user-requested interrupt is not a failure: keep the
                    // completion's `error` empty so downstream flows (e.g.
                    // handover) report "cancelled", not "failed".
                    let err = if matches!(kind, CrashKind::Interrupted) {
                        None
                    } else {
                        Some(reason)
                    };
                    (false, err, Some(kind))
                }
                None => {
                    let reason = match result {
                        Err(e) => e,
                        Ok(()) => "plugin provider returned without emitting Completed or Crashed"
                            .to_string(),
                    };
                    let error_kind = CrashKind::classify(&reason);
                    emit_event(
                        &db,
                        &broadcaster,
                        &session_id,
                        ProviderEvent::Crashed {
                            reason: reason.clone(),
                            error_kind,
                            exit_code: None,
                            stderr: None,
                        },
                    )
                    .await;
                    (false, Some(reason), Some(error_kind))
                }
            };
            let _ = completion_tx
                .send(ProcessCompletion {
                    session_id,
                    completed,
                    error,
                    run_id,
                    error_kind,
                    turn_end_only: false,
                })
                .await;
        });
        Ok(())
    }

    async fn cancel(&self, session_id: &str) {
        self.runtime.request_stop(session_id);
    }

    async fn interrupt(&self, session_id: &str) {
        // Cooperative: the plugin polls `peckboard_provider_should_stop`
        // between HTTP chunks; the per-call WASM timeout is the hard
        // backstop that guarantees the turn terminates regardless. The
        // stop flag goes first — the optional `provider.interrupt` hook is
        // only a cleanup signal and cannot preempt the in-flight call (one
        // extism instance per plugin).
        if !self.runtime.interrupt_owned(&self.plugin_id, session_id) {
            return;
        }
        self.manager
            .dispatch_provider_interrupt(&self.plugin_id, session_id, &self.provider_id);
    }

    async fn write_stdin(&self, session_id: &str, text: &str) -> bool {
        self.runtime.write_child_stdin(session_id, text)
    }

    fn supports_mid_stream_injection(&self) -> bool {
        // Declared per registration. `true` ⇒ the SessionManager dispatches a
        // mid-turn message straight here and `send_message` hands it to the
        // live turn's injection queue instead of the DB queue.
        self.mid_stream
    }
    async fn is_running(&self, session_id: &str) -> bool {
        self.runtime.is_active_for(&self.plugin_id, session_id)
    }

    async fn wait_for_termination(&self, session_id: &str) {
        let wait = async {
            while self.runtime.is_active(session_id) {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        if tokio::time::timeout(std::time::Duration::from_secs(15), wait)
            .await
            .is_err()
        {
            tracing::warn!(session_id, "plugin provider wait_for_termination timed out");
            self.runtime.request_stop(session_id);
        }
    }

    async fn cleanup(&self) {}

    async fn shutdown(&self) {
        self.runtime.request_stop_for_plugin(&self.plugin_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(id: &str) -> ProviderRegistration {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "display_name": "Test",
            "models": [{ "id": "m1", "display_name": "M1" }],
        }))
        .unwrap()
    }

    #[test]
    fn validate_registration_accepts_well_formed() {
        let r: ProviderRegistration = serde_json::from_value(serde_json::json!({
            "id": "acme-ai_2",
            "display_name": "Acme AI",
            "models": [
                { "id": "fast-1", "display_name": "Fast 1", "capabilities": ["reasoning"], "tier": 1 },
                { "id": "slow-1", "display_name": "Slow 1" },
            ],
            "effort_levels": [{ "id": "low", "label": "Low" }],
            "pricing": { "fast-1": { "input_usd_per_mtok": 0.5, "output_usd_per_mtok": 1.5 } },
        }))
        .unwrap();
        assert!(validate_registration(&r).is_ok());
        assert_eq!(r.pricing["fast-1"].output_usd_per_mtok, 1.5);
    }
    #[test]
    fn effective_capabilities_defaults_and_clamps() {
        // Omitted capabilities → conservative defaults, with thinking
        // derived from the model catalog's tags.
        let plain = reg("plain");
        let caps = effective_capabilities(&plain);
        assert!(!caps.supports_thinking);
        assert!(caps.supports_images_in);
        assert!(!caps.supports_usage);
        assert!(caps.supports_resume);
        assert_eq!(caps.interrupt_kind, InterruptKind::Cooperative);
        assert_eq!(caps.answer_transport, AnswerTransport::NewTurn);

        let thinking: ProviderRegistration = serde_json::from_value(serde_json::json!({
            "id": "th",
            "display_name": "Th",
            "models": [{ "id": "m1", "display_name": "M1", "capabilities": ["reasoning"] }],
        }))
        .unwrap();
        assert!(effective_capabilities(&thinking).supports_thinking);

        // Declared capabilities are honored for interrupt/stdin; mid-stream
        // injection still requires the dedicated top-level flag.
        let declared: ProviderRegistration = serde_json::from_value(serde_json::json!({
            "id": "decl",
            "display_name": "Decl",
            "models": [{ "id": "m1", "display_name": "M1" }],
            "capabilities": {
                "supports_images_in": false,
                "supports_usage": true,
                "interrupt_kind": "soft",
                "supports_mid_stream_injection": true,
                "answer_transport": "stdin",
            },
        }))
        .unwrap();
        let caps = effective_capabilities(&declared);
        assert!(!caps.supports_images_in);
        assert!(caps.supports_usage);
        assert_eq!(caps.interrupt_kind, InterruptKind::Soft);
        assert!(!caps.supports_mid_stream_injection);
        assert_eq!(caps.answer_transport, AnswerTransport::Stdin);

        // Mid-stream injection is read from the dedicated top-level flag, so
        // the `capabilities` blob above could not switch it on.
        let midstream: ProviderRegistration = serde_json::from_value(serde_json::json!({
            "id": "ms",
            "display_name": "Ms",
            "models": [{ "id": "m1", "display_name": "M1" }],
            "supports_mid_stream_injection": true,
        }))
        .unwrap();
        assert!(effective_capabilities(&midstream).supports_mid_stream_injection);
    }

    #[test]
    fn completed_with_result_meta_error_is_a_failed_turn() {
        match terminal_from_completed(&serde_json::json!({})) {
            Terminal::Completed => {}
            other => panic!("empty meta should complete: {other:?}"),
        }
        match terminal_from_completed(&serde_json::json!({
            "error": "Failed to authenticate: OAuth session expired",
            "errorKind": "auth_expired",
        })) {
            Terminal::Crashed { kind, reason } => {
                assert_eq!(kind, CrashKind::AuthExpired);
                assert!(reason.contains("OAuth"));
            }
            Terminal::Completed => panic!("auth error must fail the turn"),
        }
        match terminal_from_completed(&serde_json::json!({
            "error": "Failed to authenticate. API Error: 401",
        })) {
            Terminal::Crashed { kind, .. } => assert_eq!(kind, CrashKind::AuthExpired),
            Terminal::Completed => panic!("401 text must classify as auth"),
        }
    }

    #[test]
    fn validate_registration_rejects_bad_ids_and_models() {
        for bad in ["", "Has-Upper", "with space", "semi;colon", &"x".repeat(65)] {
            assert!(validate_registration(&reg(bad)).is_err(), "id {bad:?}");
        }
        let mut r = reg("ok");
        r.models.clear();
        assert!(validate_registration(&r).is_err(), "empty models");
        // ...but an empty refresh catalog is valid: an account-scoped
        // provider with no accounts offers nothing, not its bare seed.
        assert!(
            validate_refresh_models(&[]).is_ok(),
            "empty refresh catalog"
        );
        let mut r = reg("ok");
        r.display_name = "  ".into();
        assert!(validate_registration(&r).is_err(), "blank display name");
        let mut r = reg("ok");
        r.models[0].id = "m@acct".into();
        assert!(validate_registration(&r).is_err(), "model id with @");
        let mut r = reg("ok");
        r.models.push(r.models[0].clone());
        assert!(validate_registration(&r).is_err(), "duplicate model id");
    }

    #[test]
    fn runtime_guards_turn_ownership_and_stop_flag() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let runtime = Arc::new(PluginProviderRuntime::new());
        let dir = tempfile::tempdir().unwrap();
        let db = Db::in_memory().unwrap();
        runtime
            .begin_turn(
                "s1",
                TurnState {
                    plugin_id: "p1".into(),
                    interrupt_frame: Some("original-interrupt\n".into()),
                    stop: AtomicBool::new(false),
                    tool_permissions: Default::default(),
                    retire: AtomicBool::new(false),
                    end_linger: AtomicBool::new(false),
                    lingering: AtomicBool::new(false),
                    linger_signal: None,
                    terminal: std::sync::Mutex::new(None),
                    injected: Default::default(),
                    stdin_q: Default::default(),
                    plugins: None,
                    db,
                    broadcaster: Broadcaster::new(),
                    rt: rt.handle().clone(),
                    snapshot: SessionSnapshot {
                        folder_path: dir.path().to_str().unwrap().into(),
                        folder_id: String::new(),
                        card_id: Some("c1".into()),
                        project_id: None,
                        is_worker: true,
                        mcp_config_path: Some("/tmp/mcp.json".into()),
                    },
                },
            )
            .unwrap();

        // Double-begin refused; ownership enforced for the foreign plugin.
        assert!(
            runtime
                .begin_turn(
                    "s1",
                    TurnState {
                        plugin_id: "p1".into(),
                        interrupt_frame: None,
                        stop: AtomicBool::new(false),
                        tool_permissions: Default::default(),
                        retire: AtomicBool::new(false),
                        end_linger: AtomicBool::new(false),
                        lingering: AtomicBool::new(false),
                        linger_signal: None,
                        terminal: std::sync::Mutex::new(None),
                        injected: Default::default(),
                        stdin_q: Default::default(),
                        plugins: None,
                        db: Db::in_memory().unwrap(),
                        broadcaster: Broadcaster::new(),
                        rt: rt.handle().clone(),
                        snapshot: SessionSnapshot {
                            folder_path: String::new(),
                            folder_id: String::new(),
                            card_id: None,
                            project_id: None,
                            is_worker: false,
                            mcp_config_path: None,
                        },
                    },
                )
                .is_err()
        );
        let foreign = runtime.emit_from_plugin(
            "p2",
            &serde_json::json!({ "session_id": "s1", "event": { "kind": "text", "text": "hi" } })
                .to_string(),
        );
        assert!(foreign.contains("another plugin"), "got: {foreign}");

        // Owned session snapshot round-trips; foreign/missing sessions refuse.
        let snap: serde_json::Value =
            serde_json::from_str(&runtime.get_session_json("p1", r#"{"session_id":"s1"}"#))
                .unwrap();
        assert_eq!(snap["folder_path"], dir.path().to_str().unwrap());
        assert_eq!(snap["card_id"], "c1");
        assert_eq!(snap["is_worker"], true);
        let mcp: serde_json::Value =
            serde_json::from_str(&runtime.get_mcp_config_json("p1", r#"{"session_id":"s1"}"#))
                .unwrap();
        assert_eq!(mcp["path"], "/tmp/mcp.json");
        assert!(
            runtime
                .get_session_json("p2", r#"{"session_id":"s1"}"#)
                .contains("error")
        );

        // Stop flag: false until requested; foreign/unknown polls read true.
        let owned: serde_json::Value =
            serde_json::from_str(&runtime.should_stop_json("p1", r#"{"session_id":"s1"}"#))
                .unwrap();
        assert_eq!(owned["stop"], false);
        assert!(!runtime.interrupt_owned("p2", "s1"));
        assert!(!runtime.turn("s1").unwrap().stop.load(Ordering::SeqCst));
        #[cfg(unix)]
        {
            let spawned = runtime.spawn_json(
                "p1",
                &serde_json::json!({
                    "session_id": "s1", "command": "/bin/cat", "cwd": dir.path()
                })
                .to_string(),
            );
            assert!(spawned.contains("\"ok\":true"), "{spawned}");
            assert!(runtime.interrupt_owned("p1", "s1"));
            let echoed: serde_json::Value = serde_json::from_str(
                &runtime.read_line_json("p1", r#"{"session_id":"s1","timeout_ms":2000}"#),
            )
            .unwrap();
            assert_eq!(echoed["line"], "original-interrupt");
            assert!(!runtime.turn("s1").unwrap().stop.load(Ordering::SeqCst));
            runtime.kill_child("s1");
        }
        assert!(runtime.interrupt_owned("p1", "s1"));
        let owned: serde_json::Value =
            serde_json::from_str(&runtime.should_stop_json("p1", r#"{"session_id":"s1"}"#))
                .unwrap();
        assert_eq!(owned["stop"], true);
        let unknown: serde_json::Value =
            serde_json::from_str(&runtime.should_stop_json("p1", r#"{"session_id":"nope"}"#))
                .unwrap();
        assert_eq!(unknown["stop"], true);

        // Mid-stream injection: only the owning plugin may enqueue, and the
        // turn drains its queue FIFO.
        assert!(!runtime.queue_injection("p2", "s1", serde_json::json!({ "text": "foreign" })));
        assert!(!runtime.queue_injection("p1", "nope", serde_json::json!({ "text": "gone" })));
        assert!(runtime.queue_injection("p1", "s1", serde_json::json!({ "text": "first" })));
        assert!(runtime.queue_injection("p1", "s1", serde_json::json!({ "text": "second" })));
        for expected in ["first", "second"] {
            let taken: serde_json::Value =
                serde_json::from_str(&runtime.take_message_json("p1", r#"{"session_id":"s1"}"#))
                    .unwrap();
            assert_eq!(taken["message"]["text"], expected);
        }
        let drained: serde_json::Value =
            serde_json::from_str(&runtime.take_message_json("p1", r#"{"session_id":"s1"}"#))
                .unwrap();
        assert!(drained["message"].is_null());
        assert!(
            runtime
                .take_message_json("p2", r#"{"session_id":"s1"}"#)
                .contains("error")
        );

        // Retiring starves injection without touching the turn: a queued
        // message is no longer handed out, and the turn stays active.
        assert!(runtime.queue_injection("p1", "s1", serde_json::json!({ "text": "late" })));
        runtime.retire_turn("s1");
        let retired: serde_json::Value =
            serde_json::from_str(&runtime.take_message_json("p1", r#"{"session_id":"s1"}"#))
                .unwrap();
        assert!(retired["message"].is_null());
        assert!(runtime.is_active("s1"));
        assert!(runtime.end_turn("s1").is_none());
        assert!(!runtime.is_active("s1"));
    }

    /// A settled turn keeps its child for background subagents: output
    /// after `Completed` must still land (refusing it killed the child and
    /// every subagent in it), the linger announcement flips the turn
    /// injectable and fires a drain-only completion, and injected messages
    /// the plugin never took come back from `end_turn_full` — unless the
    /// turn was stopped.
    #[test]
    fn settled_turn_keeps_emitting_and_lingers_injectably() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let db = Db::in_memory().unwrap();
        rt.block_on(async {
            let ts = chrono::Utc::now().to_rfc3339();
            db.create_folder(crate::db::models::NewFolder {
                id: "f1".into(),
                name: "F".into(),
                path: ".".into(),
                created_at: ts.clone(),
            })
            .await
            .unwrap();
            db.create_session(crate::db::models::NewSession {
                id: "s1".into(),
                name: "S".into(),
                folder_id: "f1".into(),
                created_at: ts.clone(),
                last_activity: ts,
                ..Default::default()
            })
            .await
            .unwrap();
        });
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let runtime = PluginProviderRuntime::new();
        let begin = |runtime: &PluginProviderRuntime, tx| {
            runtime
                .begin_turn(
                    "s1",
                    TurnState {
                        plugin_id: "p1".into(),
                        interrupt_frame: None,
                        stop: AtomicBool::new(false),
                        tool_permissions: Default::default(),
                        retire: AtomicBool::new(false),
                        end_linger: AtomicBool::new(false),
                        lingering: AtomicBool::new(false),
                        linger_signal: Some(LingerSignal { tx, run_id: 7 }),
                        terminal: std::sync::Mutex::new(None),
                        injected: Default::default(),
                        stdin_q: Default::default(),
                        plugins: None,
                        db: db.clone(),
                        broadcaster: Broadcaster::new(),
                        rt: rt.handle().clone(),
                        snapshot: SessionSnapshot {
                            folder_path: ".".into(),
                            folder_id: "f1".into(),
                            card_id: None,
                            project_id: None,
                            is_worker: false,
                            mcp_config_path: None,
                        },
                    },
                )
                .unwrap();
        };
        let emit = |runtime: &PluginProviderRuntime, ev: ProviderEvent| {
            runtime.emit_from_plugin(
                "p1",
                &serde_json::json!({ "session_id": "s1", "event": ev }).to_string(),
            )
        };
        begin(&runtime, tx.clone());
        // Only the owning plugin reports the run: the runtime is shared, and
        // a non-owner claiming it made `running_provider` pick a provider at
        // random (a force-send then skipped the cancel for per-turn runs).
        assert!(runtime.is_active_for("p1", "s1"));
        assert!(!runtime.is_active_for("p2", "s1"));

        let completed = ProviderEvent::Completed {
            conversation_id: None,
            result_meta: serde_json::Value::Null,
        };
        assert!(emit(&runtime, completed.clone()).contains("ok"));
        assert!(!runtime.is_lingering("s1"));
        let late = emit(
            &runtime,
            ProviderEvent::Text {
                text: "background agent output".into(),
                parent_tool_use_id: None,
            },
        );
        assert!(late.contains("ok"), "post-Completed emit refused: {late}");

        let linger = emit(
            &runtime,
            ProviderEvent::System {
                text: Some("1 background subagent(s) still running".into()),
                subtype: BACKGROUND_LINGER_SUBTYPE.into(),
                detail: serde_json::json!({ "ids": ["a1"] }),
            },
        );
        assert!(linger.contains("ok"), "{linger}");
        assert!(runtime.is_lingering("s1"));
        let signal = rx.try_recv().expect("linger fires a drain");
        assert!(signal.turn_end_only && signal.completed);
        assert_eq!(signal.run_id, 7);

        // Taking an injected message starts a new turn: no longer idle.
        assert!(runtime.queue_injection("p1", "s1", serde_json::json!({ "text": "next" })));
        let taken: serde_json::Value =
            serde_json::from_str(&runtime.take_message_json("p1", r#"{"session_id":"s1"}"#))
                .unwrap();
        assert_eq!(taken["message"]["text"], "next");
        assert!(!runtime.is_lingering("s1"));
        assert!(emit(&runtime, completed).contains("ok"));

        // One delivered after the plugin's last poll comes back to requeue.
        assert!(runtime.queue_injection("p1", "s1", serde_json::json!({ "text": "late" })));
        let ended = runtime.end_turn_full("s1");
        assert!(matches!(ended.terminal, Some(Terminal::Completed)));
        assert_eq!(ended.untaken.len(), 1);
        assert_eq!(ended.untaken[0]["text"], "late");

        // A stopped turn drops them: cancel/terminate cleared the queue.
        begin(&runtime, tx);
        assert!(runtime.queue_injection("p1", "s1", serde_json::json!({ "text": "x" })));
        runtime.request_stop("s1");
        assert!(runtime.end_turn_full("s1").untaken.is_empty());
    }

    fn begin_test_turn(runtime: &PluginProviderRuntime, folder: &str) -> tokio::runtime::Runtime {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime
            .begin_turn(
                "s1",
                TurnState {
                    plugin_id: "p1".into(),
                    interrupt_frame: None,
                    stop: AtomicBool::new(false),
                    tool_permissions: Default::default(),
                    retire: AtomicBool::new(false),
                    end_linger: AtomicBool::new(false),
                    lingering: AtomicBool::new(false),
                    linger_signal: None,
                    terminal: std::sync::Mutex::new(None),
                    injected: Default::default(),
                    stdin_q: Default::default(),
                    plugins: None,
                    db: Db::in_memory().unwrap(),
                    broadcaster: Broadcaster::new(),
                    rt: rt.handle().clone(),
                    snapshot: SessionSnapshot {
                        folder_path: folder.into(),
                        folder_id: String::new(),
                        card_id: None,
                        project_id: None,
                        is_worker: false,
                        mcp_config_path: None,
                    },
                },
            )
            .unwrap();
        rt
    }

    /// A CLI out of quota answers with a one-line notice and a clean result.
    /// That must end the turn as a rate-limit stop, not as a completed one,
    /// or a worker's card is counted as "finished without progress".
    #[test]
    fn a_usage_limit_notice_ends_the_turn_as_a_rate_limit_stop() {
        let emit = |runtime: &PluginProviderRuntime, ev: ProviderEvent| {
            let out = runtime.emit_from_plugin(
                "p1",
                &serde_json::json!({ "session_id": "s1", "event": ev }).to_string(),
            );
            assert!(out.contains("ok"), "{out}");
        };
        let text = |t: &str| ProviderEvent::Text {
            text: t.into(),
            parent_tool_use_id: None,
        };
        let completed = || ProviderEvent::Completed {
            conversation_id: None,
            result_meta: serde_json::Value::Null,
        };
        let notice = "You've hit your weekly limit \u{00b7} resets 8am (UTC)";

        // The notice is the whole reply.
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, ".");
        emit(&runtime, text(notice));
        emit(&runtime, completed());
        match runtime.end_turn_full("s1").terminal {
            Some(Terminal::Crashed { reason, kind }) => {
                assert_eq!(kind, CrashKind::RateLimit);
                assert_eq!(reason, notice);
            }
            other => panic!("expected a rate-limit stop, got {other:?}"),
        }

        // Mid-task: the model talked and used a tool, then the limit hit.
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, ".");
        emit(&runtime, text("Running the tests now."));
        emit(
            &runtime,
            ProviderEvent::ToolStart {
                tool_use_id: "t1".into(),
                name: "Bash".into(),
                input: serde_json::json!({}),
                parent_tool_use_id: None,
            },
        );
        emit(&runtime, text("Almost there."));
        emit(&runtime, text(notice));
        emit(&runtime, completed());
        assert!(matches!(
            runtime.end_turn_full("s1").terminal,
            Some(Terminal::Crashed {
                kind: CrashKind::RateLimit,
                ..
            })
        ));

        // An answer that talks about a limit is still an answer.
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, ".");
        emit(
            &runtime,
            text("The worker stopped with \"You've hit your weekly limit\"; I moved it to Fable."),
        );
        emit(&runtime, completed());
        assert!(matches!(
            runtime.end_turn_full("s1").terminal,
            Some(Terminal::Completed)
        ));
    }
    /// cursor-agent only reads `.cursor/mcp.json` at the git root, so that one
    /// file can resolve there from a session folder below it.
    #[test]
    fn project_root_reaches_only_the_mcp_config_at_the_git_root() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let sub = repo.join("packages/app");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();

        assert_eq!(
            project_config_base(&sub, ".cursor/mcp.json", true).unwrap(),
            repo
        );
        assert_eq!(
            project_config_base(&sub, ".cursor/mcp.json", false).unwrap(),
            sub
        );
        assert!(project_config_base(&sub, "other.txt", true).is_err());

        let outside = dir.path().join("plain");
        std::fs::create_dir(&outside).unwrap();
        assert_eq!(
            project_config_base(&outside, ".cursor/mcp.json", true).unwrap(),
            outside
        );
    }

    /// A screenshot is routinely over 1 MiB, so staging an image attachment
    /// must not hit the text-config cap; text stays capped.
    #[test]
    fn write_file_caps_text_at_1_mib_but_takes_a_large_image() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, dir.path().to_str().unwrap());
        let mib = 1024 * 1024;
        let encode = |n: usize| base64::engine::general_purpose::STANDARD.encode(vec![7u8; n]);
        let write = |body: serde_json::Value| runtime.write_file_json("p1", &body.to_string());

        let ok = write(serde_json::json!({
            "session_id": "s1", "path": "img/big.png", "contents_base64": encode(5 * mib),
        }));
        assert!(ok.contains("\"ok\":true"), "{ok}");
        assert_eq!(
            std::fs::metadata(dir.path().join("img/big.png"))
                .unwrap()
                .len(),
            5 * mib as u64
        );

        let huge = write(serde_json::json!({
            "session_id": "s1", "path": "img/huge.png", "contents_base64": encode(21 * mib),
        }));
        assert!(huge.contains("max 20 MiB"), "{huge}");

        let text = write(serde_json::json!({
            "session_id": "s1", "path": "a.txt", "contents": "x".repeat(mib + 1),
        }));
        assert!(text.contains("max 1 MiB"), "{text}");
    }
    /// A worker retired by a terminal card tool must not linger for
    /// background work once its turn settles: the run is stopped (and so
    /// stops reporting `is_running`), where a plain retire keeps lingering.
    #[test]
    fn finished_worker_turn_does_not_linger() {
        let linger = serde_json::json!({
            "session_id": "s1",
            "event": ProviderEvent::System {
                text: Some("1 background task(s) still running".into()),
                subtype: BACKGROUND_LINGER_SUBTYPE.into(),
                detail: serde_json::json!({ "ids": ["b1"] }),
            },
        })
        .to_string();
        let stopped = |runtime: &PluginProviderRuntime| {
            runtime
                .should_stop_json("p1", r#"{"session_id":"s1"}"#)
                .contains("true")
        };

        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, "/tmp");
        runtime.retire_turn("s1");
        assert!(runtime.emit_from_plugin("p1", &linger).contains("ok"));
        assert!(!stopped(&runtime), "a plain retire may linger");

        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, "/tmp");
        runtime.retire_turn_ending_linger("s1");
        assert!(!stopped(&runtime), "the in-flight turn still settles");
        assert!(runtime.emit_from_plugin("p1", &linger).contains("ok"));
        assert!(
            stopped(&runtime),
            "finished worker ends instead of lingering"
        );
        assert!(!runtime.is_lingering("s1"));
    }

    #[test]
    fn runtime_spawns_cli_child_reads_lines_and_eof() {
        let folder = std::env::temp_dir().to_string_lossy().into_owned();
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, &folder);

        let spawn: serde_json::Value = serde_json::from_str(
            &runtime.spawn_json(
                "p1",
                &serde_json::json!({
                    "session_id": "s1",
                    "command": "/bin/echo",
                    "args": ["hello-plugin-cli"],
                    "cwd": folder,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(spawn["ok"], true, "spawn: {spawn}");

        let line: serde_json::Value = serde_json::from_str(&runtime.read_line_json(
            "p1",
            &serde_json::json!({ "session_id": "s1", "timeout_ms": 2000 }).to_string(),
        ))
        .unwrap();
        assert_eq!(line["line"], "hello-plugin-cli", "line: {line}");

        let eof: serde_json::Value = serde_json::from_str(&runtime.read_line_json(
            "p1",
            &serde_json::json!({ "session_id": "s1", "timeout_ms": 2000 }).to_string(),
        ))
        .unwrap();
        assert_eq!(eof["eof"], true, "eof: {eof}");
        assert_eq!(eof["exit_code"], 0);

        assert!(
            eof["signal"].is_null(),
            "clean exit carries no signal: {eof}"
        );
        // Foreign plugin cannot spawn on this turn.
        let runtime2 = PluginProviderRuntime::new();
        let _rt2 = begin_test_turn(&runtime2, &folder);
        let foreign = runtime2.spawn_json(
            "p2",
            &serde_json::json!({
                "session_id": "s1",
                "command": "/bin/echo",
                "args": ["nope"],
            })
            .to_string(),
        );
        assert!(
            foreign.contains("another plugin") || foreign.contains("error"),
            "got: {foreign}"
        );

        runtime.end_turn("s1");
    }

    /// A child killed by a signal (the OOM killer's SIGKILL in production)
    /// exits with no code and no stderr; the eof frame must carry the signal
    /// so plugins can name the real cause instead of "exited without a
    /// successful result".
    #[cfg(unix)]
    #[test]
    fn signal_killed_child_reports_signal_on_eof() {
        let folder = std::env::temp_dir().to_string_lossy().into_owned();
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, &folder);

        let spawn: serde_json::Value = serde_json::from_str(
            &runtime.spawn_json(
                "p1",
                &serde_json::json!({
                    "session_id": "s1",
                    "command": "/bin/sh",
                    "args": ["-c", "kill -KILL $$"],
                    "cwd": folder,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(spawn["ok"], true, "spawn: {spawn}");

        let eof: serde_json::Value = serde_json::from_str(&runtime.read_line_json(
            "p1",
            &serde_json::json!({ "session_id": "s1", "timeout_ms": 5000 }).to_string(),
        ))
        .unwrap();
        assert_eq!(eof["eof"], true, "eof: {eof}");
        assert!(eof["exit_code"].is_null(), "eof: {eof}");
        assert_eq!(eof["signal"], 9, "eof: {eof}");

        runtime.end_turn("s1");
    }

    /// Regression: `codex exec` reads piped stdin to EOF before starting,
    /// so a held-open pipe hung every Codex turn with no output. With
    /// `close_stdin` the child sees EOF at once; a later kill of a stalled
    /// child still hands back its stderr and signal.
    #[cfg(unix)]
    #[test]
    fn close_stdin_gives_eof_and_kill_returns_stderr() {
        let folder = std::env::temp_dir().to_string_lossy().into_owned();
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, &folder);

        let spawn: serde_json::Value = serde_json::from_str(
            &runtime.spawn_json(
                "p1",
                &serde_json::json!({
                    "session_id": "s1",
                    "command": "/bin/sh",
                    "args": ["-c", "cat; echo stalled >&2; echo stdin-closed; exec sleep 30"],
                    "cwd": folder,
                    "close_stdin": true,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(spawn["ok"], true, "spawn: {spawn}");

        let line: serde_json::Value = serde_json::from_str(&runtime.read_line_json(
            "p1",
            &serde_json::json!({ "session_id": "s1", "timeout_ms": 5000 }).to_string(),
        ))
        .unwrap();
        assert_eq!(line["line"], "stdin-closed", "line: {line}");

        let killed: serde_json::Value = serde_json::from_str(
            &runtime.kill_json("p1", &serde_json::json!({ "session_id": "s1" }).to_string()),
        )
        .unwrap();
        assert_eq!(killed["ok"], true, "kill: {killed}");
        assert_eq!(killed["signal"], 9, "kill: {killed}");
        assert_eq!(killed["stderr"], "stalled\n", "kill: {killed}");

        runtime.end_turn("s1");
    }

    /// Regression: `peckboard_provider_spawn` hands the CLI a *default*
    /// SIGINT even when the server process has it ignored (inherited from a
    /// `&` background launch in a non-interactive shell). A shell cannot
    /// trap an inherited-ignored SIGINT, so without the `pre_exec` reset the
    /// self-signal below is dropped and the child prints `missed` — and so
    /// would every shell an agent's Bash tool runs.
    #[cfg(unix)]
    #[test]
    fn spawned_child_gets_default_sigint_even_when_the_server_ignores_it() {
        let _ignore = crate::provider::turn::IgnoreSigint::new();
        let folder = std::env::temp_dir().to_string_lossy().into_owned();
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, &folder);

        let spawn: serde_json::Value = serde_json::from_str(
            &runtime.spawn_json(
                "p1",
                &serde_json::json!({
                    "session_id": "s1",
                    "command": "/bin/bash",
                    "args": ["-c", "trap 'echo caught; exit 0' INT\nkill -INT $$\nsleep 1\necho missed"],
                    "cwd": folder,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(spawn["ok"], true, "spawn: {spawn}");

        let line: serde_json::Value = serde_json::from_str(&runtime.read_line_json(
            "p1",
            &serde_json::json!({ "session_id": "s1", "timeout_ms": 5000 }).to_string(),
        ))
        .unwrap();
        assert_eq!(line["line"], "caught", "line: {line}");

        runtime.end_turn("s1");
    }

    #[test]
    fn runtime_write_stdin_round_trips_through_cat() {
        let folder = std::env::temp_dir().to_string_lossy().into_owned();
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, &folder);

        let spawn: serde_json::Value = serde_json::from_str(
            &runtime.spawn_json(
                "p1",
                &serde_json::json!({
                    "session_id": "s1",
                    "command": "/bin/cat",
                    "cwd": folder,
                })
                .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(spawn["ok"], true, "spawn: {spawn}");

        assert!(runtime.write_child_stdin("s1", "via-adapter\n"));
        let via_plugin = runtime.write_stdin_json(
            "p1",
            &serde_json::json!({ "session_id": "s1", "text": "via-plugin\n" }).to_string(),
        );
        assert!(via_plugin.contains("ok"), "write: {via_plugin}");

        let first: serde_json::Value = serde_json::from_str(&runtime.read_line_json(
            "p1",
            &serde_json::json!({ "session_id": "s1", "timeout_ms": 2000 }).to_string(),
        ))
        .unwrap();
        let second: serde_json::Value = serde_json::from_str(&runtime.read_line_json(
            "p1",
            &serde_json::json!({ "session_id": "s1", "timeout_ms": 2000 }).to_string(),
        ))
        .unwrap();
        let got = [
            first["line"].as_str().unwrap_or(""),
            second["line"].as_str().unwrap_or(""),
        ];
        assert!(got.contains(&"via-adapter"), "got {got:?}");
        assert!(got.contains(&"via-plugin"), "got {got:?}");

        runtime.kill_json("p1", r#"{"session_id":"s1"}"#);
        runtime.end_turn("s1");
    }

    #[test]
    fn runtime_spawn_rejects_cwd_outside_session_folder() {
        let folder = std::env::temp_dir().to_string_lossy().into_owned();
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, &folder);
        let err = runtime.spawn_json(
            "p1",
            &serde_json::json!({
                "session_id": "s1",
                "command": "/bin/echo",
                "cwd": "/etc",
            })
            .to_string(),
        );
        assert!(err.contains("cwd must equal"), "got: {err}");
        runtime.end_turn("s1");
    }

    #[test]
    fn runtime_invoke_mcp_refuses_without_plugin_manager() {
        let folder = std::env::temp_dir().to_string_lossy().into_owned();
        let runtime = PluginProviderRuntime::new();
        let _rt = begin_test_turn(&runtime, &folder);
        let out = runtime.invoke_mcp_json(
            "p1",
            r#"{"session_id":"s1","name":"list_models","arguments":{}}"#,
        );
        assert!(out.contains("no plugin manager"), "got: {out}");
        runtime.end_turn("s1");
    }

    /// A stale probe entry is served instantly and refreshed once in the
    /// background — the catalog read never blocks on the CLI again.
    #[test]
    fn probe_cache_serves_stale_and_refreshes_in_background() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CACHE: std::sync::LazyLock<ProbeCache> = std::sync::LazyLock::new(ProbeCache::new);
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        static RELEASED: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
        static RELEASE: std::sync::Condvar = std::sync::Condvar::new();
        fn slow_probe(_: &str) -> String {
            if RUNS.fetch_add(1, Ordering::SeqCst) != 0 {
                let (_released, result) = RELEASE
                    .wait_timeout_while(
                        RELEASED.lock().unwrap(),
                        Duration::from_secs(5),
                        |released| !*released,
                    )
                    .unwrap();
                assert!(!result.timed_out(), "stale read blocked on the refresh");
            }
            "fresh".to_string()
        }

        // Cold: runs inline.
        assert_eq!(CACHE.get("k", slow_probe), "fresh");
        assert_eq!(RUNS.load(Ordering::SeqCst), 1);

        // Age the entry past the TTL (but inside max-stale).
        let old = Instant::now() - PROBE_CACHE_TTL - Duration::from_secs(1);
        CACHE
            .entries
            .lock()
            .unwrap()
            .values
            .insert("k".into(), (old, "stale".into()));

        assert_eq!(CACHE.get("k", slow_probe), "stale");
        assert_eq!(CACHE.get("k", slow_probe), "stale");
        *RELEASED.lock().unwrap() = true;
        RELEASE.notify_all();

        // Exactly one background refresh lands the fresh value.
        let deadline = Instant::now() + Duration::from_secs(5);
        while CACHE.entries.lock().unwrap().values["k"].1 != "fresh" {
            assert!(Instant::now() < deadline, "background refresh never landed");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(RUNS.load(Ordering::SeqCst), 2);
        assert_eq!(CACHE.get("k", slow_probe), "fresh");
    }

    #[test]
    fn probe_cache_sign_in_invalidation_rejects_in_flight_stale_results() {
        use std::sync::Barrier;
        static CACHE: std::sync::LazyLock<ProbeCache> = std::sync::LazyLock::new(ProbeCache::new);
        static STARTED: std::sync::LazyLock<Barrier> = std::sync::LazyLock::new(|| Barrier::new(2));
        static RELEASE: std::sync::LazyLock<Barrier> = std::sync::LazyLock::new(|| Barrier::new(2));
        const INPUT: &str = r#"{"command":"/test/gemini"}"#;
        const OTHER: &str = r#"{"command":"/test/other"}"#;
        fn old_probe(_: &str) -> String {
            STARTED.wait();
            RELEASE.wait();
            "signed-out".into()
        }
        assert_eq!(CACHE.get(OTHER, |_| "unrelated".into()), "unrelated");
        let old = std::thread::spawn(|| CACHE.get(INPUT, old_probe));
        STARTED.wait();
        CACHE.invalidate_command("/test/gemini");
        assert_eq!(
            CACHE.get(INPUT, |_| "authenticated".into()),
            "authenticated"
        );
        RELEASE.wait();
        assert_eq!(old.join().unwrap(), "signed-out");
        assert_eq!(
            CACHE.get(INPUT, |_| panic!("fresh result was replaced")),
            "authenticated"
        );
        assert_eq!(
            CACHE.get(OTHER, |_| panic!("unrelated cache was evicted")),
            "unrelated"
        );
    }

    /// A catalog dump bigger than the old 256 KiB cap comes back whole —
    /// a truncated dump is unparseable and discovery falls back to the seed.
    #[test]
    fn probe_returns_large_catalog_dump_whole() {
        let input = serde_json::json!({
            "command": "sh",
            "args": ["-c", "yes x | head -c 600000"],
        })
        .to_string();
        let out: serde_json::Value = serde_json::from_str(&probe_cli_uncached(&input)).unwrap();
        assert_eq!(
            out["stdout"].as_str().map(str::len),
            Some(600_000),
            "got: {out}"
        );
    }
}

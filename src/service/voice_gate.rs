//! Voice relay gate: decides WHEN a relay (another session's question or
//! turn-end update, see [`crate::service::voice_relay`]) reaches the voice
//! assistant session, so the assistant never talks over the user.
//!
//! Every relay is held here first. Nothing is delivered while
//! - the user is speaking (the browser reports interim speech through
//!   `POST /api/voice/activity`), or
//! - a user utterance was sent and the assistant has not finished answering
//!   it (or a relay turn is still running), or
//! - the assistant's reply is still being read aloud,
//!
//! and never before [`QUIET_GAP`] of silence after any of those. Past the
//! gap, relays about the conversation's current *focus* (the session or
//! project the assistant last messaged, read, created, interrupted, or
//! opened with `show_view`, or the relay it is discussing) are delivered,
//! batched into one turn. Everything else is off-topic: it waits until
//! [`IDLE_RELEASE`] passes with no speech from either side, or until the
//! assistant asks for it with the `voice_queue` tool — and then only one
//! topic (source session) at a time, questions first.
//!
//! A due Assistant-target repeating task ([`enqueue_scheduled`]) is held
//! here too, as a source-less `scheduled` relay, and is always its own
//! topic (focus mode): with no conversation going on (the user hasn't
//! spoken for [`IDLE_RELEASE`]) it goes out at the first quiet gap;
//! mid-conversation it waits like any off-topic relay. Either way it gets a
//! turn to itself, never batched with another topic's relays.
//!
//! Durability: every held relay is a row in `voice_relay_queue` and
//! [`spawn_ticker`] reloads the table at boot, so nothing is lost across a
//! restart. A delivered relay keeps its row, marked `delivered_at`, until
//! the turn that received it ends ([`TurnState`]: a relay queued behind
//! another turn outlives that turn); a row still marked at boot was cut by a
//! restart and is queued again, flagged as repeated — once; cut a second
//! time it is given up on. Held questions have no
//! timeout: a question stays queued until delivered, and is only dropped
//! when it was answered some other way in the meantime (checked at
//! delivery).
//!
//! A relay turn that does not start is retried on a backoff; after
//! [`MAX_START_ATTEMPTS`] the assistant's chat gets a [`RELAY_FAILED_KIND`]
//! event instead (and a scheduled task's run is marked failed). While the
//! assistant's model is on a usage limit, relays stay queued.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::db::Db;
use crate::db::models::{Session, VoiceRelayItem};
use crate::provider::manager::SendOutcome;
use crate::service::mcp_server::ExpertDispatcher;
use crate::state::AppState;
use crate::ws::broadcaster::Broadcaster;

/// Silence (no user speech, no assistant turn or speech) required before
/// any relay is delivered.
pub const QUIET_GAP: Duration = Duration::from_millis(1750);
/// Silence after which off-topic relays are released on their own.
pub const IDLE_RELEASE: Duration = Duration::from_secs(45);
/// A "speaking" report holds relays this long unless refreshed (the client
/// re-reports while interim results keep coming).
const SPEAKING_TTL: Duration = Duration::from_secs(6);
/// Caps a lost "tts_end" report.
const TTS_TTL: Duration = Duration::from_secs(90);
/// Caps a lost turn end: an assistant turn stops holding relays after this.
const BUSY_TTL: Duration = Duration::from_secs(300);
/// How often the ticker re-evaluates held relays.
const TICK: Duration = Duration::from_millis(400);
/// Cap on a relay's one-line summary.
const SUMMARY_CHARS: usize = 120;

/// WS event carrying [`queue_payload`] whenever the held queue changes.
pub const VOICE_QUEUE_EVENT: &str = "voice-queue";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayKind {
    Question,
    Update,
    /// A due Assistant-target repeating task (no source session).
    Scheduled,
}

impl RelayKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RelayKind::Question => "question",
            RelayKind::Update => "update",
            RelayKind::Scheduled => "scheduled",
        }
    }
}

/// `source_name` of a scheduled relay (it has no source session).
const SCHEDULED_SOURCE_NAME: &str = "scheduled task";

/// What the browser reports about the conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    /// The user is talking (interim speech that is not our own echo).
    Speaking,
    /// The user stopped without sending anything.
    Idle,
    /// A user utterance was sent: the assistant owes a reply.
    Sent,
    /// The assistant's reply started being read aloud.
    TtsStart,
    /// Nothing more to read aloud.
    TtsEnd,
}

impl Activity {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "speaking" => Activity::Speaking,
            "idle" => Activity::Idle,
            "sent" => Activity::Sent,
            "tts_start" => Activity::TtsStart,
            "tts_end" => Activity::TtsEnd,
            _ => return None,
        })
    }
}

/// One held relay (in-memory mirror of a `voice_relay_queue` row, plus the
/// source session's context for topic matching).
#[derive(Clone, Debug)]
pub struct Held {
    pub id: String,
    /// `None` only for [`RelayKind::Scheduled`].
    pub source_session_id: Option<String>,
    pub source_name: String,
    pub source_project_id: Option<String>,
    pub source_parent_id: Option<String>,
    pub kind: RelayKind,
    pub question_event_id: Option<String>,
    pub text: String,
    pub summary: String,
    /// When it was first queued; kept whenever the row is written again.
    pub created_at: String,
    /// The repeating-task run a scheduled task belongs to.
    pub run_id: Option<String>,
}

/// The voice conversation's current topic.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Focus {
    session_id: Option<String>,
    parent_id: Option<String>,
    project_id: Option<String>,
}

impl Focus {
    fn of_session(s: &Session) -> Self {
        Focus {
            session_id: Some(s.id.clone()),
            parent_id: s.parent_session_id.clone(),
            project_id: s.project_id.clone(),
        }
    }

    fn of_held(h: &Held) -> Self {
        Focus {
            session_id: h.source_session_id.clone(),
            parent_id: h.source_parent_id.clone(),
            project_id: h.source_project_id.clone(),
        }
    }

    /// The focused session itself, its parent, its subagents, or anything
    /// in the focused project. A scheduled relay is never part of a focus:
    /// it is its own topic (see `decide`).
    fn covers(&self, h: &Held) -> bool {
        if h.kind == RelayKind::Scheduled {
            return false;
        }
        if let Some(f) = &self.session_id
            && (h.source_session_id.as_ref() == Some(f) || h.source_parent_id.as_ref() == Some(f))
        {
            return true;
        }
        if self.parent_id.is_some() && self.parent_id == h.source_session_id {
            return true;
        }
        matches!((&self.project_id, &h.source_project_id), (Some(a), Some(b)) if a == b)
    }
}

/// Turns 2 and 3 of a relay turn that did not start wait this long.
const START_BACKOFF: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(60)];
/// Failed starts after which a relay is given up on ([`RELAY_FAILED_KIND`]).
pub const MAX_START_ATTEMPTS: u32 = 3;
/// After a failed append (nothing reached the chat), wait this long.
const APPEND_RETRY: Duration = Duration::from_secs(5);
/// Session event appended when a relay is given up on. Data `{text, reason}`.
pub const RELAY_FAILED_KIND: &str = "voice-relay-failed";
/// Put after [`crate::service::voice_relay::RELAY_PREFIX`] on a relay whose
/// turn a restart cut short.
const REPEATED_MARK: &str = "(repeated after a restart) ";

/// A relay turn whose `user` event is in the chat but whose turn did not
/// start. Only the start is retried.
struct Stalled {
    items: Vec<Held>,
    text: String,
    /// Failed starts so far.
    attempts: u32,
    retry_at: Instant,
}

/// Where a relay handed to the assistant stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TurnState {
    /// Being handed over: not known yet whether its turn starts now.
    Starting,
    /// In the session's own message queue, behind a running turn. That
    /// turn's end is not this relay's.
    Queued,
    /// Its turn runs: the next turn end is its own.
    Running,
}

struct InFlight {
    held: Held,
    /// The text of the turn it was handed over in; `None` when the
    /// assistant took it inside its own turn ([`take_next`]).
    turn_text: Option<String>,
    state: TurnState,
}

/// Why (and until when) the gate holds relays over a usage limit.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LimitHold {
    /// A relay turn just hit a limit; the hold itself is about to be
    /// recorded ([`note_limit_hold`]).
    Stopped(Instant),
    /// The hold a turn ran into: the model id it was recorded under (the
    /// one the turn actually ran on, account included), and the model
    /// stored on the session at the time.
    Turn {
        model: Option<String>,
        stored: Option<String>,
    },
    /// The session's own model is held, or a turn of it is parked.
    Session,
}

/// The relays a limit stop took back ([`take_limit_requeue`]).
struct LimitRequeue {
    /// Exactly the text of the relay turn, as it was dispatched.
    turn_text: String,
    ids: Vec<String>,
    /// The stopped turn's own end was seen; the next one drops this.
    own_end_seen: bool,
}

/// How long [`LimitHold::Stopped`] waits for the hold to be recorded.
const LIMIT_HOLD_WAIT: Duration = Duration::from_secs(60);

struct Gate {
    queue: Vec<Held>,
    focus: Focus,
    user_active_until: Option<Instant>,
    /// A user utterance or relay turn is being answered since then.
    busy_since: Option<Instant>,
    tts_until: Option<Instant>,
    /// When the user last spoke or sent something: "in a conversation"
    /// while that is within [`IDLE_RELEASE`] (focus mode for scheduled tasks).
    user_spoke_at: Option<Instant>,
    last_activity: Instant,
    /// Last logged hold reason, so a steady hold logs once, not every tick.
    last_reason: Option<&'static str>,
    /// Queue ids last pushed to the Assistant page ([`VOICE_QUEUE_EVENT`]).
    announced: Vec<String>,
    /// Handed to the assistant; their rows go when their turn ends.
    in_flight: Vec<InFlight>,
    /// Rows whose turn ended, deleted on the next tick.
    finished: Vec<String>,
    /// `(id, text)` of rows taken back after a limit stop (or a dropped
    /// session queue): no longer delivered, cleared on the next tick.
    requeued: Vec<(String, String)>,
    stalled: Option<Stalled>,
    /// Hold until then after a failed append.
    retry_at: Option<Instant>,
    /// The assistant is on a usage limit ([`refresh_limits`]).
    limited: Option<LimitHold>,
    limit_requeue: Option<LimitRequeue>,
}

impl Gate {
    fn new(now: Instant) -> Self {
        Gate {
            queue: Vec::new(),
            focus: Focus::default(),
            user_active_until: None,
            busy_since: None,
            tts_until: None,
            user_spoke_at: None,
            // A fresh gate (first use, or after a restart) counts as recent
            // activity: off-topic relays still wait out the idle window.
            last_activity: now,
            last_reason: None,
            announced: Vec::new(),
            in_flight: Vec::new(),
            finished: Vec::new(),
            requeued: Vec::new(),
            stalled: None,
            retry_at: None,
            limited: None,
            limit_requeue: None,
        }
    }

    /// Forget `ids` as in flight (their turn did not start after all).
    fn untrack(&mut self, ids: &[String]) {
        self.in_flight.retain(|f| !ids.contains(&f.held.id));
        self.finished.retain(|id| !ids.contains(id));
    }

    fn track(&mut self, items: &[Held], turn_text: Option<&str>, state: TurnState) {
        self.in_flight.extend(items.iter().map(|h| InFlight {
            held: h.clone(),
            turn_text: turn_text.map(str::to_string),
            state,
        }));
    }

    /// Take the in-flight relays matching `f` out, in order.
    fn take_in_flight(&mut self, f: impl Fn(&InFlight) -> bool) -> Vec<InFlight> {
        let (out, keep) = self.in_flight.drain(..).partition(f);
        self.in_flight = keep;
        out
    }

    /// Back to the head of the queue; their rows are un-marked on the next
    /// tick.
    fn put_back(&mut self, mut back: Vec<Held>) {
        self.requeued
            .extend(back.iter().map(|h| (h.id.clone(), h.text.clone())));
        back.append(&mut self.queue);
        self.queue = back;
    }
}

static GATES: LazyLock<Mutex<HashMap<String, Gate>>> = LazyLock::new(Default::default);

/// Tests that drive [`GATES`] hold this: the map is process-wide and
/// [`tick_at`] evaluates every gate in it, so two tests ticking in parallel
/// (each on its own in-memory DB) would release each other's relays.
#[cfg(test)]
pub(crate) static GATE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn gates() -> std::sync::MutexGuard<'static, HashMap<String, Gate>> {
    GATES.lock().unwrap_or_else(|e| e.into_inner())
}

fn with_gate<R>(voice_id: &str, now: Instant, f: impl FnOnce(&mut Gate) -> R) -> R {
    let mut g = gates();
    f(g.entry(voice_id.to_string())
        .or_insert_with(|| Gate::new(now)))
}

/// Drop `session_id`'s gate and everything it holds: its session was
/// deleted (`routes::sessions::delete_session_core`). No-op for a session
/// that never had one.
pub fn forget(session_id: &str) {
    gates().remove(session_id);
}
/// Record a browser activity report for `voice_id`.
pub fn note_activity(voice_id: &str, activity: Activity) {
    note_activity_at(voice_id, activity, Instant::now());
}

pub fn note_activity_at(voice_id: &str, activity: Activity, now: Instant) {
    with_gate(voice_id, now, |g| {
        g.last_activity = now;
        match activity {
            Activity::Speaking => {
                g.user_active_until = Some(now + SPEAKING_TTL);
                g.user_spoke_at = Some(now);
            }
            Activity::Idle => g.user_active_until = None,
            Activity::Sent => {
                g.user_active_until = None;
                g.busy_since = Some(now);
                g.user_spoke_at = Some(now);
            }
            Activity::TtsStart => g.tts_until = Some(now + TTS_TTL),
            Activity::TtsEnd => g.tts_until = None,
        }
        if activity != Activity::Speaking && !g.queue.is_empty() {
            tracing::info!(voice_session = %voice_id, ?activity, held = g.queue.len(), "voice gate: activity");
        }
    });
}

/// A session's agent turn ended (completed, crashed or limit-stopped). Only
/// matters for voice sessions the gate knows (a no-op map lookup otherwise).
/// The relays that turn received are done: their rows go on the next tick.
pub fn note_turn_end(session_id: &str) {
    note_turn_end_at(session_id, Instant::now());
}

pub fn note_turn_end_at(session_id: &str, now: Instant) {
    if let Some(g) = gates().get_mut(session_id) {
        let done = g.take_in_flight(|f| f.state == TurnState::Running);
        g.finished.extend(done.into_iter().map(|f| f.held.id));
        // A relay queued behind this turn has its own still to come.
        g.busy_since = (!g.in_flight.is_empty()).then_some(now);
        g.last_activity = now;
        match &mut g.limit_requeue {
            Some(r) if !r.own_end_seen => r.own_end_seen = true,
            _ => g.limit_requeue = None,
        }
    }
}

/// A turn with `text` is being dispatched into `session_id`
/// (`SessionManager::send_message_locked`, the one place every turn starts,
/// right before the provider gets it). Relays handed over in that text now
/// have their turn. → their ids, for [`note_dispatch_failed`].
pub fn note_dispatch(session_id: &str, text: &str) -> Vec<String> {
    let mut all = gates();
    let Some(g) = all.get_mut(session_id) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for f in &mut g.in_flight {
        if f.state != TurnState::Running && f.turn_text.as_deref().is_some_and(|t| text.contains(t))
        {
            f.state = TurnState::Running;
            ids.push(f.held.id.clone());
        }
    }
    if !ids.is_empty() {
        g.busy_since = Some(Instant::now());
    }
    ids
}

/// The dispatch [`note_dispatch`] announced failed: those relays are back to
/// waiting in the session's queue.
pub fn note_dispatch_failed(session_id: &str, ids: &[String]) {
    if let Some(g) = gates().get_mut(session_id) {
        for f in &mut g.in_flight {
            if ids.contains(&f.held.id) {
                f.state = TurnState::Queued;
            }
        }
    }
}

/// `session_id`'s message queue was dropped by a hard stop (terminate,
/// cancel): relays that were waiting in it come back to the gate.
pub fn note_queue_dropped(session_id: &str) {
    if let Some(g) = gates().get_mut(session_id) {
        let back = g.take_in_flight(|f| f.state == TurnState::Queued);
        if back.is_empty() {
            return;
        }
        tracing::info!(voice_session = %session_id, count = back.len(), "voice gate: the session's queue was dropped; holding its relays");
        g.last_activity = Instant::now();
        g.put_back(back.into_iter().map(|f| f.held).collect());
    }
}

/// The user removed queued messages of `session_id` by hand: the one with
/// `text`, or all of them. A relay among them is dismissed.
pub fn note_queue_removed(session_id: &str, text: Option<&str>) {
    if let Some(g) = gates().get_mut(session_id) {
        let gone = g.take_in_flight(|f| {
            f.state == TurnState::Queued
                && text.is_none_or(|t| f.turn_text.as_deref().is_some_and(|r| t.contains(r)))
        });
        g.finished.extend(gone.into_iter().map(|f| f.held.id));
    }
}

/// A voice session's turn ended on a usage limit (called before
/// [`note_turn_end`]): the relays it received did not get an answer, so
/// they go back to the head of the queue, where they wait out the hold
/// ([`refresh_limits`]) instead of being replayed by the limit recovery
/// outside the gate. Relays still behind that turn stay in the session's
/// own queue.
pub fn note_limit_stop(session_id: &str) {
    if let Some(g) = gates().get_mut(session_id) {
        let back = g.take_in_flight(|f| f.state == TurnState::Running);
        if back.is_empty() {
            return;
        }
        tracing::info!(voice_session = %session_id, count = back.len(), "voice gate: relay turn hit a usage limit; holding its relays");
        let mut texts: Vec<&str> = Vec::new();
        for t in back.iter().filter_map(|f| f.turn_text.as_deref()) {
            // Every relay of one turn carries that turn's whole text.
            if texts.last() != Some(&t) {
                texts.push(t);
            }
        }
        g.limit_requeue = Some(LimitRequeue {
            turn_text: texts.join("\n\n"),
            ids: back.iter().map(|f| f.held.id.clone()).collect(),
            own_end_seen: false,
        });
        g.put_back(back.into_iter().map(|f| f.held).collect());
        g.limited = Some(LimitHold::Stopped(Instant::now()));
    }
}

/// Whether `text`, the turn of `session_id` a limit just stopped, is exactly
/// the relay turn whose relays [`note_limit_stop`] took back (then the limit
/// recovery must not park it too). When it carried more than relays (the
/// user's own words, queued together) it is parked whole, so the relays in
/// it leave the gate's queue again and wait for that turn. Asked once.
pub fn take_limit_requeue(session_id: &str, text: &str) -> bool {
    let mut all = gates();
    let Some(g) = all.get_mut(session_id) else {
        return false;
    };
    let Some(r) = g.limit_requeue.take() else {
        return false;
    };
    if !r.turn_text.is_empty() && r.turn_text == text {
        return true;
    }
    let (parked, keep): (Vec<Held>, Vec<Held>) = g
        .queue
        .drain(..)
        .partition(|h| r.ids.contains(&h.id) && text.contains(&h.text));
    g.queue = keep;
    for h in &parked {
        g.track(std::slice::from_ref(h), Some(&h.text), TurnState::Queued);
    }
    false
}

/// A turn of `session_id` hit the limit recorded under `model` (the model
/// the turn ran on; `stored` is the one on the session row). Its relays
/// wait until that hold is gone.
pub fn note_limit_hold(session_id: &str, model: Option<&str>, stored: Option<&str>) {
    if let Some(g) = gates().get_mut(session_id) {
        tracing::info!(voice_session = %session_id, ?model, "voice gate: holding relays until the usage limit ends");
        g.limited = Some(LimitHold::Turn {
            model: model.map(str::to_string),
            stored: stored.map(str::to_string),
        });
    }
}

/// What the gate knows about the conversation right now — read by the
/// Assistant's auto-clear (`service::assistant_memory::lifecycle`), which
/// must never clear over the user, a reply being read aloud, or a relay it
/// still owes the user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversationState {
    pub user_speaking: bool,
    pub tts_playing: bool,
    /// A user utterance or relay turn is still being answered.
    pub answering: bool,
    /// `(source session, source project)` of every held relay.
    pub held: Vec<(Option<String>, Option<String>)>,
}

pub fn conversation_state(voice_id: &str) -> ConversationState {
    conversation_state_at(voice_id, Instant::now())
}

pub fn conversation_state_at(voice_id: &str, now: Instant) -> ConversationState {
    gates()
        .get(voice_id)
        .map(|g| ConversationState {
            user_speaking: g.user_active_until.is_some_and(|t| now < t),
            tts_playing: g.tts_until.is_some_and(|t| now < t),
            answering: g.busy_since.is_some_and(|t| now < t + BUSY_TTL),
            held: g
                .stalled
                .iter()
                .flat_map(|s| s.items.iter())
                .chain(g.queue.iter())
                .map(|h| (h.source_session_id.clone(), h.source_project_id.clone()))
                .collect(),
        })
        .unwrap_or_default()
}
/// The voice assistant turned to `session_id` (messaged, read, created,
/// interrupted, or opened it).
pub async fn focus_session(db: &Db, voice_id: &str, session_id: &str) {
    let Ok(Some(s)) = db.get_session(session_id).await else {
        return;
    };
    let focus = Focus::of_session(&s);
    tracing::info!(voice_session = %voice_id, focus = %s.name, "voice gate: focus -> session");
    with_gate(voice_id, Instant::now(), |g| g.focus = focus);
}

/// The voice assistant opened a project (or a card in it).
pub fn focus_project(voice_id: &str, project_id: &str) {
    tracing::info!(voice_session = %voice_id, project_id, "voice gate: focus -> project");
    with_gate(voice_id, Instant::now(), |g| {
        g.focus = Focus {
            session_id: None,
            parent_id: None,
            project_id: Some(project_id.to_string()),
        }
    });
}

fn summarize(s: &str) -> String {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > SUMMARY_CHARS {
        let cut: String = line.chars().take(SUMMARY_CHARS).collect();
        format!("{cut}\u{2026}")
    } else {
        line
    }
}

/// `source` is `None` only for a `scheduled` row.
fn held_from(item: &VoiceRelayItem, source: Option<&Session>) -> Held {
    let kind = match item.kind.as_str() {
        "question" => RelayKind::Question,
        "scheduled" => RelayKind::Scheduled,
        _ => RelayKind::Update,
    };
    let source_name = match source {
        Some(s) => s.name.clone(),
        None => item
            .source_name
            .clone()
            .unwrap_or_else(|| SCHEDULED_SOURCE_NAME.to_string()),
    };
    Held {
        id: item.id.clone(),
        source_session_id: source.map(|s| s.id.clone()),
        source_name,
        source_project_id: source.and_then(|s| s.project_id.clone()),
        source_parent_id: source.and_then(|s| s.parent_session_id.clone()),
        kind,
        question_event_id: item.question_event_id.clone(),
        text: item.text.clone(),
        summary: item.summary.clone(),
        created_at: item.created_at.clone(),
        run_id: item.run_id.clone(),
    }
}

/// Persist `item` (best effort) and hold it in memory.
async fn hold(db: &Db, item: VoiceRelayItem, source: Option<&Session>) {
    let voice_id = item.voice_session_id.clone();
    if let Err(e) = db.insert_voice_relay(item.clone()).await {
        // Still hold it in memory: losing it now would be worse than
        // losing it only on a restart.
        tracing::warn!(voice_session = %voice_id, "voice gate: persisting relay failed: {e}");
    }
    let held = held_from(&item, source);
    tracing::info!(
        voice_session = %voice_id,
        source = %held.source_name,
        kind = held.kind.as_str(),
        "voice gate: relay queued"
    );
    with_gate(&voice_id, Instant::now(), |g| g.queue.push(held));
}

/// Hold a relay for `voice_id` (persisted first, so a restart keeps it).
/// `summary_source` is the text the one-line summary is cut from.
pub async fn enqueue(
    db: &Db,
    voice_id: &str,
    source: &Session,
    kind: RelayKind,
    question_event_id: Option<&str>,
    text: &str,
    summary_source: &str,
) {
    if let Some(qid) = question_event_id {
        let dup = gates().get(voice_id).is_some_and(|g| {
            g.queue
                .iter()
                .any(|h| h.question_event_id.as_deref() == Some(qid))
        });
        if dup {
            return;
        }
    }
    let item = VoiceRelayItem {
        id: uuid::Uuid::new_v4().to_string(),
        voice_session_id: voice_id.to_string(),
        source_session_id: Some(source.id.clone()),
        kind: kind.as_str().to_string(),
        question_event_id: question_event_id.map(str::to_string),
        text: text.to_string(),
        summary: summarize(summary_source),
        created_at: chrono::Utc::now().to_rfc3339(),
        delivered_at: None,
        source_name: None,
        run_id: None,
    };
    hold(db, item, Some(source)).await;
}

/// Hold a due Assistant-target repeating task for `voice_id`. It has no
/// source session: it is delivered at the next quiet gap whatever the
/// focus (the user asked for it at this time), never over the user.
/// `run_id` is the run-history row, marked failed if the relay never starts.
/// Takes the voice-sessions lock the assistant was looked up under, so that
/// assistant can't be deleted in between (`routes::assistants::remove`).
pub(crate) async fn enqueue_scheduled(
    _lock: &crate::routes::voice::VoiceSessionsLock,
    db: &Db,
    voice_id: &str,
    text: &str,
    summary_source: &str,
    run_id: Option<&str>,
) {
    let item = VoiceRelayItem {
        id: uuid::Uuid::new_v4().to_string(),
        voice_session_id: voice_id.to_string(),
        source_session_id: None,
        kind: RelayKind::Scheduled.as_str().to_string(),
        question_event_id: None,
        text: text.to_string(),
        summary: summarize(summary_source),
        created_at: chrono::Utc::now().to_rfc3339(),
        delivered_at: None,
        source_name: None,
        run_id: run_id.map(str::to_string),
    };
    hold(db, item, None).await;
}

/// Hold a task another assistant (`from_name`) handed to `voice_id`. Like a
/// scheduled task it has no source session — so deleting the sender does
/// not take it along — and is its own topic; the sender's name is kept.
pub async fn enqueue_handoff(
    db: &Db,
    voice_id: &str,
    from_name: &str,
    text: &str,
    summary_source: &str,
) {
    let item = VoiceRelayItem {
        id: uuid::Uuid::new_v4().to_string(),
        voice_session_id: voice_id.to_string(),
        source_session_id: None,
        kind: RelayKind::Scheduled.as_str().to_string(),
        question_event_id: None,
        text: text.to_string(),
        summary: summarize(summary_source),
        created_at: chrono::Utc::now().to_rfc3339(),
        delivered_at: None,
        source_name: Some(from_name.to_string()),
        run_id: None,
    };
    hold(db, item, None).await;
}

/// Pending relays for `voice_id`, in queue order: a relay turn waiting for
/// a retried start first, then the held queue.
pub fn list(voice_id: &str) -> Vec<Held> {
    gates()
        .get(voice_id)
        .map(|g| {
            g.stalled
                .iter()
                .flat_map(|s| s.items.iter())
                .chain(g.queue.iter())
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// `{count, items: [{id, kind, summary, source_name, source_session_id,
/// question_id}]}` — the held queue as the Assistant page shows it
/// (`GET /api/voice/queue` and the [`VOICE_QUEUE_EVENT`] payload).
pub fn queue_payload(voice_id: &str) -> serde_json::Value {
    let items: Vec<serde_json::Value> = list(voice_id)
        .iter()
        .map(|h| {
            serde_json::json!({
                "id": h.id,
                "kind": h.kind.as_str(),
                "summary": h.summary,
                "source_name": h.source_name,
                "source_session_id": h.source_session_id,
                "question_id": h.question_event_id,
            })
        })
        .collect();
    serde_json::json!({ "count": items.len(), "items": items })
}

/// Push [`queue_payload`] for every gate whose queue changed since the last
/// push. Called at the end of every tick, so enqueue, delivery, and
/// `voice_queue next` all reach the page within one [`TICK`].
fn announce_changes(broadcaster: &Broadcaster) {
    let changed: Vec<String> = {
        let mut all = gates();
        all.iter_mut()
            .filter_map(|(voice_id, g)| {
                let ids: Vec<String> = g
                    .stalled
                    .iter()
                    .flat_map(|s| s.items.iter())
                    .chain(g.queue.iter())
                    .map(|h| h.id.clone())
                    .collect();
                (ids != g.announced).then(|| {
                    g.announced = ids;
                    voice_id.clone()
                })
            })
            .collect()
    };
    for voice_id in changed {
        broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
            event_type: VOICE_QUEUE_EVENT.into(),
            data: queue_payload(&voice_id),
            session_id: voice_id,
        });
    }
}

/// Drop the held relay carrying question `question_event_id` (the user
/// snoozed it). `true` when one was held.
pub async fn drop_question(db: &Db, voice_id: &str, question_event_id: &str) -> bool {
    let removed: Vec<String> = with_gate(voice_id, Instant::now(), |g| {
        let (gone, keep): (Vec<Held>, Vec<Held>) = g
            .queue
            .drain(..)
            .partition(|h| h.question_event_id.as_deref() == Some(question_event_id));
        g.queue = keep;
        gone.into_iter().map(|h| h.id).collect()
    });
    if removed.is_empty() {
        return false;
    }
    if let Err(e) = db.delete_voice_relays(removed).await {
        tracing::warn!(voice_session = %voice_id, "voice gate: deleting snoozed relay failed: {e}");
    }
    true
}

/// The user tapped "N updates waiting": the next topic group, delivered as
/// one relay turn right away (the same text `voice_queue next` hands the
/// assistant). → how many relays were delivered; `Err` when the turn could
/// not be started, in which case they stay queued (and are retried).
pub async fn release_next(
    db: &Db,
    broadcaster: &Broadcaster,
    dispatcher: Option<&dyn ExpertDispatcher>,
    voice_id: &str,
) -> anyhow::Result<usize> {
    let items = take_group(db, voice_id).await;
    if items.is_empty() {
        return Ok(0);
    }
    // The relay turn is an assistant turn: hold the rest until it ends. Not
    // the user speaking, so only the busy marker (no `user_spoke_at`).
    let now = Instant::now();
    with_gate(voice_id, now, |g| {
        g.busy_since = Some(now);
        g.last_activity = now;
    });
    dispatch(db, broadcaster, dispatcher, voice_id, items, now)
        .await
        .map_err(|e| anyhow::anyhow!("couldn't deliver the relay to the Assistant: {e}"))
}

/// Hand `items` to the assistant as one relay turn. The rows stay (marked
/// delivered) until that turn ends. On a failure the gate is freed and the
/// relays are kept: back at the head of the queue when nothing reached the
/// chat, or as the [`Stalled`] turn whose start is retried on a backoff.
/// → how many were handed over, or the error.
async fn dispatch(
    db: &Db,
    broadcaster: &Broadcaster,
    dispatcher: Option<&dyn ExpertDispatcher>,
    voice_id: &str,
    items: Vec<Held>,
    now: Instant,
) -> Result<usize, String> {
    use crate::service::voice_relay::Delivery;
    let text = items
        .iter()
        .map(|h| h.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let ids: Vec<String> = items.iter().map(|h| h.id.clone()).collect();
    // Tracked before the start: a fast turn may end before `deliver` returns.
    with_gate(voice_id, now, |g| {
        g.track(&items, Some(&text), TurnState::Starting)
    });
    match crate::service::voice_relay::deliver(db, broadcaster, dispatcher, voice_id, &text).await {
        d @ (Delivery::Started | Delivery::Queued) => {
            let queued = matches!(d, Delivery::Queued);
            // Nobody watching the Assistant? Tell their browser (web push).
            crate::service::push::notify_assistant_relays(&items);
            handed_over(db, voice_id, ids, queued).await;
            Ok(items.len())
        }
        Delivery::Gone => {
            with_gate(voice_id, now, |g| g.untrack(&ids));
            if let Err(e) = db.delete_voice_relays(ids).await {
                tracing::warn!(voice_session = %voice_id, "voice gate: deleting relays of a deleted session failed: {e}");
            }
            Ok(0)
        }
        Delivery::NotAppended(e) => {
            with_gate(voice_id, now, |g| {
                g.untrack(&ids);
                g.busy_since = None;
                g.retry_at = Some(now + APPEND_RETRY);
                let mut back = items;
                back.append(&mut g.queue);
                g.queue = back;
            });
            Err(e)
        }
        Delivery::NotStarted(e) => {
            with_gate(voice_id, now, |g| {
                g.untrack(&ids);
                g.busy_since = None;
                match &mut g.stalled {
                    // Another turn is already waiting for its start: retry
                    // both together.
                    Some(s) => {
                        s.items.extend(items);
                        s.text = format!("{}\n\n{}", s.text, text);
                    }
                    None => {
                        g.stalled = Some(Stalled {
                            items,
                            text,
                            attempts: 1,
                            retry_at: now + START_BACKOFF[0],
                        })
                    }
                }
            });
            Err(e)
        }
    }
}

/// `ids` reached the voice session: their turn started, or (`queued`) waits
/// behind a running one. Marks their rows delivered.
async fn handed_over(db: &Db, voice_id: &str, ids: Vec<String>, queued: bool) {
    with_gate(voice_id, Instant::now(), |g| {
        for f in &mut g.in_flight {
            if f.state == TurnState::Starting && ids.contains(&f.held.id) {
                f.state = if queued {
                    TurnState::Queued
                } else {
                    TurnState::Running
                };
            }
        }
    });
    let at = chrono::Utc::now().to_rfc3339();
    if let Err(e) = db.mark_voice_relays_delivered(ids.clone(), at).await {
        tracing::warn!(voice_session = %voice_id, "voice gate: marking delivered relays failed: {e}");
    }
    if !queued {
        return;
    }
    // A hard stop may have dropped the session's queue before the relays
    // were known to be in it. (A drain marks them running before it removes
    // their row, so a missing row of a still queued relay means dropped.)
    if let Ok(rows) = db.list_queued_messages(voice_id).await {
        with_gate(voice_id, Instant::now(), |g| {
            let lost = g.take_in_flight(|f| {
                f.state == TurnState::Queued
                    && ids.contains(&f.held.id)
                    && !rows
                        .iter()
                        .any(|r| f.turn_text.as_deref().is_some_and(|t| r.text.contains(t)))
            });
            g.put_back(lost.into_iter().map(|f| f.held).collect());
        });
    }
}

/// Retry the start of every [`Stalled`] relay turn that is due; give up on
/// one after [`MAX_START_ATTEMPTS`] failed starts.
async fn retry_stalled(
    db: &Db,
    broadcaster: &Broadcaster,
    dispatcher: Option<&dyn ExpertDispatcher>,
    now: Instant,
) {
    let due: Vec<(String, Stalled)> = {
        let mut all = gates();
        all.iter_mut()
            .filter_map(|(voice_id, g)| {
                let ready = g.limited.is_none()
                    && g.busy_since.is_none_or(|t| now >= t + BUSY_TTL)
                    && g.stalled.as_ref().is_some_and(|s| now >= s.retry_at);
                if !ready {
                    return None;
                }
                let s = g.stalled.take()?;
                g.busy_since = Some(now);
                g.track(&s.items, Some(&s.text), TurnState::Starting);
                Some((voice_id.clone(), s))
            })
            .collect()
    };
    for (voice_id, mut s) in due {
        let ids: Vec<String> = s.items.iter().map(|h| h.id.clone()).collect();
        match crate::service::voice_relay::restart(dispatcher, &voice_id, &s.text).await {
            Ok(outcome) => {
                tracing::info!(voice_session = %voice_id, attempt = s.attempts + 1, "voice gate: relay turn started on retry");
                let queued = outcome == SendOutcome::Queued;
                handed_over(db, &voice_id, ids, queued).await;
            }
            Err(e) => {
                s.attempts += 1;
                tracing::warn!(voice_session = %voice_id, attempts = s.attempts, "voice gate: relay turn still did not start: {e}");
                let give_up = s.attempts >= MAX_START_ATTEMPTS;
                let items = with_gate(&voice_id, now, |g| {
                    g.untrack(&ids);
                    g.busy_since = None;
                    if give_up {
                        return Some(std::mem::take(&mut s.items));
                    }
                    let wait =
                        START_BACKOFF[(s.attempts as usize - 1).min(START_BACKOFF.len() - 1)];
                    s.retry_at = now + wait;
                    g.stalled = Some(Stalled {
                        items: std::mem::take(&mut s.items),
                        text: std::mem::take(&mut s.text),
                        attempts: s.attempts,
                        retry_at: s.retry_at,
                    });
                    None
                });
                if let Some(items) = items {
                    give_up_on(db, broadcaster, &voice_id, items, &e.to_string()).await;
                }
            }
        }
    }
}

/// A relay turn never started (or restarts cut it twice): tell the user in
/// the assistant's chat ([`RELAY_FAILED_KIND`]), mark a scheduled task's run
/// failed, and drop the rows.
async fn give_up_on(
    db: &Db,
    broadcaster: &Broadcaster,
    voice_id: &str,
    items: Vec<Held>,
    reason: &str,
) {
    for h in &items {
        tracing::error!(voice_session = %voice_id, source = %h.source_name, "voice gate: giving up on a relay: {reason}");
        let data = serde_json::json!({ "text": h.summary, "reason": reason });
        match db
            .append_event(voice_id, RELAY_FAILED_KIND, data.clone())
            .await
        {
            Ok(ev) => broadcaster.broadcast(crate::ws::broadcaster::WsEvent {
                event_type: "event".into(),
                session_id: voice_id.to_string(),
                data: serde_json::json!({
                    "id": ev.id,
                    "seq": ev.seq,
                    "ts": ev.ts,
                    "kind": ev.kind,
                    "data": data,
                }),
            }),
            Err(e) => {
                tracing::warn!(voice_session = %voice_id, "voice gate: appending {RELAY_FAILED_KIND} failed: {e}")
            }
        }
        if let Some(run_id) = h.run_id.as_deref()
            && let Err(e) = db.fail_repeating_task_run(run_id, reason).await
        {
            tracing::warn!(
                run_id,
                "voice gate: marking the task run failed failed: {e}"
            );
        }
    }
    let ids = items.into_iter().map(|h| h.id).collect();
    if let Err(e) = db.delete_voice_relays(ids).await {
        tracing::warn!(voice_session = %voice_id, "voice gate: deleting given-up relays failed: {e}");
    }
}

/// `(source session, whether it holds a question)` groups in release order:
/// sources with a question first, then by first arrival.
fn topic_order(queue: &[Held]) -> Vec<Option<String>> {
    let mut sources: Vec<(Option<String>, bool, usize)> = Vec::new();
    for (i, h) in queue.iter().enumerate() {
        match sources.iter_mut().find(|s| s.0 == h.source_session_id) {
            Some(s) => s.1 |= h.kind == RelayKind::Question,
            None => sources.push((
                h.source_session_id.clone(),
                h.kind == RelayKind::Question,
                i,
            )),
        }
    }
    sources.sort_by_key(|s| (!s.1, s.2));
    sources.into_iter().map(|s| s.0).collect()
}

/// Questions first, otherwise queue order.
fn questions_first(mut items: Vec<Held>) -> Vec<Held> {
    items.sort_by_key(|h| h.kind != RelayKind::Question);
    items
}

enum Decision {
    Hold(&'static str),
    /// Deliver these (removed from the queue); `topic` becomes the focus.
    Deliver {
        items: Vec<Held>,
        topic: Option<Focus>,
        why: &'static str,
    },
}

fn decide(g: &mut Gate, now: Instant) -> Decision {
    if g.limited.is_some() {
        return Decision::Hold("the assistant's model is on a usage limit");
    }
    if g.stalled.is_some() {
        return Decision::Hold("a relay turn did not start; retrying it first");
    }
    if g.retry_at.is_some_and(|t| now < t) {
        return Decision::Hold("retrying a failed delivery");
    }
    if g.user_active_until.is_some_and(|t| now < t) {
        return Decision::Hold("user is speaking");
    }
    if g.busy_since.is_some_and(|t| now < t + BUSY_TTL) {
        return Decision::Hold("assistant is answering");
    }
    if g.tts_until.is_some_and(|t| now < t) {
        return Decision::Hold("assistant is speaking");
    }
    let quiet = now.saturating_duration_since(g.last_activity);
    if quiet < QUIET_GAP {
        return Decision::Hold("waiting for a quiet gap");
    }
    let (on, off): (Vec<Held>, Vec<Held>) = g.queue.drain(..).partition(|h| g.focus.covers(h));
    g.queue = off;
    if !on.is_empty() {
        return Decision::Deliver {
            items: questions_first(on),
            topic: None,
            why: "on-topic",
        };
    }
    // Focus mode: a due scheduled task is its own topic. It goes out at the
    // first quiet gap only when the user isn't in a conversation (no speech
    // for IDLE_RELEASE); mid-conversation it waits like any other off-topic
    // relay, and it is never folded into another topic's turn.
    let conversing = g
        .user_spoke_at
        .is_some_and(|t| now.saturating_duration_since(t) < IDLE_RELEASE);
    if !conversing && let Some(i) = g.queue.iter().position(|h| h.kind == RelayKind::Scheduled) {
        let one = g.queue.remove(i);
        return Decision::Deliver {
            items: vec![one],
            topic: None,
            why: "scheduled, no conversation going on",
        };
    }
    if quiet < IDLE_RELEASE {
        return Decision::Hold("off-topic: waiting for idle or voice_queue next");
    }
    match take_topic(&mut g.queue) {
        Some((items, topic)) => Decision::Deliver {
            items,
            topic: Some(topic),
            why: "off-topic, released after idle",
        },
        None => Decision::Hold("empty"),
    }
}

/// Remove the next topic group (one source session) from `queue`. Scheduled
/// relays have no source session; each is its own topic, one per turn.
fn take_topic(queue: &mut Vec<Held>) -> Option<(Vec<Held>, Focus)> {
    let source = topic_order(queue).into_iter().next()?;
    if source.is_none() {
        let i = queue.iter().position(|h| h.source_session_id.is_none())?;
        let one = queue.remove(i);
        let topic = Focus::of_held(&one);
        return Some((vec![one], topic));
    }
    let (group, rest): (Vec<Held>, Vec<Held>) =
        queue.drain(..).partition(|h| h.source_session_id == source);
    *queue = rest;
    let topic = Focus::of_held(&group[0]);
    Some((questions_first(group), topic))
}
/// Drop questions answered some other way while held. Deletes their rows.
async fn still_relevant(db: &Db, items: Vec<Held>) -> Vec<Held> {
    let mut out = Vec::with_capacity(items.len());
    let mut stale = Vec::new();
    for h in items {
        if let (RelayKind::Question, Some(qid), Some(source)) = (
            h.kind,
            h.question_event_id.as_deref(),
            h.source_session_id.as_deref(),
        ) {
            let pending = crate::service::questions::pending_question_events(db, source)
                .await
                .map(|p| p.iter().any(|e| e.id == qid))
                // A failed scan must not lose the question.
                .unwrap_or(true);
            if !pending {
                tracing::info!(source = %h.source_name, question_id = qid, "voice gate: dropping held question answered elsewhere");
                stale.push(h.id.clone());
                continue;
            }
        }
        out.push(h);
    }
    if let Err(e) = db.delete_voice_relays(stale).await {
        tracing::warn!("voice gate: deleting stale relays failed: {e}");
    }
    out
}

/// Write what turn ends and limit stops decided since the last tick: rows
/// whose turn ended go, rows taken back are no longer marked delivered.
async fn flush_row_changes(db: &Db) {
    let (finished, requeued): (Vec<String>, Vec<(String, String)>) = {
        let mut all = gates();
        let mut f = Vec::new();
        let mut r = Vec::new();
        for g in all.values_mut() {
            f.append(&mut g.finished);
            r.append(&mut g.requeued);
        }
        (f, r)
    };
    if let Err(e) = db.delete_voice_relays(finished).await {
        tracing::warn!("voice gate: deleting answered relays failed: {e}");
    }
    for (id, text) in requeued {
        if let Err(e) = db.requeue_voice_relay(id, text).await {
            tracing::warn!("voice gate: un-marking a held-back relay failed: {e}");
        }
    }
}

/// Evaluate every voice session's held relays and deliver what is due.
pub async fn tick(db: &Db, broadcaster: &Broadcaster, dispatcher: Option<&dyn ExpertDispatcher>) {
    tick_at(db, broadcaster, dispatcher, Instant::now()).await;
}

pub async fn tick_at(
    db: &Db,
    broadcaster: &Broadcaster,
    dispatcher: Option<&dyn ExpertDispatcher>,
    now: Instant,
) {
    flush_row_changes(db).await;
    retry_stalled(db, broadcaster, dispatcher, now).await;
    let mut due: Vec<(String, Vec<Held>, &'static str)> = Vec::new();
    {
        let mut all = gates();
        for (voice_id, g) in all.iter_mut() {
            if g.queue.is_empty() {
                g.last_reason = None;
                continue;
            }
            match decide(g, now) {
                Decision::Hold(reason) => {
                    if g.last_reason != Some(reason) {
                        tracing::info!(voice_session = %voice_id, held = g.queue.len(), reason, "voice gate: holding relays");
                        g.last_reason = Some(reason);
                    }
                }
                Decision::Deliver { items, topic, why } => {
                    if let Some(topic) = topic {
                        g.focus = topic;
                    }
                    // The relay turn is an assistant turn: hold the rest
                    // until it ends.
                    g.busy_since = Some(now);
                    g.last_activity = now;
                    g.last_reason = None;
                    g.retry_at = None;
                    due.push((voice_id.clone(), items, why));
                }
            }
        }
    }
    for (voice_id, items, why) in due {
        let items = still_relevant(db, items).await;
        if items.is_empty() {
            // Nothing left to say: don't hold the rest behind a turn that
            // never starts.
            with_gate(&voice_id, now, |g| {
                g.busy_since = None;
                g.last_activity = now;
            });
            continue;
        }
        let sources: Vec<&str> = items.iter().map(|h| h.source_name.as_str()).collect();
        tracing::info!(voice_session = %voice_id, count = items.len(), ?sources, why, "voice gate: releasing relays");
        let _ = dispatch(db, broadcaster, dispatcher, &voice_id, items, now).await;
    }
    announce_changes(broadcaster);
}

/// The next topic group, taken out of the queue (the current topic's relays
/// first). The group's session becomes the focus. Empty when nothing is
/// queued.
async fn take_group(db: &Db, voice_id: &str) -> Vec<Held> {
    let taken = {
        let mut all = gates();
        let Some(g) = all.get_mut(voice_id) else {
            return Vec::new();
        };
        // Anything on the current topic goes first.
        let (on, off): (Vec<Held>, Vec<Held>) = g.queue.drain(..).partition(|h| g.focus.covers(h));
        g.queue = off;
        if !on.is_empty() {
            questions_first(on)
        } else {
            match take_topic(&mut g.queue) {
                Some((items, topic)) => {
                    g.focus = topic;
                    items
                }
                None => Vec::new(),
            }
        }
    };
    if taken.is_empty() {
        return taken;
    }
    still_relevant(db, taken).await
}

/// `voice_queue next`: take the next topic group now, bypassing the gate
/// (the assistant asked for it, inside its own turn). The rows stay, marked
/// delivered, until that turn ends.
pub async fn take_next(db: &Db, voice_id: &str) -> Vec<Held> {
    let items = take_group(db, voice_id).await;
    if items.is_empty() {
        return items;
    }
    let sources: Vec<&str> = items.iter().map(|h| h.source_name.as_str()).collect();
    tracing::info!(voice_session = %voice_id, count = items.len(), ?sources, "voice gate: released by voice_queue next");
    with_gate(voice_id, Instant::now(), |g| {
        g.track(&items, None, TurnState::Running)
    });
    let ids = items.iter().map(|h| h.id.clone()).collect();
    let at = chrono::Utc::now().to_rfc3339();
    if let Err(e) = db.mark_voice_relays_delivered(ids, at).await {
        tracing::warn!(voice_session = %voice_id, "voice gate: marking released relays failed: {e}");
    }
    items
}

/// `text` flagged as repeated after a restart; `None` when it already is
/// (a restart cut it a second time).
fn repeated(text: &str) -> Option<String> {
    use crate::service::voice_relay::RELAY_PREFIX;
    let rest = text.strip_prefix(RELAY_PREFIX).unwrap_or(text);
    (!rest.starts_with(REPEATED_MARK)).then(|| format!("{RELAY_PREFIX}{REPEATED_MARK}{rest}"))
}

/// Hand everything held for voice session `from` (an assistant being
/// deleted) to voice session `to`, oldest first, and turn the hand-offs
/// `from` sent into source-less ones named `from_name`, so deleting `from`
/// takes none of them along. → how many relays now wait for `to`.
pub async fn move_all(db: &Db, from: &str, to: &str, from_name: &str) -> anyhow::Result<usize> {
    // Rows whose turn just ended are done, not waiting.
    flush_row_changes(db).await;
    let moved = db
        .move_voice_relays(from.to_string(), to.to_string(), from_name.to_string())
        .await?;
    let now = Instant::now();
    let mut all = gates();
    for g in all.values_mut() {
        let stalled = g.stalled.iter_mut().flat_map(|s| s.items.iter_mut());
        for h in g.queue.iter_mut().chain(stalled) {
            if h.source_session_id.as_deref() == Some(from) && h.kind != RelayKind::Question {
                h.source_session_id = None;
                h.source_project_id = None;
                h.source_parent_id = None;
                h.kind = RelayKind::Scheduled;
                h.source_name = from_name.to_string();
            }
        }
    }
    let taken: Vec<Held> = match all.get_mut(from) {
        Some(g) => {
            let mut v: Vec<Held> = g.stalled.take().map(|s| s.items).unwrap_or_default();
            v.extend(g.in_flight.drain(..).map(|f| f.held));
            v.append(&mut g.queue);
            v
        }
        None => Vec::new(),
    };
    let target = all.entry(to.to_string()).or_insert_with(|| Gate::new(now));
    target.queue.extend(taken);
    target.queue.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(moved)
}

/// Reload held relays from the DB (boot). Rows whose source session is gone
/// are deleted. Rows marked delivered were cut by a restart before their
/// turn ended: they are queued again, flagged as repeated (the assistant
/// may have started on them) — or, already flagged, given up on. A relay
/// still in its session's own (durable) message queue is delivered by that
/// queue and only tracked here.
pub async fn load(db: &Db, broadcaster: &Broadcaster) {
    let rows = match db.list_voice_relays().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("voice gate: loading held relays failed: {e}");
            return;
        }
    };
    let mut orphans = Vec::new();
    let mut cut_twice: Vec<(String, Held)> = Vec::new();
    let mut queued: HashMap<String, Vec<String>> = HashMap::new();
    let now = Instant::now();
    for mut row in rows {
        let source = match row.source_session_id.as_deref() {
            // A scheduled relay has no source session.
            None => None,
            Some(id) => match db.get_session(id).await {
                Ok(Some(s)) => Some(s),
                _ => {
                    orphans.push(row.id);
                    continue;
                }
            },
        };
        if !queued.contains_key(&row.voice_session_id) {
            let texts = db
                .list_queued_messages(&row.voice_session_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|m| m.text)
                .collect();
            queued.insert(row.voice_session_id.clone(), texts);
        }
        if queued[&row.voice_session_id]
            .iter()
            .any(|t| t.contains(&row.text))
        {
            let held = held_from(&row, source.as_ref());
            with_gate(&row.voice_session_id, now, |g| {
                g.track(
                    std::slice::from_ref(&held),
                    Some(&held.text),
                    TurnState::Queued,
                );
                g.busy_since = Some(now);
            });
            continue;
        }
        if row.delivered_at.is_some() {
            let Some(text) = repeated(&row.text) else {
                let held = held_from(&row, source.as_ref());
                cut_twice.push((row.voice_session_id, held));
                continue;
            };
            row.text = text;
            row.delivered_at = None;
            if let Err(e) = db
                .requeue_voice_relay(row.id.clone(), row.text.clone())
                .await
            {
                tracing::warn!(voice_session = %row.voice_session_id, "voice gate: re-queuing an interrupted relay failed: {e}");
            }
            tracing::info!(voice_session = %row.voice_session_id, "voice gate: re-queuing a relay a restart cut short");
        }
        let held = held_from(&row, source.as_ref());
        with_gate(&row.voice_session_id, now, |g| {
            if !g.queue.iter().any(|h| h.id == held.id) {
                g.queue.push(held);
            }
        });
    }
    if !orphans.is_empty() {
        let _ = db.delete_voice_relays(orphans).await;
    }
    for (voice_id, held) in cut_twice {
        let reason = "a server restart cut it short twice";
        give_up_on(db, broadcaster, &voice_id, vec![held], reason).await;
    }
    let held: usize = gates().values().map(|g| g.queue.len()).sum();
    if held > 0 {
        tracing::info!(held, "voice gate: reloaded held relays");
    }
}

/// Ticks between two looks at the assistants' usage-limit holds.
const LIMIT_CHECK_EVERY: u32 = 10;

/// Mark the gates of voice sessions on a usage limit, so their relays stay
/// queued instead of each starting (and being parked by) a turn that cannot
/// run. A gate that was told which hold its turn ran into waits for exactly
/// that one (or until the assistant is switched to another model): the
/// session row may name no model, so it can't say.
async fn refresh_limits(state: &Arc<AppState>) {
    let gated: Vec<(String, Option<LimitHold>)> = gates()
        .iter()
        .filter(|(_, g)| !g.queue.is_empty() || g.stalled.is_some() || g.limited.is_some())
        .map(|(id, g)| (id.clone(), g.limited.clone()))
        .collect();
    for (id, known) in gated {
        match &known {
            Some(LimitHold::Stopped(at)) if at.elapsed() < LIMIT_HOLD_WAIT => continue,
            Some(LimitHold::Turn { model, stored }) => {
                let limits = &state.provider_registry.rate_limits;
                let same_model = match state.db.get_session(&id).await {
                    Ok(Some(s)) => s.model == *stored,
                    Ok(None) => false,
                    Err(_) => true,
                };
                if same_model && limits.is_limited(model.as_deref(), chrono::Utc::now()) {
                    continue;
                }
            }
            _ => {}
        }
        let held = crate::provider::limit_recovery::holds_turns_of(state, &id).await;
        let next = held.then_some(LimitHold::Session);
        if let Some(g) = gates().get_mut(&id)
            // Not over a hold reported meanwhile.
            && g.limited == known
            && g.limited != next
        {
            tracing::info!(voice_session = %id, limited = held, "voice gate: usage-limit hold changed");
            g.limited = next;
        }
    }
}

/// Reload the queue and the session links, then re-evaluate the queue
/// every [`TICK`]. Called once from `voice_relay::spawn_listener`.
pub fn spawn_ticker(state: Arc<AppState>) {
    tokio::spawn(async move {
        load(&state.db, &state.broadcaster).await;
        crate::service::voice_relay::load_links(&state.db).await;
        let dispatcher = crate::service::mcp_server::AppExpertDispatcher::new(state.clone());
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut n: u32 = 0;
        loop {
            interval.tick().await;
            if n % LIMIT_CHECK_EVERY == 0 {
                refresh_limits(&state).await;
            }
            n = n.wrapping_add(1);
            tick(&state.db, &state.broadcaster, Some(&dispatcher)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::{NewFolder, NewSession};

    async fn setup() -> (Db, Arc<Broadcaster>) {
        let db = Db::in_memory().unwrap();
        db.create_folder(NewFolder {
            id: "f1".into(),
            name: "f".into(),
            path: "/tmp".into(),
            created_at: "now".into(),
        })
        .await
        .unwrap();
        (db, Broadcaster::new())
    }

    async fn seed(db: &Db, name: &str, voice: bool) -> Session {
        let now = chrono::Utc::now().to_rfc3339();
        db.create_session(NewSession {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.into(),
            folder_id: "f1".into(),
            created_at: now.clone(),
            last_activity: now,
            is_expert: voice,
            expert_kind: voice.then(|| "voice".to_string()),
            user_id: Some("u1".into()),
            ..Default::default()
        })
        .await
        .unwrap()
    }

    async fn delivered(db: &Db, voice_id: &str) -> Vec<String> {
        db.list_events_by_session(voice_id, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "user")
            .filter_map(|e| {
                serde_json::from_str::<serde_json::Value>(&e.data)
                    .ok()?
                    .get("text")?
                    .as_str()
                    .map(str::to_string)
            })
            .collect()
    }

    async fn update(db: &Db, voice: &Session, source: &Session, text: &str) {
        enqueue(db, &voice.id, source, RelayKind::Update, None, text, text).await;
    }

    #[tokio::test]
    async fn on_topic_waits_for_quiet_gap_and_user_speech() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let dev = seed(&db, "dev", false).await;
        focus_session(&db, &voice.id, &dev.id).await;
        let t0 = Instant::now();
        note_activity_at(&voice.id, Activity::Speaking, t0);
        update(&db, &voice, &dev, "[relay] update from dev: done").await;

        // The user is mid-utterance: held.
        tick_at(&db, &bc, None, t0 + Duration::from_secs(2)).await;
        assert!(delivered(&db, &voice.id).await.is_empty());
        // Utterance sent: held while the assistant answers.
        note_activity_at(&voice.id, Activity::Sent, t0 + Duration::from_secs(3));
        tick_at(&db, &bc, None, t0 + Duration::from_secs(10)).await;
        assert!(delivered(&db, &voice.id).await.is_empty());
        // Reply finished, but not yet a quiet gap.
        note_turn_end_at(&voice.id, t0 + Duration::from_secs(11));
        tick_at(&db, &bc, None, t0 + Duration::from_millis(11_500)).await;
        assert!(delivered(&db, &voice.id).await.is_empty());
        // Quiet gap passed: delivered.
        tick_at(&db, &bc, None, t0 + Duration::from_secs(13)).await;
        assert_eq!(
            delivered(&db, &voice.id).await,
            vec!["[relay] update from dev: done"]
        );
        // The row stays, marked delivered, until the turn that got it ends.
        let rows = db.list_voice_relays().await.unwrap();
        assert!(rows.len() == 1 && rows[0].delivered_at.is_some());
        note_turn_end_at(&voice.id, t0 + Duration::from_secs(20));
        tick_at(&db, &bc, None, t0 + Duration::from_secs(21)).await;
        assert!(db.list_voice_relays().await.unwrap().is_empty());
    }

    /// Focus mode: mid-conversation a due scheduled task does not ride along
    /// with the on-topic relay (the MochiMask-check-in-the-PCB-talk bug); it
    /// waits for the idle window and then gets a turn to itself.
    #[tokio::test]
    async fn scheduled_task_waits_out_a_conversation_and_goes_alone() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let pcb = seed(&db, "pcb", false).await;
        focus_session(&db, &voice.id, &pcb.id).await;
        let t0 = Instant::now();
        note_activity_at(&voice.id, Activity::Sent, t0);
        note_turn_end_at(&voice.id, t0 + Duration::from_secs(2));
        enqueue_scheduled(
            &crate::routes::voice::lock_voice_sessions().await,
            &db,
            &voice.id,
            "[relay] scheduled task \"board check\": check the boards",
            "board check",
            None,
        )
        .await;
        update(&db, &voice, &pcb, "[relay] update from pcb: plan ready").await;

        // Quiet gap: only the on-topic update, on its own.
        tick_at(&db, &bc, None, t0 + Duration::from_secs(5)).await;
        assert_eq!(
            delivered(&db, &voice.id).await,
            vec!["[relay] update from pcb: plan ready"]
        );
        // Still within the conversation window: the scheduled task waits.
        note_turn_end_at(&voice.id, t0 + Duration::from_secs(8));
        tick_at(&db, &bc, None, t0 + Duration::from_secs(20)).await;
        assert_eq!(delivered(&db, &voice.id).await.len(), 1);
        // Idle long enough: it goes out alone.
        tick_at(&db, &bc, None, t0 + Duration::from_secs(60)).await;
        let all = delivered(&db, &voice.id).await;
        assert_eq!(all.len(), 2);
        assert_eq!(
            all[1],
            "[relay] scheduled task \"board check\": check the boards"
        );
    }

    #[tokio::test]
    async fn off_topic_is_held_until_idle_one_topic_at_a_time_questions_first() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let a = seed(&db, "alpha", false).await;
        let b = seed(&db, "beta", false).await;
        let focus = seed(&db, "focus", false).await;
        focus_session(&db, &voice.id, &focus.id).await;
        let t0 = Instant::now();
        note_activity_at(&voice.id, Activity::Idle, t0);
        update(&db, &voice, &a, "[relay] update from alpha 1").await;
        update(&db, &voice, &b, "[relay] update from beta").await;
        let q = db
            .append_event(
                &b.id,
                "question",
                serde_json::json!({"questions": [{"question": "Which DB?"}]}),
            )
            .await
            .unwrap();
        enqueue(
            &db,
            &voice.id,
            &b,
            RelayKind::Question,
            Some(&q.id),
            "[relay] question from beta",
            "Which DB?",
        )
        .await;
        update(&db, &voice, &a, "[relay] update from alpha 2").await;

        // Quiet but off-topic: held (and the question never times out).
        tick_at(&db, &bc, None, t0 + Duration::from_secs(30)).await;
        assert!(delivered(&db, &voice.id).await.is_empty());
        assert_eq!(list(&voice.id).len(), 4);

        // Idle long enough: beta's group (it has a question) goes first,
        // batched into one turn, question first.
        tick_at(&db, &bc, None, t0 + Duration::from_secs(46)).await;
        assert_eq!(
            delivered(&db, &voice.id).await,
            vec!["[relay] question from beta\n\n[relay] update from beta"]
        );
        // Alpha stays held behind the relay turn, then waits for idle again.
        let t1 = t0 + Duration::from_secs(50);
        note_turn_end_at(&voice.id, t1);
        tick_at(&db, &bc, None, t1 + Duration::from_secs(5)).await;
        assert_eq!(delivered(&db, &voice.id).await.len(), 1);
        tick_at(&db, &bc, None, t1 + Duration::from_secs(46)).await;
        assert_eq!(
            delivered(&db, &voice.id).await[1],
            "[relay] update from alpha 1\n\n[relay] update from alpha 2"
        );
    }

    #[tokio::test]
    async fn voice_queue_next_releases_the_next_topic_now() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let a = seed(&db, "alpha", false).await;
        let b = seed(&db, "beta", false).await;
        update(&db, &voice, &a, "[relay] alpha").await;
        update(&db, &voice, &b, "[relay] beta").await;

        let first = take_next(&db, &voice.id).await;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].source_name, "alpha");
        // Alpha is now the focus: its next update is on-topic.
        update(&db, &voice, &a, "[relay] alpha again").await;
        let next = take_next(&db, &voice.id).await;
        assert_eq!(next[0].text, "[relay] alpha again");
        assert_eq!(take_next(&db, &voice.id).await[0].source_name, "beta");
        assert!(take_next(&db, &voice.id).await.is_empty());
        // Handed to the model: the rows go when its turn ends, not now.
        assert_eq!(db.list_voice_relays().await.unwrap().len(), 3);
        note_turn_end(&voice.id);
        tick(&db, &bc, None).await;
        assert!(db.list_voice_relays().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn held_relays_survive_a_restart_and_answered_questions_drop() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let a = seed(&db, "alpha", false).await;
        let q = db
            .append_event(
                &a.id,
                "question",
                serde_json::json!({"questions": [{"question": "Which DB?"}]}),
            )
            .await
            .unwrap();
        enqueue(
            &db,
            &voice.id,
            &a,
            RelayKind::Question,
            Some(&q.id),
            "[relay] q",
            "Which DB?",
        )
        .await;
        update(&db, &voice, &a, "[relay] u").await;

        // "Restart": forget the in-memory queue, reload from the DB.
        gates().remove(&voice.id);
        load(&db, &bc).await;
        let held = list(&voice.id);
        assert_eq!(held.len(), 2);
        assert_eq!(held[0].summary, "Which DB?");

        // Answered in the UI meanwhile: the question is dropped, not relayed.
        db.append_event(
            &a.id,
            "question-resolved",
            serde_json::json!({"question_id": q.id, "answers": {"0": "x"}}),
        )
        .await
        .unwrap();
        let next = take_next(&db, &voice.id).await;
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].text, "[relay] u");
    }

    /// Fails every start, counting the attempts.
    #[derive(Default)]
    struct FailingDispatcher {
        calls: std::sync::atomic::AtomicUsize,
    }

    impl ExpertDispatcher for FailingDispatcher {
        fn dispatch_capture<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a>>
        {
            Box::pin(async { Ok(()) })
        }

        fn resume_session<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<SendOutcome>> + Send + 'a>,
        > {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { anyhow::bail!("no model to run it on") })
        }

        fn resume_session_appended<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<SendOutcome>> + Send + 'a>,
        > {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { anyhow::bail!("no model to run it on") })
        }
    }

    /// A relay turn that can't start frees the gate, stays queued, is
    /// retried on a backoff (not every tick) and after three failed starts
    /// becomes a visible `voice-relay-failed` event; a scheduled task's run
    /// is marked failed.
    #[tokio::test]
    async fn a_relay_that_cannot_start_is_retried_then_reported() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let now = chrono::Utc::now().to_rfc3339();
        let task = db
            .create_repeating_task(crate::db::models::NewRepeatingTask {
                id: uuid::Uuid::new_v4().to_string(),
                name: "check in".into(),
                description: String::new(),
                folder_id: "f1".into(),
                prompt: "Say what changed.".into(),
                schedule_kind: "interval".into(),
                schedule_value: r#"{"minutes":60}"#.into(),
                model: None,
                effort: None,
                enabled: true,
                next_run_at: None,
                last_run_at: None,
                created_at: now.clone(),
                updated_at: now.clone(),
                timezone: None,
                target: Some("assistant".into()),
            })
            .await
            .unwrap();
        let run = db
            .create_repeating_task_run(
                crate::db::models::NewRepeatingTaskRun {
                    id: uuid::Uuid::new_v4().to_string(),
                    task_id: task.id.clone(),
                    session_id: Some(voice.id.clone()),
                    started_at: now,
                    status: "spawned".into(),
                    trigger: "manual".into(),
                    detail: None,
                },
                100,
            )
            .await
            .unwrap();
        enqueue_scheduled(
            &crate::routes::voice::lock_voice_sessions().await,
            &db,
            &voice.id,
            "[relay] scheduled task",
            "check in",
            Some(&run.id),
        )
        .await;
        let failing = FailingDispatcher::default();
        let calls = || failing.calls.load(std::sync::atomic::Ordering::SeqCst);
        let t0 = Instant::now();
        note_activity_at(&voice.id, Activity::Idle, t0);

        // First try: in the chat, the turn did not start. Gate free, kept.
        tick_at(&db, &bc, Some(&failing), t0 + Duration::from_secs(2)).await;
        assert_eq!(calls(), 1);
        assert_eq!(delivered(&db, &voice.id).await.len(), 1);
        assert_eq!(list(&voice.id).len(), 1);
        assert!(!conversation_state_at(&voice.id, t0 + Duration::from_secs(2)).answering);
        // Not retried every tick.
        tick_at(&db, &bc, Some(&failing), t0 + Duration::from_secs(5)).await;
        assert_eq!(calls(), 1);
        // Retried on the backoff, start only (no second chat line).
        tick_at(&db, &bc, Some(&failing), t0 + Duration::from_secs(13)).await;
        assert_eq!(calls(), 2);
        assert_eq!(delivered(&db, &voice.id).await.len(), 1);
        assert_eq!(list(&voice.id).len(), 1);
        // Third failure: given up, and the user is told.
        tick_at(&db, &bc, Some(&failing), t0 + Duration::from_secs(80)).await;
        assert_eq!(calls(), 3);
        assert!(list(&voice.id).is_empty());
        assert!(db.list_voice_relays().await.unwrap().is_empty());
        let failed: Vec<_> = db
            .list_events_by_session(&voice.id, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == RELAY_FAILED_KIND)
            .collect();
        assert_eq!(failed.len(), 1);
        let data: serde_json::Value = serde_json::from_str(&failed[0].data).unwrap();
        assert_eq!(data["text"], "check in");
        assert!(data["reason"].as_str().unwrap().contains("no model"));
        let runs = db.list_repeating_task_runs(&task.id, 10).await.unwrap();
        assert_eq!(runs[0].status, "failed");
        assert!(runs[0].detail.as_deref().unwrap().contains("no model"));
        tick_at(&db, &bc, Some(&failing), t0 + Duration::from_secs(200)).await;
        assert_eq!(calls(), 3);
        forget(&voice.id);
    }

    /// A relay whose turn a restart cut short comes back, flagged; one whose
    /// turn ended does not. Tapping "updates waiting" is not the user
    /// speaking.
    #[tokio::test]
    async fn a_relay_cut_by_a_restart_is_repeated_once() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let a = seed(&db, "alpha", false).await;
        update(&db, &voice, &a, "[relay] update from alpha: done").await;
        assert_eq!(release_next(&db, &bc, None, &voice.id).await.unwrap(), 1);
        assert!(gates().get(&voice.id).unwrap().user_spoke_at.is_none());

        // Restart mid-turn.
        gates().remove(&voice.id);
        load(&db, &bc).await;
        let held = list(&voice.id);
        assert_eq!(held.len(), 1);
        assert_eq!(
            held[0].text,
            "[relay] (repeated after a restart) update from alpha: done"
        );
        let rows = db.list_voice_relays().await.unwrap();
        assert!(rows[0].delivered_at.is_none() && rows[0].text == held[0].text);

        // Delivered again, and this time the turn ends: gone for good.
        assert_eq!(release_next(&db, &bc, None, &voice.id).await.unwrap(), 1);
        note_turn_end(&voice.id);
        tick(&db, &bc, None).await;
        gates().remove(&voice.id);
        load(&db, &bc).await;
        assert!(list(&voice.id).is_empty());

        // Cut a second time: not repeated again, the user is told.
        update(&db, &voice, &a, "[relay] update from alpha: again").await;
        for _ in 0..2 {
            assert_eq!(release_next(&db, &bc, None, &voice.id).await.unwrap(), 1);
            gates().remove(&voice.id);
            load(&db, &bc).await;
        }
        assert!(list(&voice.id).is_empty());
        assert!(db.list_voice_relays().await.unwrap().is_empty());
        let events = db.list_events_by_session(&voice.id, None).await.unwrap();
        let failed: Vec<_> = events
            .iter()
            .filter(|e| e.kind == RELAY_FAILED_KIND)
            .collect();
        assert_eq!(failed.len(), 1);
        assert!(failed[0].data.contains("restart"));
        assert!(
            !events
                .iter()
                .any(|e| e.data.matches(REPEATED_MARK).count() > 1)
        );
        forget(&voice.id);
    }

    /// A relay turn stopped by a usage limit goes back into the queue and
    /// is held while the limit stands, then delivered through the gate.
    #[tokio::test]
    async fn a_limit_stopped_relay_waits_in_the_gate() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let a = seed(&db, "alpha", false).await;
        update(&db, &voice, &a, "[relay] alpha").await;
        assert_eq!(release_next(&db, &bc, None, &voice.id).await.unwrap(), 1);

        note_limit_stop(&voice.id);
        note_turn_end(&voice.id);
        assert!(take_limit_requeue(&voice.id, "[relay] alpha"));
        assert!(!take_limit_requeue(&voice.id, "[relay] alpha"));
        assert_eq!(list(&voice.id).len(), 1);
        let t0 = Instant::now();
        tick_at(&db, &bc, None, t0 + Duration::from_secs(120)).await;
        // Held: still one delivery, the row kept and no longer "delivered".
        assert_eq!(delivered(&db, &voice.id).await.len(), 1);
        let rows = db.list_voice_relays().await.unwrap();
        assert!(rows.len() == 1 && rows[0].delivered_at.is_none());
        // The reset: delivered through the gate again.
        with_gate(&voice.id, t0, |g| g.limited = None);
        tick_at(&db, &bc, None, t0 + Duration::from_secs(240)).await;
        assert_eq!(delivered(&db, &voice.id).await.len(), 2);
        forget(&voice.id);
    }

    /// A limit-stopped turn that carried more than the relay is parked whole
    /// (the relay waits in it, not in the gate as well), and a limit stop
    /// nobody asked about does not count for a later turn.
    #[tokio::test]
    async fn only_exactly_the_relay_turn_is_not_parked() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let (db, bc) = setup().await;
        let voice = seed(&db, "Voice", true).await;
        let a = seed(&db, "alpha", false).await;
        let start = || async {
            update(&db, &voice, &a, "[relay] alpha").await;
            assert_eq!(release_next(&db, &bc, None, &voice.id).await.unwrap(), 1);
            note_limit_stop(&voice.id);
            note_turn_end(&voice.id);
        };

        // A later turn, not asked about before it ended.
        start().await;
        note_turn_end(&voice.id);
        assert!(!take_limit_requeue(&voice.id, "[relay] alpha"));
        assert_eq!(list(&voice.id).len(), 1);
        forget(&voice.id);
        db.delete_voice_relays(
            db.list_voice_relays()
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.id)
                .collect(),
        )
        .await
        .unwrap();

        // Another relay turn's text is not this one.
        start().await;
        assert!(!take_limit_requeue(&voice.id, "[relay] something else"));
        assert_eq!(list(&voice.id).len(), 1);
        forget(&voice.id);
        db.delete_voice_relays(
            db.list_voice_relays()
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.id)
                .collect(),
        )
        .await
        .unwrap();

        // Parked together with the user's words: waits there, once.
        start().await;
        let parked = "what's new?\n\n[relay] alpha";
        assert!(!take_limit_requeue(&voice.id, parked));
        assert!(list(&voice.id).is_empty());
        tick(&db, &bc, None).await;
        assert_eq!(db.list_voice_relays().await.unwrap().len(), 1);
        // That turn is replayed and ends: done.
        assert_eq!(note_dispatch(&voice.id, parked).len(), 1);
        note_turn_end(&voice.id);
        tick(&db, &bc, None).await;
        assert!(db.list_voice_relays().await.unwrap().is_empty());
        forget(&voice.id);
    }

    /// A live app (the registry double) with a voice session and a session
    /// that reports to it.
    async fn live(dir: &std::path::Path, model: Option<&str>) -> (Arc<AppState>, Session, Session) {
        let state = crate::auth::middleware::tests::test_state(dir);
        crate::provider::test_double::register_mock_provider(&state.provider_registry).await;
        state
            .db
            .create_folder(NewFolder {
                id: "f1".into(),
                name: "f".into(),
                path: dir.to_string_lossy().into(),
                created_at: "now".into(),
            })
            .await
            .unwrap();
        let voice = seed(&state.db, "Voice", true).await;
        let a = seed(&state.db, "alpha", false).await;
        let set = crate::db::models::UpdateSession {
            model: Some(model.map(str::to_string)),
            ..Default::default()
        };
        state.db.update_session(&voice.id, set).await.unwrap();
        (state, voice, a)
    }

    /// T1 runs on the voice session, the relay is handed over meanwhile.
    async fn relay_behind_a_turn(dir: &std::path::Path) -> (Arc<AppState>, Session) {
        let (state, voice, a) = live(dir, Some("mock:block")).await;
        let d = crate::service::mcp_server::AppExpertDispatcher::new(state.clone());
        d.resume_session(&voice.id, "hello").await.unwrap();
        assert!(state.session_manager.is_running(&voice.id).await);
        update(&state.db, &voice, &a, "[relay] alpha").await;
        release_next(&state.db, &state.broadcaster, Some(&d), &voice.id)
            .await
            .unwrap();
        let queued = state.db.list_queued_messages(&voice.id).await.unwrap();
        assert_eq!(queued.len(), 1);
        (state, voice)
    }

    /// A relay queued behind a running turn outlives that turn (also when a
    /// limit stops it), keeps the gate busy, survives a restart in both
    /// places exactly once, and is done when its own turn ends.
    #[tokio::test]
    async fn a_relay_queued_behind_a_turn_is_done_only_after_its_own() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (state, voice) = relay_behind_a_turn(dir.path()).await;
        let (db, bc) = (&state.db, &state.broadcaster);

        // T1 ends on a limit: the relay stays in the session's queue only.
        note_limit_stop(&voice.id);
        assert!(list(&voice.id).is_empty());
        state.session_manager.cancel_and_wait(&voice.id).await;
        tick(db, bc, None).await;
        assert_eq!(db.list_voice_relays().await.unwrap().len(), 1);
        assert!(conversation_state(&voice.id).answering);

        // Restart here: its own queue delivers it, the gate doesn't too.
        gates().remove(&voice.id);
        load(db, bc).await;
        assert!(list(&voice.id).is_empty());

        // Its own turn, T2.
        crate::worker::orchestrator::drain_queue_for_session(&state, &voice.id)
            .await
            .unwrap();
        assert!(state.session_manager.is_running(&voice.id).await);
        assert!(db.list_queued_messages(&voice.id).await.unwrap().is_empty());
        tick(db, bc, None).await;
        let rows = db.list_voice_relays().await.unwrap();
        assert!(
            rows.len() == 1 && rows[0].delivered_at.is_some(),
            "{rows:?}"
        );
        assert!(conversation_state(&voice.id).answering);

        // The user interrupts T2: done, once.
        state.session_manager.interrupt(&voice.id).await;
        state.session_manager.cancel_and_wait(&voice.id).await;
        // The turn's end reaches the gate from the provider's event task,
        // a moment after the cancel returns.
        for _ in 0..250 {
            if !conversation_state(&voice.id).answering {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(!conversation_state(&voice.id).answering);
        tick(db, bc, None).await;
        assert!(db.list_voice_relays().await.unwrap().is_empty());
        assert!(list(&voice.id).is_empty());
        forget(&voice.id);
    }

    /// A limit stop of the relay's own turn, after it was queued, puts it
    /// back in the gate (and nowhere else).
    #[tokio::test]
    async fn a_relay_stopped_in_its_own_turn_after_waiting_goes_back() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (state, voice) = relay_behind_a_turn(dir.path()).await;
        state.session_manager.cancel_and_wait(&voice.id).await;
        crate::worker::orchestrator::drain_queue_for_session(&state, &voice.id)
            .await
            .unwrap();
        note_limit_stop(&voice.id);
        state.session_manager.cancel_and_wait(&voice.id).await;
        assert!(take_limit_requeue(&voice.id, "[relay] alpha"));
        assert_eq!(list(&voice.id).len(), 1);
        forget(&voice.id);
    }

    /// Terminating the assistant drops its message queue: the relay in it is
    /// held by the gate again. One the user removes by hand is dismissed.
    #[tokio::test]
    async fn a_dropped_session_queue_gives_the_relay_back() {
        let _serial = GATE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (state, voice) = relay_behind_a_turn(dir.path()).await;
        let (db, bc) = (&state.db, &state.broadcaster);
        crate::provider::manager::clear_queued_message(db, bc, &voice.id).await;
        state.session_manager.cancel_and_wait(&voice.id).await;
        assert_eq!(list(&voice.id).len(), 1);
        flush_row_changes(db).await;
        let rows = db.list_voice_relays().await.unwrap();
        assert!(
            rows.len() == 1 && rows[0].delivered_at.is_none(),
            "{rows:?}"
        );
        forget(&voice.id);

        let dir = tempfile::tempdir().unwrap();
        let (state, voice) = relay_behind_a_turn(dir.path()).await;
        note_queue_removed(&voice.id, Some("[relay] alpha"));
        assert!(list(&voice.id).is_empty());
        state.session_manager.cancel_and_wait(&voice.id).await;
        assert!(!conversation_state(&voice.id).answering);
        flush_row_changes(&state.db).await;
        assert!(state.db.list_voice_relays().await.unwrap().is_empty());
        forget(&voice.id);
    }

    /// The hold is recorded under the model the turn really ran on. A
    /// session that names no model must not make the gate think it is over.
    #[tokio::test]
    async fn a_limit_hold_stands_for_a_session_that_names_no_model() {
        use crate::routes::settings::{DEFAULT_MODEL_KEY, SETTINGS_COLLECTION, SETTINGS_NS};
        let _serial = GATE_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (state, voice, a) = live(dir.path(), None).await;
        let default_model = |v: &str| {
            state
                .db
                .plugin_store_put_blocking(
                    SETTINGS_NS,
                    SETTINGS_COLLECTION,
                    DEFAULT_MODEL_KEY,
                    &serde_json::json!({ "model": v }).to_string(),
                )
                .unwrap()
        };
        default_model("mock:block");
        let d = crate::service::mcp_server::AppExpertDispatcher::new(state.clone());
        update(&state.db, &voice, &a, "[relay] alpha").await;
        release_next(&state.db, &state.broadcaster, Some(&d), &voice.id)
            .await
            .unwrap();
        // From here on neither the session nor the settings name the model
        // the turn runs on.
        default_model("default");
        note_limit_stop(&voice.id);
        state.session_manager.cancel_and_wait(&voice.id).await;
        // Before the hold is recorded: not released either.
        refresh_limits(&state).await;
        assert!(gates()[&voice.id].limited.is_some());
        let stop = crate::provider::agent::ProcessCompletion {
            session_id: voice.id.clone(),
            completed: false,
            error: Some("You've hit your weekly limit".into()),
            run_id: state
                .session_manager
                .last_dispatched_turn(&voice.id)
                .await
                .unwrap()
                .run_id,
            error_kind: Some(crate::provider::stream::CrashKind::RateLimit),
            turn_end_only: false,
        };
        crate::provider::limit_recovery::handle_completion(&state, &stop).await;
        let queued = state.db.list_queued_messages(&voice.id).await.unwrap();
        assert!(queued.is_empty(), "parked outside the gate: {queued:?}");
        refresh_limits(&state).await;
        assert!(gates()[&voice.id].limited.is_some());
        let later = Instant::now() + Duration::from_secs(120);
        tick_at(&state.db, &state.broadcaster, None, later).await;
        assert_eq!(delivered(&state.db, &voice.id).await.len(), 1);

        // Another assistant's hold ending changes nothing; this one does.
        let limits = &state.provider_registry.rate_limits;
        limits.clear(Some("claude:opus"));
        refresh_limits(&state).await;
        assert!(gates()[&voice.id].limited.is_some());
        limits.clear(Some("mock:block"));
        refresh_limits(&state).await;
        assert!(gates()[&voice.id].limited.is_none());
        tick_at(&state.db, &state.broadcaster, None, later).await;
        assert_eq!(delivered(&state.db, &voice.id).await.len(), 2);
        forget(&voice.id);
    }
}

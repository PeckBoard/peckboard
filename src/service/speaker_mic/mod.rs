//! Speaker microphones: core holds ONE hub WebSocket per speaker with
//! `mic_enabled`, detects speech, transcribes it, and matches the start of
//! the transcript against every assistant's `wake_phrase`. A match becomes a
//! user turn in that assistant's ONE voice conversation, tagged with the
//! speaker that heard it; that turn's reply plays on that speaker.
//!
//! Interface used by other modules (stable):
//! - [`start`]: boot entry point, skipped under `PECKBOARD_NO_RESUME`.
//! - [`turn_finished`]: the reply path reports the end of a speaker turn's
//!   reply, which opens the follow-up window and sets the ring back.
//! - [`settings`]: the listening settings (pause that ends a phrase,
//!   follow-up window, wrap-up phrases end the conversation).
//!
//! Layout: [`hub`] speaks the speaker's hub protocol, [`vad`] cuts phrases
//! out of the mic stream, [`wake`] matches wake phrases, [`turn_end`] spots
//! unfinished sentences and wrap-ups, [`coordinator`]
//! picks the louder speaker when two hear the same phrase, and [`link`]
//! runs one speaker. The manager here keeps one link per mic-enabled
//! speaker, following the `audio_outputs` table.

mod coordinator;
pub mod health;
mod hub;
mod link;
pub mod settings;
mod turn_end;
mod vad;
mod wake;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::db::models::{Assistant, AudioOutput};
use crate::state::AppState;
use coordinator::Coordinator;
use link::LinkCmd;

/// What the listener needs from the rest of Peckboard; tests swap in fakes.
#[async_trait::async_trait]
pub(crate) trait Backend: Send + Sync + 'static {
    async fn outputs(&self) -> anyhow::Result<Vec<AudioOutput>>;
    /// Loaded fresh for every phrase: wake phrases and colours change.
    async fn assistants(&self) -> anyhow::Result<Vec<Assistant>>;
    /// One phrase of s16le mono 16 kHz audio → its transcript.
    async fn transcribe(&self, pcm: Vec<i16>) -> anyhow::Result<String>;
    /// `assistant`'s voice session id, created when it has none.
    async fn session_for(&self, assistant: &Assistant) -> anyhow::Result<String>;
    /// Send `text` heard on `output_id` to `session_id` as a speaker turn.
    async fn submit(&self, session_id: &str, text: String, output_id: &str) -> anyhow::Result<()>;
    /// The listening settings; read every speaker-list poll.
    async fn listening(&self) -> settings::Listening {
        settings::Listening::default()
    }
}

/// Timings; [`Config::default`] is production.
#[derive(Clone, Debug)]
pub(crate) struct Config {
    /// How often the speaker list is re-read.
    pub poll: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// After a phrase that sounds cut off ("turn off the"), how long the
    /// next phrase may take to start and still be joined to it.
    pub continue_wait: Duration,
    /// After a bare wake phrase, how long the request may take to start.
    pub await_request: Duration,
    /// Longest wait for another speaker hearing the same wake phrase.
    pub arbitration: Duration,
    /// Mic frames stopping this long mid-phrase ends the phrase.
    pub frame_gap: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(5),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            continue_wait: Duration::from_millis(2500),
            await_request: Duration::from_secs(6),
            arbitration: Duration::from_millis(1500),
            frame_gap: Duration::from_millis(500),
        }
    }
}

/// Running links by speaker id, for [`turn_finished`].
static LINKS: LazyLock<Mutex<HashMap<String, mpsc::UnboundedSender<LinkCmd>>>> =
    LazyLock::new(Default::default);

fn links() -> std::sync::MutexGuard<'static, HashMap<String, mpsc::UnboundedSender<LinkCmd>>> {
    LINKS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Boot entry: keep one hub link per mic-enabled speaker, following
/// speaker settings changes. Returns immediately (spawns its own tasks).
pub fn start(state: Arc<AppState>) {
    tokio::spawn(run_manager(
        Arc::new(StateBackend(state)),
        Config::default(),
    ));
}

/// A reply to a speaker turn is done on `audio_output_id`. `spoke` is true
/// when audio reached the speaker (it then sets speaking/idle itself), false
/// when nothing was spoken (send `idle`). Non-blocking; safe to call from
/// any task.
pub fn turn_finished(audio_output_id: &str, session_id: &str, spoke: bool) {
    if let Some(tx) = links().get(audio_output_id) {
        let _ = tx.send(LinkCmd::TurnFinished {
            session_id: session_id.to_string(),
            spoke,
        });
    }
}

/// What a link was started with; a change restarts it.
#[derive(PartialEq, Eq, Clone)]
struct LinkKey {
    kind: String,
    address: String,
    hub_url: Option<String>,
    hub_token: Option<String>,
    allow_public: bool,
}

impl LinkKey {
    fn of(o: &AudioOutput) -> Self {
        Self {
            kind: o.kind.clone(),
            address: o.address.clone(),
            hub_url: o.hub_url.clone(),
            hub_token: o.hub_token.clone(),
            allow_public: o.allow_public_address,
        }
    }
}

struct Running {
    key: LinkKey,
    tx: mpsc::UnboundedSender<LinkCmd>,
    task: tokio::task::JoinHandle<()>,
}

/// Follow the speaker list forever, one link per mic-enabled TCP speaker.
pub(crate) async fn run_manager(backend: Arc<dyn Backend>, cfg: Config) {
    let coord = Coordinator::new(cfg.arbitration);
    let listening = Arc::new(RwLock::new(backend.listening().await));
    let mut running: HashMap<String, Running> = HashMap::new();
    let mut refused: HashSet<String> = HashSet::new();
    loop {
        let now = backend.listening().await;
        *listening.write().unwrap_or_else(|e| e.into_inner()) = now;
        match backend.outputs().await {
            Ok(outputs) => reconcile(
                &backend,
                &coord,
                &listening,
                &cfg,
                &mut running,
                &mut refused,
                outputs,
            ),
            Err(e) => tracing::warn!("speaker mic: loading speakers failed: {e:#}"),
        }
        tokio::time::sleep(cfg.poll).await;
    }
}

fn reconcile(
    backend: &Arc<dyn Backend>,
    coord: &Arc<Coordinator>,
    listening: &Arc<RwLock<settings::Listening>>,
    cfg: &Config,
    running: &mut HashMap<String, Running>,
    refused: &mut HashSet<String>,
    outputs: Vec<AudioOutput>,
) {
    let mut wanted: HashMap<String, AudioOutput> = HashMap::new();
    let mut refused_now: HashSet<String> = HashSet::new();
    for o in outputs {
        if !o.mic_enabled || o.kind != "tcp_pcm" {
            continue;
        }
        if let Err(e) = hub::hub_url(&o) {
            // Warn once per speaker setting, not every poll.
            if refused.insert(format!("{}\n{}\n{:?}", o.id, o.address, o.hub_url)) {
                tracing::warn!(speaker = %o.name, "speaker mic: hub address refused: {e:#}");
            }
            health::hub(&o.id, "failed", Some(format!("Hub address refused: {e:#}")));
            refused_now.insert(o.id.clone());
            continue;
        }
        wanted.insert(o.id.clone(), o);
    }
    // A speaker whose mic was turned off (or deleted) while its hub address
    // was refused has no link to clear its health; forget it here.
    refused.retain(|key| {
        let id = key.split('\n').next().unwrap_or_default();
        let keep = refused_now.contains(id);
        if !keep && !wanted.contains_key(id) {
            health::clear(id);
        }
        keep
    });
    let stale: Vec<String> = running
        .iter()
        .filter(|(id, r)| wanted.get(*id).is_none_or(|o| LinkKey::of(o) != r.key))
        .map(|(id, _)| id.clone())
        .collect();
    for id in stale {
        if let Some(r) = running.remove(&id) {
            stop(&id, r);
        }
    }
    for (id, o) in wanted {
        if running.contains_key(&id) {
            continue;
        }
        tracing::info!(speaker = %o.name, "speaker mic: listening");
        health::hub(&id, "connecting", None);
        let (tx, rx) = mpsc::unbounded_channel();
        let key = LinkKey::of(&o);
        let task = tokio::spawn(link::run(
            o,
            backend.clone(),
            coord.clone(),
            listening.clone(),
            cfg.clone(),
            rx,
        ));
        links().insert(id.clone(), tx.clone());
        running.insert(id, Running { key, tx, task });
    }
}

/// Stop a link: it turns the mics off and closes; abort it if it hangs.
fn stop(id: &str, r: Running) {
    tracing::info!(speaker = %id, "speaker mic: stopped listening");
    health::clear(id);
    {
        let mut map = links();
        if map.get(id).is_some_and(|tx| tx.same_channel(&r.tx)) {
            map.remove(id);
        }
    }
    let _ = r.tx.send(LinkCmd::Stop);
    let mut task = r.task;
    tokio::spawn(async move {
        if tokio::time::timeout(Duration::from_secs(3), &mut task)
            .await
            .is_err()
        {
            task.abort();
        }
    });
}

/// The production backend.
struct StateBackend(Arc<AppState>);

#[async_trait::async_trait]
impl Backend for StateBackend {
    async fn outputs(&self) -> anyhow::Result<Vec<AudioOutput>> {
        self.0.db.list_audio_outputs().await
    }

    async fn assistants(&self) -> anyhow::Result<Vec<Assistant>> {
        self.0.db.list_assistants().await
    }

    async fn transcribe(&self, pcm: Vec<i16>) -> anyhow::Result<String> {
        crate::ws::voice_stt::transcribe_pcm(&self.0.db, &pcm).await
    }

    async fn session_for(&self, assistant: &Assistant) -> anyhow::Result<String> {
        use crate::routes::voice::{ensure_assistant_session, error_text, lock_voice_sessions};
        let lock = lock_voice_sessions().await;
        ensure_assistant_session(&lock, &self.0, assistant)
            .await
            .map(|s| s.id)
            .map_err(|e| anyhow::anyhow!(error_text(&e)))
    }

    async fn submit(&self, session_id: &str, text: String, output_id: &str) -> anyhow::Result<()> {
        crate::routes::sessions::send_speaker_turn(&self.0, session_id, text, output_id).await
    }

    async fn listening(&self) -> settings::Listening {
        settings::load(&self.0.db).await
    }
}

#[cfg(test)]
mod tests;

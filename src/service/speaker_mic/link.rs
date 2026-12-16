//! One speaker's hub link: the connection loop (reconnect with backoff),
//! VAD over its mic frames, and a worker that transcribes each phrase in
//! turn and acts on it (wake match → arbitration → turn; request after a
//! bare wake phrase; follow-up without one).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::coordinator::Coordinator;
use super::hub::{self, HubStream, Led};
use super::vad::{Phrase, Vad, VadEvent};
use super::{Backend, Config, wake};
use crate::db::models::{Assistant, AudioOutput};

/// Commands to a running link.
#[derive(Debug)]
pub(crate) enum LinkCmd {
    TurnFinished { session_id: String, spoke: bool },
    Stop,
}

/// The phrase handling a link is in the middle of.
#[derive(Default)]
struct Shared {
    /// After a bare wake phrase: the next phrase starting before `deadline`
    /// is the request for `assistant`.
    awaiting: Option<(Assistant, Instant)>,
    /// After a reply: the next phrase goes to this session.
    follow_up: Option<FollowUp>,
    /// A submitted turn whose reply hasn't finished, and since when.
    busy: Option<(String, Instant)>,
    /// The last turn's session and ring colour.
    last_turn: Option<(String, String)>,
    /// Phrases started but not yet handled.
    in_flight: usize,
}

struct FollowUp {
    session_id: String,
    /// Ring colour to show while listening, when the reply was spoken.
    color: Option<String>,
    /// Mic frames left in the window (ducked playback sends none, so the
    /// window starts once the speaker stops talking).
    frames_left: u32,
    opened: Instant,
    /// Frames seen since it opened, and whether a playback gap was seen.
    frames_seen: u32,
    gap_seen: bool,
    /// The ring shows the colour.
    lit: bool,
}

/// A phrase heard, for the worker.
struct Heard {
    phrase: Phrase,
    started: Instant,
    ended: Instant,
}

/// Longest a turn may wait for its reply before the link stops calling it
/// busy.
const BUSY_LIMIT: Duration = Duration::from_secs(600);
/// A follow-up window never outlives this, frames or not.
const FOLLOW_UP_LIMIT: Duration = Duration::from_secs(60);
/// A silence of mic frames this long is the speaker playing (ducked).
const PLAYBACK_GAP: Duration = Duration::from_millis(200);
/// Light the follow-up ring after this many frames without a playback gap.
const LIGHT_AFTER_FRAMES: u32 = 30;
/// No message from the speaker for this long: the link is dead (it pings
/// every 15 s).
const SILENCE_LIMIT: Duration = Duration::from_secs(45);

pub(crate) struct Link {
    output: AudioOutput,
    backend: Arc<dyn Backend>,
    coord: Arc<Coordinator>,
    cfg: Config,
    shared: Mutex<Shared>,
    led_tx: mpsc::UnboundedSender<Led>,
}

enum Exit {
    Stop,
    Dropped,
}

impl Link {
    fn state(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn id(&self) -> &str {
        &self.output.id
    }

    fn led(&self, led: Led) {
        let _ = self.led_tx.send(led);
    }
}

/// Run `output`'s link until [`LinkCmd::Stop`] (or every sender is gone).
pub(crate) async fn run(
    output: AudioOutput,
    backend: Arc<dyn Backend>,
    coord: Arc<Coordinator>,
    cfg: Config,
    mut cmd_rx: mpsc::UnboundedReceiver<LinkCmd>,
) {
    let (led_tx, mut led_rx) = mpsc::unbounded_channel();
    let (phrase_tx, phrase_rx) = mpsc::unbounded_channel();
    let link = Arc::new(Link {
        output,
        backend,
        coord,
        cfg: cfg.clone(),
        shared: Mutex::new(Shared::default()),
        led_tx,
    });
    let worker = tokio::spawn(work(link.clone(), phrase_rx));
    let mut backoff = cfg.backoff_min;
    let mut warned = false;
    'outer: loop {
        match hub::connect(&link.output).await {
            Ok(ws) => {
                tracing::info!(speaker = %link.output.name, "speaker mic: hub connected");
                super::health::hub(link.id(), "connected", None);
                warned = false;
                backoff = cfg.backoff_min;
                // Ring commands queued while offline are stale.
                while led_rx.try_recv().is_ok() {}
                match session(&link, ws, &mut cmd_rx, &mut led_rx, &phrase_tx).await {
                    Exit::Stop => break 'outer,
                    Exit::Dropped => {
                        tracing::info!(speaker = %link.output.name, "speaker mic: hub link dropped");
                        super::health::hub(link.id(), "connecting", None);
                    }
                }
            }
            Err(e) => {
                super::health::hub(
                    link.id(),
                    "failed",
                    Some(format!("Can't reach the speaker's hub: {e:#}")),
                );
                if warned {
                    tracing::debug!(speaker = %link.output.name, "speaker mic: hub connect failed: {e:#}");
                } else {
                    tracing::warn!(speaker = %link.output.name, "speaker mic: hub connect failed: {e:#}");
                    warned = true;
                }
            }
        }
        let wait = tokio::time::sleep(backoff);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                _ = &mut wait => break,
                cmd = cmd_rx.recv() => match cmd {
                    None | Some(LinkCmd::Stop) => break 'outer,
                    Some(LinkCmd::TurnFinished { session_id, spoke }) => {
                        turn_finished(&link, session_id, spoke);
                    }
                },
                _ = led_rx.recv() => {}
            }
        }
        backoff = (backoff * 2).min(cfg.backoff_max);
    }
    worker.abort();
}

/// The reply to a turn on this speaker is done: open the follow-up window.
fn turn_finished(link: &Link, session_id: String, spoke: bool) {
    let mut st = link.state();
    if st.busy.as_ref().is_some_and(|(s, _)| *s == session_id) {
        st.busy = None;
    }
    let color = st
        .last_turn
        .as_ref()
        .filter(|(s, _)| *s == session_id)
        .map(|(_, c)| c.clone());
    st.follow_up = Some(FollowUp {
        session_id,
        color: color.filter(|_| spoke),
        frames_left: link.cfg.follow_up_frames,
        opened: Instant::now(),
        frames_seen: 0,
        gap_seen: false,
        lit: false,
    });
    st.awaiting = None;
    drop(st);
    if !spoke {
        link.led(Led::Idle);
    }
}

/// One connected session; returns why it ended.
async fn session(
    link: &Arc<Link>,
    mut ws: HubStream,
    cmd_rx: &mut mpsc::UnboundedReceiver<LinkCmd>,
    led_rx: &mut mpsc::UnboundedReceiver<Led>,
    phrase_tx: &mpsc::UnboundedSender<Heard>,
) -> Exit {
    let mut vad = Vad::new();
    let mut started = Instant::now();
    let mut last_frame = Instant::now();
    let mut last_message = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    let exit = loop {
        tokio::select! {
            msg = ws.next() => {
                last_message = Instant::now();
                match msg {
                    Some(Ok(Message::Binary(data))) => {
                        let Some(frame) = hub::decode_frame(&data) else { continue };
                        let gap = last_frame.elapsed() >= PLAYBACK_GAP;
                        last_frame = Instant::now();
                        if let Some(led) = follow_up_frame(link, gap)
                            && hub::send(&mut ws, led.to_json()).await.is_err()
                        {
                            break Exit::Dropped;
                        }
                        match vad.push(frame) {
                            Some(VadEvent::Start) => {
                                started = Instant::now();
                                link.state().in_flight += 1;
                                link.coord.begin(link.id());
                            }
                            Some(VadEvent::End(phrase)) => {
                                let _ = phrase_tx.send(Heard { phrase, started, ended: Instant::now() });
                            }
                            None => {}
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if ws.send(Message::Pong(payload)).await.is_err() {
                            break Exit::Dropped;
                        }
                    }
                    Some(Ok(Message::Text(t))) => {
                        tracing::trace!(speaker = %link.output.name, "speaker mic: hub says {t}");
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break Exit::Dropped,
                    Some(Ok(_)) => {}
                }
            }
            cmd = cmd_rx.recv() => match cmd {
                None | Some(LinkCmd::Stop) => break Exit::Stop,
                Some(LinkCmd::TurnFinished { session_id, spoke }) => {
                    turn_finished(link, session_id, spoke);
                }
            },
            Some(led) = led_rx.recv() => {
                if hub::send(&mut ws, led.to_json()).await.is_err() {
                    break Exit::Dropped;
                }
            }
            _ = tick.tick() => {
                if last_message.elapsed() > SILENCE_LIMIT {
                    break Exit::Dropped;
                }
                // The stream paused mid-phrase (the speaker started playing).
                if vad.active() && last_frame.elapsed() > link.cfg.frame_gap
                    && let Some(phrase) = vad.flush()
                {
                    let _ = phrase_tx.send(Heard { phrase, started, ended: Instant::now() });
                }
                if let Some(led) = expire(link, vad.active())
                    && hub::send(&mut ws, led.to_json()).await.is_err()
                {
                    break Exit::Dropped;
                }
            }
        }
    };
    // A phrase cut off by the drop is lost.
    if vad.flush().is_some() {
        link.state().in_flight -= 1;
        link.coord.end(link.id());
    }
    if matches!(exit, Exit::Stop) {
        let _ = hub::send(&mut ws, hub::mic_off()).await;
        let _ = ws.close(None).await;
    }
    exit
}

/// Count a mic frame against the follow-up window; light the ring once
/// the speaker has stopped talking.
fn follow_up_frame(link: &Link, gap: bool) -> Option<Led> {
    let mut st = link.state();
    let f = st.follow_up.as_mut()?;
    f.frames_left = f.frames_left.saturating_sub(1);
    f.frames_seen += 1;
    // A frame after a silence: the reply finished playing.
    f.gap_seen |= gap;
    if !f.lit && (f.gap_seen || f.frames_seen >= LIGHT_AFTER_FRAMES) {
        f.lit = true;
        return f.color.clone().map(Led::Wake);
    }
    None
}

/// Close windows that ran out with nothing said.
fn expire(link: &Link, speaking: bool) -> Option<Led> {
    let mut st = link.state();
    if speaking || st.in_flight > 0 {
        return None;
    }
    if st
        .busy
        .as_ref()
        .is_some_and(|(_, at)| at.elapsed() > BUSY_LIMIT)
    {
        st.busy = None;
    }
    if st
        .awaiting
        .as_ref()
        .is_some_and(|(_, deadline)| Instant::now() > *deadline)
    {
        st.awaiting = None;
        return Some(Led::Idle);
    }
    if st
        .follow_up
        .as_ref()
        .is_some_and(|f| f.frames_left == 0 || f.opened.elapsed() > FOLLOW_UP_LIMIT)
    {
        let f = st.follow_up.take()?;
        if f.lit && f.color.is_some() && st.busy.is_none() {
            return Some(Led::Idle);
        }
    }
    None
}

/// Transcribe and handle phrases one at a time, in order.
async fn work(link: Arc<Link>, mut rx: mpsc::UnboundedReceiver<Heard>) {
    while let Some(heard) = rx.recv().await {
        handle(&link, heard).await;
        link.state().in_flight -= 1;
        link.coord.end(link.id());
    }
}

/// Where a request goes.
enum Target {
    Assistant(Box<Assistant>),
    Session { session_id: String, color: String },
}

async fn handle(link: &Arc<Link>, heard: Heard) {
    super::health::heard(link.id());
    let text = match link.backend.transcribe(heard.phrase.pcm).await {
        Ok(t) => {
            super::health::ok(link.id(), super::health::Step::Speech);
            t
        }
        Err(e) => {
            tracing::warn!(speaker = %link.output.name, "speaker mic: transcription failed: {e:#}");
            super::health::problem(
                link.id(),
                super::health::Step::Speech,
                format!("Speech-to-text failed: {e:#}"),
            );
            String::new()
        }
    };
    if wake::normalize(&text).is_empty() {
        return;
    }
    tracing::debug!(speaker = %link.output.name, rms = heard.phrase.mean_rms, "speaker mic: heard {text:?}");
    let assistants = match link.backend.assistants().await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!("speaker mic: loading assistants failed: {e:#}");
            super::health::problem(
                link.id(),
                super::health::Step::Turn,
                format!("Couldn't load assistants: {e:#}"),
            );
            Vec::new()
        }
    };
    if let Some((assistant, request)) = wake::match_wake(&text, &assistants) {
        let assistant = assistant.clone();
        if !link
            .coord
            .claim(&assistant.id, link.id(), heard.phrase.mean_rms)
            .await
        {
            // Another speaker heard it louder.
            if link.state().busy.is_none() {
                link.led(Led::Idle);
            }
            return;
        }
        let color = hub::ring_color(assistant.color.as_deref());
        link.led(Led::Wake(color));
        {
            let mut st = link.state();
            st.follow_up = None;
            st.awaiting = None;
            if request.is_empty() {
                st.awaiting = Some((assistant, heard.ended + link.cfg.await_request));
                return;
            }
        }
        submit(link, Target::Assistant(Box::new(assistant)), request).await;
        return;
    }
    let target = {
        let mut st = link.state();
        if let Some((assistant, _)) = st
            .awaiting
            .take_if(|(_, deadline)| heard.started <= *deadline)
        {
            Some(Target::Assistant(Box::new(assistant)))
        } else if let Some(f) = st.follow_up.take() {
            let color = f
                .color
                .or_else(|| {
                    st.last_turn
                        .as_ref()
                        .filter(|(s, _)| *s == f.session_id)
                        .map(|(_, c)| c.clone())
                })
                .unwrap_or_else(|| hub::ring_color(None));
            Some(Target::Session {
                session_id: f.session_id,
                color,
            })
        } else {
            None
        }
    };
    match target {
        Some(target) => submit(link, target, text.trim().to_string()).await,
        None => {
            if link.state().busy.is_none() {
                link.led(Led::Idle);
            }
        }
    }
}

/// Hand `request` to its assistant's voice session as a speaker turn.
async fn submit(link: &Arc<Link>, target: Target, request: String) {
    link.led(Led::Thinking);
    let (session, color) = match target {
        Target::Assistant(a) => {
            let color = hub::ring_color(a.color.as_deref());
            match link.backend.session_for(&a).await {
                Ok(s) => (s, color),
                Err(e) => {
                    tracing::warn!(assistant = %a.name, "speaker mic: no voice session: {e:#}");
                    super::health::problem(
                        link.id(),
                        super::health::Step::Turn,
                        format!("Couldn't open {}'s conversation: {e:#}", a.name),
                    );
                    link.led(Led::Idle);
                    return;
                }
            }
        }
        Target::Session { session_id, color } => (session_id, color),
    };
    {
        let mut st = link.state();
        st.busy = Some((session.clone(), Instant::now()));
        st.last_turn = Some((session.clone(), color));
    }
    if let Err(e) = link.backend.submit(&session, request, link.id()).await {
        tracing::warn!(speaker = %link.output.name, "speaker mic: turn not sent: {e:#}");
        super::health::problem(
            link.id(),
            super::health::Step::Turn,
            format!("Couldn't send what was heard to the assistant: {e:#}"),
        );
        let mut st = link.state();
        if st.busy.as_ref().is_some_and(|(s, _)| *s == session) {
            st.busy = None;
        }
        drop(st);
        link.led(Led::Idle);
    } else {
        super::health::ok(link.id(), super::health::Step::Turn);
    }
}

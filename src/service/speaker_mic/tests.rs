//! End-to-end listener tests against in-process fakes: a fake speaker hub
//! (tokio-tungstenite server) and a fake backend (transcripts keyed by the
//! phrase's loudness, recorded turns). No speech server, no real speakers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::vad::tests::frame;
use super::wake::tests::assistant;
use super::*;

// ── Fake hub ─────────────────────────────────────

enum HubCmd {
    Frames(Vec<Vec<i16>>),
    Ping,
    Drop,
}

struct FakeHub {
    url: String,
    got: Arc<Mutex<Vec<Value>>>,
    cmd: mpsc::UnboundedSender<HubCmd>,
    conns: Arc<AtomicUsize>,
}

impl FakeHub {
    async fn start(auth_required: bool) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let got = Arc::new(Mutex::new(Vec::new()));
        let conns = Arc::new(AtomicUsize::new(0));
        let (cmd, mut rx) = mpsc::unbounded_channel();
        let (g, c) = (got.clone(), conns.clone());
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let Ok(mut ws) = tokio_tungstenite::accept_async(tcp).await else {
                    continue;
                };
                c.fetch_add(1, Ordering::SeqCst);
                let hello = json!({"type": "hello", "fw": "0.2.1", "auth_required": auth_required});
                if ws
                    .send(Message::Text(hello.to_string().into()))
                    .await
                    .is_err()
                {
                    continue;
                }
                loop {
                    tokio::select! {
                        m = ws.next() => match m {
                            Some(Ok(Message::Text(t))) => {
                                g.lock().unwrap().push(serde_json::from_str(&t).unwrap());
                            }
                            Some(Ok(Message::Pong(_))) => g.lock().unwrap().push(json!({"type": "pong"})),
                            Some(Ok(_)) => {}
                            _ => break,
                        },
                        cmd = rx.recv() => match cmd {
                            Some(HubCmd::Frames(frames)) => {
                                for f in frames {
                                    let mut b = vec![hub::MIC_FRAME];
                                    b.extend(f.iter().flat_map(|s| s.to_le_bytes()));
                                    let _ = ws.send(Message::Binary(b.into())).await;
                                }
                            }
                            Some(HubCmd::Ping) => {
                                let _ = ws.send(Message::Ping(Vec::new().into())).await;
                            }
                            Some(HubCmd::Drop) | None => {
                                let _ = ws.close(None).await;
                                break;
                            }
                        }
                    }
                }
            }
        });
        Self {
            url,
            got,
            cmd,
            conns,
        }
    }

    fn got(&self) -> Vec<Value> {
        self.got.lock().unwrap().clone()
    }

    fn count(&self, v: &Value) -> usize {
        self.got().iter().filter(|g| *g == v).count()
    }

    fn leds(&self) -> Vec<Value> {
        self.got()
            .into_iter()
            .filter(|v| v["type"] == "led")
            .collect()
    }

    /// Quiet, `amp` loud speech, then the quiet that ends the phrase.
    fn say(&self, amp: i16) {
        let mut frames = vec![frame(60); 15];
        frames.extend(vec![frame(amp); 20]);
        frames.extend(vec![frame(60); 30]);
        self.cmd.send(HubCmd::Frames(frames)).unwrap();
    }
}

fn led(mode: &str) -> Value {
    json!({"type": "led", "mode": mode})
}

fn wake_led(color: &str) -> Value {
    json!({"type": "led", "mode": "wake", "color": color})
}

// ── Fake backend ─────────────────────────────────

#[derive(Default)]
struct Fake {
    outputs: Mutex<Vec<AudioOutput>>,
    assistants: Mutex<Vec<Assistant>>,
    /// Transcript by the phrase's peak sample.
    script: Mutex<HashMap<u16, String>>,
    stt_delay: Duration,
    /// When set, every transcription fails with this error.
    stt_error: Mutex<Option<String>>,
    submits: Mutex<Vec<(String, String, String)>>,
    /// Listening settings; `None` = production defaults with an 0.8 s end
    /// of phrase (what `FakeHub::say` sends).
    listening: Mutex<Option<settings::Listening>>,
}

#[async_trait::async_trait]
impl Backend for Fake {
    async fn outputs(&self) -> anyhow::Result<Vec<AudioOutput>> {
        Ok(self.outputs.lock().unwrap().clone())
    }
    async fn assistants(&self) -> anyhow::Result<Vec<Assistant>> {
        Ok(self.assistants.lock().unwrap().clone())
    }
    async fn transcribe(&self, pcm: Vec<i16>) -> anyhow::Result<String> {
        tokio::time::sleep(self.stt_delay).await;
        if let Some(e) = self.stt_error.lock().unwrap().clone() {
            anyhow::bail!(e);
        }
        let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        Ok(self
            .script
            .lock()
            .unwrap()
            .get(&peak)
            .cloned()
            .unwrap_or_default())
    }
    async fn session_for(&self, assistant: &Assistant) -> anyhow::Result<String> {
        Ok(format!("sess-{}", assistant.id))
    }
    async fn submit(&self, session_id: &str, text: String, output_id: &str) -> anyhow::Result<()> {
        self.submits
            .lock()
            .unwrap()
            .push((session_id.into(), text, output_id.into()));
        Ok(())
    }
    async fn listening(&self) -> settings::Listening {
        self.listening
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(settings::Listening {
                end_silence_ms: 800,
                ..Default::default()
            })
    }
}

impl Fake {
    fn submits(&self) -> Vec<(String, String, String)> {
        self.submits.lock().unwrap().clone()
    }
}

fn speaker(hub_url: &str) -> AudioOutput {
    AudioOutput {
        id: uuid::Uuid::new_v4().to_string(),
        name: "Kitchen".into(),
        kind: "tcp_pcm".into(),
        address: "tcp://127.0.0.1:8081".into(),
        sample_rate: 16000,
        volume: 1.0,
        allow_public_address: false,
        created_at: String::new(),
        updated_at: String::new(),
        mic_enabled: true,
        hub_url: Some(hub_url.into()),
        hub_token: None,
        eq_bass_db: 0.0,
        eq_mid_db: 0.0,
        eq_treble_db: 0.0,
    }
}

fn test_config() -> Config {
    Config {
        poll: Duration::from_millis(30),
        backoff_min: Duration::from_millis(30),
        backoff_max: Duration::from_millis(100),
        await_request: Duration::from_secs(2),
        continue_wait: Duration::from_millis(400),
        ..Config::default()
    }
}

async fn until(what: &str, f: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn spawn(fake: &Arc<Fake>) -> tokio::task::JoinHandle<()> {
    let backend: Arc<dyn Backend> = fake.clone();
    tokio::spawn(run_manager(backend, test_config()))
}

// ── Tests ────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speaker_mic_wake_phrase_turn_led_sequence_and_follow_up() {
    let hub = FakeHub::start(false).await;
    let out = speaker(&hub.url);
    let fake = Arc::new(Fake::default());
    *fake.outputs.lock().unwrap() = vec![out.clone()];
    *fake.assistants.lock().unwrap() = vec![
        assistant("nova", Some("Hey Nova"), Some("#FF8800")),
        assistant("quiet", None, Some("#00ff00")),
    ];
    {
        let mut s = fake.script.lock().unwrap();
        s.insert(1000, "Hey, Nova. Turn on the lights.".into());
        s.insert(1100, "And the kitchen too".into());
    }
    let manager = spawn(&fake);
    until("mic on", || hub.count(&hub::mic_on()) == 1).await;

    hub.say(1000);
    until("the turn", || fake.submits().len() == 1).await;
    assert_eq!(
        fake.submits()[0],
        (
            "sess-nova".into(),
            "Turn on the lights.".into(),
            out.id.clone()
        )
    );
    until("thinking", || hub.leds().len() == 2).await;
    assert_eq!(hub.leds(), vec![wake_led("#ff8800"), led("thinking")]);

    // Nothing was spoken: idle; the follow-up needs no wake phrase.
    turn_finished(&out.id, "sess-nova", false);
    until("idle", || hub.leds().len() == 3).await;
    assert_eq!(hub.leds()[2], led("idle"));
    hub.say(1100);
    until("the follow-up turn", || fake.submits().len() == 2).await;
    assert_eq!(
        fake.submits()[1],
        (
            "sess-nova".into(),
            "And the kitchen too".into(),
            out.id.clone()
        )
    );
    until("thinking again", || hub.leds().len() == 4).await;
    assert_eq!(hub.leds()[3], led("thinking"));
    manager.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speaker_mic_no_match_idles_and_bare_wake_waits_for_the_request() {
    let hub = FakeHub::start(false).await;
    let out = speaker(&hub.url);
    let fake = Arc::new(Fake::default());
    *fake.outputs.lock().unwrap() = vec![out.clone()];
    *fake.assistants.lock().unwrap() = vec![assistant("max", Some("Max"), Some("#112233"))];
    {
        let mut s = fake.script.lock().unwrap();
        s.insert(900, "What's the weather like?".into());
        s.insert(1000, "Max.".into());
        s.insert(1100, "set a timer".into());
        s.insert(1200, "what about tomorrow".into());
    }
    let manager = spawn(&fake);
    until("mic on", || hub.count(&hub::mic_on()) == 1).await;

    // No wake phrase, no window: idle, no turn.
    hub.say(900);
    until("idle", || hub.leds() == vec![led("idle")]).await;
    assert!(fake.submits().is_empty());

    // Only the wake phrase: ring on, the next phrase is the request.
    hub.say(1000);
    until("wake", || hub.leds().len() == 2).await;
    assert_eq!(hub.leds()[1], wake_led("#112233"));
    assert!(fake.submits().is_empty());
    hub.say(1100);
    until("the turn", || fake.submits().len() == 1).await;
    assert_eq!(
        fake.submits()[0],
        ("sess-max".into(), "set a timer".into(), out.id.clone())
    );
    until("thinking", || hub.leds().len() == 3).await;
    assert_eq!(hub.leds()[2], led("thinking"));

    // Spoken reply: the ring shows the assistant again once the speaker
    // is quiet, and the next phrase goes to the same session.
    turn_finished(&out.id, "sess-max", true);
    tokio::time::sleep(Duration::from_millis(250)).await;
    hub.say(1200);
    until("the follow-up turn", || fake.submits().len() == 2).await;
    assert_eq!(fake.submits()[1].0, "sess-max");
    assert_eq!(fake.submits()[1].1, "what about tomorrow");
    let leds = hub.leds();
    assert_eq!(leds[3], wake_led("#112233"), "{leds:?}");
    manager.abort();
}

/// A speech server without a speech-to-text model: the speaker's mic health
/// says so (the settings row shows it), and clears once transcription works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speaker_mic_health_shows_a_failing_speech_server() {
    let hub = FakeHub::start(false).await;
    let out = speaker(&hub.url);
    let fake = Arc::new(Fake::default());
    *fake.outputs.lock().unwrap() = vec![out.clone()];
    *fake.stt_error.lock().unwrap() =
        Some("speech server: No speech-to-text model is installed".into());
    fake.script.lock().unwrap().insert(1000, "hello".into());
    let manager = spawn(&fake);
    until("mic on", || hub.count(&hub::mic_on()) == 1).await;
    until("hub connected", || {
        health::get(&out.id).is_some_and(|h| h.hub == "connected")
    })
    .await;

    hub.say(1000);
    until("the speech problem", || {
        health::get(&out.id).is_some_and(|h| h.problem.is_some())
    })
    .await;
    let h = health::get(&out.id).unwrap();
    assert_eq!(h.problem_step, Some(health::Step::Speech));
    assert!(
        h.problem
            .as_deref()
            .unwrap()
            .contains("No speech-to-text model"),
        "{h:?}"
    );
    assert!(h.last_heard_at.is_some());

    *fake.stt_error.lock().unwrap() = None;
    hub.say(1000);
    until("the problem cleared", || {
        health::get(&out.id).is_some_and(|h| h.problem.is_none())
    })
    .await;

    // Mic off: the speaker has no mic health any more.
    fake.outputs.lock().unwrap()[0].mic_enabled = false;
    until("health cleared", || health::get(&out.id).is_none()).await;
    manager.abort();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn speaker_mic_louder_speaker_takes_the_turn() {
    let loud = FakeHub::start(false).await;
    let soft = FakeHub::start(false).await;
    let (loud_out, soft_out) = (speaker(&loud.url), speaker(&soft.url));
    let fake = Arc::new(Fake {
        stt_delay: Duration::from_millis(150),
        ..Fake::default()
    });
    *fake.outputs.lock().unwrap() = vec![soft_out.clone(), loud_out.clone()];
    *fake.assistants.lock().unwrap() = vec![assistant("nova", Some("Nova"), Some("#0000ff"))];
    {
        let mut s = fake.script.lock().unwrap();
        s.insert(2000, "Nova, what time is it?".into());
        s.insert(1000, "Nova, what time is it?".into());
    }
    let manager = spawn(&fake);
    until("mics on", || {
        loud.count(&hub::mic_on()) == 1 && soft.count(&hub::mic_on()) == 1
    })
    .await;

    soft.say(1000);
    loud.say(2000);
    until("the turn", || fake.submits().len() == 1).await;
    until("loser idles", || soft.leds() == vec![led("idle")]).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        fake.submits(),
        vec![(
            "sess-nova".into(),
            "what time is it?".into(),
            loud_out.id.clone()
        )]
    );
    assert_eq!(loud.leds(), vec![wake_led("#0000ff"), led("thinking")]);
    manager.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speaker_mic_token_ping_reconnect_and_mic_off() {
    let hub = FakeHub::start(true).await;
    let mut out = speaker(&hub.url);
    out.hub_token = Some("t1".into());
    let fake = Arc::new(Fake::default());
    *fake.outputs.lock().unwrap() = vec![out.clone()];
    let manager = spawn(&fake);
    until("mic on", || hub.count(&hub::mic_on()) == 1).await;
    assert_eq!(hub.got()[0], json!({"type": "hello", "token": "t1"}));

    hub.cmd.send(HubCmd::Ping).unwrap();
    until("pong", || hub.count(&json!({"type": "pong"})) == 1).await;

    // The hub drops: one new connection, mics on again.
    hub.cmd.send(HubCmd::Drop).unwrap();
    until("reconnect", || hub.count(&hub::mic_on()) == 2).await;
    assert_eq!(hub.conns.load(Ordering::SeqCst), 2);

    // Mic turned off in settings: mics off, link closed, no reconnect.
    fake.outputs.lock().unwrap()[0].mic_enabled = false;
    until("mic off", || hub.count(&hub::mic_off()) == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(hub.conns.load(Ordering::SeqCst), 2);
    assert!(!links().contains_key(&out.id));

    // A token-less link to a hub that wants one never turns mics on.
    let hub2 = FakeHub::start(true).await;
    let mut out2 = speaker(&hub2.url);
    out2.id = uuid::Uuid::new_v4().to_string();
    fake.outputs.lock().unwrap().push(out2);
    until("refused", || hub2.conns.load(Ordering::SeqCst) >= 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(hub2.count(&hub::mic_on()), 0);
    manager.abort();
}

/// "Nope, that's it" after a reply ends the conversation: nothing is sent,
/// the ring goes idle, and the next phrase needs the wake phrase again.
/// With the setting off it is an ordinary follow-up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speaker_mic_wrap_up_ends_the_conversation() {
    let hub = FakeHub::start(false).await;
    let out = speaker(&hub.url);
    let fake = Arc::new(Fake::default());
    *fake.outputs.lock().unwrap() = vec![out.clone()];
    *fake.assistants.lock().unwrap() = vec![assistant("nova", Some("Nova"), Some("#FF8800"))];
    {
        let mut s = fake.script.lock().unwrap();
        s.insert(1000, "Nova, what's the weather?".into());
        s.insert(1100, "Nope, that's it.".into());
        s.insert(1200, "And tomorrow?".into());
        s.insert(1300, "Thanks, bye.".into());
    }
    let manager = spawn(&fake);
    until("mic on", || hub.count(&hub::mic_on()) == 1).await;

    hub.say(1000);
    until("the turn", || fake.submits().len() == 1).await;
    turn_finished(&out.id, "sess-nova", false);
    until("idle", || hub.leds().len() == 3).await;

    // The wrap-up: not sent, conversation over.
    hub.say(1100);
    until("idle again", || hub.leds().len() == 4).await;
    assert_eq!(hub.leds()[3], led("idle"));
    hub.say(1200);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(fake.submits().len(), 1, "{:?}", fake.submits());

    // Setting off: a wrap-up is just another follow-up.
    *fake.listening.lock().unwrap() = Some(settings::Listening {
        end_silence_ms: 800,
        end_on_wrap_up: false,
        ..Default::default()
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    hub.say(1000);
    until("the second turn", || fake.submits().len() == 2).await;
    turn_finished(&out.id, "sess-nova", false);
    tokio::time::sleep(Duration::from_millis(100)).await;
    hub.say(1300);
    until("the wrap-up sent", || fake.submits().len() == 3).await;
    assert_eq!(fake.submits()[2].1, "Thanks, bye.");
    manager.abort();
}

/// A pause after "can you tell" doesn't cut the request in half: the next
/// phrase is joined to it. A cut-off phrase nobody continues is still sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speaker_mic_joins_a_request_split_by_a_pause() {
    let hub = FakeHub::start(false).await;
    let out = speaker(&hub.url);
    let fake = Arc::new(Fake::default());
    *fake.outputs.lock().unwrap() = vec![out.clone()];
    *fake.assistants.lock().unwrap() = vec![assistant("nova", Some("Nova"), Some("#FF8800"))];
    {
        let mut s = fake.script.lock().unwrap();
        s.insert(1000, "Nova, can you tell".into());
        s.insert(1100, "me the weather.".into());
        s.insert(1200, "Nova, turn off the.".into());
    }
    let manager = spawn(&fake);
    until("mic on", || hub.count(&hub::mic_on()) == 1).await;

    hub.say(1000);
    hub.say(1100);
    until("the turn", || fake.submits().len() == 1).await;
    assert_eq!(fake.submits()[0].1, "can you tell me the weather.");
    turn_finished(&out.id, "sess-nova", false);

    hub.say(1200);
    until("the cut-off turn", || fake.submits().len() == 2).await;
    assert_eq!(fake.submits()[1].1, "turn off the.");
    manager.abort();
}

/// Follow-up window 0: after a reply only the wake phrase works.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speaker_mic_follow_up_can_be_turned_off() {
    let hub = FakeHub::start(false).await;
    let out = speaker(&hub.url);
    let fake = Arc::new(Fake::default());
    *fake.listening.lock().unwrap() = Some(settings::Listening {
        end_silence_ms: 800,
        follow_up_secs: 0,
        ..Default::default()
    });
    *fake.outputs.lock().unwrap() = vec![out.clone()];
    *fake.assistants.lock().unwrap() = vec![assistant("nova", Some("Nova"), Some("#FF8800"))];
    {
        let mut s = fake.script.lock().unwrap();
        s.insert(1000, "Nova, what's the weather?".into());
        s.insert(1100, "And tomorrow?".into());
    }
    let manager = spawn(&fake);
    until("mic on", || hub.count(&hub::mic_on()) == 1).await;
    hub.say(1000);
    until("the turn", || fake.submits().len() == 1).await;
    turn_finished(&out.id, "sess-nova", false);
    hub.say(1100);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(fake.submits().len(), 1);
    manager.abort();
}

//! Network speaker transport. Resolve and pin each destination before every
//! connection: stored addresses can change DNS answers after configuration.

pub mod eq;
pub mod replies;
pub mod routing;
pub mod stream_in;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use anyhow::{Context, bail};
use reqwest::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::db::models::AudioOutput;
use crate::service::{speech_server, tts};
use crate::state::AppState;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const SEND_TIMEOUT: Duration = Duration::from_secs(8);
const BUSY_RETRIES: usize = 2;
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(100);
/// Raw PCM firmware serves its JSON status over HTTP on this port.
const PCM_STATUS_PORT: u16 = 80;
/// How long a fresh PCM connection must stay open to count as accepted: a
/// busy speaker closes it at once, an idle one sends nothing.
const PCM_BUSY_PROBE: Duration = Duration::from_millis(150);
const MAX_CLIPS: usize = 32;

fn allowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Check syntax and public-address policy before storing a speaker.
pub fn validate_address(kind: &str, address: &str, allow_public: bool) -> anyhow::Result<Url> {
    let url = Url::parse(address.trim()).context("invalid speaker address")?;
    let scheme = match kind {
        "http_wav" => "http",
        "tcp_pcm" => "tcp",
        _ => bail!("speaker kind must be http_wav or tcp_pcm"),
    };
    if url.scheme() != scheme
        || url.host_str().is_none()
        || url.password().is_some()
        || !url.username().is_empty()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("speaker address must be a {scheme} URL without credentials, query, or fragment");
    }
    if kind == "tcp_pcm" && (url.port().is_none() || url.path() != "") {
        bail!("TCP speaker address needs a port and no path");
    }
    let host = url
        .host_str()
        .context("speaker has no host")?
        .trim_matches(&['[', ']'][..]);
    if !allow_public
        && let Ok(ip) = host.parse::<IpAddr>()
        && !allowed_ip(ip)
    {
        bail!("public speaker address refused; an admin may enable allow_public_address");
    }
    if !allow_public
        && host.parse::<IpAddr>().is_err()
        && !host.ends_with(".local")
        && !host.eq_ignore_ascii_case("localhost")
    {
        bail!("speaker hostname must end in .local unless an admin enables allow_public_address");
    }
    Ok(url)
}

/// Check a speaker's hub WebSocket URL (`ws://host:port/path`) before storing
/// it, under the same private-address policy as [`validate_address`]. The
/// hub token travels separately, so credentials, query and fragment are
/// refused.
pub fn validate_hub_url(address: &str, allow_public: bool) -> anyhow::Result<Url> {
    let url = Url::parse(address.trim()).context("invalid hub URL")?;
    if url.scheme() != "ws"
        || url.host_str().is_none()
        || url.password().is_some()
        || !url.username().is_empty()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("hub URL must be a ws:// URL without credentials, query, or fragment");
    }
    let host = url
        .host_str()
        .context("hub URL has no host")?
        .trim_matches(&['[', ']'][..]);
    if !allow_public
        && let Ok(ip) = host.parse::<IpAddr>()
        && !allowed_ip(ip)
    {
        bail!("public hub address refused; an admin may enable allow_public_address");
    }
    if !allow_public
        && host.parse::<IpAddr>().is_err()
        && !host.ends_with(".local")
        && !host.eq_ignore_ascii_case("localhost")
    {
        bail!("hub hostname must end in .local unless an admin enables allow_public_address");
    }
    Ok(url)
}

async fn destination(output: &AudioOutput) -> anyhow::Result<(Url, SocketAddr)> {
    let url = validate_address(&output.kind, &output.address, output.allow_public_address)?;
    let host = url
        .host_str()
        .context("speaker has no host")?
        .trim_matches(&['[', ']'][..]);
    let port = url.port_or_known_default().context("speaker has no port")?;
    let addresses = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, port)))
        .await
        .context("speaker DNS timed out")??
        .collect::<Vec<_>>();
    if addresses.is_empty() {
        bail!("speaker hostname did not resolve");
    }
    if !output.allow_public_address && addresses.iter().any(|addr| !allowed_ip(addr.ip())) {
        bail!("speaker DNS resolved to a public address");
    }
    let address = addresses
        .into_iter()
        .next()
        .context("speaker hostname did not resolve")?;
    Ok((url, address))
}

/// Kernel send buffer for speaker audio. The speaker reads only as fast as
/// it plays, so whatever sits in this buffer is audio already committed:
/// keeping it small (~0.3 s at 24 kHz mono) makes a volume, equalizer or
/// pause change audible quickly instead of seconds later.
const PCM_SEND_BUFFER: u32 = 16 * 1024;

async fn connect(address: SocketAddr) -> anyhow::Result<tokio::net::TcpStream> {
    let socket = if address.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    // Best effort: an OS that refuses keeps its default.
    let _ = socket.set_send_buffer_size(PCM_SEND_BUFFER);
    tokio::time::timeout(CONNECT_TIMEOUT, socket.connect(address))
        .await
        .context("speaker connection timed out")?
        .context("speaker connection failed")
}

/// Connect for a PCM stream. A busy speaker (another stream, or its own hub
/// playing) accepts and closes at once; retry that like an HTTP 503. An idle
/// speaker sends nothing, so a connection still quiet after the probe is ours.
async fn connect_pcm(address: SocketAddr) -> anyhow::Result<tokio::net::TcpStream> {
    let mut retries = 0;
    loop {
        let mut stream = connect(address).await?;
        let mut probe = [0u8; 1];
        match tokio::time::timeout(PCM_BUSY_PROBE, stream.read(&mut probe)).await {
            Err(_) => return Ok(stream),
            Ok(Ok(n)) if n > 0 => return Ok(stream),
            Ok(_) => {}
        }
        if retries >= BUSY_RETRIES {
            bail!("speaker remained busy after retries");
        }
        retries += 1;
        tokio::time::sleep(BUSY_RETRY_DELAY).await;
    }
}

#[derive(serde::Deserialize)]
struct HttpSpeakerStatus {
    ok: bool,
    volume: u8,
    /// Raw-PCM firmware 0.2.4+: a second PCM port for media. Same stream
    /// format and queue as the PCM port; the speaker shows its music light
    /// show for streams sent there.
    #[serde(default)]
    pcm_media_port: Option<u16>,
}

/// Reachability probe. Firmware answers GET /status with an affirmative live
/// status and its 0–100 volume: an HTTP WAV speaker on its own port, a raw
/// PCM speaker on port 80. Never connect to the PCM port to probe: that takes
/// the speaker's single stream slot and interrupts what it plays. Destination
/// is resolved, validated, and pinned each time.
pub async fn status(output: &AudioOutput) -> anyhow::Result<Option<u8>> {
    status_with_pcm_status_port(output, PCM_STATUS_PORT).await
}

async fn status_with_pcm_status_port(
    output: &AudioOutput,
    pcm_status_port: u16,
) -> anyhow::Result<Option<u8>> {
    Ok(Some(fetch_status(output, pcm_status_port).await?.volume))
}

/// Speakers whose firmware takes `POST /volume` (roundspk 0.2.5+): Peckboard
/// then sets the device volume and sends full-scale audio, so the two volume
/// stages don't multiply. Learned from the last attempt; absent = unknown.
fn device_volume_known() -> std::sync::MutexGuard<'static, HashMap<String, bool>> {
    static KNOWN: LazyLock<std::sync::Mutex<HashMap<String, bool>>> =
        LazyLock::new(Default::default);
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Set a raw-PCM speaker's own volume (0.0..=1.0 → 0..=100; the firmware's
/// curve is already perceptual). Applies within ~20 ms to whatever plays.
/// `Ok(false)` when the firmware has no volume endpoint.
pub async fn set_device_volume(output: &AudioOutput, volume: f64) -> anyhow::Result<bool> {
    set_device_volume_at(output, volume, PCM_STATUS_PORT).await
}

async fn set_device_volume_at(
    output: &AudioOutput,
    volume: f64,
    port: u16,
) -> anyhow::Result<bool> {
    if output.kind != "tcp_pcm" {
        return Ok(false);
    }
    let (url, mut address) = destination(output).await?;
    let host = url
        .host_str()
        .context("speaker has no host")?
        .trim_matches(&['[', ']'][..])
        .to_string();
    address.set_port(port);
    let target = Url::parse(&format!(
        "http://{}:{port}/volume",
        url.host_str().unwrap_or(&host)
    ))?;
    let client = crate::http_client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(Duration::from_secs(3))
        .no_proxy()
        .resolve(&host, address)
        .build()?;
    let level = (volume.clamp(0.0, 1.0) * 100.0).round() as u8;
    let response = client
        .post(target)
        .json(&serde_json::json!({ "volume": level }))
        .send()
        .await?;
    let supported = match response.status().as_u16() {
        200..=299 => true,
        404 | 405 => false,
        code => bail!("speaker volume returned HTTP {code}"),
    };
    device_volume_known().insert(output.id.clone(), supported);
    Ok(supported)
}

/// The gain Peckboard applies to the samples it sends: full scale when the
/// speaker sets its own volume (synced on first use), else the saved volume.
pub(crate) async fn sample_volume(output: &AudioOutput) -> f64 {
    if output.kind != "tcp_pcm" {
        return output.volume;
    }
    let known = device_volume_known().get(&output.id).copied();
    let device = match known {
        Some(device) => device,
        None => {
            let device = set_device_volume(output, output.volume)
                .await
                .unwrap_or(false);
            // Unreachable counts as "no device volume" until a volume change
            // in Settings tries again.
            device_volume_known().insert(output.id.clone(), device);
            device
        }
    };
    if device { 1.0 } else { output.volume }
}

/// The speaker's media PCM port, when its firmware has one (raw-PCM
/// speakers only); `None` means send media to the normal PCM port.
pub(crate) async fn media_port(output: &AudioOutput) -> Option<u16> {
    if output.kind != "tcp_pcm" {
        return None;
    }
    fetch_status(output, PCM_STATUS_PORT)
        .await
        .ok()
        .and_then(|s| s.pcm_media_port)
        .filter(|p| *p != 0)
}

async fn fetch_status(
    output: &AudioOutput,
    pcm_status_port: u16,
) -> anyhow::Result<HttpSpeakerStatus> {
    let (mut url, mut address) = destination(output).await?;
    if output.kind == "tcp_pcm" {
        let host = url.host_str().context("speaker has no host")?.to_string();
        url = Url::parse(&format!("http://{host}:{pcm_status_port}/"))?;
        address.set_port(pcm_status_port);
    }
    let host = url
        .host_str()
        .context("speaker has no host")?
        .trim_matches(&['[', ']'][..])
        .to_string();
    url.set_path("/status");
    let client = crate::http_client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(SEND_TIMEOUT)
        .no_proxy()
        .resolve(&host, address)
        .build()?;
    let mut response = client.get(url).send().await?;
    if !response.status().is_success() {
        bail!("speaker status returned HTTP {}", response.status());
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim);
    if !content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json")) {
        bail!("speaker status content type must be application/json");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > 16 * 1024 {
            bail!("speaker status response is too large");
        }
        body.extend_from_slice(&chunk);
    }
    let status: HttpSpeakerStatus =
        serde_json::from_slice(&body).context("speaker status must be JSON with ok and volume")?;
    if !status.ok {
        bail!("speaker reports unavailable");
    }
    if status.volume > 100 {
        bail!("speaker status volume must be between 0 and 100");
    }
    Ok(status)
}

fn pcm(wav: &[u8]) -> anyhow::Result<&[u8]> {
    if wav.len() < 44 || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE" || &wav[36..40] != b"data" {
        bail!("TTS returned an invalid PCM WAV clip");
    }
    Ok(&wav[44..])
}

/// Convert 16-bit mono WAV to the speaker's rate and volume. Both HTTP and
/// raw TCP consume this result, so settings have the same meaning.
fn render_wav(wav: &[u8], sample_rate: i32, volume: f64) -> anyhow::Result<Vec<u8>> {
    let bytes = pcm(wav)?;
    if wav[20..22] != [1, 0]
        || wav[22..24] != [1, 0]
        || wav[34..36] != [16, 0]
        || bytes.len() % 2 != 0
        || !volume.is_finite()
        || !(0.0..=1.0).contains(&volume)
        || ![16_000, 22_050, 24_000, 44_100, 48_000].contains(&sample_rate)
    {
        bail!("speaker requires 16-bit mono PCM, a supported sample rate, and volume from 0 to 1");
    }
    let source_rate = u32::from_le_bytes(wav[24..28].try_into().unwrap());
    if source_rate == 0 {
        bail!("TTS WAV has no sample rate");
    }
    if source_rate == sample_rate as u32 && volume == 1.0 {
        return Ok(wav.to_vec());
    }
    let source_count = bytes.len() / 2;
    if source_count == 0 {
        return Ok(tts::kokoro::encode_wav(&[], sample_rate as u32));
    }
    let target_count = ((source_count as u64 * sample_rate as u64 + u64::from(source_rate) / 2)
        / u64::from(source_rate)) as usize;
    let sample = |index: usize| -> f64 {
        let i = index.min(source_count - 1) * 2;
        i16::from_le_bytes([bytes[i], bytes[i + 1]]) as f64 / i16::MAX as f64
    };
    let mut output = Vec::with_capacity(target_count);
    for index in 0..target_count {
        let position = index as f64 * source_rate as f64 / sample_rate as f64;
        let left = position.floor() as usize;
        let fraction = position.fract();
        let value = (sample(left) * (1.0 - fraction) + sample(left + 1) * fraction) * volume;
        output.push(value.clamp(-1.0, 1.0) as f32);
    }
    Ok(tts::kokoro::encode_wav(&output, sample_rate as u32))
}

/// A failed push may have reached the current clip without receiving an ACK.
/// Only clips after both counts are safe for browser fallback.
#[derive(Debug)]
pub struct PushFailure {
    pub acknowledged_clips: usize,
    pub ambiguous_clips: usize,
    pub error: anyhow::Error,
}
impl PushFailure {
    pub(super) fn unsent(error: anyhow::Error) -> Self {
        Self {
            acknowledged_clips: 0,
            ambiguous_clips: 0,
            error,
        }
    }

    fn after(acknowledged_clips: usize, ambiguous_clips: usize, error: anyhow::Error) -> Self {
        Self {
            acknowledged_clips,
            ambiguous_clips,
            error,
        }
    }
}

/// One speaker plays one stream at a time (it keeps a short line of waiting
/// streams and refuses more), so everything sent to a speaker — replies from
/// several sessions, the settings Test, streamed music — takes its turn here,
/// in arrival order (tokio's mutex is fair). `waiting` counts replies queued
/// behind the holder: long-running music yields the speaker to them.
pub(crate) struct SpeakerQueue {
    turn: tokio::sync::Mutex<()>,
    waiting: std::sync::atomic::AtomicUsize,
}

impl SpeakerQueue {
    /// Replies waiting for the speaker right now.
    pub(crate) fn replies_waiting(&self) -> usize {
        self.waiting.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Take the speaker for one reply, counted as waiting until it has it.
    async fn reply_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        struct Waiting<'a>(&'a std::sync::atomic::AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        self.waiting
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _waiting = Waiting(&self.waiting);
        self.turn.lock().await
    }

    /// Take the speaker for streamed music (not counted as a waiting reply).
    pub(crate) async fn music_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.turn.lock().await
    }
}

pub(crate) fn playback_queue(output_id: &str) -> Arc<SpeakerQueue> {
    type Queues = std::sync::Mutex<HashMap<String, Weak<SpeakerQueue>>>;
    static QUEUES: LazyLock<Queues> = LazyLock::new(Default::default);
    let mut queues = QUEUES.lock().unwrap_or_else(|e| e.into_inner());
    queues.retain(|_, queue| queue.strong_count() > 0);
    if let Some(queue) = queues.get(output_id).and_then(Weak::upgrade) {
        return queue;
    }
    let queue = Arc::new(SpeakerQueue {
        turn: tokio::sync::Mutex::new(()),
        waiting: std::sync::atomic::AtomicUsize::new(0),
    });
    queues.insert(output_id.to_owned(), Arc::downgrade(&queue));
    queue
}

/// Push complete reply in order. TCP keeps one connection for every clip.
/// On failure, distinguish clips acknowledged, possibly delivered, and untouched.
pub async fn push_wavs(output: &AudioOutput, wavs: &[Vec<u8>]) -> Result<usize, PushFailure> {
    push_wavs_to(output, wavs, false).await
}

/// [`push_wavs`] for music: on a raw-PCM speaker with a media port
/// (firmware 0.2.4+), sent there so the speaker shows its music light show.
pub async fn push_media_wavs(output: &AudioOutput, wavs: &[Vec<u8>]) -> Result<usize, PushFailure> {
    push_wavs_to(output, wavs, true).await
}

async fn push_wavs_to(
    output: &AudioOutput,
    wavs: &[Vec<u8>],
    media: bool,
) -> Result<usize, PushFailure> {
    let gain = sample_volume(output).await;
    let mut rendered = wavs
        .iter()
        .map(|wav| render_wav(wav, output.sample_rate, gain))
        .collect::<anyhow::Result<Vec<_>>>()
        .map_err(PushFailure::unsent)?;
    // One equalizer for the whole reply, so clips join without clicks.
    if let Some(mut eq) = eq::Equalizer::new(eq::EqSettings::of(output), output.sample_rate as u32)
    {
        for wav in &mut rendered {
            if wav.len() > 44 {
                eq.process(&mut wav[44..]);
            }
        }
    }
    let queue = playback_queue(&output.id);
    let _turn = queue.reply_turn().await;
    let (url, mut address) = destination(output).await.map_err(PushFailure::unsent)?;
    let mut acknowledged = 0;
    if output.kind == "tcp_pcm" {
        if media && let Some(port) = media_port(output).await {
            address.set_port(port);
        }
        let mut stream = connect_pcm(address).await.map_err(PushFailure::unsent)?;
        let mut written = 0;
        for wav in &rendered {
            let bytes = pcm(wav).map_err(|e| PushFailure::after(0, written, e))?;
            // The speaker reads only as fast as it plays, so a write takes
            // about as long as the clip itself.
            let playtime =
                Duration::from_secs_f64(bytes.len() as f64 / (2.0 * f64::from(output.sample_rate)));
            tokio::time::timeout(SEND_TIMEOUT + playtime, stream.write_all(bytes))
                .await
                .map_err(|e| PushFailure::after(0, written + 1, e.into()))?
                .map_err(|e| PushFailure::after(0, written + 1, e.into()))?;
            // TCP has no application ACK; a successful write still may be in flight.
            written += 1;
        }
        stream
            .shutdown()
            .await
            .map_err(|e| PushFailure::after(0, written, e.into()))?;
        Ok(written)
    } else {
        let host = url
            .host_str()
            .unwrap_or_default()
            .trim_matches(&['[', ']'][..]);
        let client = crate::http_client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(SEND_TIMEOUT)
            .no_proxy()
            .resolve(host, address)
            .build()
            .map_err(|e| PushFailure::unsent(e.into()))?;
        for wav in &rendered {
            let mut busy_retries = 0;
            loop {
                let response = match client
                    .post(url.clone())
                    .header(reqwest::header::CONTENT_TYPE, "audio/wav")
                    .body(wav.clone())
                    .send()
                    .await
                {
                    Ok(response) => response,
                    Err(error) => {
                        // A failed connect cannot have sent this clip. Other errors
                        // include a receiver that consumed WAV then lost its ACK.
                        let ambiguous = usize::from(!error.is_connect());
                        return Err(PushFailure::after(acknowledged, ambiguous, error.into()));
                    }
                };
                if response.status().is_success() {
                    acknowledged += 1;
                    break;
                }
                if response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
                    if busy_retries < BUSY_RETRIES {
                        busy_retries += 1;
                        tokio::time::sleep(BUSY_RETRY_DELAY).await;
                        continue;
                    }
                    // The firmware contract reserves 503 for a clip it rejected,
                    // so this clip and every later clip remain safe to fall back.
                    return Err(PushFailure::after(
                        acknowledged,
                        0,
                        anyhow::anyhow!("speaker remained busy after retries"),
                    ));
                }
                return Err(PushFailure::after(
                    acknowledged,
                    1,
                    anyhow::anyhow!("speaker returned HTTP {}", response.status()),
                ));
            }
        }
        Ok(acknowledged)
    }
}

/// Ordered sentence clips. Existing assistant voice and browser rate are used.
/// All TTS completes before transport starts, so TTS failure never leaves a
/// partly spoken reply on the speaker.
pub async fn synthesize_reply(
    state: &AppState,
    voice: Option<&str>,
    rate: Option<f32>,
    clips: &[String],
) -> anyhow::Result<Vec<Vec<u8>>> {
    synthesize_with_db(&state.db, Some(&state.config.data_dir), voice, rate, clips).await
}

pub(super) async fn synthesize_with_db(
    db: &crate::db::Db,
    data_dir: Option<&std::path::Path>,
    voice: Option<&str>,
    rate: Option<f32>,
    clips: &[String],
) -> anyhow::Result<Vec<Vec<u8>>> {
    if clips.is_empty() || clips.len() > MAX_CLIPS || clips.iter().any(|s| s.trim().is_empty()) {
        bail!("give one to {MAX_CLIPS} nonempty sentence clips");
    }
    let rate = rate.unwrap_or(1.0).clamp(0.5, 2.0);
    let mut wavs = Vec::with_capacity(clips.len());
    if let Some(studio_voice) = voice.and_then(|v| v.strip_prefix(speech_server::VOICE_PREFIX)) {
        let server = speech_server::load(db)
            .await?
            .context("speech server is not configured")?;
        for text in clips {
            if text.chars().count() > speech_server::MAX_TEXT_CHARS {
                bail!("sentence clip is too long");
            }
            wavs.push(server.speak(text, studio_voice, rate).await?);
        }
    } else {
        let svc = tts::service_for(data_dir.context("Kokoro data directory unavailable")?);
        let lex = tts::lexicon::store(db).await.ok();
        let voice = voice.map(|v| v.strip_prefix("kokoro:").unwrap_or(v));
        for text in clips {
            let wav = match svc
                .synthesize(text, voice, Some(rate), None, lex.clone())
                .await
            {
                Ok(wav) => wav,
                Err(tts::TtsError::NotReady(_)) => {
                    svc.prepare();
                    let mut result = None;
                    for _ in 0..20 {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        match svc
                            .synthesize(text, voice, Some(rate), None, lex.clone())
                            .await
                        {
                            Ok(wav) => {
                                result = Some(wav);
                                break;
                            }
                            Err(tts::TtsError::NotReady(_)) => continue,
                            Err(e) => return Err(e.into()),
                        }
                    }
                    result.context("TTS is still preparing")?
                }
                Err(e) => return Err(e.into()),
            };
            wavs.push(wav);
        }
    }
    Ok(wavs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_address_is_refused_without_admin_override() {
        assert!(validate_address("http_wav", "http://8.8.8.8:1234/audio", false).is_err());
        assert!(validate_address("tcp_pcm", "tcp://192.168.1.10:9000", false).is_ok());
        assert!(validate_address("http_wav", "http://8.8.8.8:1234/audio", true).is_ok());
        assert!(validate_address("http_wav", "http://[::1]:9000/play", false).is_ok());
        assert!(validate_address("http_wav", "http://speaker.example/audio", false).is_err());
    }

    #[test]
    fn hub_url_is_a_private_ws_url_unless_public_is_allowed() {
        assert!(validate_hub_url("ws://192.168.1.10:8080/", false).is_ok());
        assert!(validate_hub_url("ws://speaker.local:8080/hub", false).is_ok());
        assert!(validate_hub_url("ws://[::1]:8080/", false).is_ok());
        assert!(validate_hub_url("ws://8.8.8.8:8080/", false).is_err());
        assert!(validate_hub_url("ws://8.8.8.8:8080/", true).is_ok());
        assert!(validate_hub_url("ws://hub.example:8080/", false).is_err());
        for bad in [
            "http://192.168.1.10:8080/",
            "wss://192.168.1.10:8080/",
            "ws://user:pw@192.168.1.10:8080/",
            "ws://192.168.1.10:8080/?token=x",
            "ws://192.168.1.10:8080/#x",
            "not a url",
        ] {
            assert!(validate_hub_url(bad, true).is_err(), "{bad}");
        }
    }

    /// Two replies for one speaker take turns: the second stream starts only
    /// after the first is complete (the speaker plays one stream at a time).
    #[tokio::test]
    async fn one_speaker_streams_one_reply_at_a_time() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let streaming = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let server = {
            let (streaming, most) = (streaming.clone(), most.clone());
            tokio::spawn(async move {
                let mut readers = Vec::new();
                for _ in 0..2 {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let (streaming, most) = (streaming.clone(), most.clone());
                    readers.push(tokio::spawn(async move {
                        let mut received = vec![0u8; 1];
                        assert_eq!(stream.read(&mut received).await.unwrap(), 1);
                        let now = streaming.fetch_add(1, Ordering::SeqCst) + 1;
                        most.fetch_max(now, Ordering::SeqCst);
                        // A slow reader: a stream sent alongside would start now.
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        stream.read_to_end(&mut received).await.unwrap();
                        streaming.fetch_sub(1, Ordering::SeqCst);
                        received
                    }));
                }
                let mut received = Vec::new();
                for reader in readers {
                    received.push(reader.await.unwrap());
                }
                received
            })
        };
        let mut speaker = row("tcp_pcm", format!("tcp://127.0.0.1:{port}"));
        speaker.id = "one-reply-at-a-time".into();
        let wav = tts::kokoro::encode_wav(&[0.1; 2400], tts::kokoro::SAMPLE_RATE);
        let (a, b) = tokio::join!(
            push_wavs(&speaker, std::slice::from_ref(&wav)),
            push_wavs(&speaker, std::slice::from_ref(&wav)),
        );
        assert_eq!((a.unwrap(), b.unwrap()), (1, 1));
        assert_eq!(server.await.unwrap(), vec![wav[44..].to_vec(); 2]);
        assert_eq!(most.load(Ordering::SeqCst), 1, "streams overlapped");
    }

    fn row(kind: &str, address: String) -> AudioOutput {
        AudioOutput {
            id: "test".into(),
            name: "Test speaker".into(),
            kind: kind.into(),
            address,
            sample_rate: 24_000,
            volume: 1.0,
            allow_public_address: false,
            created_at: String::new(),
            updated_at: String::new(),
            mic_enabled: false,
            hub_url: None,
            hub_token: None,
            eq_bass_db: 0.0,
            eq_mid_db: 0.0,
            eq_treble_db: 0.0,
        }
    }

    async fn receive_http_wav(listener: &tokio::net::TcpListener, status: &str) -> Vec<u8> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let (end, length) = loop {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(n > 0);
            request.extend_from_slice(&buf[..n]);
            if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..end]);
                let length: usize = headers
                    .lines()
                    .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
                    .unwrap()
                    .split(':')
                    .nth(1)
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                if request.len() >= end + 4 + length {
                    break (end, length);
                }
            }
        };
        let body = request[end + 4..end + 4 + length].to_vec();
        let response =
            format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        stream.write_all(response.as_bytes()).await.unwrap();
        body
    }
    async fn http_status_response(
        status_line: &str,
        content_type: &str,
        body: &[u8],
    ) -> anyhow::Result<Option<u8>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let status_line = status_line.to_string();
        let content_type = content_type.to_string();
        let body = body.to_vec();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            let headers = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });
        let speaker = row(
            "http_wav",
            format!("http://127.0.0.1:{}/play", address.port()),
        );
        let result = status(&speaker).await;
        server.await.unwrap();
        result
    }

    #[tokio::test]
    async fn http_status_accepts_required_contract() {
        assert_eq!(
            http_status_response("200 OK", "application/json", br#"{"ok":true,"volume":42}"#)
                .await
                .unwrap(),
            Some(42)
        );
    }

    #[tokio::test]
    async fn http_status_rejects_malformed_contract() {
        let error = http_status_response("200 OK", "text/plain", br#"{"ok":true,"volume":42}"#)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "speaker status content type must be application/json"
        );

        let error = http_status_response("200 OK", "application/json", b"online")
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("must be JSON with ok and volume")
        );
        let error = http_status_response("200 OK", "application/json", br#"{"ok":true}"#)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("must be JSON with ok and volume")
        );
    }

    #[tokio::test]
    async fn http_status_rejects_false_ok() {
        let error =
            http_status_response("200 OK", "application/json", br#"{"ok":false,"volume":50}"#)
                .await
                .unwrap_err();
        assert_eq!(error.to_string(), "speaker reports unavailable");
    }

    #[tokio::test]
    async fn http_status_rejects_out_of_range_volume() {
        let error =
            http_status_response("200 OK", "application/json", br#"{"ok":true,"volume":101}"#)
                .await
                .unwrap_err();
        assert_eq!(
            error.to_string(),
            "speaker status volume must be between 0 and 100"
        );
    }

    #[tokio::test]
    async fn http_status_rejects_oversized_body() {
        let error = http_status_response("200 OK", "application/json", &vec![b' '; 16 * 1024 + 1])
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "speaker status response is too large");
    }

    #[tokio::test]
    async fn http_status_requires_status_endpoint() {
        let error = http_status_response("404 Not Found", "text/plain", b"")
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "speaker status returned HTTP 404 Not Found"
        );
    }
    #[test]
    fn speaker_rate_and_volume_change_pcm_and_wav_header() {
        let source = tts::kokoro::encode_wav(&[0.8, 0.8], 24_000);
        let rendered = render_wav(&source, 48_000, 0.5).unwrap();
        assert_eq!(
            u32::from_le_bytes(rendered[24..28].try_into().unwrap()),
            48_000
        );
        assert_eq!(rendered.len(), 44 + 4 * 2);
        let first = i16::from_le_bytes(rendered[44..46].try_into().unwrap());
        assert!((i32::from(first) - 13_107).abs() < 16);
    }

    #[tokio::test]
    async fn http_push_keeps_sentence_clips_ordered() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let first = tts::kokoro::encode_wav(&[0.1], tts::kokoro::SAMPLE_RATE);
        let second = tts::kokoro::encode_wav(&[0.2], tts::kokoro::SAMPLE_RATE);
        let expected = vec![first.clone(), second.clone()];
        let server = tokio::spawn(async move {
            let mut received = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let (end, length) = loop {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]);
                        let length: usize = headers
                            .lines()
                            .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
                            .unwrap()
                            .split(':')
                            .nth(1)
                            .unwrap()
                            .trim()
                            .parse()
                            .unwrap();
                        if request.len() >= end + 4 + length {
                            break (end, length);
                        }
                    }
                };
                received.push(request[end + 4..end + 4 + length].to_vec());
                let response = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                stream.write_all(response).await.unwrap();
            }
            received
        });
        let speaker = row(
            "http_wav",
            format!("http://127.0.0.1:{}/audio", address.port()),
        );
        assert_eq!(push_wavs(&speaker, &expected).await.unwrap(), 2);
        let received = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, vec![first, second]);
    }

    #[tokio::test]
    async fn http_push_retries_busy_clip_then_preserves_order() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let first = tts::kokoro::encode_wav(&[0.1], tts::kokoro::SAMPLE_RATE);
        let second = tts::kokoro::encode_wav(&[0.2], tts::kokoro::SAMPLE_RATE);
        let server = tokio::spawn(async move {
            let mut received = Vec::new();
            received.push(receive_http_wav(&listener, "503 Service Unavailable").await);
            received.push(receive_http_wav(&listener, "200 OK").await);
            received.push(receive_http_wav(&listener, "200 OK").await);
            received
        });
        let speaker = row("http_wav", format!("http://127.0.0.1:{port}/play"));

        assert_eq!(
            push_wavs(&speaker, &[first.clone(), second.clone()])
                .await
                .unwrap(),
            2
        );
        assert_eq!(server.await.unwrap(), vec![first.clone(), first, second]);
    }

    #[tokio::test]
    async fn persistent_http_busy_leaves_rejected_and_later_clips_unsent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let first = tts::kokoro::encode_wav(&[0.1], tts::kokoro::SAMPLE_RATE);
        let second = tts::kokoro::encode_wav(&[0.2], tts::kokoro::SAMPLE_RATE);
        let third = tts::kokoro::encode_wav(&[0.3], tts::kokoro::SAMPLE_RATE);
        let server = tokio::spawn(async move {
            let mut received = Vec::new();
            received.push(receive_http_wav(&listener, "200 OK").await);
            for _ in 0..=BUSY_RETRIES {
                received.push(receive_http_wav(&listener, "503 Service Unavailable").await);
            }
            received
        });
        let speaker = row("http_wav", format!("http://127.0.0.1:{port}/play"));

        let failure = push_wavs(&speaker, &[first.clone(), second.clone(), third])
            .await
            .unwrap_err();
        assert_eq!(failure.acknowledged_clips, 1);
        assert_eq!(failure.ambiguous_clips, 0);
        assert_eq!(
            server.await.unwrap(),
            vec![first, second.clone(), second.clone(), second]
        );
    }

    #[tokio::test]
    async fn tcp_reply_uses_one_connection_for_ordered_pcm() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let first = tts::kokoro::encode_wav(&[0.1], tts::kokoro::SAMPLE_RATE);
        let second = tts::kokoro::encode_wav(&[0.2], tts::kokoro::SAMPLE_RATE);
        let expected = [first[44..].to_vec(), second[44..].to_vec()].concat();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err()
            );
            received
        });
        let speaker = row("tcp_pcm", format!("tcp://127.0.0.1:{port}"));
        assert_eq!(push_wavs(&speaker, &[first, second]).await.unwrap(), 2);
        assert_eq!(server.await.unwrap(), expected);
    }

    /// A busy PCM speaker accepts and closes at once; the reply retries and
    /// lands whole on the next connection.
    #[tokio::test]
    async fn tcp_busy_close_is_retried_not_counted_as_sent() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let wav = tts::kokoro::encode_wav(&[0.1, 0.2], tts::kokoro::SAMPLE_RATE);
        let expected = wav[44..].to_vec();
        let server = tokio::spawn(async move {
            drop(listener.accept().await.unwrap());
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await.unwrap();
            received
        });
        let speaker = row("tcp_pcm", format!("tcp://127.0.0.1:{port}"));
        assert_eq!(push_wavs(&speaker, &[wav]).await.unwrap(), 1);
        assert_eq!(server.await.unwrap(), expected);
    }

    #[tokio::test]
    async fn tcp_speaker_that_stays_busy_leaves_every_clip_unsent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            for _ in 0..=BUSY_RETRIES {
                drop(listener.accept().await.unwrap());
            }
        });
        let speaker = row("tcp_pcm", format!("tcp://127.0.0.1:{port}"));
        let wav = tts::kokoro::encode_wav(&[0.1], tts::kokoro::SAMPLE_RATE);
        let failure = push_wavs(&speaker, &[wav]).await.unwrap_err();
        assert_eq!(failure.acknowledged_clips, 0);
        assert_eq!(failure.ambiguous_clips, 0);
        assert_eq!(
            failure.error.to_string(),
            "speaker remained busy after retries"
        );
        server.await.unwrap();
    }

    /// A PCM speaker's status comes from its HTTP /status endpoint; the
    /// probe never touches the PCM port.
    #[tokio::test]
    async fn device_volume_is_set_over_http_and_switches_to_full_scale() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = http.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for status in ["200 OK", "404 Not Found"] {
                let (mut stream, _) = http.accept().await.unwrap();
                let mut request = vec![0u8; 2048];
                let n = stream.read(&mut request).await.unwrap();
                seen.push(String::from_utf8_lossy(&request[..n]).into_owned());
                let body = r#"{"ok":true,"volume":40}"#;
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
            seen
        });
        let mut speaker = row("tcp_pcm", "tcp://127.0.0.1:9".into());
        speaker.id = format!("device-volume-{port}");
        speaker.volume = 0.4;
        assert!(set_device_volume_at(&speaker, 0.4, port).await.unwrap());
        // Peckboard now sends full scale; the speaker applies the volume.
        assert_eq!(sample_volume(&speaker).await, 1.0);
        // Older firmware without /volume: Peckboard scales the samples.
        assert!(!set_device_volume_at(&speaker, 0.4, port).await.unwrap());
        assert_eq!(sample_volume(&speaker).await, 0.4);
        let seen = server.await.unwrap();
        assert!(seen[0].starts_with("POST /volume "), "{}", seen[0]);
        assert!(seen[0].ends_with(r#"{"volume":40}"#), "{}", seen[0]);
    }

    #[tokio::test]
    async fn tcp_status_reports_the_media_port() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_port = http.local_addr().unwrap().port();
        tokio::spawn(async move {
            for body in [
                &br#"{"ok":true,"volume":60,"pcm_port":8081,"pcm_media_port":8082}"#[..],
                &br#"{"ok":true,"volume":60,"pcm_port":8081}"#[..],
            ] {
                let (mut stream, _) = http.accept().await.unwrap();
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request).await.unwrap();
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(body).await.unwrap();
            }
        });
        let speaker = row("tcp_pcm", "tcp://127.0.0.1:9".into());
        let first = fetch_status(&speaker, http_port).await.unwrap();
        assert_eq!(first.pcm_media_port, Some(8082));
        // Older firmware: no media port, music goes to the PCM port.
        let second = fetch_status(&speaker, http_port).await.unwrap();
        assert_eq!(second.pcm_media_port, None);
    }

    #[tokio::test]
    async fn tcp_status_reads_http_status_without_touching_pcm_port() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let pcm = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pcm_port = pcm.local_addr().unwrap().port();
        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_port = http.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = http.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let n = stream.read(&mut request).await.unwrap();
            let body = br#"{"ok":true,"volume":60,"name":"roundspk-dac4","fw":"0.2.0","pcm_port":8081,"pcm_rate":24000,"busy":false}"#;
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            String::from_utf8_lossy(&request[..n]).into_owned()
        });
        let speaker = row("tcp_pcm", format!("tcp://127.0.0.1:{pcm_port}"));
        assert_eq!(
            status_with_pcm_status_port(&speaker, http_port)
                .await
                .unwrap(),
            Some(60)
        );
        assert!(server.await.unwrap().starts_with("GET /status "));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), pcm.accept())
                .await
                .is_err(),
            "status must not connect to the PCM port"
        );
    }
    #[tokio::test]
    async fn offline_speaker_returns_zero_sent_for_browser_fallback() {
        // Reserve a port without listening, so another test cannot reuse it.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = socket.local_addr().unwrap().port();
        let speaker = row("tcp_pcm", format!("tcp://127.0.0.1:{port}"));
        let wav = tts::kokoro::encode_wav(&[0.2], tts::kokoro::SAMPLE_RATE);
        let err = push_wavs(&speaker, &[wav]).await.unwrap_err();
        assert_eq!(err.acknowledged_clips, 0);
        assert_eq!(err.ambiguous_clips, 0);
    }

    #[tokio::test]
    async fn consumed_http_wav_without_ack_is_ambiguous_and_stops_push() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let first = tts::kokoro::encode_wav(&[0.1], tts::kokoro::SAMPLE_RATE);
        let second = tts::kokoro::encode_wav(&[0.2], tts::kokoro::SAMPLE_RATE);
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let (end, length) = loop {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..end]);
                    let length: usize = headers
                        .lines()
                        .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
                        .unwrap()
                        .split(':')
                        .nth(1)
                        .unwrap()
                        .trim()
                        .parse()
                        .unwrap();
                    if request.len() >= end + 4 + length {
                        break (end, length);
                    }
                }
            };
            let body = request[end + 4..end + 4 + length].to_vec();
            drop(stream); // Receiver consumed the WAV but lost its HTTP ACK.
            assert!(
                tokio::time::timeout(Duration::from_millis(100), listener.accept())
                    .await
                    .is_err()
            );
            body
        });
        let speaker = row("http_wav", format!("http://127.0.0.1:{port}/play"));
        let failure = push_wavs(&speaker, &[first.clone(), second])
            .await
            .unwrap_err();
        assert_eq!(failure.acknowledged_clips, 0);
        assert_eq!(failure.ambiguous_clips, 1);
        assert_eq!(server.await.unwrap(), first);
    }

    #[tokio::test]
    async fn reply_completion_routes_audio_without_browser_clients() {
        // Own session id: the turn route is process-wide state.
        const SID: &str = "voice-routes";
        use crate::db::{
            Db,
            models::{NewFolder, NewSession},
        };
        use crate::provider::{agent::emit_event, stream::ProviderEvent};
        use crate::ws::broadcaster::Broadcaster;
        let db = Db::in_memory().unwrap();
        db.create_folder(NewFolder {
            id: "f".into(),
            name: "f".into(),
            path: ".".into(),
            created_at: String::new(),
        })
        .await
        .unwrap();
        db.create_session(NewSession {
            id: SID.into(),
            name: "Assistant".into(),
            folder_id: "f".into(),
            expert_kind: Some("voice".into()),
            is_expert: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let assistant = db.default_assistant().await.unwrap();
        db.set_assistant_session(&assistant.id, Some(SID))
            .await
            .unwrap();
        db.create_audio_output(row("http_wav", "http://127.0.0.1:1/play".into()))
            .await
            .unwrap();
        // A turn heard by speaker "test".
        routing::begin_turn(SID, Some("test"));
        let broadcaster = Broadcaster::new(); // No WS/browser subscribers.
        emit_event(
            &db,
            &broadcaster,
            SID,
            ProviderEvent::Started {
                model: "mock:echo".into(),
                conversation_id: None,
                metadata: serde_json::json!({}),
            },
        )
        .await;
        emit_event(
            &db,
            &broadcaster,
            SID,
            ProviderEvent::Text {
                text: "Server reply.".into(),
                parent_tool_use_id: None,
            },
        )
        .await;
        emit_event(
            &db,
            &broadcaster,
            SID,
            ProviderEvent::Completed {
                conversation_id: None,
                result_meta: serde_json::json!({}),
            },
        )
        .await;
        let result = db
            .latest_event_of_kinds(SID, &["audio-output-result"])
            .await
            .unwrap();
        assert!(
            result.is_some(),
            "server completion must produce speaker outcome with zero browser clients"
        );
        let end = db
            .latest_event_of_kinds(SID, &["agent-end"])
            .await
            .unwrap()
            .unwrap();
        // Repeated completion delivery must reuse its durable receipt.
        replies::complete(&db, &broadcaster, &end).await.unwrap();
        let outcomes: Vec<_> = db
            .list_events_by_session(SID, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "audio-output-result")
            .collect();
        assert_eq!(outcomes.len(), 1);
        let data: serde_json::Value = serde_json::from_str(&outcomes[0].data).unwrap();
        assert_eq!(data["played"], false);
        assert!(data["error"].as_str().unwrap().contains("Kokoro"));
        let reply = data["reply_id"].as_str().unwrap();
        let (a, b) = tokio::join!(
            replies::claim_fallback(&db, SID, reply),
            replies::claim_fallback(&db, SID, reply),
        );
        let claims = [a.unwrap().unwrap(), b.unwrap().unwrap()];
        assert_eq!(claims.iter().filter(|v| v["granted"] == true).count(), 1);
        assert_eq!(
            claims
                .iter()
                .filter_map(|v| v["remaining"].as_array())
                .map(Vec::len)
                .sum::<usize>(),
            1
        );
        assert_eq!(
            replies::claim_fallback(&db, SID, reply)
                .await
                .unwrap()
                .unwrap()["granted"],
            false
        );
        assert!(
            replies::claim_fallback(&db, "other-session", reply)
                .await
                .unwrap()
                .is_none()
        );
        // Persistent providers can answer again without another Started.
        emit_event(
            &db,
            &broadcaster,
            SID,
            ProviderEvent::Text {
                text: "Subagent narration must stay silent.".into(),
                parent_tool_use_id: Some("child".into()),
            },
        )
        .await;
        emit_event(
            &db,
            &broadcaster,
            SID,
            ProviderEvent::Text {
                text: "Next reply.".into(),
                parent_tool_use_id: None,
            },
        )
        .await;
        emit_event(
            &db,
            &broadcaster,
            SID,
            ProviderEvent::Completed {
                conversation_id: None,
                result_meta: serde_json::json!({}),
            },
        )
        .await;
        let next = db
            .latest_event_of_kinds(SID, &["audio-output-result"])
            .await
            .unwrap()
            .unwrap();
        let next: serde_json::Value = serde_json::from_str(&next.data).unwrap();
        assert_ne!(next["reply_id"], data["reply_id"]);
        assert_eq!(next["clips"], serde_json::json!(["Next reply."]));
        // Each owned reply finished its speaker turn once (nothing was
        // spoken: Kokoro is unavailable here); the repeated completion,
        // which owned nothing, did not.
        assert_eq!(
            replies::test_hook::finished(SID),
            vec![("test".to_string(), false), ("test".to_string(), false)]
        );
        routing::begin_turn(SID, None);
    }
}

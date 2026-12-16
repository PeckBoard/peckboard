//! Streamed audio into a speaker, e.g. from a Spotify Connect bridge
//! (librespot's `subprocess` backend). A local Unix socket,
//! `<data dir>/speaker-audio.sock` (owner-only), takes one header line
//! `<speaker name or id> <sample rate> <channels>\n` followed by raw s16le
//! PCM, and plays it on that `tcp_pcm` speaker, converted to the speaker's
//! mono rate and volume.
//!
//! Replies come first. Before every chunk the stream checks the speaker's
//! playback queue; when a reply is waiting it closes its speaker stream and
//! stops reading. The source is paced by the socket, so it pauses rather
//! than skipping ahead. After the reply has played, the stream reopens and
//! carries on where it stopped. A source that goes quiet (paused) releases
//! the speaker after [`IDLE`] and takes it again when audio comes back.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use super::{connect_pcm, destination, media_port, playback_queue, sample_volume};
use crate::db::Db;
use crate::db::models::AudioOutput;
use crate::state::AppState;

/// File name of the input socket inside the data directory.
pub const SOCKET_NAME: &str = "speaker-audio.sock";
/// No audio for this long: give the speaker back (the source paused).
const IDLE: Duration = Duration::from_secs(3);
/// Longest wait for the speaker to take one chunk (it reads at play speed).
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HEADER: usize = 256;
/// How often a playing stream re-reads the speaker's volume and equalizer.
const SETTINGS_REFRESH: Duration = Duration::from_secs(1);

/// Where the input socket lives for a data directory.
pub fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SOCKET_NAME)
}

/// Boot entry: listen on the input socket. Returns immediately.
pub fn start(state: Arc<AppState>) {
    let path = socket_path(&state.config.data_dir);
    let db = state.db.clone();
    tokio::spawn(async move {
        if let Err(e) = serve(db, &path).await {
            tracing::warn!(path = %path.display(), "speaker audio input unavailable: {e:#}");
        }
    });
}

#[cfg(unix)]
async fn serve(db: Db, path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(path);
    let listener = tokio::net::UnixListener::bind(path).context("bind speaker audio socket")?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    tracing::info!(path = %path.display(), "speaker audio input listening");
    loop {
        let (conn, _) = listener.accept().await?;
        let db = db.clone();
        tokio::spawn(async move {
            if let Err(e) = play(&db, conn).await {
                tracing::warn!("speaker audio stream ended: {e:#}");
            }
        });
    }
}

#[cfg(not(unix))]
async fn serve(_db: Db, _path: &Path) -> anyhow::Result<()> {
    bail!("speaker audio input needs Unix sockets")
}

/// The stream header: which speaker, and the PCM format that follows.
#[derive(Debug, PartialEq)]
struct Header {
    speaker: String,
    rate: u32,
    channels: u16,
}

/// `<speaker name or id> <rate> <channels>`; the name may contain spaces.
fn parse_header(line: &str) -> anyhow::Result<Header> {
    let mut parts = line.trim().rsplitn(3, ' ');
    let channels: u16 = parts.next().unwrap_or("").parse().context("channels")?;
    let rate: u32 = parts.next().unwrap_or("").parse().context("sample rate")?;
    let speaker = parts.next().unwrap_or("").trim().to_string();
    if speaker.is_empty() {
        bail!("header names no speaker");
    }
    if !(8_000..=192_000).contains(&rate) {
        bail!("sample rate {rate} out of range");
    }
    if !(1..=2).contains(&channels) {
        bail!("channels must be 1 or 2");
    }
    Ok(Header {
        speaker,
        rate,
        channels,
    })
}

/// Read the header, find the speaker, and play the rest of `input` on it.
pub(crate) async fn play<R: AsyncRead + Unpin>(db: &Db, mut input: R) -> anyhow::Result<()> {
    let mut line = Vec::new();
    loop {
        let mut b = [0u8; 1];
        if input.read(&mut b).await? == 0 {
            bail!("stream closed before its header");
        }
        if b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
        if line.len() > MAX_HEADER {
            bail!("header too long");
        }
    }
    let header = parse_header(&String::from_utf8_lossy(&line))?;
    let outputs = db.list_audio_outputs().await?;
    let output = outputs
        .into_iter()
        .find(|o| o.id == header.speaker || o.name.eq_ignore_ascii_case(&header.speaker))
        .with_context(|| format!("no speaker named {:?}", header.speaker))?;
    if output.kind != "tcp_pcm" {
        bail!("{} is not a TCP PCM speaker", output.name);
    }
    tracing::info!(speaker = %output.name, rate = header.rate, channels = header.channels, "speaker audio stream started");
    let result = stream_to_speaker(&output, input, header.rate, header.channels, Some(db)).await;
    tracing::info!(speaker = %output.name, "speaker audio stream finished");
    result
}

/// How one speaker session ended.
enum Session {
    /// The source closed: done.
    Ended,
    /// A reply is waiting for the speaker.
    Yield,
    /// The source went quiet.
    Idle,
}

/// Play `input` (s16le, `rate` Hz, `channels`) on `output`, yielding the
/// speaker to replies and releasing it while the source is quiet. With `db`,
/// the speaker's volume and equalizer are re-read about once a second, so a
/// change in Settings is heard while the music plays.
pub(crate) async fn stream_to_speaker<R: AsyncRead + Unpin>(
    output: &AudioOutput,
    mut input: R,
    rate: u32,
    channels: u16,
    db: Option<&Db>,
) -> anyhow::Result<()> {
    let mut settings = (output.volume, super::eq::EqSettings::of(output));
    let mut refreshed = std::time::Instant::now();
    let queue = playback_queue(&output.id);
    let mut conv = Converter::new(
        rate,
        output.sample_rate as u32,
        channels,
        sample_volume(output).await,
    );
    let mut eq =
        super::eq::Equalizer::new(super::eq::EqSettings::of(output), output.sample_rate as u32);
    let mut pending: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 8192];
    // Music goes to the speaker's media port when it has one (it then
    // shows its music light show); asked once per stream.
    let media = media_port(output).await;
    loop {
        let _turn = queue.music_turn().await;
        let (_, mut address) = destination(output).await?;
        if let Some(port) = media {
            address.set_port(port);
        }
        let mut tcp = connect_pcm(address).await?;
        let mut out = Vec::new();
        conv.push(&std::mem::take(&mut pending), &mut out);
        if let Some(eq) = eq.as_mut() {
            eq.process(&mut out);
        }
        let ended = loop {
            if !out.is_empty() {
                tokio::time::timeout(WRITE_TIMEOUT, tcp.write_all(&out))
                    .await
                    .context("speaker stopped taking audio")?
                    .context("speaker closed the stream")?;
                out.clear();
            }
            if queue.replies_waiting() > 0 {
                break Session::Yield;
            }
            if let Some(db) = db
                && refreshed.elapsed() >= SETTINGS_REFRESH
            {
                refreshed = std::time::Instant::now();
                if let Ok(Some(row)) = db.get_audio_output(&output.id).await {
                    let now = (row.volume, super::eq::EqSettings::of(&row));
                    if now != settings {
                        conv.volume = sample_volume(&row).await.clamp(0.0, 1.0) as f32;
                        if now.1 != settings.1 {
                            eq = super::eq::Equalizer::new(now.1, output.sample_rate as u32);
                        }
                        settings = now;
                    }
                }
            }
            match tokio::time::timeout(IDLE, input.read(&mut buf)).await {
                Err(_) => break Session::Idle,
                Ok(Ok(0)) => break Session::Ended,
                Ok(Ok(n)) => {
                    conv.push(&buf[..n], &mut out);
                    if let Some(eq) = eq.as_mut() {
                        eq.process(&mut out);
                    }
                }
                Ok(Err(e)) => return Err(e.into()),
            }
        };
        let _ = tcp.shutdown().await;
        drop(tcp);
        match ended {
            Session::Ended => return Ok(()),
            Session::Yield => {
                tracing::debug!(speaker = %output.name, "speaker audio stream yields to a reply");
            }
            Session::Idle => {
                // Give the speaker back while paused; wait for audio again.
                drop(_turn);
                let n = input.read(&mut buf).await?;
                if n == 0 {
                    return Ok(());
                }
                pending.extend_from_slice(&buf[..n]);
            }
        }
    }
}

/// s16le interleaved PCM at one rate → s16le mono at another, with volume.
/// Linear interpolation; state carries across chunks (and split frames).
struct Converter {
    step: f64,
    channels: usize,
    volume: f32,
    /// Position of the next output sample, relative to `prev`.
    pos: f64,
    prev: f32,
    /// Bytes of a frame split across chunks.
    partial: Vec<u8>,
}

impl Converter {
    fn new(in_rate: u32, out_rate: u32, channels: u16, volume: f64) -> Self {
        Self {
            step: f64::from(in_rate) / f64::from(out_rate.max(1)),
            channels: usize::from(channels.max(1)),
            volume: volume.clamp(0.0, 1.0) as f32,
            pos: 1.0,
            prev: 0.0,
            partial: Vec::new(),
        }
    }

    fn push(&mut self, bytes: &[u8], out: &mut Vec<u8>) {
        let frame = 2 * self.channels;
        let mut data = std::mem::take(&mut self.partial);
        data.extend_from_slice(bytes);
        let whole = data.len() / frame * frame;
        self.partial = data[whole..].to_vec();
        let mono: Vec<f32> = data[..whole]
            .chunks_exact(frame)
            .map(|f| {
                let sum: f32 = f
                    .chunks_exact(2)
                    .map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])))
                    .sum();
                sum / self.channels as f32
            })
            .collect();
        let n = mono.len();
        if n == 0 {
            return;
        }
        let prev = self.prev;
        let at = |i: usize| if i == 0 { prev } else { mono[i - 1] };
        // Sample i of the virtual sequence [prev, mono...]; i + 1 must exist.
        while (self.pos.floor() as usize) < n {
            let i = self.pos.floor() as usize;
            let f = (self.pos - i as f64) as f32;
            let s = at(i) * (1.0 - f) + at(i + 1) * f;
            let v = (s * self.volume).round().clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&v.to_le_bytes());
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev = mono[n - 1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::audio_outputs::push_wavs;
    use crate::service::tts;

    fn speaker(port: u16) -> AudioOutput {
        AudioOutput {
            id: format!("stream-test-{port}"),
            name: "Kitchen".into(),
            kind: "tcp_pcm".into(),
            address: format!("tcp://127.0.0.1:{port}"),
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

    #[test]
    fn speaker_stream_header_allows_spaces_in_the_name() {
        assert_eq!(
            parse_header("Kitchen speaker 44100 2\n").unwrap(),
            Header {
                speaker: "Kitchen speaker".into(),
                rate: 44_100,
                channels: 2
            }
        );
        assert!(parse_header("Kitchen 44100 3").is_err());
        assert!(parse_header("44100 2").is_err());
    }

    #[test]
    fn speaker_stream_converts_stereo_44k_to_mono_24k_across_chunks() {
        let mut conv = Converter::new(44_100, 24_000, 2, 0.5);
        // One second of stereo: left 1000, right 3000 → mono 2000, volume 0.5 → 1000.
        let frame = [1000i16.to_le_bytes(), 3000i16.to_le_bytes()].concat();
        let second: Vec<u8> = frame.iter().copied().cycle().take(44_100 * 4).collect();
        let mut out = Vec::new();
        // Split mid-frame to exercise the carry.
        conv.push(&second[..10_001], &mut out);
        conv.push(&second[10_001..], &mut out);
        let samples = out.len() / 2;
        assert!((23_990..=24_010).contains(&samples), "{samples}");
        let last = i16::from_le_bytes([out[out.len() - 2], out[out.len() - 1]]);
        assert_eq!(last, 1000);
    }

    /// A volume change in Settings is heard while the music plays.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn speaker_stream_follows_a_volume_change_while_playing() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut all = Vec::new();
            let _ = s.read_to_end(&mut all).await;
            all
        });
        let db = crate::db::Db::in_memory().unwrap();
        let out = speaker(port);
        db.create_audio_output(out.clone()).await.unwrap();
        let (mut source, input) = tokio::io::duplex(64 * 1024);
        let music = {
            let (out, db) = (out.clone(), db.clone());
            tokio::spawn(async move { stream_to_speaker(&out, input, 24_000, 1, Some(&db)).await })
        };
        let chunk: Vec<u8> = 1000i16.to_le_bytes().repeat(1_200);
        for i in 0..60 {
            if i == 20 {
                let mut row = out.clone();
                row.volume = 0.5;
                assert!(db.update_audio_output(row).await.unwrap());
            }
            source.write_all(&chunk).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        drop(source);
        music.await.unwrap().unwrap();
        let all = received.await.unwrap();
        let sample = |i: usize| i16::from_le_bytes([all[2 * i], all[2 * i + 1]]);
        assert_eq!(sample(10), 1000, "full volume at first");
        assert_eq!(
            sample(all.len() / 2 - 10),
            500,
            "half volume after the change"
        );
    }

    /// Music plays on the speaker; a reply takes the speaker, plays whole on
    /// its own stream, and the music continues on a new stream afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn speaker_stream_yields_to_a_reply_then_resumes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (got_tx, mut got_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let playing = Arc::new(tokio::sync::Notify::new());
        // The fake speaker: one stream at a time, recording each; it says
        // when the first audio arrives.
        {
            let playing = playing.clone();
            tokio::spawn(async move {
                loop {
                    let (mut s, _) = listener.accept().await.unwrap();
                    let mut all = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match s.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if all.is_empty() {
                                    playing.notify_one();
                                }
                                all.extend_from_slice(&buf[..n]);
                            }
                        }
                    }
                    if got_tx.send(all).is_err() {
                        break;
                    }
                }
            });
        }
        let out = speaker(port);
        let (mut source, input) = tokio::io::duplex(64 * 1024);
        let music = {
            let out = out.clone();
            tokio::spawn(async move { stream_to_speaker(&out, input, 24_000, 1, None).await })
        };
        // Music: a steady 500.
        let chunk: Vec<u8> = 500i16.to_le_bytes().repeat(2_400);
        let feeder = tokio::spawn(async move {
            for _ in 0..80 {
                if source.write_all(&chunk).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            drop(source);
        });
        // Once music is playing, a reply arrives.
        tokio::time::timeout(Duration::from_secs(5), playing.notified())
            .await
            .expect("music reaches the speaker");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let wav = tts::kokoro::encode_wav(&[0.25; 480], 24_000);
        let reply_pcm = wav[44..].to_vec();
        assert_eq!(push_wavs(&out, &[wav]).await.unwrap(), 1);

        feeder.await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), music)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let first = got_rx.recv().await.unwrap();
        let second = got_rx.recv().await.unwrap();
        let third = got_rx.recv().await.unwrap();
        assert!(!first.is_empty() && first.chunks(2).all(|s| s == 500i16.to_le_bytes()));
        assert_eq!(second, reply_pcm, "the reply plays whole on its own stream");
        assert!(!third.is_empty() && third.chunks(2).all(|s| s == 500i16.to_le_bytes()));
    }
}

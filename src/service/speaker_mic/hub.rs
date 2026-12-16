//! The speaker hub WebSocket (roundspk firmware 0.2.x): one connection per
//! speaker (a new one replaces the old), a `hello` from the speaker first,
//! our `hello` with the token when one is set, then JSON commands (`mic`,
//! `led`) up and binary mic frames (`0x01` + s16le mono 16 kHz) down.

use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use reqwest::Url;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::db::models::AudioOutput;
use crate::service::audio_outputs::validate_address;

/// Port the hub listens on when no `hub_url` is set.
pub(crate) const HUB_PORT: u16 = 8080;
/// First byte of a mic audio frame.
pub(crate) const MIC_FRAME: u8 = 0x01;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// The speaker drops a client that hasn't said hello in 5 s; it says
/// hello first, so wait as long for its.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_MESSAGE: usize = 64 * 1024;

pub(crate) type HubStream = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// Where a speaker's hub is, policy-checked like the speaker address.
pub(crate) fn hub_url(output: &AudioOutput) -> anyhow::Result<Url> {
    let url = match output
        .hub_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        Some(u) => {
            let url = Url::parse(u).context("invalid hub URL")?;
            if url.scheme() != "ws"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                bail!("hub URL must be a ws:// URL without credentials or fragment");
            }
            url
        }
        None => {
            let speaker =
                validate_address(&output.kind, &output.address, output.allow_public_address)?;
            let host = speaker.host_str().context("speaker has no host")?;
            Url::parse(&format!("ws://{host}:{HUB_PORT}/")).context("invalid hub URL")?
        }
    };
    let host = url.host_str().context("hub URL has no host")?;
    let port = url.port_or_known_default().context("hub URL has no port")?;
    // The same private-address policy as the speaker itself.
    validate_address(
        "tcp_pcm",
        &format!("tcp://{host}:{port}"),
        output.allow_public_address,
    )?;
    Ok(url)
}

/// Resolve, re-check every answer against the policy, and connect to the
/// pinned address.
async fn connect_tcp(url: &Url, allow_public: bool) -> anyhow::Result<tokio::net::TcpStream> {
    let host = url
        .host_str()
        .context("hub URL has no host")?
        .trim_matches(&['[', ']'][..]);
    let port = url.port_or_known_default().context("hub URL has no port")?;
    let addrs: Vec<_> =
        tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, port)))
            .await
            .context("hub DNS timed out")??
            .collect();
    for addr in &addrs {
        validate_address("tcp_pcm", &format!("tcp://{addr}"), allow_public)
            .context("hub DNS resolved to a refused address")?;
    }
    let addr = addrs.first().context("hub hostname did not resolve")?;
    tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr))
        .await
        .context("hub connection timed out")?
        .context("hub connection failed")
}

/// Connect, exchange hellos and turn the mics on.
pub(crate) async fn connect(output: &AudioOutput) -> anyhow::Result<HubStream> {
    let url = hub_url(output)?;
    let tcp = connect_tcp(&url, output.allow_public_address).await?;
    let _ = tcp.set_nodelay(true);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (mut ws, _) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio_tungstenite::client_async_with_config(url.as_str(), tcp, Some(config)),
    )
    .await
    .context("hub handshake timed out")?
    .context("hub handshake failed")?;
    let hello = tokio::time::timeout(HELLO_TIMEOUT, async {
        while let Some(msg) = ws.next().await {
            match msg? {
                Message::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
                    if v["type"] == "hello" {
                        return Ok(v);
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        bail!("hub closed before hello")
    })
    .await
    .context("hub sent no hello")??;
    let token = output
        .hub_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    match token {
        Some(token) => send(&mut ws, json!({ "type": "hello", "token": token })).await?,
        None if hello["auth_required"] == true => {
            bail!("the speaker hub requires a token; set one on the speaker")
        }
        None => {}
    }
    send(&mut ws, mic_on()).await?;
    Ok(ws)
}

pub(crate) async fn send(ws: &mut HubStream, v: Value) -> anyhow::Result<()> {
    ws.send(Message::Text(v.to_string().into()))
        .await
        .context("hub send failed")
}

pub(crate) fn mic_on() -> Value {
    json!({ "type": "mic", "enable": true, "channels": 1, "gain_db": 12, "duck": true })
}

pub(crate) fn mic_off() -> Value {
    json!({ "type": "mic", "enable": false })
}

/// Ring commands. `Wake` plays the comet in the assistant's colour, then
/// the speaker shows listening by itself.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Led {
    Wake(String),
    Thinking,
    Idle,
}

impl Led {
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Led::Wake(color) => json!({ "type": "led", "mode": "wake", "color": color }),
            Led::Thinking => json!({ "type": "led", "mode": "thinking" }),
            Led::Idle => json!({ "type": "led", "mode": "idle" }),
        }
    }
}

/// `#rrggbb` as the ring colour; anything else (or none) is white.
pub(crate) fn ring_color(color: Option<&str>) -> String {
    match color.map(str::trim) {
        Some(c)
            if c.len() == 7
                && c.starts_with('#')
                && c[1..].chars().all(|ch| ch.is_ascii_hexdigit()) =>
        {
            c.to_ascii_lowercase()
        }
        _ => "#ffffff".to_string(),
    }
}

/// A mic frame's samples (`None` for anything else).
pub(crate) fn decode_frame(data: &[u8]) -> Option<Vec<i16>> {
    let (&kind, pcm) = data.split_first()?;
    if kind != MIC_FRAME || pcm.is_empty() {
        return None;
    }
    Some(
        pcm.chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn output(address: &str, hub: Option<&str>, allow_public: bool) -> AudioOutput {
        AudioOutput {
            id: "o".into(),
            name: "Kitchen".into(),
            kind: "tcp_pcm".into(),
            address: address.into(),
            sample_rate: 16000,
            volume: 1.0,
            allow_public_address: allow_public,
            created_at: String::new(),
            updated_at: String::new(),
            mic_enabled: true,
            hub_url: hub.map(Into::into),
            hub_token: None,
            eq_bass_db: 0.0,
            eq_mid_db: 0.0,
            eq_treble_db: 0.0,
        }
    }

    #[test]
    fn speaker_mic_hub_url_follows_the_speaker_address_policy() {
        let u = hub_url(&output("tcp://10.0.0.5:8081", None, false)).unwrap();
        assert_eq!(u.as_str(), "ws://10.0.0.5:8080/");
        let u = hub_url(&output(
            "tcp://speaker.local:8081",
            Some("ws://10.0.0.6:9000/"),
            false,
        ))
        .unwrap();
        assert_eq!(u.as_str(), "ws://10.0.0.6:9000/");
        let u = hub_url(&output("tcp://[fd00::5]:8081", None, false)).unwrap();
        assert_eq!(u.as_str(), "ws://[fd00::5]:8080/");
        // Public hosts need the admin override, for the hub URL too.
        assert!(hub_url(&output("tcp://8.8.8.8:8081", None, false)).is_err());
        assert!(
            hub_url(&output(
                "tcp://10.0.0.5:8081",
                Some("ws://8.8.8.8:8080/"),
                false
            ))
            .is_err()
        );
        assert!(
            hub_url(&output(
                "tcp://10.0.0.5:8081",
                Some("ws://8.8.8.8:8080/"),
                true
            ))
            .is_ok()
        );
        assert!(
            hub_url(&output(
                "tcp://10.0.0.5:8081",
                Some("http://10.0.0.5/"),
                false
            ))
            .is_err()
        );
        assert!(
            hub_url(&output(
                "tcp://10.0.0.5:8081",
                Some("ws://u:p@10.0.0.5/"),
                false
            ))
            .is_err()
        );
    }

    #[test]
    fn speaker_mic_hub_frames_and_colors() {
        assert_eq!(
            decode_frame(&[1, 0x10, 0x00, 0xff, 0xff]),
            Some(vec![16, -1])
        );
        assert_eq!(decode_frame(&[2, 0, 0]), None);
        assert_eq!(decode_frame(&[1]), None);
        assert_eq!(ring_color(Some("#A1B2C3")), "#a1b2c3");
        assert_eq!(ring_color(Some("red")), "#ffffff");
        assert_eq!(ring_color(None), "#ffffff");
        assert_eq!(
            Led::Wake("#00ff00".into()).to_json(),
            json!({"type": "led", "mode": "wake", "color": "#00ff00"})
        );
    }
}

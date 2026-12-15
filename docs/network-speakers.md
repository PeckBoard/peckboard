---
title: Network Speaker Firmware
nav_order: 7.9
---

# Network Speaker Firmware

Add speaker in Settings → Assistant → Speakers, then choose it under
**Audio output** when editing an assistant. Browser audio remains default.
Deleting speaker resets assigned assistants to browser audio.

## HTTP WAV

Configure `http://host:port/play` (`http_wav`). Firmware must:

- Accept `POST /play` with `Content-Type: audio/wav`. Body is complete
  RIFF/WAVE: PCM format 1, signed 16-bit little-endian, mono.
- Return **200** only after accepting clip into ordered playback queue.
  Play clips in arrival order. Do not wait for playback to finish before replying.
- Return **503** when busy and clip was **not** accepted. PeckBoard retries the
  clip twice after brief waits, then stops that reply's network playback.
- Answer `GET /status` with `Content-Type: application/json` and
  `{"ok":true,"volume":50}`, where `volume` is an integer from 0 to 100.
  Return `{"ok":false,"volume":50}` or a non-2xx status when unavailable.
  Keep status body at or below 16 KiB. Missing fields, malformed JSON, and
  out-of-range volume make the speaker offline in PeckBoard.

`GET /status` is required for HTTP WAV speakers. Older receivers without it
can still accept **Test** audio, but PeckBoard reports them offline until their
firmware implements the live status contract. Redirects are refused. Connection
timeout is 2 seconds; HTTP request timeout is 8 seconds. A lost acknowledgment
can leave playback outcome uncertain.

PeckBoard’s admin `GET /api/audio-outputs/{id}/status` returns
`{"online":true,"volume":50}` for a valid HTTP status. Invalid firmware status
returns `online:false`. Firmware `volume` reports the device setting and does
not change PeckBoard’s saved audio gain.

## Optional Raw TCP

Configure `tcp://host:port` (`tcp_pcm`). One connection carries all clips
of one reply in order, without headers or delimiters. Bytes are raw **s16le,
mono**. Configure firmware with same sample rate as speaker setting:
16,000, 22,050, 24,000, 44,100, or 48,000 Hz (default 24,000 Hz).
Read until EOF; PeckBoard closes write side at reply end. Read only as fast as
you play: TCP backpressure paces PeckBoard, and each clip may take its own
playtime plus 8 seconds to send. A busy speaker closes a new connection at
once; PeckBoard treats that as busy and retries twice before falling back to
the browser. Reachability uses the same HTTP `GET /status` contract on
**port 80** of the same host, never a connection to the PCM port. TCP has no
queue acknowledgment; successful write does not prove sound reached amplifier.

## Audio and Failure Behavior

PeckBoard resamples audio and applies saved volume (0–1) before sending,
for both transports. HTTP firmware must read sample rate from WAV header;
TCP firmware uses configured rate. UI creates HTTP speakers at 24,000 Hz.

**Test** synthesizes exact phrase **“Hello from PeckBoard”** with server Kokoro.
It requires downloaded Kokoro assets. Test success means transport accepted
audio; check amplifier and speaker physically to confirm audibility.

Assistant replies start server playback after the reply is saved, even with no
browser open. Browsers wait for the saved result; only one browser can claim
fallback speech for that reply. Reconnecting or retrying a claim does not replay it.
If transport fails, browser speaks only clips the server knows were unsent.
Attempted HTTP clips with a lost acknowledgment or a non-503 error and TCP clips
with a partial write may have reached the speaker, so browser does not repeat them.
A 503 explicitly rejects its clip; after retries, that clip and later untouched clips
can fall back. Connection refusal also permits full fallback. Speech synthesis
unavailability falls back to browser voice.

## Network Access

Speaker settings, Test, and reachability routes require administrator access.
Private, loopback, link-local addresses and `.local` names are allowed by
default. Public destinations require explicit administrator override.
PeckBoard resolves, validates, and pins destination IP for each transport call;
HTTP redirects and environment proxies cannot change destination.

Firmware endpoint has no PeckBoard login or TLS. Keep it on trusted network.
Do not expose speaker endpoint publicly without independent access controls.

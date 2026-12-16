/**
 * A mock network speaker with microphones, plus a mock speech server, for
 * driving the speaker-microphone flows end to end without hardware.
 *
 * Mock speaker (roundspk firmware protocol v1):
 * - Hub WebSocket: sends `hello`, records every JSON command (mic, led),
 *   streams mic frames (`0x01` + s16le mono 16 kHz, 512 samples / 32 ms)
 *   while the mic is on, and stops them while a reply plays (`duck`).
 * - Raw PCM port: records each reply stream (one TCP connection per reply).
 * `say(amp)` plays a "phrase": a square wave of peak `amp` for ~0.6 s, then
 * quiet room noise. The mock speech server transcribes a phrase by its peak,
 * so each test phrase is a distinct amplitude (see `script`).
 *
 * Mock speech server (VoiceStudio-shaped): `/health`, `/v1/audio/voices`,
 * `/v1/audio/speech` (raw 24 kHz PCM tone) and the streaming transcription
 * WebSocket `/v1/audio/transcriptions/stream` (binary PCM, then
 * `input_audio.end`; answers an utterance final and a summary final).
 */
import { createServer as createHttpServer, type Server as HttpServer } from 'node:http'
import { createServer as createTcpServer, type Server as TcpServer, type Socket } from 'node:net'
import type { AddressInfo } from 'node:net'
import { WebSocketServer, type WebSocket } from 'ws'

const FRAME_SAMPLES = 512
const FRAME_MS = 32
/** Quiet-room noise peak, like the real speaker at 12 dB gain (rms ~80). */
const NOISE_PEAK = 140

export interface MockSpeaker {
  /** `127.0.0.1:<pcm port>` for the speaker's Host:port field. */
  hostPort: string
  /** `ws://127.0.0.1:<hub port>/` for the speaker's hub address. */
  hubUrl: string
  /** Every JSON command the hub received, in order. */
  commands: Record<string, unknown>[]
  /** LED commands only. */
  leds(): Record<string, unknown>[]
  /** Mic currently on (last mic command enabled it, link open). */
  micOn(): boolean
  /** Hub connections accepted so far. */
  hubConnections(): number
  /** Bytes of each finished reply stream. */
  replies: Buffer[]
  /** A reply stream is open right now (mic frames are ducked). */
  playing(): boolean
  /** Speak one phrase whose loudest sample is `amp`. */
  say(amp: number): void
  close(): Promise<void>
}

export async function startMockSpeaker(): Promise<MockSpeaker> {
  const commands: Record<string, unknown>[] = []
  const replies: Buffer[] = []
  let hubConns = 0
  let current: WebSocket | null = null
  let micOn = false
  let openStreams = 0
  let speechFrames: Int16Array[] = []

  // ── Raw PCM sink: one connection per reply ──
  const pcm: TcpServer = createTcpServer((sock: Socket) => {
    openStreams++
    const chunks: Buffer[] = []
    sock.on('data', (c: Buffer) => chunks.push(c))
    sock.on('close', () => {
      openStreams--
      replies.push(Buffer.concat(chunks))
    })
    sock.on('error', () => {})
  })
  await new Promise<void>((r) => pcm.listen(0, '127.0.0.1', r))
  const pcmPort = (pcm.address() as AddressInfo).port

  // ── Hub WebSocket ──
  const hubHttp: HttpServer = createHttpServer()
  const hub = new WebSocketServer({ server: hubHttp })
  hub.on('connection', (ws) => {
    hubConns++
    // Only one hub client: a new one replaces the old.
    if (current && current !== ws) current.close()
    current = ws
    micOn = false
    ws.send(
      JSON.stringify({
        type: 'hello',
        name: 'mock-speaker',
        fw: '0.2.3-mock',
        auth_required: false,
        pcm_port: pcmPort,
        pcm_rate: 24000,
      }),
    )
    ws.on('message', (data, isBinary) => {
      if (isBinary) return
      try {
        const cmd = JSON.parse(String(data)) as Record<string, unknown>
        commands.push(cmd)
        if (cmd.type === 'mic') micOn = cmd.enable === true
      } catch {
        // ignore non-JSON
      }
    })
    ws.on('close', () => {
      if (current === ws) {
        current = null
        micOn = false
      }
    })
  })
  await new Promise<void>((r) => hubHttp.listen(0, '127.0.0.1', r))
  const hubPort = (hubHttp.address() as AddressInfo).port

  // Mic frames every 32 ms while the mic is on and nothing plays.
  const timer = setInterval(() => {
    if (!current || !micOn || openStreams > 0) return
    const samples = speechFrames.shift() ?? noise()
    const frame = Buffer.alloc(1 + FRAME_SAMPLES * 2)
    frame[0] = 0x01
    for (let i = 0; i < FRAME_SAMPLES; i++) frame.writeInt16LE(samples[i], 1 + i * 2)
    current.send(frame, { binary: true })
  }, FRAME_MS)

  return {
    hostPort: `127.0.0.1:${pcmPort}`,
    hubUrl: `ws://127.0.0.1:${hubPort}/`,
    commands,
    leds: () => commands.filter((c) => c.type === 'led'),
    micOn: () => micOn,
    hubConnections: () => hubConns,
    replies,
    playing: () => openStreams > 0,
    say(amp: number) {
      // ~0.6 s of speech: a square wave with exact peak `amp`.
      const frames: Int16Array[] = []
      for (let f = 0; f < 19; f++) {
        const s = new Int16Array(FRAME_SAMPLES)
        for (let i = 0; i < FRAME_SAMPLES; i++) s[i] = Math.floor(i / 16) % 2 === 0 ? amp : -amp
        frames.push(s)
      }
      speechFrames = frames
    },
    async close() {
      clearInterval(timer)
      for (const c of hub.clients) c.terminate()
      await new Promise<void>((r) => hub.close(() => r()))
      await new Promise<void>((r) => hubHttp.close(() => r()))
      await new Promise<void>((r) => pcm.close(() => r()))
    },
  }
}

function noise(): Int16Array {
  const s = new Int16Array(FRAME_SAMPLES)
  for (let i = 0; i < FRAME_SAMPLES; i++) s[i] = Math.round((Math.random() * 2 - 1) * NOISE_PEAK)
  return s
}

export interface MockSpeechServer {
  /** `http://127.0.0.1:<port>` for Settings → speech server. */
  url: string
  /** Transcript by a phrase's peak sample. */
  script: Map<number, string>
  /** When set, every transcription fails with this VoiceStudio error. */
  sttError: string | null
  /** Peaks of the phrases transcribed so far. */
  transcribed: number[]
  /** Texts synthesized by `/v1/audio/speech`. */
  spoken: string[]
  close(): Promise<void>
}

export async function startMockSpeechServer(): Promise<MockSpeechServer> {
  const state: MockSpeechServer = {
    url: '',
    script: new Map(),
    sttError: null,
    transcribed: [],
    spoken: [],
    close: async () => {},
  }
  const http = createHttpServer((req, res) => {
    const send = (status: number, body: unknown) => {
      res.writeHead(status, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify(body))
    }
    if (req.url === '/health') return send(200, { status: 'ok', version: 'mock', device: 'cpu' })
    if (req.url === '/v1/audio/voices') {
      return send(200, { voices: [{ voice_id: 'v-ana', name: 'Ana', type: 'profile' }] })
    }
    if (req.url === '/v1/audio/speech' && req.method === 'POST') {
      let raw = ''
      req.on('data', (c) => (raw += c))
      req.on('end', () => {
        state.spoken.push((JSON.parse(raw) as { input: string }).input)
        // 0.3 s of a quiet tone, raw s16le mono at 24 kHz.
        const n = 7200
        const out = Buffer.alloc(n * 2)
        for (let i = 0; i < n; i++) {
          out.writeInt16LE(Math.round(Math.sin((i / 24_000) * 2 * Math.PI * 440) * 2000), i * 2)
        }
        res.writeHead(200, { 'Content-Type': 'audio/pcm' })
        res.end(out)
      })
      return
    }
    send(404, { detail: 'not found' })
  })
  const stt = new WebSocketServer({ noServer: true })
  http.on('upgrade', (req, socket, head) => {
    if (!req.url?.startsWith('/v1/audio/transcriptions/stream')) {
      socket.destroy()
      return
    }
    stt.handleUpgrade(req, socket, head, (ws) => {
      ws.send(JSON.stringify({ type: 'session.started', protocol: 'voicestudio.speech.v1' }))
      let peak = 0
      ws.on('message', (data, isBinary) => {
        if (isBinary) {
          const buf = data as Buffer
          for (let i = 0; i + 1 < buf.length; i += 2)
            peak = Math.max(peak, Math.abs(buf.readInt16LE(i)))
          return
        }
        const msg = JSON.parse(String(data)) as { type?: string }
        if (msg.type !== 'input_audio.end') return
        if (state.sttError) {
          ws.send(
            JSON.stringify({
              type: 'error',
              kind: 'asr_model_missing',
              message: state.sttError,
              error: 'asr_model_missing',
            }),
          )
          ws.close()
          return
        }
        state.transcribed.push(peak)
        const text = state.script.get(peak) ?? ''
        ws.send(JSON.stringify({ type: 'final', final_kind: 'utterance', text }))
        ws.send(JSON.stringify({ type: 'final', final_kind: 'summary', text }))
        ws.close()
      })
    })
  })
  await new Promise<void>((r) => http.listen(0, '127.0.0.1', r))
  state.url = `http://127.0.0.1:${(http.address() as AddressInfo).port}`
  state.close = async () => {
    for (const c of stt.clients) c.terminate()
    await new Promise<void>((r) => stt.close(() => r()))
    http.closeAllConnections()
    await new Promise<void>((r) => http.close(() => r()))
  }
  return state
}

import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { openVoicePanel } from './voice-harness'

/**
 * Speech recognition through the speech server (Settings → Speech Server →
 * Speech recognition: Speech server) in a browser with NO
 * webkitSpeechRecognition — the Android WebView case.
 *
 * The microphone is a stubbed `getUserMedia` (an oscillator stream), so the
 * real capture path — AudioContext, the `/pcm16-worklet.js` AudioWorklet,
 * 16 kHz PCM16 frames — runs. The `/api/voice/stt` socket is replaced in
 * the page by a fake that records what the client sends (`__sttSent`,
 * `__sttAudioBytes`) and lets the test push server frames (`__sttEmit`).
 * The relay itself is covered by `ws::voice_stt` tests in Rust.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

async function authenticate(request: APIRequestContext): Promise<string> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-stt-'))
  const folderRes = await request.post('/api/folders', {
    headers: { Authorization: `Bearer ${token}` },
    data: { name: `stt-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  return token
}

async function setSpeechServer(request: APIRequestContext, token: string, baseUrl: string) {
  const res = await request.put('/api/voice/speech-server', {
    headers: { Authorization: `Bearer ${token}` },
    data: { base_url: baseUrl },
  })
  expect(res.ok(), `save speech server failed: ${await res.text()}`).toBeTruthy()
}

type StubWindow = {
  __sttSent: { type?: string; token?: string }[]
  __sttAudioBytes: number
  __sttSockets: number
  __sttEmit: (frame: Record<string, unknown>) => void
  __spoken: string[]
}

/** Stubs: no Web Speech recognition, a recording speechSynthesis, an
 *  oscillator microphone and a fake `/api/voice/stt` socket. */
async function primePage(page: Page, token: string) {
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
    localStorage.setItem(
      'peckboard_voice_prefs',
      JSON.stringify({ voiceURI: 'stub-alpha', rate: 1, pitch: 1, lang: '', autoListen: true }),
    )
    localStorage.setItem('peckboard.voice.recognition', 'server')
    const w = window as unknown as Record<string, unknown>
    delete w.SpeechRecognition
    for (const name of ['SpeechRecognition', 'webkitSpeechRecognition']) {
      Object.defineProperty(window, name, { value: undefined, configurable: true })
    }
    w.__spoken = [] as string[]
    class FakeUtterance {
      text: string
      voice: unknown = null
      lang = ''
      rate = 1
      pitch = 1
      volume = 1
      onend: (() => void) | null = null
      onerror: ((ev: { error: string }) => void) | null = null
      constructor(text: string) {
        this.text = text
      }
    }
    w.SpeechSynthesisUtterance = FakeUtterance
    const voices = [
      {
        voiceURI: 'stub-alpha',
        name: 'Stub Alpha',
        lang: 'en-US',
        default: true,
        localService: true,
      },
    ]
    Object.defineProperty(window, 'speechSynthesis', {
      configurable: true,
      value: {
        speaking: false,
        pending: false,
        paused: false,
        getVoices: () => voices,
        speak: (u: FakeUtterance) => {
          if (!u.text.trim()) return
          ;(w.__spoken as string[]).push(u.text)
          setTimeout(() => u.onend?.(), 5)
        },
        cancel: () => {},
        pause: () => {},
        resume: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
      },
    })

    // The microphone: a quiet tone from a separate audio graph.
    w.__micRequests = []
    navigator.mediaDevices.enumerateDevices = async () =>
      [
        { kind: 'audioinput', deviceId: 'default', label: 'Default', groupId: 'g' },
        { kind: 'audioinput', deviceId: 'built-in', label: 'Built-in Mic', groupId: 'g' },
        { kind: 'audioinput', deviceId: 'usb-mic', label: 'USB Mic', groupId: 'u' },
        { kind: 'audiooutput', deviceId: 'speakers', label: 'Speakers', groupId: 'g' },
      ] as MediaDeviceInfo[]
    navigator.mediaDevices.getUserMedia = async (constraints) => {
      ;(w.__micRequests as unknown[]).push((constraints as { audio: unknown }).audio)
      const ctx = new AudioContext()
      if (ctx.state !== 'running') await ctx.resume()
      const osc = ctx.createOscillator()
      const gain = ctx.createGain()
      gain.gain.value = 0.1
      const dest = ctx.createMediaStreamDestination()
      osc.connect(gain)
      gain.connect(dest)
      osc.start()
      return dest.stream
    }

    w.__sttSent = []
    w.__sttAudioBytes = 0
    w.__sttSockets = 0
    const sockets: FakeSttSocket[] = []
    class FakeSttSocket {
      readyState = 0
      binaryType = 'blob'
      bufferedAmount = 0
      onopen: ((ev: Event) => void) | null = null
      onmessage: ((ev: MessageEvent) => void) | null = null
      onclose: ((ev: CloseEvent) => void) | null = null
      onerror: ((ev: Event) => void) | null = null
      url: string
      constructor(url: string) {
        this.url = url
        w.__sttSockets = (w.__sttSockets as number) + 1
        sockets.push(this)
        setTimeout(() => {
          this.readyState = 1
          this.onopen?.(new Event('open'))
        }, 0)
      }
      send(data: string | ArrayBuffer) {
        if (typeof data === 'string') {
          const msg = JSON.parse(data) as { type?: string }
          ;(w.__sttSent as unknown[]).push(msg)
          if (msg.type === 'auth') setTimeout(() => this.emit({ type: 'ready' }), 0)
        } else {
          w.__sttAudioBytes = (w.__sttAudioBytes as number) + data.byteLength
        }
      }
      emit(frame: Record<string, unknown>) {
        this.onmessage?.(new MessageEvent('message', { data: JSON.stringify(frame) }))
      }
      close() {
        if (this.readyState === 3) return
        this.readyState = 3
        setTimeout(() => this.onclose?.(new CloseEvent('close')), 0)
      }
    }
    w.__sttEmit = (frame: Record<string, unknown>) => {
      const live = sockets.filter((s) => s.readyState === 1).pop()
      if (!live) throw new Error('no live speech-server socket')
      live.emit(frame)
    }
    const RealWebSocket = window.WebSocket
    function PatchedWebSocket(url: string | URL, protocols?: string | string[]) {
      if (String(url).endsWith('/api/voice/stt')) return new FakeSttSocket(String(url))
      return new RealWebSocket(url, protocols)
    }
    PatchedWebSocket.prototype = RealWebSocket.prototype
    Object.assign(PatchedWebSocket, { CONNECTING: 0, OPEN: 1, CLOSING: 2, CLOSED: 3 })
    w.WebSocket = PatchedWebSocket
  }, token)
}

const stub = <K extends keyof StubWindow>(page: Page, key: K) =>
  page.evaluate((k) => (window as unknown as StubWindow)[k], key) as Promise<StubWindow[K]>

test('speech-server recognition streams the mic and sends a recognized utterance', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await request.post('/api/voice/session', {
    headers: { Authorization: `Bearer ${token}` },
    data: { model: 'mock:echo' },
  })
  expect(voice.ok(), `voice session failed: ${await voice.text()}`).toBeTruthy()
  // Nothing listens there: only "a server is saved" matters to the page.
  await setSpeechServer(request, token, 'http://127.0.0.1:9')
  try {
    await primePage(page, token)

    // Settings: no browser recognition, but the speech server can listen.
    await page.goto('/settings/voice')
    const select = page.getByTestId('speech-recognition-select')
    await expect(select).toBeEnabled({ timeout: 10_000 })
    await expect(select).toHaveValue('server')
    await expect(page.getByTestId('voice-unsupported')).toHaveCount(0)
    await select.selectOption('browser')
    await expect(page.getByTestId('voice-unsupported')).toBeVisible()
    await select.selectOption('server')
    await expect(page.getByTestId('voice-unsupported')).toHaveCount(0)

    await page.goto('/')
    await openVoicePanel(page)
    await expect(page.getByTestId('voice-status')).toHaveText('Listening')
    await expect
      .poll(() => stub(page, '__sttSent'))
      .toContainEqual(expect.objectContaining({ type: 'auth', token }))
    // 100 ms PCM16 frames from the AudioWorklet reach the socket.
    await expect
      .poll(() => stub(page, '__sttAudioBytes'), { timeout: 10_000 })
      .toBeGreaterThan(3200)

    const said = 'Hello from the speech server.'
    await page.evaluate(() => {
      const w = window as unknown as StubWindow
      w.__sttEmit({ type: 'partial', text: 'Hello from the' })
    })
    await expect(page.getByTestId('voice-interim')).toContainText('Hello from the')
    await page.evaluate((t) => {
      const w = window as unknown as StubWindow
      w.__sttEmit({ type: 'final', final_kind: 'utterance', text: t })
      // The whole-session summary repeats it: not a second utterance.
      w.__sttEmit({ type: 'final', final_kind: 'summary', text: t })
    }, said)

    await expect(page.getByTestId('voice-line-user').last()).toContainText(said, {
      timeout: 15_000,
    })
    await expect
      .poll(() => stub(page, '__spoken'), { timeout: 15_000 })
      .toContainEqual(expect.stringContaining('Hello from the speech server'))
    await expect(page.getByTestId('voice-line-user').filter({ hasText: said })).toHaveCount(1)
  } finally {
    await setSpeechServer(request, token, '')
  }
})

test('a pause after a cut-off phrase does not send it: the rest joins the same message', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await request.post('/api/voice/session', {
    headers: { Authorization: `Bearer ${token}` },
    data: { model: 'mock:echo' },
  })
  expect(voice.ok(), `voice session failed: ${await voice.text()}`).toBeTruthy()
  await setSpeechServer(request, token, 'http://127.0.0.1:9')
  try {
    await primePage(page, token)
    await page.goto('/')
    await openVoicePanel(page)
    await expect(page.getByTestId('voice-status')).toHaveText('Listening')
    await expect
      .poll(() => stub(page, '__sttAudioBytes'), { timeout: 10_000 })
      .toBeGreaterThan(3200)

    // Speech servers punctuate every phrase, even a cut-off one: "the."
    // must still wait for the rest.
    const first = 'Tell Infra to turn off the.'
    await page.evaluate((t) => {
      const w = window as unknown as StubWindow
      w.__sttEmit({ type: 'partial', text: 'Tell Infra to turn off the' })
      w.__sttEmit({ type: 'final', final_kind: 'utterance', text: t })
    }, first)
    // A pause well past the 2.5 s end-of-turn wait.
    await page.waitForTimeout(3_200)
    await expect(page.getByTestId('voice-line-user').filter({ hasText: 'Tell Infra' })).toHaveCount(
      0,
    )
    await page.evaluate(() => {
      const w = window as unknown as StubWindow
      w.__sttEmit({ type: 'partial', text: 'lights in the kitchen' })
      w.__sttEmit({ type: 'final', final_kind: 'utterance', text: 'lights in the kitchen.' })
    })
    const line = page.getByTestId('voice-line-user').filter({ hasText: 'Tell Infra' })
    await expect(line).toHaveCount(1, { timeout: 15_000 })
    await expect(line).toContainText('lights in the kitchen')
  } finally {
    await setSpeechServer(request, token, '')
  }
})
test('a speech-server recognizer that stops answering is reopened without a mic toggle', async ({
  request,
  page,
}) => {
  test.setTimeout(90_000)
  const token = await authenticate(request)
  const voice = await request.post('/api/voice/session', {
    headers: { Authorization: `Bearer ${token}` },
    data: { model: 'mock:echo' },
  })
  expect(voice.ok(), `voice session failed: ${await voice.text()}`).toBeTruthy()
  await setSpeechServer(request, token, 'http://127.0.0.1:9')
  try {
    await primePage(page, token)
    await page.goto('/')
    await openVoicePanel(page)
    await expect(page.getByTestId('voice-status')).toHaveText('Listening')
    await expect.poll(() => stub(page, '__sttSockets')).toBe(1)

    // The fake recognizer says "ready" and then never answers, while the
    // (oscillator) mic streams speech-level audio: a hung recognizer. The
    // page must give up on it and open a fresh session by itself.
    await expect
      .poll(() => stub(page, '__sttSockets'), { timeout: 45_000 })
      .toBeGreaterThanOrEqual(2)
    await expect(page.getByTestId('voice-status')).toHaveText('Listening')
    await expect(page.getByTestId('voice-fab')).toHaveAttribute('aria-pressed', 'true')

    // The new session works: what it hears is sent.
    const said = 'Back after the stall.'
    await page.evaluate((t) => {
      const w = window as unknown as StubWindow
      w.__sttEmit({ type: 'partial', text: 'Back after' })
      w.__sttEmit({ type: 'final', final_kind: 'utterance', text: t })
    }, said)
    await expect(page.getByTestId('voice-line-user').last()).toContainText(said, {
      timeout: 15_000,
    })
  } finally {
    await setSpeechServer(request, token, '')
  }
})

test('a speech server that cannot recognize speech stops the mic with its reason instead of flapping', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await request.post('/api/voice/session', {
    headers: { Authorization: `Bearer ${token}` },
    data: { model: 'mock:echo' },
  })
  expect(voice.ok(), `voice session failed: ${await voice.text()}`).toBeTruthy()
  await setSpeechServer(request, token, 'http://127.0.0.1:9')
  try {
    await primePage(page, token)
    await page.clock.install()
    await page.goto('/')
    await openVoicePanel(page)
    await expect(page.getByTestId('voice-status')).toHaveText('Listening')
    await expect.poll(() => stub(page, '__sttSockets')).toBe(1)

    // What the relay sends when VoiceStudio has no speech-to-text model
    // (VoiceStudio's `asr_model_missing`): a setup problem, not a hiccup.
    await page.evaluate(() =>
      (window as unknown as StubWindow).__sttEmit({
        type: 'error',
        error: 'speech server: No speech-to-text model is installed.',
        code: 'stt-unavailable',
      }),
    )
    await expect(page.getByTestId('voice-fab')).toHaveAttribute('aria-pressed', 'true')
    await expect(page.getByTestId('voice-error')).toContainText(
      'No speech-to-text model is installed',
    )
    await expect(page.getByTestId('voice-error')).toContainText('Settings → Assistant')
    await expect(page.getByTestId('voice-status')).not.toHaveText('Listening')
    // No reconnect loop: the mic stays off, one socket only.
    await page.clock.fastForward(3_000)
    expect(await stub(page, '__sttSockets')).toBe(1)
  } finally {
    await setSpeechServer(request, token, '')
  }
})

test('the microphone picker lists inputs, only works with server recognition, and switches live', async ({
  request,
  page,
}, testInfo) => {
  const token = await authenticate(request)
  const voice = await request.post('/api/voice/session', {
    headers: { Authorization: `Bearer ${token}` },
    data: { model: 'mock:echo' },
  })
  expect(voice.ok(), `voice session failed: ${await voice.text()}`).toBeTruthy()
  await setSpeechServer(request, token, 'http://127.0.0.1:9')
  const requests = () =>
    page.evaluate(
      () =>
        (window as unknown as { __micRequests: { deviceId?: { ideal: string } }[] }).__micRequests,
    )
  try {
    await primePage(page, token)
    await page.goto('/')
    await page.locator('.rail-avatar').click()
    await page.locator('.user-menu-dropdown').getByRole('menuitem', { name: 'Settings' }).click()
    const settings = page.getByTestId('settings-page')
    await settings.getByTestId('settings-nav-assistant').click()

    const source = settings.getByTestId('speech-recognition-select')
    const picker = settings.getByTestId('microphone-select')
    await expect(source).toBeEnabled({ timeout: 10_000 })
    await source.selectOption('browser')
    // Browser recognition can't choose a device: say so, offer no choice.
    await expect(picker).toBeDisabled()
    await expect(settings.getByTestId('microphone-reason')).toContainText('default input')
    await picker.scrollIntoViewIfNeeded()
    await page.screenshot({ path: testInfo.outputPath('picker-browser.png') })

    await source.selectOption('server')
    await expect(picker).toBeEnabled()
    await expect(settings.getByTestId('microphone-reason')).toHaveCount(0)
    // Real inputs only: no alias of the default, and no speakers.
    await expect(picker.locator('option')).toHaveText(['System default', 'Built-in Mic', 'USB Mic'])

    await picker.selectOption('usb-mic')
    await page.screenshot({ path: testInfo.outputPath('picker-server.png') })
    await page.reload()
    await page.locator('.rail-avatar').click()
    await page.locator('.user-menu-dropdown').getByRole('menuitem', { name: 'Settings' }).click()
    await page.getByTestId('settings-page').getByTestId('settings-nav-assistant').click()
    await expect(page.getByTestId('microphone-select')).toHaveValue('usb-mic')

    // Capture asks for the chosen input, softly, so an unplugged one falls back.
    await openVoicePanel(page)
    await expect.poll(async () => (await requests()).length, { timeout: 15_000 }).toBeGreaterThan(0)
    expect((await requests())[0].deviceId).toEqual({ ideal: 'usb-mic' })

    // Changing it with the mic running reopens capture on the new one.
    const before = (await requests()).length
    await page.locator('.rail-avatar').click()
    await page.locator('.user-menu-dropdown').getByRole('menuitem', { name: 'Settings' }).click()
    await page.getByTestId('settings-page').getByTestId('settings-nav-assistant').click()
    await page.getByTestId('microphone-select').selectOption('built-in')
    await expect
      .poll(async () => (await requests()).length, { timeout: 15_000 })
      .toBeGreaterThan(before)
    expect((await requests()).at(-1)?.deviceId).toEqual({ ideal: 'built-in' })
  } finally {
    await setSpeechServer(request, token, '')
  }
})

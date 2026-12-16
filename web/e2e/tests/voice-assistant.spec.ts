import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { openVoicePanel, voiceTypeInput } from './voice-harness'

/**
 * Voice assistant e2e.
 *
 * The browser's Web Speech API is stubbed via `addInitScript`:
 * `SpeechRecognition` records the live instance so a test can inject what
 * the user says (`__voiceInterim(text)` for a partial hypothesis,
 * `__voiceSay(text)` for a final one), and `speechSynthesis.speak` appends
 * every utterance's text to `window.__spoken` so we can assert what was
 * (and was not) read aloud. Utterances finish on their own after 5ms unless
 * `__ttsHold` is set, which keeps the assistant "speaking" until
 * `cancel()` — that is how barge-in is exercised. The assistant runs on
 * `mock:*` models so replies are deterministic.
 *
 * Backend contract exercised: `POST /api/voice/session` (get-or-create the
 * user's voice session, optionally switching its model), the normal
 * `/api/sessions/:id/message` send route, `/interrupt`, and the WS event
 * stream.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
/** Prefix the client puts on an utterance that talked over the assistant. */
const INTERRUPT_MARKER =
  '[user interrupted; the rest of your previous reply was not heard, do not repeat it] '

/** 16-bit mono 24 kHz WAV of a quiet tone, `seconds` long. */
function wav(seconds: number): Buffer {
  const rate = 24_000
  const n = Math.round(rate * seconds)
  const buf = Buffer.alloc(44 + n * 2)
  buf.write('RIFF', 0)
  buf.writeUInt32LE(36 + n * 2, 4)
  buf.write('WAVEfmt ', 8)
  buf.writeUInt32LE(16, 16)
  buf.writeUInt16LE(1, 20)
  buf.writeUInt16LE(1, 22)
  buf.writeUInt32LE(rate, 24)
  buf.writeUInt32LE(rate * 2, 28)
  buf.writeUInt16LE(2, 32)
  buf.writeUInt16LE(16, 34)
  buf.write('data', 36)
  buf.writeUInt32LE(n * 2, 40)
  for (let i = 0; i < n; i++) {
    buf.writeInt16LE(Math.round(Math.sin((i / rate) * 2 * Math.PI * 440) * 2000), 44 + i * 2)
  }
  return buf
}

/** Log in and make sure at least one folder exists: the voice session is
 *  created inside the user's most recent folder, so a bare install (as the
 *  e2e server starts) has to register one first. */
async function authenticate(request: APIRequestContext): Promise<string> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-voice-'))
  const folderRes = await request.post('/api/folders', {
    headers: { Authorization: `Bearer ${token}` },
    data: { name: `voice-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  return token
}

type StubWindow = {
  __voiceRec: { finish: () => void } | null
  __recStarts: number
  __voiceSay: (t: string) => void
  __voiceInterim: (t: string) => void
  __voiceResult: (t: string, isFinal: boolean, confidence: number) => void
  __voiceStale: (t: string) => void
  __spoken: string[]
  __cancels: number
  __ttsHold: boolean
  __ttsFinish: () => void
}

/** Install the Web Speech stubs + the auth token before any app script runs. */
async function primePage(page: Page, token: string) {
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)

    type Handler<T> = ((ev: T) => void) | null
    class FakeRecognition {
      lang = ''
      continuous = false
      interimResults = false
      maxAlternatives = 1
      onresult: Handler<unknown> = null
      onend: Handler<void> = null
      onerror: Handler<{ error: string }> = null
      start() {
        const w = window as unknown as {
          __voiceRec: FakeRecognition | null
          __recStarts: number
          __voiceRecs: FakeRecognition[]
        }
        w.__voiceRec = this
        w.__recStarts = (w.__recStarts ?? 0) + 1
        w.__voiceRecs = [...(w.__voiceRecs ?? []), this]
      }
      stop() {
        this.finish()
      }
      abort() {
        this.finish()
      }
      finish() {
        const w = window as unknown as { __voiceRec: FakeRecognition | null }
        if (w.__voiceRec === this) w.__voiceRec = null
        this.onend?.()
      }
      deliver(text: string, isFinal: boolean, confidence?: number) {
        const result = Object.assign([{ transcript: text, confidence }], { isFinal, length: 1 })
        this.onresult?.({ resultIndex: 0, results: [result] })
      }
    }
    const w = window as unknown as Record<string, unknown>
    w.SpeechRecognition = FakeRecognition
    w.webkitSpeechRecognition = FakeRecognition
    w.__voiceRec = null
    w.__recStarts = 0
    const live = () => {
      const rec = (window as unknown as { __voiceRec: FakeRecognition | null }).__voiceRec
      if (!rec) throw new Error('no live recognition')
      return rec
    }
    // A final transcript. Continuous recognition keeps the session open;
    // a non-continuous one ends after its result, like the real engine.
    w.__voiceSay = (text: string) => {
      const rec = live()
      rec.deliver(text, true)
      if (!rec.continuous) rec.finish()
    }
    w.__voiceInterim = (text: string) => live().deliver(text, false)
    // A result with an engine confidence (Chrome reports one on finals).
    w.__voiceResult = (text: string, isFinal: boolean, confidence: number) =>
      live().deliver(text, isFinal, confidence)
    // A late result from the recognition session before the live one.
    w.__voiceStale = (text: string) => {
      const recs = w.__voiceRecs as FakeRecognition[]
      const prev = recs[recs.length - 2]
      if (!prev) throw new Error('no earlier recognition')
      prev.deliver(text, true)
    }

    w.__spoken = [] as string[]
    w.__cancels = 0
    w.__ttsHold = false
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
      {
        voiceURI: 'stub-beta',
        name: 'Stub Beta',
        lang: 'en-GB',
        default: false,
        localService: true,
      },
    ]
    let current: FakeUtterance[] = []
    const synth = {
      speaking: false,
      pending: false,
      paused: false,
      getVoices: () => voices,
      speak: (u: FakeUtterance) => {
        // The silent unlock utterance isn't speech worth asserting on.
        if (!u.text.trim()) return
        ;(w.__spoken as string[]).push(u.text)
        if (w.__ttsHold) current.push(u)
        else setTimeout(() => u.onend?.(), 5)
      },
      cancel: () => {
        w.__cancels = (w.__cancels as number) + 1
        const held = current
        current = []
        for (const u of held) u.onerror?.({ error: 'interrupted' })
      },
      pause: () => {},
      resume: () => {},
      addEventListener: () => {},
      removeEventListener: () => {},
    }
    // Ends the utterances `__ttsHold` kept "playing", as if read to the end.
    w.__ttsFinish = () => {
      const held = current
      current = []
      for (const u of held) u.onend?.()
    }
    Object.defineProperty(window, 'speechSynthesis', { value: synth, configurable: true })
  }, token)
}

async function spoken(page: Page): Promise<string[]> {
  return page.evaluate(() => (window as unknown as StubWindow).__spoken)
}

async function setVoiceModel(request: APIRequestContext, token: string, model: string) {
  const res = await request.post('/api/voice/session', {
    headers: { Authorization: `Bearer ${token}` },
    data: { model },
  })
  expect(res.ok(), `voice session failed: ${await res.text()}`).toBeTruthy()
  return (await res.json()) as { session_id: string; model: string }
}

async function sessionEvents(
  request: APIRequestContext,
  token: string,
  sessionId: string,
): Promise<{ seq: number; kind: string; data: Record<string, unknown> }[]> {
  const res = await request.get(`/api/sessions/${sessionId}/events?limit=500`, {
    headers: { Authorization: `Bearer ${token}` },
  })
  expect(res.ok()).toBeTruthy()
  return res.json()
}

test('Listen opens an always-on mic; an utterance is answered, spoken, and the mic stays live', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.goto('/')

  const panel = await openVoicePanel(page)
  await expect(panel.locator('.voice-panel-title')).toHaveText('Assistant')
  // No mic press needed: opening the panel starts continuous listening.
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  await expect(page.getByTestId('assistant-listen')).toHaveAttribute('aria-pressed', 'true')
  await expect
    .poll(() => page.evaluate(() => (window as unknown as StubWindow).__recStarts))
    .toBeGreaterThan(0)

  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceSay('Hello voice assistant. How are you?'),
  )

  // The utterance shows as a user line; the echo reply lands and is spoken
  // sentence by sentence.
  await expect(page.getByTestId('voice-line-user').first()).toContainText('Hello voice assistant.')
  await expect(page.getByTestId('voice-line-assistant').first()).toContainText(
    'Hello voice assistant.',
    { timeout: 15_000 },
  )
  await expect.poll(async () => spoken(page)).toContain('Hello voice assistant.')
  await expect.poll(async () => spoken(page)).toContain('How are you?')

  // Back to listening — and recognition is still (or again) live, with no
  // button press: a second utterance goes straight through.
  await expect(page.getByTestId('voice-status')).toHaveText('Listening', { timeout: 10_000 })
  await expect
    .poll(() => page.evaluate(() => (window as unknown as StubWindow).__voiceRec !== null))
    .toBe(true)
  await page.evaluate(() => (window as unknown as StubWindow).__voiceSay('second turn please'))
  await expect.poll(async () => spoken(page), { timeout: 15_000 }).toContain('second turn please')

  // The page's Listen button mutes the always-on mic.
  const listen = page.getByTestId('assistant-listen')
  await listen.click()
  await expect(page.getByTestId('voice-status')).toHaveText('Ready')
  await expect(listen).toHaveAttribute('aria-pressed', 'false')

  // On the Assistant page the rail's Listen button ends the conversation:
  // the panel goes and the button is no longer pressed.
  const fab = page.getByTestId('voice-fab')
  await expect(fab).toHaveAttribute('title', 'End the conversation')
  await fab.click()
  await expect(panel).toBeHidden()
  await expect(fab).toHaveAttribute('aria-pressed', 'false')
})

test('typed fallback sends without the microphone', async ({ request, page }) => {
  const token = await authenticate(request)
  await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.goto('/')

  await openVoicePanel(page)
  await voiceTypeInput(page).fill('typed hello')
  await page.getByTestId('voice-type-send').click()
  await expect(page.getByTestId('voice-line-user').last()).toContainText('typed hello')
  await expect(page.getByTestId('voice-line-assistant').last()).toContainText('typed hello', {
    timeout: 15_000,
  })
  await expect
    .poll(async () => (await spoken(page)).some((s) => s.includes('typed hello')))
    .toBe(true)
})

test('saying another assistant’s name talks to that assistant, in its own conversation', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const headers = { Authorization: `Bearer ${token}` }
  const first = await setVoiceModel(request, token, 'mock:echo')

  // A second assistant, Nova, on the echo model too.
  const listed = await request.get('/api/assistants', { headers })
  const existing = ((await listed.json()) as { assistants: { id: string; name: string }[] })
    .assistants
  for (const a of existing.filter((a) => a.name === 'Nova')) {
    await request.delete(`/api/assistants/${a.id}`, { headers })
  }
  const created = await request.post('/api/assistants', {
    headers,
    data: { name: 'Nova', job: 'Answers questions about the build.' },
  })
  expect(created.status(), await created.text()).toBe(201)
  const novaId = ((await created.json()) as { id: string }).id
  const opened = await request.post('/api/voice/session', {
    headers,
    data: { assistant: novaId, model: 'mock:echo' },
  })
  expect(opened.ok(), await opened.text()).toBeTruthy()
  const novaSession = ((await opened.json()) as { session_id: string }).session_id
  expect(novaSession).not.toBe(first.session_id)

  await primePage(page, token)
  await page.goto('/')
  const panel = await openVoicePanel(page)
  const title = panel.getByTestId('voice-panel-title')
  await expect(title).toHaveText('Assistant')

  // The name is dropped from what is sent; the rest goes to Nova.
  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceSay('Hey Nova, is the build green'),
  )
  await expect(title).toHaveText('Nova')
  await expect(page.getByTestId('voice-line-user').last()).toHaveText('is the build green')
  await expect(page.getByTestId('voice-line-assistant').last()).toContainText(
    'is the build green',
    { timeout: 15_000 },
  )
  const userTexts = async (sessionId: string) =>
    (await sessionEvents(request, token, sessionId))
      .filter((e) => e.kind === 'user')
      .map((e) => String(e.data.text ?? ''))
  expect(await userTexts(novaSession)).toContain('is the build green')
  expect((await userTexts(first.session_id)).join('\n')).not.toContain('build green')

  // Without a name the conversation stays with Nova; naming the default
  // assistant goes back to it.
  await expect(page.getByTestId('voice-status')).toHaveText('Listening', { timeout: 10_000 })
  await page.evaluate(() => (window as unknown as StubWindow).__voiceSay('and the tests'))
  await expect.poll(async () => userTexts(novaSession)).toContain('and the tests')
  await expect(page.getByTestId('voice-status')).toHaveText('Listening', { timeout: 10_000 })
  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceSay('Assistant, what time is it'),
  )
  await expect(title).toHaveText('Assistant')
  await expect.poll(async () => userTexts(first.session_id)).toContain('what time is it')

  await request.delete(`/api/assistants/${novaId}`, { headers })
})

test('room mode: an assistant that starts answering takes the floor, and “everyone” asks each in turn', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const headers = { Authorization: `Bearer ${token}` }
  const first = await setVoiceModel(request, token, 'mock:echo')
  const listed = await request.get('/api/assistants', { headers })
  const existing = ((await listed.json()) as { assistants: { id: string; name: string }[] })
    .assistants
  for (const a of existing.filter((a) => a.name === 'Nova')) {
    await request.delete(`/api/assistants/${a.id}`, { headers })
  }
  const created = await request.post('/api/assistants', { headers, data: { name: 'Nova' } })
  expect(created.status(), await created.text()).toBe(201)
  const novaId = ((await created.json()) as { id: string }).id
  const opened = await request.post('/api/voice/session', {
    headers,
    data: { assistant: novaId, model: 'mock:echo' },
  })
  expect(opened.ok(), await opened.text()).toBeTruthy()
  const novaSession = ((await opened.json()) as { session_id: string }).session_id

  await primePage(page, token)
  await page.addInitScript(() => localStorage.setItem('peckboard_voice_room', '1'))
  await page.goto('/')
  const roster = page.waitForResponse((r) => r.url().endsWith('/api/assistants') && r.ok())
  const panel = await openVoicePanel(page)
  const title = panel.getByTestId('voice-panel-title')
  await expect(title).toHaveText('Assistant')
  await roster
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')

  // Nova is given something to say from elsewhere, the way a scheduled task
  // or a hand-off reaches her. Nobody is talking, so she takes the floor
  // and her reply is heard from its start.
  const nudge = await request.post(`/api/sessions/${novaSession}/message`, {
    headers,
    data: { text: 'nova has news about the build' },
  })
  expect(nudge.ok(), await nudge.text()).toBeTruthy()
  await expect(title).toHaveText('Nova', { timeout: 15_000 })
  await expect
    .poll(async () => (await spoken(page)).some((s) => s.includes('nova has news')), {
      timeout: 15_000,
    })
    .toBe(true)

  // "Everyone, …" goes to each assistant in turn, the one talking first.
  const userTexts = async (sessionId: string) =>
    (await sessionEvents(request, token, sessionId))
      .filter((e) => e.kind === 'user')
      .map((e) => String(e.data.text ?? ''))
  await expect(page.getByTestId('voice-status')).toHaveText('Listening', { timeout: 10_000 })
  await page.evaluate(() => (window as unknown as StubWindow).__voiceSay('Everyone, say your name'))
  await expect
    .poll(async () => userTexts(novaSession), { timeout: 20_000 })
    .toContain('say your name')
  await expect
    .poll(async () => userTexts(first.session_id), { timeout: 30_000 })
    .toContain('say your name')
  await expect(title).toHaveText('Assistant')

  await request.delete(`/api/assistants/${novaId}`, { headers })
})
test('relayed updates render muted and are not spoken; the reply to them is', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.goto('/')

  await openVoicePanel(page)

  // Simulate the backend injecting a relay line: a user-role message with
  // the `[relay] ` prefix. `mock:happy-path` ignores its input and replies
  // "Working on it...", runs a tool, then "Done.", so the only way
  // "[relay]" could be spoken is if the UI read the relay line itself.
  const relay = '[relay] Worker session "api-refactor" asks: should I also update the docs?'
  const res = await request.post(`/api/sessions/${voice.session_id}/message`, {
    headers: { Authorization: `Bearer ${token}` },
    data: { text: relay, model: 'mock:happy-path' },
  })
  expect(res.ok(), `relay send failed: ${await res.text()}`).toBeTruthy()

  const relayLine = page.getByTestId('voice-line-relay').first()
  await expect(relayLine).toBeVisible({ timeout: 15_000 })
  await expect(relayLine).toContainText('Worker session "api-refactor" asks')
  await expect(relayLine).not.toContainText('[relay]')
  // Not a user bubble. (The voice session is shared across tests, so
  // earlier utterances may still be in the transcript — only the relay
  // text must be absent from user bubbles.)
  await expect(page.getByTestId('voice-line-user').filter({ hasText: 'api-refactor' })).toHaveCount(
    0,
  )

  await expect(page.getByTestId('voice-line-assistant').last()).toContainText('Done.', {
    timeout: 15_000,
  })
  await expect.poll(async () => spoken(page)).toContain('Done.')
  const all = await spoken(page)
  // Text before the tool call was spoken as its own chunk, ahead of "Done.".
  expect(all.indexOf('Working on it...')).toBeGreaterThanOrEqual(0)
  expect(all.indexOf('Working on it...')).toBeLessThan(all.indexOf('Done.'))
  expect(all.some((s) => s.includes('[relay]') || s.includes('api-refactor'))).toBe(false)
})

test('speech streams while the turn runs; talking over it ignores echo, then barges in', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  // `mock:block` says "working…" and then holds the turn open until it is
  // interrupted — a reply that is still streaming.
  const voice = await setVoiceModel(request, token, 'mock:block')
  await primePage(page, token)
  await page.clock.install()
  await page.goto('/')
  const cancels = () => page.evaluate(() => (window as unknown as StubWindow).__cancels)

  await openVoicePanel(page)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  await page.evaluate(() => {
    ;(window as unknown as StubWindow).__ttsHold = true
  })

  await page.evaluate(() => (window as unknown as StubWindow).__voiceSay('start the long job'))
  await expect(page.getByTestId('voice-line-user').last()).toContainText('start the long job')

  // The streamed text is spoken while the turn is still running — no
  // waiting for the end of the turn.
  await expect.poll(async () => spoken(page), { timeout: 15_000 }).toContain('working…')
  await expect(page.getByTestId('voice-status')).toHaveText('Speaking')
  expect((await sessionEvents(request, token, voice.session_id)).at(-1)?.kind).not.toBe('agent-end')
  const cancelsBefore = await cancels()

  // The mic hearing the assistant's own voice is not the user talking.
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('working'))
  await page.clock.runFor(300)
  await expect(page.getByTestId('voice-status')).toHaveText('Speaking')
  expect(await cancels()).toBe(cancelsBefore)
  await expect(page.getByTestId('voice-interim')).toHaveCount(0)

  // The user talks over it: speech stops at once and the turn is interrupted.
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('no wait actually'))
  await expect.poll(cancels).toBeGreaterThan(cancelsBefore)
  await expect(page.getByTestId('voice-status')).not.toHaveText('Speaking')
  await expect(page.getByTestId('voice-interim')).toContainText('no wait actually')

  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceSay('no wait actually do the short one'),
  )
  await expect(page.getByTestId('voice-line-user').last()).toContainText(
    'no wait actually do the short one',
    { timeout: 10_000 },
  )
  // The interrupted turn ended before the new utterance reached the session.
  await expect
    .poll(
      async () => {
        const events = await sessionEvents(request, token, voice.session_id)
        const firstTurn = events.findIndex(
          (e) => e.kind === 'user' && e.data.text === 'start the long job',
        )
        const endIdx = events.findIndex((e, i) => i > firstTurn && e.kind === 'agent-end')
        const nextUser = events.findIndex(
          (e) =>
            e.kind === 'user' &&
            e.data.text === INTERRUPT_MARKER + 'no wait actually do the short one',
        )
        return firstTurn >= 0 && endIdx > firstTurn && nextUser > endIdx
      },
      { timeout: 15_000 },
    )
    .toBe(true)

  // Leave the shared voice session idle for whatever runs next.
  await request.post(`/api/sessions/${voice.session_id}/interrupt`, {
    headers: { Authorization: `Bearer ${token}` },
  })
})

test('an interrupted reply is never spoken again, and the model is told it was cut off', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.clock.install()
  await page.goto('/')

  await openVoicePanel(page)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  await expect
    .poll(() => page.evaluate(() => (window as unknown as StubWindow).__voiceRec !== null))
    .toBe(true)
  await page.evaluate(() => {
    ;(window as unknown as StubWindow).__ttsHold = true
  })

  // `mock:echo` replies with the utterance itself: four sentences, read
  // one at a time.
  const reply = [
    'Alpha is the first point.',
    'Bravo is the second point.',
    'Charlie is the third point.',
    'Delta is the fourth point.',
  ]
  await page.evaluate((t) => (window as unknown as StubWindow).__voiceSay(t), reply.join(' '))
  await expect.poll(async () => spoken(page), { timeout: 15_000 }).toContain(reply[0])
  await expect(page.getByTestId('voice-status')).toHaveText('Speaking')

  // The user starts talking over it — too few words to cut in yet — and
  // the sentence being read finishes: the rest waits while they talk.
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('hold on'))
  await page.evaluate(() => {
    const w = window as unknown as StubWindow
    w.__ttsHold = false
    w.__ttsFinish()
  })
  await page.clock.runFor(300)
  expect(await spoken(page)).not.toContain(reply[1])

  // They finish their sentence. It talked over the reply, so the held rest
  // is dropped, not read out once they stop.
  const said = 'hold on tell me about zebras'
  await page.evaluate((t) => (window as unknown as StubWindow).__voiceSay(t), said)
  await expect(page.getByTestId('voice-line-user').last()).toContainText(said, {
    timeout: 10_000,
  })
  // The transcript shows what they said, not the marker for the model…
  await expect(
    page.getByTestId('voice-line-user').filter({ hasText: '[user interrupted' }),
  ).toHaveCount(0)
  // …which the session did receive.
  await expect
    .poll(
      async () =>
        (await sessionEvents(request, token, voice.session_id)).some(
          (e) => e.kind === 'user' && e.data.text === INTERRUPT_MARKER + said,
        ),
      { timeout: 10_000 },
    )
    .toBe(true)
  await expect
    .poll(async () => (await spoken(page)).some((s) => s.includes('zebras')), {
      timeout: 15_000,
    })
    .toBe(true)

  // A later turn (a relay reply) is spoken — and still nothing of the
  // interrupted reply.
  const res = await request.post(`/api/sessions/${voice.session_id}/message`, {
    headers: { Authorization: `Bearer ${token}` },
    data: { text: '[relay] update from "zoo": PANGOLIN count finished.' },
  })
  expect(res.ok(), `relay send failed: ${await res.text()}`).toBeTruthy()
  await expect
    .poll(async () => (await spoken(page)).some((s) => s.includes('PANGOLIN')), {
      timeout: 15_000,
    })
    .toBe(true)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  const all = await spoken(page)
  for (const unheard of reply.slice(1)) {
    expect(all.some((s) => s.includes(unheard.split(' ')[0]))).toBe(false)
  }
})

test('a sentence heard before a barge-in is never read again', async ({ request, page }) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.goto('/')

  await openVoicePanel(page)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  await expect
    .poll(() => page.evaluate(() => (window as unknown as StubWindow).__voiceRec !== null))
    .toBe(true)
  await page.evaluate(() => {
    ;(window as unknown as StubWindow).__ttsHold = true
  })
  await page.evaluate(
    (t) => (window as unknown as StubWindow).__voiceSay(t),
    'Fair enough. Golf is the second point. Hotel is the third point.',
  )
  await expect.poll(async () => spoken(page), { timeout: 15_000 }).toContain('Fair enough.')
  // "Fair enough." is read to the end; the user talks over the next one.
  await page.evaluate(() => (window as unknown as StubWindow).__ttsFinish())
  await expect.poll(async () => spoken(page)).toContain('Golf is the second point.')
  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceInterim('stop right there please'),
  )
  await expect(page.getByTestId('voice-status')).not.toHaveText('Speaking')

  await page.evaluate(() => {
    const w = window as unknown as StubWindow
    w.__ttsHold = false
    w.__voiceSay('stop right there please and count zebras')
  })
  await expect
    .poll(async () => (await spoken(page)).some((s) => s.includes('zebras')), {
      timeout: 15_000,
    })
    .toBe(true)
  const res = await request.post(`/api/sessions/${voice.session_id}/message`, {
    headers: { Authorization: `Bearer ${token}` },
    data: { text: '[relay] update from "zoo": PANGOLIN count finished.' },
  })
  expect(res.ok(), `relay send failed: ${await res.text()}`).toBeTruthy()
  await expect
    .poll(async () => (await spoken(page)).some((s) => s.includes('PANGOLIN')), {
      timeout: 15_000,
    })
    .toBe(true)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  const all = await spoken(page)
  expect(all.filter((s) => s.includes('Fair enough')).length).toBe(1)
  expect(all.some((s) => s.includes('Hotel'))).toBe(false)
})

test('Kokoro audio fetched before a barge-in never plays after it', async ({ request, page }) => {
  const token = await authenticate(request)
  await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.addInitScript(() => {
    const w = window as unknown as Record<string, number>
    w.__audioStarts = 0
    w.__unheardStarts = 0
    const proto = AudioBufferSourceNode.prototype
    const start = proto.start
    proto.start = function (...args: Parameters<typeof start>) {
      w.__audioStarts += 1
      if (this.buffer && this.buffer.duration >= 2 && this.buffer.duration < 3) w.__unheardStarts++
      return start.apply(this, args)
    }
  })
  // Kokoro (the default voice) is ready; the first sentence plays for a
  // while, and every later sentence's audio arrives only after a delay.
  const ready = { state: 'ready', progress: 1, error: null }
  await page.route('**/api/voice/tts/prepare', (r) => r.fulfill({ json: ready }))
  await page.route('**/api/voice/tts/status', (r) => r.fulfill({ json: ready }))
  const requested: string[] = []
  let releasePrefetch!: () => void
  const held = new Promise<void>((resolve) => {
    releasePrefetch = resolve
  })
  let prefetchSettled = false
  await page.route('**/api/voice/tts', async (r) => {
    const text = String((r.request().postDataJSON() as { text?: string }).text ?? '')
    requested.push(text)

    if (text.startsWith('Lima')) await held
    await r
      .fulfill({
        status: 200,
        contentType: 'audio/wav',
        body: wav(text.startsWith('Kilo') ? 6 : /^(Lima|Mike)/.test(text) ? 2.25 : 0.2),
      })
      .catch(() => undefined)
    if (text.startsWith('Lima')) prefetchSettled = true
  })
  await page.goto('/')
  const audioStarts = () =>
    page.evaluate(() => (window as unknown as { __audioStarts: number }).__audioStarts)

  await openVoicePanel(page)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  // A click inside the panel is the gesture that unlocks audio output.
  await page.getByTestId('voice-panel').click({ position: { x: 10, y: 10 } })
  await expect
    .poll(() => page.evaluate(() => (window as unknown as StubWindow).__voiceRec !== null))
    .toBe(true)

  const reply = [
    'Kilo is the first point.',
    'Lima is the second point.',
    'Mike is the third point.',
  ]
  await page.evaluate((t) => (window as unknown as StubWindow).__voiceSay(t), reply.join(' '))
  await expect.poll(audioStarts, { timeout: 15_000 }).toBe(1)
  // The next sentence is being prefetched while the first plays.
  await expect.poll(() => requested.some((text) => text.startsWith('Lima'))).toBe(true)

  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceInterim('stop right there please'),
  )
  const requestCountAtBarge = requested.length
  await expect(page.getByTestId('voice-status')).not.toHaveText('Speaking')
  // The prefetched audio lands after the barge-in: it must not play.
  releasePrefetch()
  await expect.poll(() => prefetchSettled).toBe(true)
  expect(await audioStarts()).toBe(1)
  expect(
    requested.slice(requestCountAtBarge).some((text) => /^(Lima|Mike)/.test(text)),
    'no unheard sentence is fetched after the barge-in',
  ).toBe(false)

  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceSay('stop right there please and count zebras'),
  )
  await expect
    .poll(() => requested.some((text) => text.includes('zebras')), {
      timeout: 15_000,
    })
    .toBe(true)
  await expect.poll(audioStarts).toBeGreaterThan(1)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  expect(
    await page.evaluate(() => (window as unknown as { __unheardStarts: number }).__unheardStarts),
  ).toBe(0)
  expect(requested.slice(requestCountAtBarge).some((text) => /^(Lima|Mike)/.test(text))).toBe(false)
})

test('a relay arriving mid-utterance is not spoken over the user and does not split the utterance', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.clock.install()
  await page.goto('/')

  await openVoicePanel(page)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  await expect
    .poll(() => page.evaluate(() => (window as unknown as StubWindow).__voiceRec !== null))
    .toBe(true)

  // The user starts talking…
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('please tell the'))
  await expect(page.getByTestId('voice-interim')).toContainText('please tell the')

  // …and a relay lands on the voice session. `mock:echo` answers it by
  // echoing it back, so its token would be spoken if the client talked
  // over the user.
  const relay = '[relay] update from "stashify dev": QUOKKA build finished.'
  const res = await request.post(`/api/sessions/${voice.session_id}/message`, {
    headers: { Authorization: `Bearer ${token}` },
    data: { text: relay },
  })
  expect(res.ok(), `relay send failed: ${await res.text()}`).toBeTruthy()
  await expect
    .poll(
      async () =>
        (await sessionEvents(request, token, voice.session_id)).some(
          (e) => e.kind === 'agent-text' && String(e.data.text ?? '').includes('QUOKKA'),
        ),
      { timeout: 15_000 },
    )
    .toBe(true)
  // The reply to the relay is in, but the user is still mid-sentence.
  await page.clock.runFor(500)
  expect((await spoken(page)).some((s) => s.includes('QUOKKA'))).toBe(false)

  // The user finishes the sentence in two phrases with a short pause: one
  // utterance, not two.
  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceSay('please tell the stashify session'),
  )
  await page.clock.runFor(300)
  expect((await spoken(page)).some((s) => s.includes('QUOKKA'))).toBe(false)
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('to add'))
  await page.evaluate(() => (window as unknown as StubWindow).__voiceSay('to add tests'))

  const full = 'please tell the stashify session to add tests'
  await expect(page.getByTestId('voice-line-user').last()).toContainText(full, {
    timeout: 10_000,
  })
  const userTexts = (await sessionEvents(request, token, voice.session_id))
    .filter((e) => e.kind === 'user')
    .map((e) => String(e.data.text ?? ''))
  expect(userTexts).toContain(full)
  expect(userTexts).not.toContain('please tell the stashify session')

  // Once the user's turn is sent, the held reply is spoken, then the answer.
  await expect.poll(async () => (await spoken(page)).some((s) => s.includes('QUOKKA'))).toBe(true)
  await expect
    .poll(async () => (await spoken(page)).some((s) => s.includes('to add tests')), {
      timeout: 15_000,
    })
    .toBe(true)
  const all = await spoken(page)
  expect(all.findIndex((s) => s.includes('QUOKKA'))).toBeLessThan(
    all.findIndex((s) => s.includes('to add tests')),
  )
})

/** Open the panel and wait for the always-on mic to be live. */
async function openListening(page: Page) {
  await openVoicePanel(page)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')
  await expect
    .poll(() => page.evaluate(() => (window as unknown as StubWindow).__voiceRec !== null))
    .toBe(true)
}

function say(page: Page, text: string) {
  return page.evaluate((t) => (window as unknown as StubWindow).__voiceSay(t), text)
}

async function userTexts(
  request: APIRequestContext,
  token: string,
  sessionId: string,
): Promise<string[]> {
  return (await sessionEvents(request, token, sessionId))
    .filter((e) => e.kind === 'user')
    .map((e) => String(e.data.text ?? ''))
}

test('a mid-sentence pause waits for the rest; the finished sentence goes as one message', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.clock.install()
  await page.goto('/')
  await openListening(page)

  const fragment = 'OK I think you might be affected by the'
  await say(page, fragment)
  // It ends on "the": the line stays up, marked as waiting for the rest.
  const heard = page.getByTestId('voice-interim')
  await expect(heard).toContainText(fragment)
  await expect(heard).toHaveAttribute('data-unfinished', 'true')
  // Well past the short end-of-turn gap: still not sent.
  await page.clock.runFor(2_000)
  expect(await userTexts(request, token, voice.session_id)).not.toContain(fragment)
  await expect(heard).toContainText(fragment)

  const resumedAt = Date.now()
  await say(page, 'latest update')
  const full = `${fragment} latest update`
  await expect(page.getByTestId('voice-line-user').filter({ hasText: full })).toHaveCount(1, {
    timeout: 5_000,
  })
  // Complete-looking, it goes after the end-of-turn wait (2.5 s, +0.5 s
  // unpunctuated), not the 5 s wait for an unfinished sentence.
  expect(Date.now() - resumedAt).toBeLessThan(4_500)
  await expect.poll(() => userTexts(request, token, voice.session_id)).toContain(full)
  expect(await userTexts(request, token, voice.session_id)).not.toContain(fragment)
})

test('a finished sentence is sent after a short silence', async ({ request, page }) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.clock.install()
  await page.goto('/')
  await openListening(page)

  const sentence = "What's the status of Stashify?"
  const line = page.getByTestId('voice-line-user').filter({ hasText: sentence })
  await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now() + 1_000)))
  await say(page, sentence)
  await page.clock.runFor(1_199)
  await expect(line).toHaveCount(0)
  await expect(page.getByTestId('voice-interim')).not.toHaveAttribute('data-unfinished', 'true')
  await page.clock.runFor(1_800)
  await expect(line).toHaveCount(1, { timeout: 5_000 })
  await expect.poll(() => userTexts(request, token, voice.session_id)).toContain(sentence)
})

test('a recognition restart mid-utterance neither sends nor drops what was heard', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.clock.install()
  await page.goto('/')
  await openListening(page)
  const recStarts = () => page.evaluate(() => (window as unknown as StubWindow).__recStarts)

  await say(page, 'please remind me to')
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('check the'))
  const startsBefore = await recStarts()
  // Chrome ends recognition sessions on silence, even mid-hypothesis.
  await page.evaluate(() => (window as unknown as StubWindow).__voiceRec?.finish())
  await expect.poll(recStarts).toBeGreaterThan(startsBefore)
  await expect(page.getByTestId('voice-interim')).toContainText('please remind me to check the')
  await page.clock.runFor(1_500)
  const early = await userTexts(request, token, voice.session_id)
  expect(early.some((t) => t.startsWith('please remind me'))).toBe(false)

  await say(page, 'deploy logs')
  const full = 'please remind me to check the deploy logs'
  await expect
    .poll(() => userTexts(request, token, voice.session_id), { timeout: 10_000 })
    .toContain(full)
  const all = await userTexts(request, token, voice.session_id)
  expect(all.filter((t) => t.startsWith('please remind me'))).toEqual([full])
})

test('a relay arriving during a mid-sentence pause is not spoken; the user still holds the floor', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  // The longest pause, so the relay's round trip can't outlast it.
  await page.addInitScript(() =>
    localStorage.setItem('peckboard_voice_prefs', JSON.stringify({ maxPauseMs: 10_000 })),
  )
  const activity: { state: string; at: number }[] = []
  page.on('request', (r) => {
    if (!r.url().endsWith('/api/voice/activity')) return
    const body = r.postDataJSON() as { state?: string }
    activity.push({ state: String(body.state), at: Date.now() })
  })
  await page.goto('/')
  await openListening(page)

  const saidAt = Date.now()
  await say(page, 'can you ask the stashify session about')
  const relay = '[relay] update from "stashify dev": WOMBAT deploy finished.'
  const res = await request.post(`/api/sessions/${voice.session_id}/message`, {
    headers: { Authorization: `Bearer ${token}` },
    data: { text: relay },
  })
  expect(res.ok(), `relay send failed: ${await res.text()}`).toBeTruthy()
  await expect
    .poll(
      async () =>
        (await sessionEvents(request, token, voice.session_id)).some(
          (e) => e.kind === 'agent-text' && String(e.data.text ?? '').includes('WOMBAT'),
        ),
      { timeout: 15_000 },
    )
    .toBe(true)
  // Past the server's 6s "speaking" hold minus slack, the client re-reported it.
  await page.waitForTimeout(Math.max(500, saidAt + 4_000 - Date.now()))
  expect((await spoken(page)).some((s) => s.includes('WOMBAT'))).toBe(false)
  await expect(page.getByTestId('voice-status')).not.toHaveText('Speaking')
  expect(activity.some((a) => a.state === 'speaking' && a.at > saidAt + 2_500)).toBe(true)
  expect(activity.some((a) => a.state === 'idle' && a.at > saidAt)).toBe(false)

  await say(page, 'the release notes')
  const full = 'can you ask the stashify session about the release notes'
  await expect
    .poll(() => userTexts(request, token, voice.session_id), { timeout: 10_000 })
    .toContain(full)
  // Once the turn is sent, the held reply is spoken.
  await expect
    .poll(async () => (await spoken(page)).some((s) => s.includes('WOMBAT')), { timeout: 15_000 })
    .toBe(true)
})

test('a short pause after a finished-sounding sentence does not end the turn', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.goto('/')
  await openListening(page)

  // A complete-looking sentence, then a pause longer than the old 1.3 s cut-off.
  await say(page, 'Tell me about the weather.')
  await page.waitForTimeout(1_800)
  expect(
    (await userTexts(request, token, voice.session_id)).some((t) => t.startsWith('Tell me')),
  ).toBe(false)
  await say(page, 'in Paris tomorrow.')
  // One turn with both parts, sent once the user is quiet for the default 2.5 s.
  await expect
    .poll(
      async () =>
        (await userTexts(request, token, voice.session_id)).filter((t) => t.includes('weather')),
      { timeout: 10_000 },
    )
    .toEqual([expect.stringMatching(/Tell me about the weather\.? in Paris tomorrow/)])
})

test('Settings → Assistant persists the chosen voice across reloads', async ({ request, page }) => {
  const token = await authenticate(request)
  await primePage(page, token)
  // The page's old URL still works and canonicalizes to the new one.
  await page.goto('/settings/voice')

  const settings = page.getByTestId('settings-page')
  await expect(settings).toBeVisible({ timeout: 10_000 })
  await expect(settings).toHaveAttribute('data-sub', 'assistant')
  await expect(page).toHaveURL(/\/settings\/assistant$/)
  await expect(page.getByTestId('voice-speech-section')).toBeVisible()

  const select = page.getByTestId('voice-voice-select')
  await expect(select.locator('option', { hasText: 'Stub Beta' })).toHaveCount(1)
  await select.selectOption('stub-beta')
  await page.getByTestId('voice-rate').fill('1.5')
  await expect(page.getByTestId('voice-rate-value')).toHaveText('1.5×')
  await page.getByTestId('voice-auto-listen').uncheck()
  await page.getByTestId('voice-max-pause').fill('3000')
  await expect(page.getByTestId('voice-max-pause-value')).toHaveText('3.0s')
  // The wait after a finished-sounding sentence defaults to 2.5 s.
  await expect(page.getByTestId('voice-end-of-turn-value')).toHaveText('2.5s')
  await page.getByTestId('voice-end-of-turn').fill('4000')
  await expect(page.getByTestId('voice-end-of-turn-value')).toHaveText('4.0s')

  // Test voice speaks a sample right away.
  await page.getByTestId('voice-test').click()
  await expect.poll(() => spoken(page)).toHaveLength(1)

  await page.reload()
  await expect(page.getByTestId('voice-voice-select')).toHaveValue('stub-beta', {
    timeout: 10_000,
  })
  await expect(page.getByTestId('voice-rate')).toHaveValue('1.5')
  await expect(page.getByTestId('voice-auto-listen')).not.toBeChecked()
  await expect(page.getByTestId('voice-max-pause')).toHaveValue('3000')
  await expect(page.getByTestId('voice-end-of-turn')).toHaveValue('4000')
  await expect(page.getByTestId('voice-end-of-turn-value')).toHaveText('4.0s')

  // The model section reads the voice session's model from the backend.
  await expect(page.getByTestId('voice-model')).toBeVisible()
  await expect(page.getByTestId('voice-model')).not.toContainText('Loading…', {
    timeout: 10_000,
  })
})

test('pronunciation hints show as plain words but reach Kokoro intact, even split across chunks', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  // `mock:echo-stream` echoes the message in 5-char chunks, so each hint
  // below arrives split across several `agent-text` events.
  await setVoiceModel(request, token, 'mock:echo-stream')
  await primePage(page, token)
  const ready = { state: 'ready', progress: 1, error: null }
  await page.route('**/api/voice/tts/prepare', (r) => r.fulfill({ json: ready }))
  await page.route('**/api/voice/tts/status', (r) => r.fulfill({ json: ready }))
  const requested: string[] = []
  await page.route('**/api/voice/tts', async (r) => {
    requested.push(String((r.request().postDataJSON() as { text?: string }).text ?? ''))
    await r
      .fulfill({ status: 200, contentType: 'audio/wav', body: wav(0.1) })
      .catch(() => undefined)
  })
  await page.goto('/')
  await openVoicePanel(page)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')

  const sentences = ['Open [Peckboard](/pˈɛkbˌɔɹd/) now.', 'Then say [Kokoro](/kOkˈOɹO/) twice.']
  await voiceTypeInput(page).fill(sentences.join(' '))
  await page.getByTestId('voice-type-send').click()

  const line = page.getByTestId('voice-line-assistant').last()
  await expect(line).toContainText('Open Peckboard now. Then say Kokoro twice.', {
    timeout: 15_000,
  })
  await expect(line).not.toContainText('](/')
  // Each sentence is sent whole, hint markup included, for the server to read.
  // (The thinking fillers, synthesized ahead when the panel opens, aside.)
  const replies = () => [...new Set(requested)].filter((t) => !/^\[(One|Let|Give)\]/.test(t))
  await expect.poll(replies, { timeout: 15_000 }).toEqual(sentences)
})

test('a fully hinted reply streamed in small chunks shows plain words and is spoken whole', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  // Every word hinted, as the voice prompt asks; `mock:echo-stream` splits
  // it into 5-char chunks.
  await setVoiceModel(request, token, 'mock:echo-stream')
  await primePage(page, token)
  const ready = { state: 'ready', progress: 1, error: null }
  await page.route('**/api/voice/tts/prepare', (r) => r.fulfill({ json: ready }))
  await page.route('**/api/voice/tts/status', (r) => r.fulfill({ json: ready }))
  const requested: string[] = []
  await page.route('**/api/voice/tts', async (r) => {
    requested.push(String((r.request().postDataJSON() as { text?: string }).text ?? ''))
    await r
      .fulfill({ status: 200, contentType: 'audio/wav', body: wav(0.1) })
      .catch(() => undefined)
  })
  await page.goto('/')
  await openVoicePanel(page)
  await expect(page.getByTestId('voice-status')).toHaveText('Listening')

  const sentences = [
    "[Got](/ɡˈɑt/) [it](/ɪt/), [I'll](/ˈIl/) [check](/ʧˈɛk/) [Stashify](/stˈæʃɪfˌI/) [now](/nˈW/).",
    '[Should](/ʃˈʊd/) [I](/ˈI/) [send](/sˈɛnd/) [it](/ɪt/)?',
  ]
  await voiceTypeInput(page).fill(sentences.join(' '))
  await page.getByTestId('voice-type-send').click()

  const line = page.getByTestId('voice-line-assistant').last()
  await expect(line).toContainText("Got it, I'll check Stashify now. Should I send it?", {
    timeout: 15_000,
  })
  await expect(line).not.toContainText('](/')
  // Whole sentences, every hint intact — the markup's length never forces
  // an early clause split. (Filler lines spoken while waiting are skipped.)
  const ours = /\[(Got|I'll|Stashify|Should|send)\]/
  const reply = () => [...new Set(requested.filter((t) => ours.test(t)))]
  await expect.poll(reply, { timeout: 15_000 }).toEqual(sentences)
})

test('the browser voice reads a hinted word without the markup', async ({ request, page }) => {
  const token = await authenticate(request)
  await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.goto('/')
  await openVoicePanel(page)
  await voiceTypeInput(page).fill('Ask [Grok](/ɡɹˈɑk/) about it.')
  await page.getByTestId('voice-type-send').click()
  await expect(page.getByTestId('voice-line-assistant').last()).toHaveText(/Ask Grok about it\./, {
    timeout: 15_000,
  })
  await expect.poll(() => spoken(page), { timeout: 15_000 }).toContain('Ask Grok about it.')
})

test('phantom finals are dropped: low confidence after a restart, and stale sessions', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  const dropped: string[] = []
  page.on('console', (m) => {
    if (m.text().includes('dropped utterance')) dropped.push(m.text())
  })
  await page.clock.install()
  await page.goto('/')
  await openListening(page)
  const recStarts = () => page.evaluate(() => (window as unknown as StubWindow).__recStarts)

  // Chrome ends a session on silence and it restarts; right away, with no
  // interim buildup, a low-confidence final lands out of nowhere.
  const startsBefore = await recStarts()
  await page.evaluate(() => (window as unknown as StubWindow).__voiceRec?.finish())
  await expect.poll(recStarts).toBeGreaterThan(startsBefore)
  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceResult('have a good morning', true, 0.3),
  )
  // …and the session that already ended delivers a late result.
  await page.evaluate(() => (window as unknown as StubWindow).__voiceStale('see you tomorrow then'))
  await page.clock.runFor(2_500)
  const texts = await userTexts(request, token, voice.session_id)
  expect(texts.some((t) => t.includes('have a good morning'))).toBe(false)
  expect(texts.some((t) => t.includes('see you tomorrow then'))).toBe(false)
  await expect(page.getByTestId('voice-line-user').filter({ hasText: 'good morning' })).toHaveCount(
    0,
  )
  expect(dropped.some((l) => l.includes('low confidence'))).toBe(true)
  expect(dropped.some((l) => l.includes('stale recognition session'))).toBe(true)

  // Real speech — interims building to a confident final — still goes, and
  // the stored event says it came from the mic.
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('what is the'))
  await page.evaluate(() =>
    (window as unknown as StubWindow).__voiceResult('what is the deploy status', true, 0.92),
  )
  await expect
    .poll(
      async () =>
        (await sessionEvents(request, token, voice.session_id)).find(
          (e) => e.kind === 'user' && e.data.text === 'what is the deploy status',
        )?.data.source,
      { timeout: 10_000 },
    )
    .toBe('voice-mic')
})

test('over the assistant, a final with no interim buildup never barges in; real speech does', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:block')
  await primePage(page, token)
  await page.clock.install()
  await page.goto('/')
  const cancels = () => page.evaluate(() => (window as unknown as StubWindow).__cancels)
  await openListening(page)
  await page.evaluate(() => {
    ;(window as unknown as StubWindow).__ttsHold = true
  })
  await say(page, 'start the long job')
  await expect.poll(async () => spoken(page), { timeout: 15_000 }).toContain('working…')
  await expect(page.getByTestId('voice-status')).toHaveText('Speaking')
  const cancelsBefore = await cancels()

  // A hallucinated phrase with no interim before it: not the user.
  await say(page, 'have a good morning everyone')
  await page.clock.runFor(300)
  await expect(page.getByTestId('voice-status')).toHaveText('Speaking')
  expect(await cancels()).toBe(cancelsBefore)

  // The user actually talks: interims build up, then the final — barge-in.
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('no wait actually'))
  await expect.poll(cancels).toBeGreaterThan(cancelsBefore)
  await say(page, 'no wait actually stop')
  await expect
    .poll(() => userTexts(request, token, voice.session_id), { timeout: 10_000 })
    .toContain(INTERRUPT_MARKER + 'no wait actually stop')
  const texts = await userTexts(request, token, voice.session_id)
  expect(texts.some((t) => t.includes('have a good morning everyone'))).toBe(false)

  await request.post(`/api/sessions/${voice.session_id}/interrupt`, {
    headers: { Authorization: `Bearer ${token}` },
  })
})

test('speech started as the last sentence ends is kept whole: one message, nothing dropped', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const voice = await setVoiceModel(request, token, 'mock:echo')
  await primePage(page, token)
  await page.clock.install()
  await page.goto('/')
  await openListening(page)
  await page.evaluate(() => {
    ;(window as unknown as StubWindow).__ttsHold = true
  })

  // `mock:echo` reads back two sentences; the second is the last.
  const reply = ['Alpha is the first point.', 'Bravo is the second point.']
  await say(page, reply.join(' '))
  await expect.poll(async () => spoken(page), { timeout: 15_000 }).toContain(reply[0])
  await page.evaluate(() => (window as unknown as StubWindow).__ttsFinish())
  await expect.poll(async () => spoken(page), { timeout: 5_000 }).toContain(reply[1])
  await expect(page.getByTestId('voice-status')).toHaveText('Speaking')

  // The user starts while the last sentence is still playing…
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('wait'))
  await page.evaluate(() => (window as unknown as StubWindow).__voiceSay('wait'))
  // …it ends, and within 300ms they go on.
  await page.evaluate(() => (window as unknown as StubWindow).__ttsFinish())
  await page.clock.runFor(150)
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('I also want'))
  await page.evaluate(() => (window as unknown as StubWindow).__voiceSay('I also want'))
  // A mid-sentence pause: the first fragment is not sent on its own.
  await page.clock.runFor(2_500)
  await page.evaluate(() => (window as unknown as StubWindow).__voiceInterim('to check'))
  await page.evaluate(() => (window as unknown as StubWindow).__voiceSay('to check Stashify'))

  const full = 'wait I also want to check Stashify'
  await expect
    .poll(() => userTexts(request, token, voice.session_id), { timeout: 10_000 })
    .toContain(full)
  const texts = await userTexts(request, token, voice.session_id)
  expect(texts.filter((t) => t.includes('I also want'))).toEqual([full])
  expect(texts).not.toContain('wait')
})

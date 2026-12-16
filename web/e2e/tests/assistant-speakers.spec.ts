import { test, expect, type APIRequestContext, type Page } from '../harness'
import { createServer, type Server } from 'node:http'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { openVoicePanel, voiceTypeInput } from './voice-harness'

// The normal matrix drives Test with a local PCM fixture. Replies reach a
// speaker only for turns spoken at it (backend tests cover that path); typed
// chat stays in the browser. Run the Kokoro waveform check with
// PECKBOARD_E2E_REAL_SPEAKER_TTS=1 and prepared TTS.
const realSpeakerTts = process.env.PECKBOARD_E2E_REAL_SPEAKER_TTS === '1'
type Auth = {
  token: string
  headers: { Authorization: string }
  assistantId: string
  sessionId: string
  previousReplyIds: string[]
}
type ReplyOutcome = {
  reply_id: string
  assistant_id: string
  clips: string[]
  played: boolean
  played_clips: number
  ambiguous_clips: number
  error?: string
}
type Speaker = { id: string; name: string; sample_rate: number; volume: number }
let restoreSettings:
  | {
      headers: Auth['headers']
      assistantId: string
      voice: string | null
      speechRate: number
      speechServer: { base_url: string; model: string }
    }
  | undefined

async function authenticate(request: APIRequestContext, realTts = false): Promise<Auth> {
  const login = await request.post('/api/auth/login', {
    data: { username: 'e2e-user', password: 'e2e-password-1234' },
  })
  expect(login.ok()).toBeTruthy()
  const { token } = await login.json()
  const headers = { Authorization: `Bearer ${token}` }
  const folder = await request.post('/api/folders', {
    headers,
    data: { name: 'speaker tests', path: mkdtempSync(path.join(tmpdir(), 'peckboard-speakers-')) },
  })
  expect(folder.ok()).toBeTruthy()
  const session = await request.post('/api/voice/session', {
    headers,
    data: { model: 'mock:echo' },
  })
  expect(session.ok()).toBeTruthy()
  const { assistant_id: assistantId, session_id: sessionId } = await session.json()
  if (!restoreSettings) {
    const roster = await request.get('/api/assistants', { headers })
    const speechServer = await request.get('/api/voice/speech-server', { headers })
    expect(roster.ok()).toBeTruthy()
    expect(speechServer.ok()).toBeTruthy()
    const assistant = (await roster.json()).assistants.find(
      (assistant: { id: string; speech_rate: number }) => assistant.id === assistantId,
    )
    const savedServer = await speechServer.json()
    restoreSettings = {
      headers,
      assistantId,
      voice: assistant.voice,
      speechRate: assistant.speech_rate,
      speechServer: { base_url: savedServer.base_url ?? '', model: savedServer.model ?? '' },
    }
  }
  if (!realTts) {
    expect(
      (
        await request.put('/api/voice/speech-server', {
          headers,
          data: { base_url: `http://127.0.0.1:${port}`, model: 'tts-1' },
        })
      ).ok(),
    ).toBeTruthy()
  }
  expect(
    (
      await request.patch(`/api/assistants/${assistantId}`, {
        headers,
        data: { voice: realTts ? null : 'studio:speaker-fixture' },
      })
    ).ok(),
  ).toBeTruthy()
  const history = await request.get(`/api/sessions/${sessionId}/events?limit=200`, { headers })
  expect(history.ok()).toBeTruthy()
  const previousReplyIds = (await history.json())
    .filter((event: { kind: string }) => event.kind === 'audio-output-result')
    .map((event: { data: ReplyOutcome }) => event.data.reply_id)
  return { token, headers, assistantId, sessionId, previousReplyIds }
}

async function outcome(request: APIRequestContext, auth: Auth, text: string) {
  const response = await request.get(`/api/sessions/${auth.sessionId}/events?limit=200`, {
    headers: auth.headers,
  })
  expect(response.ok()).toBeTruthy()
  const events: { kind: string; data: ReplyOutcome }[] = await response.json()
  return events.findLast(
    (event) =>
      event.kind === 'audio-output-result' &&
      !auth.previousReplyIds.includes(event.data.reply_id) &&
      event.data.clips.join(' ').includes(text),
  )?.data
}

async function prime(page: Page, token: string, theme = 'dark') {
  const legacyPosts: string[] = []
  page.on('request', (request) => {
    if (new URL(request.url()).pathname === '/api/voice/audio-outputs/play')
      legacyPosts.push(request.url())
  })
  await page.addInitScript(
    ({ token, theme }) => {
      localStorage.setItem('peckboard_token', token)
      localStorage.setItem(
        'peckboard_voice_prefs',
        JSON.stringify({
          voiceURI: 'speaker-test-browser',
          autoListen: false,
          thinkingCue: false,
          thinkingFiller: false,
        }),
      )
      localStorage.setItem('peckboard.voice.kokoroSpeed', '1.1')
      localStorage.setItem('peckboard_theme', theme)
      const w = window as unknown as Record<string, unknown>
      w.__speakerSpoken = []
      class Utterance {
        text: string
        onend: (() => void) | null = null
        onstart: (() => void) | null = null
        constructor(text: string) {
          this.text = text
        }
      }
      w.SpeechSynthesisUtterance = Utterance
      Object.defineProperty(window, 'speechSynthesis', {
        configurable: true,
        value: {
          getVoices: () => [
            {
              voiceURI: 'speaker-test-browser',
              name: 'Test browser',
              lang: 'en-US',
              default: true,
              localService: true,
            },
          ],
          speak: (u: Utterance) => {
            if (u.text.trim()) (w.__speakerSpoken as string[]).push(u.text)
            u.onstart?.()
            setTimeout(() => u.onend?.(), 5)
          },
          cancel: () => {},
          pause: () => {},
          resume: () => {},
          addEventListener: () => {},
          removeEventListener: () => {},
        },
      })
    },
    { token, theme },
  )
  await page.route('**/api/voice/tts/status', (route) =>
    route.fulfill({ json: { state: 'ready', progress: 1 } }),
  )
  await page.route('**/api/voice/tts/prepare', (route) =>
    route.fulfill({ json: { state: 'ready', progress: 1 } }),
  )
  return { legacyPosts }
}

async function spoken(page: Page): Promise<string[]> {
  return page.evaluate(() => (window as unknown as { __speakerSpoken: string[] }).__speakerSpoken)
}

async function editAssistant(page: Page) {
  const transcript = page.getByTestId('assistant-transcript-toggle')
  if ((await transcript.getAttribute('aria-expanded')) === 'true') await transcript.click()
  await page.getByTestId('assistant-switcher').click()
  await page.getByTestId('assistant-edit').click()
  await expect(page.getByTestId('assistant-dialog')).toBeVisible()
}

let receiver: Server
let port: number
const received: Buffer[] = []
const synthesisSpeeds: number[] = []
const synthesisInputs: string[] = []
const fixturePcm = Buffer.alloc(960, 1)
let busyAfter = Number.POSITIVE_INFINITY
let playAttempts = 0
let releasePlayback: (() => void) | null = null
let holdPlayback = false
let failSynthesis = false
test.beforeEach(() => {
  received.length = 0
  synthesisSpeeds.length = 0
  synthesisInputs.length = 0
  busyAfter = Number.POSITIVE_INFINITY
  playAttempts = 0
  holdPlayback = false
  releasePlayback = null
  failSynthesis = false
})
test.beforeAll(async () => {
  receiver = createServer((req, res) => {
    // Normal CI uses real server synthesis/transport paths with a tiny VoiceStudio
    // fixture. The opt-in Kokoro case below separately verifies genuine speech.
    if (req.method === 'POST' && req.url === '/v1/audio/speech') {
      const chunks: Buffer[] = []
      req.on('data', (chunk: Buffer) => chunks.push(chunk))
      req.on('end', () => {
        const body = JSON.parse(Buffer.concat(chunks).toString()) as {
          input: string
          speed: number
        }
        synthesisInputs.push(body.input)
        synthesisSpeeds.push(body.speed)
        if (failSynthesis)
          res
            .writeHead(503, { 'Content-Type': 'application/json' })
            .end(JSON.stringify({ error: 'Synthesis unavailable' }))
        else res.writeHead(200, { 'Content-Type': 'audio/pcm' }).end(fixturePcm)
      })
      return
    }
    if (req.method === 'GET' && req.url === '/status') {
      res.writeHead(200, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify({ ok: true, volume: 50 }))
      return
    }
    if (req.method !== 'POST' || req.url !== '/play') {
      req.resume()
      res.writeHead(404).end()
      return
    }
    const chunks: Buffer[] = []
    req.on('data', (chunk: Buffer) => chunks.push(chunk))
    req.on('end', () => {
      playAttempts++
      if (received.length >= busyAfter) {
        res.writeHead(503).end()
        return
      }
      expect(req.headers['content-type']).toBe('audio/wav')
      received.push(Buffer.concat(chunks))
      const finish = () => res.writeHead(200).end()
      if (holdPlayback) releasePlayback = finish
      else finish()
    })
  })
  await new Promise<void>((resolve) => receiver.listen(0, '127.0.0.1', resolve))
  port = (receiver.address() as { port: number }).port
})
test.afterAll(async ({ request }) => {
  if (restoreSettings) {
    const { headers, assistantId, voice, speechRate, speechServer } = restoreSettings
    expect(
      (
        await request.patch(`/api/assistants/${assistantId}`, {
          headers,
          data: { voice, speech_rate: speechRate },
        })
      ).ok(),
    ).toBeTruthy()
    expect(
      (await request.put('/api/voice/speech-server', { headers, data: speechServer })).ok(),
    ).toBeTruthy()
  }
  if (!receiver.listening) return
  receiver.closeAllConnections()
  await new Promise<void>((resolve, reject) =>
    receiver.close((error) => (error ? reject(error) : resolve())),
  )
})

for (const width of [1280, 380])
  for (const theme of ['light', 'dark']) {
    test(`speaker add, test, typed reply stays in browser, delete — ${width}px ${theme}`, async ({
      page,
      request,
    }, testInfo) => {
      const auth = await authenticate(request)
      const name = `Desk ${width} ${theme}`
      await page.setViewportSize({ width, height: 850 })
      const { legacyPosts } = await prime(page, auth.token, theme)
      await page.goto('/settings/assistant')
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
      const section = page.getByTestId('speakers-section')
      await section.scrollIntoViewIfNeeded()
      await section.getByTestId('speaker-add').click()
      const dialog = page.getByTestId('speaker-dialog')
      await dialog.getByLabel('Name', { exact: true }).fill(name)
      await dialog.getByLabel('Host:port').fill(`127.0.0.1:${port}`)
      await expect(dialog.getByLabel('Format')).toHaveValue('http_wav')
      await dialog.getByLabel('Format').selectOption('tcp_pcm')
      await expect(dialog.getByLabel('Sample rate')).toHaveJSProperty('tagName', 'SELECT')
      await dialog.getByLabel('Sample rate').selectOption('16000')
      await dialog.getByLabel('Format').selectOption('http_wav')
      await dialog.getByRole('slider', { name: /Volume/ }).fill('0.5')
      await dialog.getByRole('button', { name: 'Save speaker' }).click()
      await expect(dialog).toBeHidden()
      const list = await request.get('/api/audio-outputs', { headers: auth.headers })
      expect(list.ok()).toBeTruthy()
      const speaker = ((await list.json()).audio_outputs as Speaker[]).find((s) => s.name === name)!
      expect(speaker).toMatchObject({ sample_rate: 24000, volume: 0.5 })
      try {
        const row = page.getByTestId(`speaker-row-${speaker.id}`)
        await expect(row).toContainText('Reachable')
        const testSpeaker = section.getByRole('button', { name: `Test ${name}`, exact: true })
        const testResult = page.getByTestId('speaker-test-result')
        await testSpeaker.click()
        await expect(testResult).toHaveText(`Test sent to ${name}.`, { timeout: 30_000 })
        expect(playAttempts).toBe(1)
        expect(received).toHaveLength(1)
        const wav = received[0]
        expect(wav.subarray(0, 4).toString()).toBe('RIFF')
        expect(wav.subarray(8, 12).toString()).toBe('WAVE')
        expect(wav.readUInt32LE(24)).toBe(24000)
        if (!realSpeakerTts) {
          expect(synthesisInputs).toEqual(['Hello from PeckBoard'])
          expect(wav.length).toBe(44 + fixturePcm.length)
          // The last sample is past the fade-in and reflects the saved 50% volume.
          expect(wav.readInt16LE(wav.length - 2)).toBe(128)
        }
        await section.screenshot({ path: testInfo.outputPath(`speakers-${width}-${theme}.png`) })
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
        ).toBe(true)
        busyAfter = received.length
        await testSpeaker.click()
        await expect(testResult).toHaveText('speaker remained busy after retries', {
          timeout: 30_000,
        })
        await expect(testSpeaker).toBeEnabled()
        expect(playAttempts).toBe(4)
        expect(received).toHaveLength(1)
        if (!realSpeakerTts)
          expect(synthesisInputs).toEqual(['Hello from PeckBoard', 'Hello from PeckBoard'])
        expect(await spoken(page)).toEqual([])
        await section.screenshot({
          path: testInfo.outputPath(`speakers-busy-${width}-${theme}.png`),
        })
        busyAfter = Number.POSITIVE_INFINITY
        received.length = 0
        // Speakers are standalone: the assistant dialog has no speaker
        // picker, and a reply to typed chat plays in this browser only.
        await openVoicePanel(page)
        await editAssistant(page)
        await expect(page.getByTestId('assistant-wake-phrase')).toBeVisible()
        await expect(page.getByTestId('assistant-audio-output')).toHaveCount(0)
        await page
          .getByTestId('assistant-dialog')
          .getByRole('button', { name: 'Cancel', exact: true })
          .click()
        expect(
          (
            await request.patch(`/api/assistants/${auth.assistantId}`, {
              headers: auth.headers,
              data: { voice: null },
            })
          ).ok(),
        ).toBeTruthy()
        await page.getByTestId('assistant-transcript-toggle').click()
        const sentence = `Typed reply for ${name} stays in the browser.`
        await voiceTypeInput(page).fill(sentence)
        await voiceTypeInput(page).press('Enter')
        await expect.poll(() => spoken(page), { timeout: 20_000 }).toContain(sentence)
        expect(received).toHaveLength(0)
        expect(await outcome(request, auth, sentence)).toBeUndefined()
        expect(legacyPosts).toEqual([])

        await page.goto('/settings/assistant')
        const listRow = section.locator('.list-view-row', { has: row })
        await listRow.getByRole('button', { name: 'Row menu' }).click()
        await page.getByRole('menuitem', { name: 'Delete' }).click()
        await page.getByRole('button', { name: 'Delete speaker' }).click()
        await expect(page.getByTestId(`speaker-row-${speaker.id}`)).toHaveCount(0)
        const after = await request.get('/api/audio-outputs', { headers: auth.headers })
        expect(
          ((await after.json()).audio_outputs as Speaker[]).some((s) => s.id === speaker.id),
        ).toBe(false)
      } finally {
        await request
          .delete(`/api/audio-outputs/${speaker.id}`, { headers: auth.headers })
          .catch(() => {})
      }
    })
  }

test('assistant speech rate is saved', async ({ page, request }) => {
  const auth = await authenticate(request)
  await prime(page, auth.token)
  await page.goto('/assistant')
  await expect(page.getByTestId('assistant-page')).toBeVisible()
  await editAssistant(page)
  await page.getByTestId('assistant-speech-rate').fill('1.4')
  await expect(page.getByTestId('assistant-speech-rate-value')).toHaveText('1.4×')
  await page
    .getByTestId('assistant-dialog')
    .getByRole('button', { name: 'Save', exact: true })
    .click()
  await expect(page.getByTestId('assistant-dialog')).toBeHidden()
  const roster = await request.get('/api/assistants', { headers: auth.headers })
  const selected = (await roster.json()).assistants.find(
    (assistant: { id: string }) => assistant.id === auth.assistantId,
  )
  expect(selected.speech_rate).toBe(1.4)
})

test('speaker settings stay hidden from non-admins', async ({ page, request }) => {
  const auth = await authenticate(request)
  await prime(page, auth.token)
  await page.route('**/api/auth/me', async (route) => {
    const response = await route.fetch()
    await route.fulfill({ json: { ...(await response.json()), role: 'user' } })
  })
  await page.goto('/settings/assistant')
  await expect(page.getByTestId('voice-model-section')).toBeVisible()
  await expect(page.getByTestId('speakers-section')).toHaveCount(0)
})

test('speaker form preserves API errors and shows Kokoro unavailable explanation', async ({
  page,
  request,
}) => {
  const auth = await authenticate(request)
  await prime(page, auth.token)
  await page.route('**/api/voice/tts/status', (route) =>
    route.fulfill({
      json: { state: 'unavailable', progress: 0, error: 'Unsupported platform' },
    }),
  )
  await page.route('**/api/audio-outputs', async (route) => {
    if (route.request().method() !== 'POST') return route.continue()
    await route.fulfill({ status: 400, json: { error: 'Public speaker address refused' } })
  })
  await page.goto('/settings/assistant')
  await expect(page.getByTestId('speaker-kokoro-status')).toContainText(
    'Kokoro unavailable: Unsupported platform',
  )
  await page.getByTestId('speaker-add').click()
  const dialog = page.getByTestId('speaker-dialog')
  await expect(dialog.getByRole('button', { name: 'Save speaker' })).toBeDisabled()
  await expect(dialog.locator('.form-actions-reason')).toHaveText('Give the speaker a name')
  await dialog.getByLabel('Name', { exact: true }).fill('Outside speaker')
  await dialog.getByLabel('Host:port').fill('8.8.8.8:8080')
  await dialog.getByRole('button', { name: 'Save speaker' }).click()
  await expect(dialog.getByRole('alert')).toHaveText('Public speaker address refused')
  await expect(dialog.getByLabel('Name', { exact: true })).toHaveValue('Outside speaker')
})

test('real Kokoro Test WAV and volume reach firmware', async ({ page, request }, testInfo) => {
  test.skip(
    !realSpeakerTts,
    'Requires prepared Kokoro assets on isolated server; normal suite never downloads models',
  )
  test.setTimeout(120_000)
  const auth = await authenticate(request, true)
  const ready = await request.get('/api/voice/tts/status', { headers: auth.headers })
  expect((await ready.json()).state, 'Prepare scratch-server Kokoro before this run').toBe('ready')
  const reference = await request.post('/api/voice/tts', {
    headers: auth.headers,
    data: { text: 'Hello from PeckBoard' },
  })
  expect(reference.ok()).toBeTruthy()
  const expected = await reference.body()
  received.length = 0
  playAttempts = 0
  busyAfter = Number.POSITIVE_INFINITY
  await prime(page, auth.token)
  await page.goto('/settings/assistant')
  await page.getByTestId('speaker-add').click()
  const dialog = page.getByTestId('speaker-dialog')
  await dialog.getByLabel('Name', { exact: true }).fill('Firmware integration')
  await dialog.getByLabel('Host:port').fill(`127.0.0.1:${port}`)
  const volume = dialog.getByLabel('Volume', { exact: false })
  await volume.press('Home')
  for (let step = 0; step < 10; step++) await volume.press('ArrowRight')
  await expect(volume).toHaveValue('0.5')
  await dialog.getByRole('button', { name: 'Save speaker' }).click()
  await expect(dialog).toBeHidden()
  const list = await request.get('/api/audio-outputs', { headers: auth.headers })
  const speaker = ((await list.json()).audio_outputs as Speaker[]).find(
    (s) => s.name === 'Firmware integration',
  )!
  expect(speaker).toMatchObject({ sample_rate: 24000, volume: 0.5 })
  try {
    await page.getByRole('button', { name: 'Test Firmware integration', exact: true }).click()
    await expect(page.getByTestId('speaker-test-result')).toHaveText(
      'Test sent to Firmware integration.',
      { timeout: 30_000 },
    )
    expect(received).toHaveLength(1)
    const actual = received[0]
    expect(actual.subarray(0, 4).toString()).toBe('RIFF')
    expect(actual.readUInt32LE(24)).toBe(24000)
    expect(actual.length).toBe(expected.length)
    let peak = 0
    let largestDifference = 0
    for (let i = 44; i < actual.length; i += 2) {
      peak = Math.max(peak, Math.abs(actual.readInt16LE(i)))
      largestDifference = Math.max(
        largestDifference,
        Math.abs(actual.readInt16LE(i) - expected.readInt16LE(i) * 0.5),
      )
    }
    expect(peak, 'Test must contain audible speech, not silent test_wav').toBeGreaterThan(100)
    expect(largestDifference, 'Exact Test phrase and saved half volume').toBeLessThan(4)
    await testInfo.attach('hello-from-peckboard.wav', { body: actual, contentType: 'audio/wav' })
  } finally {
    holdPlayback = false
    releasePlayback?.()
    releasePlayback = null
    busyAfter = Number.POSITIVE_INFINITY
    await request.delete(`/api/audio-outputs/${speaker.id}`, { headers: auth.headers })
  }
})

import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import {
  startMockSpeaker,
  startMockSpeechServer,
  type MockSpeaker,
  type MockSpeechServer,
} from './mock-speaker'

// Talking to an assistant through a speaker, end to end, against a mock
// speaker with microphones (hub WebSocket + raw PCM port) and a mock speech
// server: the speaker is set up in Settings, a wake phrase said near it
// becomes a turn for that assistant, the reply plays on that speaker, a
// follow-up needs no wake phrase, other talk is ignored, and a speech server
// without a speech-to-text model shows on the speaker's row.

// Phrases, told apart by loudness (the mock transcribes by peak sample).
const WAKE = 3000
const FOLLOW_UP = 3100
const CHATTER = 3200
const UNHEARD = 3300
const COLOR = '#10b981'

type Event = { kind: string; data: Record<string, unknown> }

let speaker: MockSpeaker
let speech: MockSpeechServer
let restore: { headers: { Authorization: string }; body: Record<string, string> } | undefined

test.beforeAll(async () => {
  speaker = await startMockSpeaker()
  speech = await startMockSpeechServer()
  speech.script.set(WAKE, 'Hey, Nova. What time is it?')
  speech.script.set(FOLLOW_UP, 'And tomorrow?')
  speech.script.set(CHATTER, 'Just chatting over here.')
})

test.afterAll(async ({ request }) => {
  if (restore)
    await request.put('/api/voice/speech-server', { headers: restore.headers, data: restore.body })
  await speaker.close()
  await speech.close()
})

async function setup(request: APIRequestContext) {
  const login = await request.post('/api/auth/login', {
    data: { username: 'e2e-user', password: 'e2e-password-1234' },
  })
  expect(login.ok()).toBeTruthy()
  const { token } = await login.json()
  const headers = { Authorization: `Bearer ${token}` }
  const folder = await request.post('/api/folders', {
    headers,
    data: { name: 'speaker flow', path: mkdtempSync(path.join(tmpdir(), 'peckboard-flow-')) },
  })
  expect(folder.ok()).toBeTruthy()
  const voice = await request.post('/api/voice/session', { headers, data: { model: 'mock:echo' } })
  expect(voice.ok()).toBeTruthy()
  const { session_id: sessionId, assistant_id: assistantId } = await voice.json()

  const saved = await (await request.get('/api/voice/speech-server', { headers })).json()
  restore = { headers, body: { base_url: saved.base_url ?? '', model: saved.model ?? '' } }
  expect(
    (
      await request.put('/api/voice/speech-server', {
        headers,
        data: { base_url: speech.url, api_key: '', model: 'tts-1' },
      })
    ).ok(),
  ).toBeTruthy()
  const assistant = await request.patch(`/api/assistants/${assistantId}`, {
    headers,
    data: { wake_phrase: 'Hey Nova', voice: 'studio:v-ana', color: COLOR },
  })
  expect(assistant.ok(), await assistant.text()).toBeTruthy()
  return { token, headers, sessionId, assistantId }
}

async function events(request: APIRequestContext, headers: object, sessionId: string) {
  const res = await request.get(`/api/sessions/${sessionId}/events?limit=500`, { headers })
  expect(res.ok()).toBeTruthy()
  return (await res.json()) as Event[]
}

function speakerTurns(evs: Event[]) {
  return evs.filter((e) => e.kind === 'user' && e.data.source === 'voice-speaker')
}

async function openSettings(page: Page, token: string) {
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
    localStorage.setItem(
      'peckboard_voice_prefs',
      JSON.stringify({ autoListen: false, thinkingCue: false, thinkingFiller: false }),
    )
  }, token)
  await page.route('**/api/voice/tts/status', (route) =>
    route.fulfill({ json: { state: 'ready', progress: 1 } }),
  )
  await page.goto('/settings/assistant')
  await page.getByTestId('speakers-section').scrollIntoViewIfNeeded()
}

test('a speaker with a microphone: wake phrase, reply on the speaker, follow-up, problems shown', async ({
  page,
  request,
}, testInfo) => {
  test.setTimeout(180_000)
  const auth = await setup(request)
  // A short follow-up window, so the test can wait it out.
  const listening = await request.put('/api/settings/speaker-listening', {
    headers: auth.headers,
    data: { end_silence_ms: 1800, follow_up_secs: 6, end_on_wrap_up: true },
  })
  expect(listening.ok()).toBeTruthy()
  await openSettings(page, auth.token)
  const section = page.getByTestId('speakers-section')
  const dialog = page.getByTestId('speaker-dialog')

  // Add the speaker with its microphone on, as a user would.
  await section.getByTestId('speaker-add').click()
  await dialog.getByLabel('Name', { exact: true }).fill('Kitchen mock')
  await dialog.getByLabel('Host:port').fill(speaker.hostPort)
  await dialog.getByLabel('Format').selectOption('tcp_pcm')
  await dialog.getByLabel('Sample rate').selectOption('24000')
  await dialog.getByRole('switch', { name: 'Microphone' }).check()
  await dialog.getByTestId('speaker-hub-url').fill(speaker.hubUrl)
  await dialog.getByRole('button', { name: 'Save speaker' }).click()
  await expect(dialog).toBeHidden()
  const list = await (await request.get('/api/audio-outputs', { headers: auth.headers })).json()
  const row = (list.audio_outputs as { id: string; name: string }[]).find(
    (s) => s.name === 'Kitchen mock',
  )!

  try {
    // Peckboard connects to the hub and turns the microphones on.
    await expect.poll(() => speaker.micOn(), { timeout: 20_000 }).toBe(true)
    const mic = speaker.commands.find((c) => c.type === 'mic')!
    expect(mic).toMatchObject({ enable: true, channels: 1, duck: true })
    await expect(page.getByTestId(`speaker-mic-on-${row.id}`)).toHaveText('Listening', {
      timeout: 25_000,
    })
    await section.screenshot({ path: testInfo.outputPath('flow-listening.png') })

    // "Hey, Nova. What time is it?" → a turn for that assistant, heard here.
    speaker.say(WAKE)
    await expect
      .poll(async () => speakerTurns(await events(request, auth.headers, auth.sessionId)).length, {
        timeout: 20_000,
      })
      .toBe(1)
    const turn = speakerTurns(await events(request, auth.headers, auth.sessionId))[0]
    expect(turn.data.text).toBe('What time is it?')
    expect(turn.data.audio_output_id).toBe(row.id)
    // The ring shows the assistant's colour, then thinking.
    const leds = speaker.leds()
    expect(leds[0]).toMatchObject({ mode: 'wake', color: COLOR })
    expect(leds.some((l) => l.mode === 'thinking')).toBe(true)

    // The echo reply is spoken in the assistant's voice, on this speaker.
    await expect.poll(() => speaker.replies.length, { timeout: 20_000 }).toBe(1)
    expect(speaker.replies[0].length).toBeGreaterThan(1000)
    expect(speech.spoken.join(' ')).toContain('What time is it?')
    const reply = (await events(request, auth.headers, auth.sessionId)).find(
      (e) => e.kind === 'agent-text' && String(e.data.text).includes('What time is it?'),
    )!
    expect(reply.data.audio_output_id).toBe(row.id)

    // Follow-up within the window: no wake phrase needed.
    speaker.say(FOLLOW_UP)
    await expect
      .poll(async () => speakerTurns(await events(request, auth.headers, auth.sessionId)).length, {
        timeout: 20_000,
      })
      .toBe(2)
    expect(speakerTurns(await events(request, auth.headers, auth.sessionId))[1].data.text).toBe(
      'And tomorrow?',
    )
    await expect.poll(() => speaker.replies.length, { timeout: 20_000 }).toBe(2)

    // Once the window has passed, talk without a wake phrase is ignored.
    await page.waitForTimeout(10_000)
    const heardBefore = speech.transcribed.length
    speaker.say(CHATTER)
    await expect.poll(() => speech.transcribed.length, { timeout: 15_000 }).toBe(heardBefore + 1)
    await page.waitForTimeout(1_500)
    expect(speakerTurns(await events(request, auth.headers, auth.sessionId))).toHaveLength(2)

    // A speech server without a speech-to-text model shows on the row.
    speech.sttError =
      'No speech-to-text model is installed. Download Whisper Tiny from the Model Catalogue.'
    speaker.say(UNHEARD)
    await expect(page.getByTestId(`speaker-mic-problem-${row.id}`)).toContainText(
      'No speech-to-text model',
      { timeout: 25_000 },
    )
    await expect(page.getByTestId(`speaker-mic-on-${row.id}`)).toHaveText('Mic problem')
    await section.screenshot({ path: testInfo.outputPath('flow-problem.png') })
    // Fixed on the speech server: the next phrase clears it.
    speech.sttError = null
    speaker.say(CHATTER)
    await expect(page.getByTestId(`speaker-mic-problem-${row.id}`)).toHaveCount(0, {
      timeout: 25_000,
    })
    await expect(page.getByTestId(`speaker-mic-on-${row.id}`)).toHaveText('Listening')

    // Turning the microphone off turns the speaker's mics off.
    await page.getByTestId(`speaker-row-${row.id}`).locator('.speaker-name').click()
    await dialog.getByRole('switch', { name: 'Microphone' }).uncheck()
    await dialog.getByRole('button', { name: 'Save speaker' }).click()
    await expect(dialog).toBeHidden()
    await expect.poll(() => speaker.micOn(), { timeout: 20_000 }).toBe(false)
    await expect(page.getByTestId(`speaker-mic-on-${row.id}`)).toHaveCount(0)
  } finally {
    await request.delete(`/api/audio-outputs/${row.id}`, { headers: auth.headers })
    await request.patch(`/api/assistants/${auth.assistantId}`, {
      headers: auth.headers,
      data: { wake_phrase: '', voice: null },
    })
    await request.post(`/api/sessions/${auth.sessionId}/clear`, { headers: auth.headers })
  }
})

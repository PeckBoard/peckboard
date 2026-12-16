import { test, expect, type APIRequestContext, type Page } from '../harness'
import { openVoicePanel } from './voice-harness'
import { createServer, type Server } from 'node:http'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

// Speakers are standalone devices: a reply plays on a speaker only when the
// turn was spoken at that speaker (its microphone heard an assistant's wake
// phrase). Typed chat and browser voice replies stay in the browser, even
// with speakers configured. The speaker-turn delivery, fallback and receipt
// paths are covered by the backend tests.

let receiver: Server
let url = ''
const pushes: Buffer[] = []
const createdOutputIds: string[] = []
// The default assistant's voice session is shared with later specs: clear
// what these tests said in it so their transcript starts empty.
const usedSessionIds = new Set<string>()
let restoreSettings:
  | {
      headers: { Authorization: string }
      assistantId: string
      voice: string | null
      speechServer: { base_url: string; model: string }
    }
  | undefined

test.beforeAll(async () => {
  receiver = createServer((req, res) => {
    const chunks: Buffer[] = []
    req.on('data', (chunk: Buffer) => chunks.push(chunk))
    req.on('end', () => {
      if (req.url === '/v1/audio/speech') {
        res.writeHead(200, { 'Content-Type': 'audio/pcm' }).end(Buffer.alloc(480, 1))
      } else if (req.url === '/play') {
        pushes.push(Buffer.concat(chunks))
        res.writeHead(200).end()
      } else {
        res
          .writeHead(200, { 'Content-Type': 'application/json' })
          .end(JSON.stringify({ ok: true, volume: 50, voices: [] }))
      }
    })
  })
  await new Promise<void>((resolve) => receiver.listen(0, '127.0.0.1', resolve))
  url = `http://127.0.0.1:${(receiver.address() as { port: number }).port}`
})
test.afterAll(async ({ request }) => {
  if (restoreSettings) {
    const { headers, assistantId, voice, speechServer } = restoreSettings
    expect(
      (await request.patch(`/api/assistants/${assistantId}`, { headers, data: { voice } })).ok(),
    ).toBeTruthy()
    expect(
      (await request.put('/api/voice/speech-server', { headers, data: speechServer })).ok(),
    ).toBeTruthy()
    for (const id of createdOutputIds)
      expect((await request.delete(`/api/audio-outputs/${id}`, { headers })).ok()).toBeTruthy()
    for (const id of usedSessionIds)
      expect(
        (await request.post(`/api/sessions/${id}/clear`, { headers })).ok(),
      ).toBeTruthy()
  }
  receiver.closeAllConnections()
  await new Promise<void>((resolve) => receiver.close(() => resolve()))
})

async function setup(request: APIRequestContext) {
  const login = await request.post('/api/auth/login', {
    data: { username: 'e2e-user', password: 'e2e-password-1234' },
  })
  expect(login.ok()).toBeTruthy()
  const { token } = await login.json()
  const headers = { Authorization: `Bearer ${token}` }
  expect(
    (
      await request.post('/api/folders', {
        headers,
        data: {
          name: 'speaker lifecycle',
          path: mkdtempSync(path.join(tmpdir(), 'speaker-lifecycle-')),
        },
      })
    ).ok(),
  ).toBeTruthy()
  const voice = await request.post('/api/voice/session', { headers, data: { model: 'mock:echo' } })
  expect(voice.ok()).toBeTruthy()
  const { session_id, assistant_id } = await voice.json()
  usedSessionIds.add(session_id)
  if (!restoreSettings) {
    const roster = await request.get('/api/assistants', { headers })
    const speechServer = await request.get('/api/voice/speech-server', { headers })
    expect(roster.ok()).toBeTruthy()
    expect(speechServer.ok()).toBeTruthy()
    const assistant = (await roster.json()).assistants.find(
      (candidate: { id: string }) => candidate.id === assistant_id,
    )
    const savedServer = await speechServer.json()
    restoreSettings = {
      headers,
      assistantId: assistant_id,
      voice: assistant.voice,
      speechServer: { base_url: savedServer.base_url ?? '', model: savedServer.model ?? '' },
    }
  }
  expect(
    (
      await request.put('/api/voice/speech-server', {
        headers,
        data: { base_url: url, api_key: '', model: 'tts-1' },
      })
    ).ok(),
  ).toBeTruthy()
  const output = await request.post('/api/audio-outputs', {
    headers,
    data: { name: `Lifecycle speaker ${Date.now()}`, kind: 'http_wav', address: `${url}/play` },
  })
  expect(output.ok()).toBeTruthy()
  const { id } = await output.json()
  createdOutputIds.push(id)
  return { token, headers, session_id, assistant_id, output_id: id }
}
type Auth = Awaited<ReturnType<typeof setup>>

type SpeakerWindow = { __spoken: string[] }
async function prime(page: Page, token: string) {
  await page.addInitScript((token) => {
    localStorage.setItem('peckboard_token', token)
    localStorage.setItem(
      'peckboard_voice_prefs',
      JSON.stringify({
        voiceURI: 'test-browser',
        autoListen: false,
        thinkingCue: false,
        thinkingFiller: false,
      }),
    )
    const w = window as unknown as SpeakerWindow
    w.__spoken = []
    class Utterance {
      text: string
      onend: (() => void) | null = null
      onstart: (() => void) | null = null
      constructor(text: string) {
        this.text = text
      }
    }
    Object.defineProperty(window, 'SpeechSynthesisUtterance', { value: Utterance })
    Object.defineProperty(window, 'speechSynthesis', {
      value: {
        getVoices: () => [
          {
            voiceURI: 'test-browser',
            name: 'Test',
            lang: 'en-US',
            default: true,
            localService: true,
          },
        ],
        speak: (u: Utterance) => {
          if (u.text.trim()) w.__spoken.push(u.text)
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
  }, token)
  await page.goto('/')
  await openVoicePanel(page)
}

async function spoken(page: Page) {
  return page.evaluate(() => (window as unknown as SpeakerWindow).__spoken)
}
async function send(request: APIRequestContext, auth: Auth, text: string) {
  const response = await request.post(`/api/sessions/${auth.session_id}/message`, {
    headers: auth.headers,
    data: { text, source: 'voice-typed' },
  })
  expect(response.ok()).toBeTruthy()
}
async function events(request: APIRequestContext, auth: Auth) {
  const response = await request.get(`/api/sessions/${auth.session_id}/events?limit=200`, {
    headers: auth.headers,
  })
  expect(response.ok()).toBeTruthy()
  return (await response.json()) as { kind: string; data: Record<string, unknown> }[]
}

test('typed turn with zero browsers pushes nothing to a configured speaker', async ({
  request,
}) => {
  const auth = await setup(request)
  const before = pushes.length
  await send(request, auth, 'Zero browser reply.')
  await expect
    .poll(
      async () =>
        (await events(request, auth)).some(
          (e) => e.kind === 'agent-text' && String(e.data.text ?? '').includes('Zero browser'),
        ),
      { timeout: 20_000 },
    )
    .toBe(true)
  const replies = (await events(request, auth)).filter(
    (e) => e.kind === 'agent-text' && String(e.data.text ?? '').includes('Zero browser'),
  )
  // The server stamps no speaker on a turn that did not come from one.
  for (const reply of replies) expect(reply.data.audio_output_id ?? null).toBeNull()
  expect(
    (await events(request, auth)).some(
      (e) => e.kind === 'audio-output-result' && JSON.stringify(e.data).includes('Zero browser'),
    ),
  ).toBe(false)
  expect(pushes.length).toBe(before)
})

test('two browsers: a typed reply is spoken in the browser, not on the speaker', async ({
  browser,
  request,
}) => {
  const auth = await setup(request)
  expect(
    (
      await request.patch(`/api/assistants/${auth.assistant_id}`, {
        headers: auth.headers,
        data: { voice: null },
      })
    ).ok(),
  ).toBeTruthy()
  const a = await browser.newPage()
  const b = await browser.newPage()
  let fallbackPosts = 0
  for (const page of [a, b])
    page.on('request', (req) => {
      if (req.url().includes('/api/voice/audio-outputs/')) fallbackPosts++
    })
  try {
    await prime(a, auth.token)
    await prime(b, auth.token)
    const before = pushes.length
    await send(request, auth, 'Browser only reply.')
    await expect
      .poll(async () => [...(await spoken(a)), ...(await spoken(b))].join(' '), {
        timeout: 20_000,
      })
      .toContain('Browser only reply.')
    expect(pushes.length).toBe(before)
    expect(fallbackPosts).toBe(0)
    // A reload never replays what was already spoken.
    await a.reload()
    await expect(a.getByTestId('assistant-page')).toBeVisible()
    expect(await spoken(a)).toEqual([])
  } finally {
    await a.close()
    await b.close()
  }
})

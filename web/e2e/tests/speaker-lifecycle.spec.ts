import { test, expect, type APIRequestContext, type Page } from '../harness'
import { openVoicePanel } from './voice-harness'
import { createServer, type Server } from 'node:http'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

let receiver: Server
let url = ''
const pushes: Buffer[] = []
const synthesized: string[] = []
let failAfter = Infinity
let failSynthesis = false
let loseAckAt = Infinity
const createdOutputIds: string[] = []
let restoreSettings:
  | {
      headers: { Authorization: string }
      assistantId: string
      voice: string | null
      audioOutputId: string | null
      speechServer: { base_url: string; model: string }
    }
  | undefined
let holdSynthesis = false
let releaseSynthesis: (() => void) | null = null
test.beforeEach(() => {
  failAfter = Infinity
  loseAckAt = Infinity
  failSynthesis = false
  holdSynthesis = false
  releaseSynthesis = null
})
test.beforeAll(async () => {
  receiver = createServer((req, res) => {
    const chunks: Buffer[] = []
    req.on('data', (chunk: Buffer) => chunks.push(chunk))
    req.on('end', () => {
      if (req.url === '/v1/audio/speech') {
        synthesized.push(JSON.parse(Buffer.concat(chunks).toString()).input)
        const finish = () => {
          if (failSynthesis) {
            res
              .writeHead(503, { 'Content-Type': 'application/json' })
              .end(JSON.stringify({ error: 'Kokoro unavailable' }))
          } else res.writeHead(200, { 'Content-Type': 'audio/pcm' }).end(Buffer.alloc(480, 1))
        }
        if (holdSynthesis) releaseSynthesis = finish
        else finish()
      } else if (req.url === '/play') {
        if (pushes.length === loseAckAt) {
          pushes.push(Buffer.concat(chunks))
          req.socket.destroy()
          return
        }
        if (pushes.length >= failAfter) {
          // Non-503 errors cannot prove the receiver left this clip unplayed.
          res.writeHead(500).end()
          return
        }
        pushes.push(Buffer.concat(chunks))
        res.writeHead(200).end()
      } else {
        res
          .writeHead(200, { 'Content-Type': 'application/json' })
          .end(JSON.stringify({ voices: [] }))
      }
    })
  })
  await new Promise<void>((resolve) => receiver.listen(0, '127.0.0.1', resolve))
  url = `http://127.0.0.1:${(receiver.address() as { port: number }).port}`
})
test.afterAll(async ({ request }) => {
  if (restoreSettings) {
    const { headers, assistantId, voice, audioOutputId, speechServer } = restoreSettings
    expect(
      (
        await request.patch(`/api/assistants/${assistantId}`, {
          headers,
          data: { voice, audio_output_id: audioOutputId },
        })
      ).ok(),
    ).toBeTruthy()
    expect(
      (await request.put('/api/voice/speech-server', { headers, data: speechServer })).ok(),
    ).toBeTruthy()
    for (const id of createdOutputIds)
      expect((await request.delete(`/api/audio-outputs/${id}`, { headers })).ok()).toBeTruthy()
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
      audioOutputId: assistant.audio_output_id,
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
  expect(
    (
      await request.patch(`/api/assistants/${assistant_id}`, {
        headers,
        data: { audio_output_id: id, voice: 'studio:test' },
      })
    ).ok(),
  ).toBeTruthy()
  return { token, headers, session_id, assistant_id, output_id: id }
}

test('server pushes reply with zero browser clients', async ({ request }) => {
  const auth = await setup(request)
  const before = pushes.length
  const sent = await request.post(`/api/sessions/${auth.session_id}/message`, {
    headers: auth.headers,
    data: { text: 'Zero browser reply.', source: 'voice-typed' },
  })
  expect(sent.ok()).toBeTruthy()
  await expect.poll(() => pushes.length, { timeout: 20_000 }).toBeGreaterThan(before)
  expect(pushes[before].subarray(0, 4).toString()).toBe('RIFF')
})

type SpeakerWindow = {
  __spoken: string[]
  __normalSpeakerPosts: number
  __queuedGo: number
  __fastPlayback?: boolean
}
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
    let speechCount = 0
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
          speechCount += 1
          if (w.__fastPlayback) {
            if (speechCount % 100 === 0) queueMicrotask(() => u.onend?.())
            else u.onend?.()
          } else setTimeout(() => u.onend?.(), 5)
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
type Auth = Awaited<ReturnType<typeof setup>>
async function send(request: APIRequestContext, auth: Auth, text: string) {
  const response = await request.post(`/api/sessions/${auth.session_id}/message`, {
    headers: auth.headers,
    data: { text, source: 'voice-typed' },
  })
  expect(response.ok()).toBeTruthy()
}
async function outcome(request: APIRequestContext, auth: Auth, text: string) {
  const response = await request.get(`/api/sessions/${auth.session_id}/events?limit=200`, {
    headers: auth.headers,
  })
  const events = await response.json()
  return events.findLast(
    (e: { kind: string; data: { reply_id: string } }) =>
      e.kind === 'audio-output-result' &&
      events.some(
        (source: { id: string; data: { text?: string } }) =>
          source.id === e.data.reply_id && source.data.text?.includes(text),
      ),
  )
}

test('two browsers consume one server push; reload and legacy retry cannot replay', async ({
  browser,
  request,
}) => {
  const auth = await setup(request)
  const a = await browser.newPage()
  const b = await browser.newPage()
  let normalPosts = 0
  for (const page of [a, b])
    page.on('request', (req) => {
      if (req.url().includes('/api/voice/audio-outputs/play')) normalPosts++
    })
  try {
    await prime(a, auth.token)
    await prime(b, auth.token)
    const before = pushes.length
    await send(request, auth, 'Two browsers one reply.')
    await expect
      .poll(async () => (await outcome(request, auth, 'Two browsers one reply'))?.data.played)
      .toBe(true)
    const result = await outcome(request, auth, 'Two browsers one reply')
    expect(pushes.length - before).toBe(result.data.clips.length)
    expect(await spoken(a)).toEqual([])
    expect(await spoken(b)).toEqual([])
    expect(normalPosts).toBe(0)
    const old = await request.post('/api/voice/audio-outputs/play', {
      headers: auth.headers,
      data: { assistant_id: auth.assistant_id, clips: ['Replay'] },
    })
    expect(old.status()).toBe(410)
    await a.reload()
    await expect(a.getByTestId('assistant-page')).toBeVisible()
    expect(pushes.length - before).toBe(result.data.clips.length)
    expect(await spoken(a)).toEqual([])
  } finally {
    await a.close()
    await b.close()
  }
})

for (const failure of ['partial delivery', 'synthesis failure', 'lost ACK'] as const) {
  test(`two browsers: one fallback owner for ${failure}`, async ({
    browser,
    request,
  }, testInfo) => {
    const auth = await setup(request)
    const a = await browser.newPage()
    const b = await browser.newPage()
    try {
      await prime(a, auth.token)
      await prime(b, auth.token)
      failAfter = failure === 'partial delivery' ? pushes.length + 1 : Infinity
      loseAckAt = failure === 'lost ACK' ? pushes.length + 1 : Infinity
      failSynthesis = failure === 'synthesis failure'
      const marker = `Fallback ${failure}`
      await send(request, auth, `First sentence. ${marker}. Untouched fallback sentence.`)
      await expect
        .poll(async () => (await outcome(request, auth, marker))?.data.played, { timeout: 20_000 })
        .toBe(false)
      const result = await outcome(request, auth, marker)
      expect(result.data.ambiguous_clips).toBe(failure === 'synthesis failure' ? 0 : 1)
      const remaining = result.data.clips.slice(
        result.data.played_clips + result.data.ambiguous_clips,
      )
      expect(remaining).toEqual(
        failure === 'synthesis failure' ? result.data.clips : ['Untouched fallback sentence.'],
      )
      await expect.poll(async () => [...(await spoken(a)), ...(await spoken(b))]).toEqual(remaining)
      const aSpoken = await spoken(a)
      const bSpoken = await spoken(b)
      expect(aSpoken.length === 0 || bSpoken.length === 0).toBe(true)
      const [owner, loser] = aSpoken.length > 0 ? [a, b] : [b, a]
      const notice =
        failure === 'synthesis failure'
          ? /Speech synthesis unavailable.*used browser voice/
          : 'Speaker offline — used browser voice'
      await expect(owner.getByTestId('voice-notice')).toContainText(notice)
      await expect(loser.getByTestId('voice-notice')).toHaveCount(0)
      await owner.screenshot({ path: testInfo.outputPath('fallback.png') })
      const retry = await request.post('/api/voice/audio-outputs/fallback', {
        headers: auth.headers,
        data: { assistant_id: auth.assistant_id, reply_id: result.data.reply_id },
      })
      expect((await retry.json()).granted).toBe(false)
      await a.reload()
      await expect(a.getByTestId('assistant-page')).toBeVisible()
      expect(await spoken(a)).toEqual([])
    } finally {
      await a.close()
      await b.close()
    }
  })
}

test('client joining during server synthesis can own fallback', async ({ browser, request }) => {
  const auth = await setup(request)
  holdSynthesis = true
  await send(request, auth, 'Join while synthesis runs.')
  await expect.poll(() => releaseSynthesis !== null).toBe(true)
  const page = await browser.newPage()
  try {
    await prime(page, auth.token)
    failSynthesis = true
    releaseSynthesis?.()
    releaseSynthesis = null
    await expect
      .poll(async () => (await outcome(request, auth, 'Join while synthesis runs'))?.data.played)
      .toBe(false)
    const result = await outcome(request, auth, 'Join while synthesis runs')
    await expect.poll(() => spoken(page)).toEqual(result.data.clips)
  } finally {
    releaseSynthesis?.()
    await page.close()
  }
})

for (const mode of ['speaker', 'synthesis failure', 'oversized'] as const) {
  test(`bounded receipts preserve whole long reply: ${mode}`, async ({ browser, request }) => {
    test.setTimeout(90_000)
    const auth = await setup(request)
    const a = await browser.newPage()
    const b = await browser.newPage()
    const liveReceipts: { kind: string; data: { reply_id: string }; bytes: number }[] = []
    a.on('websocket', (socket) =>
      socket.on('framereceived', ({ payload }) => {
        const frame = JSON.parse(payload.toString())
        if (frame.type === 'event' && frame.data?.kind?.startsWith('audio-output-'))
          liveReceipts.push({ ...frame.data, bytes: Buffer.byteLength(JSON.stringify(frame.data)) })
      }),
    )
    try {
      await prime(a, auth.token)
      await prime(b, auth.token)
      const marker = `Long receipt ${mode}`
      const text =
        mode === 'oversized'
          ? `${marker}. ${'é'.repeat(540_000)}. Final sentence.`
          : Array.from({ length: 40 }, (_, i) => `${marker} sentence ${i}.`).join(' ')
      const pushBefore = pushes.length
      const synthBefore = synthesized.length
      failSynthesis = mode === 'synthesis failure'
      await send(request, auth, text)
      await expect
        .poll(async () => (await outcome(request, auth, marker))?.data.played, { timeout: 30_000 })
        .toBe(mode === 'speaker')
      const result = await outcome(request, auth, marker)
      expect(result.data.clip_count).toBeGreaterThan(32)
      expect(result.data.clips).toBeUndefined()
      expect(Buffer.byteLength(JSON.stringify(result))).toBeLessThan(4096)
      await expect
        .poll(() => liveReceipts.filter((e) => e.data.reply_id === result.data.reply_id).length)
        .toBe(2)
      expect(liveReceipts.every((e) => e.bytes < 4096)).toBe(true)

      if (mode === 'speaker') {
        expect(synthesized.slice(synthBefore).join(' ')).toBe(text)
        expect(pushes.length - pushBefore).toBe(40)
        expect(await spoken(a)).toEqual([])
        expect(await spoken(b)).toEqual([])
      } else {
        expect(pushes.length).toBe(pushBefore)
        if (mode === 'oversized') expect(synthesized.length).toBe(synthBefore)
        const spokenText = async () => {
          const words = [...(await spoken(a)), ...(await spoken(b))]
          return words.join('').replace(/\s/g, '')
        }
        // Compare bytes as a boolean to avoid dumping a megabyte on failure.
        const expected = Buffer.from(text.replace(/\s/g, ''))
        await expect
          .poll(async () => Buffer.from(await spokenText()).equals(expected), { timeout: 30_000 })
          .toBe(true)
        expect((await spoken(a)).length === 0 || (await spoken(b)).length === 0).toBe(true)
        const retry = await request.post('/api/voice/audio-outputs/fallback', {
          headers: auth.headers,
          data: { assistant_id: auth.assistant_id, reply_id: result.data.reply_id },
        })
        expect((await retry.json()).granted).toBe(false)
      }
      const delivered = pushes.length
      await a.reload()
      await b.reload()
      await expect(a.getByTestId('assistant-page')).toBeVisible()
      await expect(b.getByTestId('assistant-page')).toBeVisible()
      expect(await spoken(a)).toEqual([])
      expect(await spoken(b)).toEqual([])
      expect(pushes.length).toBe(delivered)
    } finally {
      await a.close()
      await b.close()
    }
  })
}

test('claimed fallback above Chromium argument limit preserves every clip', async ({
  browser,
  request,
}) => {
  test.setTimeout(240_000)
  const auth = await setup(request)
  const page = await browser.newPage()
  try {
    await page.addInitScript(() => {
      const w = window as unknown as SpeakerWindow
      w.__queuedGo = 0
      w.__fastPlayback = true
      // Avoid 200,000 dequeue trace messages dominating this focused regression.
      console.info = () => {}
      const nativePush = Array.prototype.push
      Array.prototype.push = function (...items) {
        if (this !== w.__spoken) for (const item of items) if (item === 'Go.') w.__queuedGo += 1
        return Reflect.apply(nativePush, this, items)
      }
    })
    await prime(page, auth.token)
    failSynthesis = true
    const clipCount = 200_000
    const text = Array.from({ length: clipCount }, () => 'Go.').join(' ')
    expect(Buffer.byteLength(text)).toBe(799_999)
    const fallbackResponse = page.waitForResponse(
      (response) =>
        response.url().endsWith('/api/voice/audio-outputs/fallback') &&
        response.request().method() === 'POST',
      { timeout: 120_000 },
    )
    await send(request, auth, text)
    await expect
      .poll(async () => (await outcome(request, auth, 'Go.'))?.data.played, { timeout: 30_000 })
      .toBe(false)
    const result = await outcome(request, auth, 'Go.')
    expect(result.data.clip_count).toBe(clipCount)
    expect(result.data.clips).toBeUndefined()
    const claimed = await fallbackResponse
    expect(claimed.ok()).toBe(true)
    await expect
      .poll(() => page.evaluate(() => (window as unknown as SpeakerWindow).__queuedGo), {
        timeout: 30_000,
      })
      .toBe(clipCount)
    await expect
      .poll(() => page.evaluate(() => (window as unknown as SpeakerWindow).__spoken.length))
      .toBeGreaterThan(0)
    expect(
      await page.evaluate(() =>
        (window as unknown as SpeakerWindow).__spoken.every((clip) => clip === 'Go.'),
      ),
    )
    const retry = await request.post('/api/voice/audio-outputs/fallback', {
      headers: auth.headers,
      data: { assistant_id: auth.assistant_id, reply_id: result.data.reply_id },
    })
    expect((await retry.json()).granted).toBe(false)
  } finally {
    await page.close()
  }
})

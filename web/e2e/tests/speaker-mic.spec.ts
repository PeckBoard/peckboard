import { test, expect, type APIRequestContext, type Page } from '../harness'
import { createServer, type Server } from 'node:net'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { openVoicePanel } from './voice-harness'

// Talking to assistants through network speakers: a TCP PCM speaker's
// microphone (off by default, with an optional hub address and write-only
// token), and each assistant's wake phrase.

type Auth = { token: string; headers: { Authorization: string }; assistantId: string }
type SpeakerJson = {
  id: string
  name: string
  kind: string
  mic_enabled: boolean
  hub_url: string | null
  has_hub_token: boolean
}

// A TCP PCM "speaker" that accepts and discards audio.
let sink: Server
let sinkPort = 0
test.beforeAll(async () => {
  sink = createServer((socket) => {
    socket.on('data', () => {})
    socket.on('error', () => {})
  })
  await new Promise<void>((resolve) => sink.listen(0, '127.0.0.1', resolve))
  sinkPort = (sink.address() as { port: number }).port
})
test.afterAll(async () => {
  await new Promise<void>((resolve) => sink.close(() => resolve()))
})

async function authenticate(request: APIRequestContext): Promise<Auth> {
  const login = await request.post('/api/auth/login', {
    data: { username: 'e2e-user', password: 'e2e-password-1234' },
  })
  expect(login.ok()).toBeTruthy()
  const { token } = await login.json()
  const headers = { Authorization: `Bearer ${token}` }
  const folder = await request.post('/api/folders', {
    headers,
    data: { name: 'speaker mic', path: mkdtempSync(path.join(tmpdir(), 'peckboard-mic-')) },
  })
  expect(folder.ok()).toBeTruthy()
  const session = await request.post('/api/voice/session', {
    headers,
    data: { model: 'mock:echo' },
  })
  expect(session.ok()).toBeTruthy()
  const { assistant_id: assistantId } = await session.json()
  return { token, headers, assistantId }
}

async function prime(page: Page, token: string, theme: string) {
  await page.addInitScript(
    ({ token, theme }) => {
      localStorage.setItem('peckboard_token', token)
      localStorage.setItem('peckboard_theme', theme)
      localStorage.setItem(
        'peckboard_voice_prefs',
        JSON.stringify({ autoListen: false, thinkingCue: false, thinkingFiller: false }),
      )
    },
    { token, theme },
  )
  await page.route('**/api/voice/tts/status', (route) =>
    route.fulfill({ json: { state: 'ready', progress: 1 } }),
  )
}

async function speakers(request: APIRequestContext, auth: Auth): Promise<SpeakerJson[]> {
  const list = await request.get('/api/audio-outputs', { headers: auth.headers })
  expect(list.ok()).toBeTruthy()
  return (await list.json()).audio_outputs
}

async function editAssistant(page: Page) {
  const transcript = page.getByTestId('assistant-transcript-toggle')
  if ((await transcript.getAttribute('aria-expanded')) === 'true') await transcript.click()
  await page.getByTestId('assistant-switcher').click()
  await page.getByTestId('assistant-edit').click()
  await expect(page.getByTestId('assistant-dialog')).toBeVisible()
}

async function noHorizontalScroll(page: Page) {
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(
    true,
  )
}

for (const width of [1280, 380])
  for (const theme of ['light', 'dark']) {
    test(`TCP PCM speaker microphone persists; HTTP WAV has none — ${width}px ${theme}`, async ({
      page,
      request,
    }, testInfo) => {
      // Waits for the mic health refresh (up to ~20 s).
      test.setTimeout(90_000)
      const auth = await authenticate(request)
      const tcpName = `Mic ${width} ${theme}`
      const wav = await request.post('/api/audio-outputs', {
        headers: auth.headers,
        data: {
          name: `Wav ${width} ${theme}`,
          kind: 'http_wav',
          address: 'http://127.0.0.1:9/play',
        },
      })
      expect(wav.ok()).toBeTruthy()
      const wavSpeaker: SpeakerJson = await wav.json()
      expect(wavSpeaker.mic_enabled).toBe(false)
      // Only TCP PCM speakers have a microphone.
      const refused = await request.patch(`/api/audio-outputs/${wavSpeaker.id}`, {
        headers: auth.headers,
        data: { mic_enabled: true },
      })
      expect(refused.status()).toBe(400)
      const created: string[] = [wavSpeaker.id]
      try {
        await page.setViewportSize({ width, height: 850 })
        await prime(page, auth.token, theme)
        await page.goto('/settings/assistant')
        await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
        const section = page.getByTestId('speakers-section')
        await section.scrollIntoViewIfNeeded()

        // HTTP WAV: no microphone switch.
        await page.getByTestId(`speaker-row-${wavSpeaker.id}`).locator('.speaker-name').click()
        const dialog = page.getByTestId('speaker-dialog')
        await expect(dialog).toBeVisible()
        await expect(dialog.getByTestId('speaker-mic-toggle')).toHaveCount(0)
        await expect(dialog.getByTestId('speaker-hub-url')).toHaveCount(0)
        await dialog.getByRole('button', { name: 'Cancel' }).click()
        await expect(dialog).toBeHidden()
        await expect(page.getByTestId(`speaker-mic-on-${wavSpeaker.id}`)).toHaveCount(0)

        // TCP PCM: the microphone is off until turned on.
        await section.getByTestId('speaker-add').click()
        await dialog.getByLabel('Name', { exact: true }).fill(tcpName)
        await dialog.getByLabel('Host:port').fill(`127.0.0.1:${sinkPort}`)
        await dialog.getByLabel('Format').selectOption('tcp_pcm')
        const mic = dialog.getByRole('switch', { name: 'Microphone' })
        await expect(mic).not.toBeChecked()
        await expect(dialog.getByTestId('speaker-hub-url')).toHaveAttribute(
          'placeholder',
          'ws://127.0.0.1:8080/',
        )
        await mic.check()
        await dialog.getByTestId('speaker-hub-url').fill('http://not-a-hub')
        await expect(dialog.getByTestId('speaker-hub-url-error')).toContainText('ws://')
        await expect(dialog.getByRole('button', { name: 'Save speaker' })).toBeDisabled()
        // Port 9 (discard) is closed locally: the listener fails fast and harmlessly.
        await dialog.getByTestId('speaker-hub-url').fill('ws://127.0.0.1:9/')
        await dialog.getByTestId('speaker-hub-token').fill('hub-secret')
        await dialog.screenshot({ path: testInfo.outputPath(`mic-dialog-${width}-${theme}.png`) })
        await dialog.getByRole('button', { name: 'Save speaker' }).click()
        await expect(dialog).toBeHidden()

        const saved = (await speakers(request, auth)).find((s) => s.name === tcpName)!
        created.push(saved.id)
        expect(saved).toMatchObject({
          kind: 'tcp_pcm',
          mic_enabled: true,
          hub_url: 'ws://127.0.0.1:9/',
          has_hub_token: true,
        })
        expect(saved).not.toHaveProperty('hub_token')
        await expect(page.getByTestId(`speaker-mic-on-${saved.id}`)).toBeVisible()
        // Nothing answers on ws://127.0.0.1:9/: the row says why the mic is
        // not listening (the list refreshes every 10 s), not just "Mic on".
        await expect(page.getByTestId(`speaker-mic-problem-${saved.id}`)).toContainText(
          "Can't reach the speaker's hub",
          { timeout: 25_000 },
        )
        await expect(page.getByTestId(`speaker-mic-on-${saved.id}`)).toHaveText('Mic problem')
        await section.screenshot({ path: testInfo.outputPath(`mic-row-${width}-${theme}.png`) })
        await noHorizontalScroll(page)

        // Persists across reload; the token is never shown, only that one is set.
        await page.reload()
        await expect(page.getByTestId(`speaker-mic-on-${saved.id}`)).toBeVisible()
        await page.getByTestId(`speaker-row-${saved.id}`).locator('.speaker-name').click()
        await expect(dialog.getByRole('switch', { name: 'Microphone' })).toBeChecked()
        await expect(dialog.getByTestId('speaker-hub-url')).toHaveValue('ws://127.0.0.1:9/')
        await expect(dialog.getByTestId('speaker-hub-token')).toHaveValue('')
        await expect(dialog.getByTestId('speaker-hub-token-set')).toContainText('Token set')
        await dialog.getByTestId('speaker-hub-token-clear').click()
        await dialog.getByRole('switch', { name: 'Microphone' }).uncheck()
        await dialog.getByRole('button', { name: 'Save speaker' }).click()
        await expect(dialog).toBeHidden()
        const cleared = (await speakers(request, auth)).find((s) => s.id === saved.id)!
        expect(cleared).toMatchObject({ mic_enabled: false, has_hub_token: false })
        await expect(page.getByTestId(`speaker-mic-on-${saved.id}`)).toHaveCount(0)
      } finally {
        for (const id of created)
          await request
            .delete(`/api/audio-outputs/${id}`, { headers: auth.headers })
            .catch(() => {})
      }
    })

    test(`assistant wake phrase: hints, duplicate error and persistence — ${width}px ${theme}`, async ({
      page,
      request,
    }, testInfo) => {
      const auth = await authenticate(request)
      const roster = await request.get('/api/assistants', { headers: auth.headers })
      const existing: { id: string; name: string; wake_phrase?: string | null }[] = (
        await roster.json()
      ).assistants
      for (const a of existing.filter((a) => a.name === 'Juniper'))
        await request.delete(`/api/assistants/${a.id}`, { headers: auth.headers })
      const own = existing.find((a) => a.id === auth.assistantId)!
      const savedPhrase = own.wake_phrase ?? null
      const other = await request.post('/api/assistants', {
        headers: auth.headers,
        data: { name: 'Juniper', wake_phrase: 'Hey Juniper' },
      })
      expect(other.status(), await other.text()).toBe(201)
      const juniperId = ((await other.json()) as { id: string }).id
      try {
        await page.setViewportSize({ width, height: 850 })
        await prime(page, auth.token, theme)
        await page.goto('/')
        await openVoicePanel(page)
        await editAssistant(page)
        const dialog = page.getByTestId('assistant-dialog')
        const field = dialog.getByLabel('Wake phrase')
        await expect(field).toHaveAttribute('placeholder', /^Hey \S/)
        await expect(dialog.getByTestId('assistant-wake-led')).toBeVisible()
        await expect(dialog.getByTestId('assistant-audio-output')).toHaveCount(0)

        await field.fill('Desk')
        await expect(dialog.getByTestId('assistant-wake-phrase-warning')).toContainText(
          'may trigger by accident',
        )
        await field.fill('Hey Junipers')
        await expect(dialog.getByTestId('assistant-wake-phrase-warning')).toContainText('Juniper')
        await field.screenshot({ path: testInfo.outputPath(`wake-field-${width}-${theme}.png`) })
        await field.fill('hey, JUNIPER!')
        await expect(dialog.getByTestId('assistant-wake-phrase-error')).toContainText('Juniper')
        // A clashing phrase blocks saving: Save stays disabled and the dialog open.
        await expect(dialog.getByRole('button', { name: 'Save', exact: true })).toBeDisabled()
        await expect(dialog).toBeVisible()
        await dialog.screenshot({ path: testInfo.outputPath(`wake-dialog-${width}-${theme}.png`) })
        await noHorizontalScroll(page)

        await field.fill('Good morning lighthouse')
        await expect(dialog.getByTestId('assistant-wake-phrase-warning')).toHaveCount(0)
        await expect(dialog.getByTestId('assistant-wake-phrase-error')).toHaveCount(0)
        await dialog.getByRole('button', { name: 'Save', exact: true }).click()
        await expect(dialog).toBeHidden()
        const after = await request.get('/api/assistants', { headers: auth.headers })
        const mine = ((await after.json()).assistants as typeof existing).find(
          (a) => a.id === auth.assistantId,
        )!
        expect(mine.wake_phrase).toBe('Good morning lighthouse')

        // Another assistant takes a phrase while the dialog is open. Either
        // the dialog already knows (live roster update: Save disabled) or the
        // server refuses it on Save; both show why under the field.
        await editAssistant(page)
        expect(
          (
            await request.patch(`/api/assistants/${juniperId}`, {
              headers: auth.headers,
              data: { wake_phrase: 'Evening lantern call' },
            })
          ).ok(),
        ).toBeTruthy()
        await field.fill('Evening lantern call')
        const save = dialog.getByRole('button', { name: 'Save', exact: true })
        if (await save.isEnabled()) await save.click({ timeout: 2_000 }).catch(() => {})
        await expect(dialog.getByTestId('assistant-wake-phrase-error')).toContainText('Juniper')
        await expect(dialog).toBeVisible()
        await dialog.getByRole('button', { name: 'Cancel', exact: true }).click()

        // Persists across reload.
        await page.reload()
        await expect(page.getByTestId('assistant-page')).toBeVisible()
        await editAssistant(page)
        await expect(dialog.getByLabel('Wake phrase')).toHaveValue('Good morning lighthouse')
      } finally {
        await request.delete(`/api/assistants/${juniperId}`, { headers: auth.headers })
        await request.patch(`/api/assistants/${auth.assistantId}`, {
          headers: auth.headers,
          data: { wake_phrase: savedPhrase },
        })
      }
    })
  }

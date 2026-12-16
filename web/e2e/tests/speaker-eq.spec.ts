import { test, expect, type APIRequestContext, type Page } from '../harness'
import { startMockSpeaker, type MockSpeaker } from './mock-speaker'

// A speaker's equalizer: presets and sliders in the speaker dialog persist,
// and "Play sample" plays a music sample on the speaker with the unsaved
// settings.

type Auth = { token: string; headers: { Authorization: string } }

let speaker: MockSpeaker
test.beforeAll(async () => {
  speaker = await startMockSpeaker()
})
test.afterAll(async () => {
  await speaker.close()
})

async function authenticate(request: APIRequestContext): Promise<Auth> {
  const login = await request.post('/api/auth/login', {
    data: { username: 'e2e-user', password: 'e2e-password-1234' },
  })
  expect(login.ok()).toBeTruthy()
  const { token } = await login.json()
  return { token, headers: { Authorization: `Bearer ${token}` } }
}

async function prime(page: Page, token: string, theme: string) {
  await page.addInitScript(
    ({ token, theme }) => {
      localStorage.setItem('peckboard_token', token)
      localStorage.setItem('peckboard_theme', theme)
    },
    { token, theme },
  )
  await page.route('**/api/voice/tts/status', (route) =>
    route.fulfill({ json: { state: 'ready', progress: 1 } }),
  )
}

for (const width of [1280, 380])
  for (const theme of ['light', 'dark']) {
    test(`speaker equalizer presets, sliders and sample — ${width}px ${theme}`, async ({
      page,
      request,
    }, testInfo) => {
      const auth = await authenticate(request)
      const created = await request.post('/api/audio-outputs', {
        headers: auth.headers,
        data: {
          name: `EQ ${width} ${theme}`,
          kind: 'tcp_pcm',
          address: `tcp://${speaker.hostPort}`,
        },
      })
      expect(created.status(), await created.text()).toBe(201)
      const row = (await created.json()) as { id: string; eq_bass_db: number }
      expect(row.eq_bass_db).toBe(0)
      // Out-of-range gains are refused.
      const refused = await request.patch(`/api/audio-outputs/${row.id}`, {
        headers: auth.headers,
        data: { eq_bass_db: 13 },
      })
      expect(refused.status()).toBe(400)
      try {
        await page.setViewportSize({ width, height: 900 })
        await prime(page, auth.token, theme)
        await page.goto('/settings/assistant')
        const dialog = page.getByTestId('speaker-dialog')

        // Volume on the row: saved at once (and sent to a speaker that sets
        // its own volume) without opening the dialog.
        await page.getByTestId(`speaker-row-volume-${row.id}`).fill('0.4')
        await expect(page.getByTestId(`speaker-row-volume-value-${row.id}`)).toHaveText('40%')
        await expect(dialog).toBeHidden()
        await expect
          .poll(async () => {
            const list = await (
              await request.get('/api/audio-outputs', { headers: auth.headers })
            ).json()
            return (list.audio_outputs as { id: string; volume: number }[]).find(
              (s) => s.id === row.id,
            )?.volume
          })
          .toBe(0.4)
        await page.getByTestId(`speaker-row-${row.id}`).locator('.speaker-name').click()
        const eq = dialog.getByTestId('speaker-eq')
        await expect(eq.getByTestId('speaker-eq-preset')).toHaveValue('flat')

        await eq.getByTestId('speaker-eq-preset').selectOption('bass')
        await expect(eq.getByTestId('speaker-eq-bass_db-value')).toHaveText('+6 dB')
        await expect(eq.getByTestId('speaker-eq-treble_db-value')).toHaveText('-1 dB')
        await eq.getByTestId('speaker-eq-treble_db').fill('3')
        await expect(eq.getByTestId('speaker-eq-preset')).toHaveValue('custom')

        // The sample plays on the speaker with the unsaved settings.
        const before = speaker.replies.length
        await eq.getByTestId('speaker-eq-play').click()
        await expect(eq.getByTestId('speaker-eq-result')).toHaveText(
          'Sample sent to the speaker.',
          { timeout: 15_000 },
        )
        await expect.poll(() => speaker.replies.length, { timeout: 10_000 }).toBe(before + 1)
        expect(speaker.replies[before].length).toBeGreaterThan(100_000)
        await eq.scrollIntoViewIfNeeded()
        await dialog.screenshot({ path: testInfo.outputPath(`eq-dialog-${width}-${theme}.png`) })
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
        ).toBe(true)

        await dialog.getByRole('button', { name: 'Save speaker' }).click()
        await expect(dialog).toBeHidden()
        const list = await (
          await request.get('/api/audio-outputs', { headers: auth.headers })
        ).json()
        const saved = (
          list.audio_outputs as {
            id: string
            eq_bass_db: number
            eq_mid_db: number
            eq_treble_db: number
          }[]
        ).find((s) => s.id === row.id)!
        expect(saved).toMatchObject({ eq_bass_db: 6, eq_mid_db: 0, eq_treble_db: 3 })

        await page.reload()
        await page.getByTestId(`speaker-row-${row.id}`).locator('.speaker-name').click()
        await expect(dialog.getByTestId('speaker-eq-bass_db-value')).toHaveText('+6 dB')
        await expect(dialog.getByTestId('speaker-eq-treble_db-value')).toHaveText('+3 dB')
      } finally {
        await request.delete(`/api/audio-outputs/${row.id}`, { headers: auth.headers })
      }
    })
  }

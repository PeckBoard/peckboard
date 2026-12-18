import { test, expect, type APIRequestContext, type Page } from '../harness'

// Speaker listening settings (Settings → Assistant → Speakers → Listening):
// the pause that ends a phrase, the follow-up window and "stop listening
// when I wrap up" are saved on the server and survive a reload.

type Auth = { token: string; headers: { Authorization: string } }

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

test.describe.configure({ mode: 'serial' })

for (const width of [1280, 380])
  for (const theme of ['light', 'dark']) {
    test(`speaker listening settings — ${width}px ${theme}`, async ({
      page,
      request,
    }, testInfo) => {
      const auth = await authenticate(request)
      const reset = { end_silence_ms: 1800, follow_up_secs: 12, end_on_wrap_up: true }
      await request.put('/api/settings/speaker-listening', { headers: auth.headers, data: reset })
      try {
        // Out-of-range values are pulled into range.
        const clamped = await request.put('/api/settings/speaker-listening', {
          headers: auth.headers,
          data: { end_silence_ms: 100, follow_up_secs: 99, end_on_wrap_up: true },
        })
        expect(clamped.ok()).toBeTruthy()
        expect(await clamped.json()).toMatchObject({ end_silence_ms: 800, follow_up_secs: 30 })
        await request.put('/api/settings/speaker-listening', { headers: auth.headers, data: reset })

        await page.setViewportSize({ width, height: 900 })
        await prime(page, auth.token, theme)
        await page.goto('/settings/assistant')
        const box = page.getByTestId('speaker-listening')
        await expect(box.getByTestId('speaker-end-silence-value')).toHaveText('1.8s')
        await expect(box.getByTestId('speaker-follow-up-value')).toHaveText('12s')
        await expect(box.getByTestId('speaker-end-on-wrap-up')).toBeChecked()

        await box.getByTestId('speaker-end-silence').fill('2500')
        await box.getByTestId('speaker-follow-up').fill('0')
        await box.getByTestId('speaker-end-on-wrap-up').uncheck()
        await expect(box.getByTestId('speaker-end-silence-value')).toHaveText('2.5s')
        await expect(box.getByTestId('speaker-follow-up-value')).toHaveText('Off')
        await expect(box.getByTestId('speaker-listening-saved')).toBeVisible()
        await expect
          .poll(async () =>
            (
              await request.get('/api/settings/speaker-listening', { headers: auth.headers })
            ).json(),
          )
          .toMatchObject({ end_silence_ms: 2500, follow_up_secs: 0, end_on_wrap_up: false })

        await box.scrollIntoViewIfNeeded()
        await box.screenshot({ path: testInfo.outputPath(`listening-${width}-${theme}.png`) })
        expect(
          await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
        ).toBe(true)

        await page.reload()
        await expect(box.getByTestId('speaker-end-silence-value')).toHaveText('2.5s')
        await expect(box.getByTestId('speaker-follow-up-value')).toHaveText('Off')
        await expect(box.getByTestId('speaker-end-on-wrap-up')).not.toBeChecked()
      } finally {
        await request.put('/api/settings/speaker-listening', { headers: auth.headers, data: reset })
      }
    })
  }

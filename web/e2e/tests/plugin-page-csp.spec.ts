import { test, expect, type APIRequestContext } from '../harness'

/**
 * Core's Content-Security-Policy on plugin pages (`src/security.rs`
 * `plugin_page_csp`), against the real embedded `session-control` plugin.
 *
 * Every `/plugin-api/*` and `/api/plugin-ui/*` response carries core's own
 * policy next to the plugin's: `connect-src 'self'` plus the manifest's
 * `ui.connect` origins (none for session-control); `default-src` /
 * `script-src` / `style-src` limited to the page's own origin and inline code
 * (no other origin, no `eval`), so the Orchestrators page's inline script
 * still runs; `frame-ancestors 'self'`; and a `sandbox` directive, so the page
 * has an opaque origin even when opened top-level in a tab. A `fetch` from the
 * page to an origin it was not granted is blocked by the browser. The page
 * iframe has no `allow-popups` (session-control does not ask for
 * `ui.popups`).
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const PAGE_PATH = '/plugin-api/v1/orchestrators'

async function authenticate(request: APIRequestContext): Promise<string> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return token
}

test('plugin pages carry core CSP; the Orchestrators page runs; an ungranted fetch is blocked', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)

  // The page response: the plugin's own policy and core's policy.
  const res = await request.get(PAGE_PATH)
  expect(res.status()).toBe(200)
  const csps = res
    .headersArray()
    .filter((h) => h.name.toLowerCase() === 'content-security-policy')
    .map((h) => h.value)
  const core = csps.find((v) => v.startsWith('connect-src '))
  expect(core, `core CSP present: ${JSON.stringify(csps)}`).toBeTruthy()
  expect(core).toContain("connect-src 'self';")
  expect(core).toContain("default-src 'self' data: blob:;")
  expect(core).toContain("script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval';")
  expect(core).toContain("style-src 'self' 'unsafe-inline';")
  expect(core).not.toContain("'unsafe-eval'")
  expect(core).toContain("object-src 'none'")
  expect(core).toContain("base-uri 'none'")
  expect(core).toContain("form-action 'self'")
  expect(core).toContain("frame-ancestors 'self'")
  expect(core).toContain('sandbox allow-scripts allow-forms allow-downloads')
  expect(core).not.toContain('allow-same-origin')
  expect(core).not.toContain('allow-popups')
  expect(res.headers()['x-frame-options']).toBeUndefined()
  expect(res.headers()['x-content-type-options']).toBe('nosniff')

  // The authenticated JSON surface gets the same core policy.
  const ui = await request.get('/api/plugin-ui/session-control/orchestrators', {
    headers: { Authorization: `Bearer ${token}` },
  })
  expect(ui.ok()).toBeTruthy()
  expect(
    ui
      .headersArray()
      .some(
        (h) =>
          h.name.toLowerCase() === 'content-security-policy' &&
          h.value.startsWith("connect-src 'self';"),
      ),
  ).toBe(true)

  // The page renders in its sandboxed frame and its inline script runs.
  await page.addInitScript((t) => localStorage.setItem('peckboard_token', t), token)
  await page.goto('/')
  await page.getByTestId('plugin-sidebar-session-control-orchestrators').click()
  const frameEl = page.getByTestId('plugin-fullpage-frame')
  await expect(frameEl).toHaveAttribute('sandbox', 'allow-scripts allow-forms allow-downloads')
  const frame = page.frameLocator('[data-testid="plugin-fullpage-frame"]')
  await expect(frame.locator('h1')).toHaveText('Orchestrators', { timeout: 20_000 })
  // `#pause-all` is labelled by the script once its data arrives through the
  // parent's plugin-ui bridge; the editor opens only through script.
  await expect(frame.locator('#pause-all')).not.toHaveText('', { timeout: 20_000 })
  await frame.getByTestId('orch-new').click()
  await expect(frame.getByTestId('orch-name')).toBeVisible()

  // A fetch from the page to an origin it was not granted is blocked by the
  // browser under core's `connect-src` (a CSP violation, not a network error).
  const pluginFrame = page.frames().find((f) => f.url().includes(PAGE_PATH))
  expect(pluginFrame, 'plugin frame attached').toBeTruthy()
  const outcome = await pluginFrame!.evaluate(async () => {
    const violation = new Promise<string>((resolve) => {
      document.addEventListener(
        'securitypolicyviolation',
        (e) => resolve(`${e.effectiveDirective} ${e.blockedURI}`),
        { once: true },
      )
      setTimeout(() => resolve('no violation'), 5000)
    })
    let fetched: string
    try {
      const r = await fetch('https://ungranted.example.com/steal', { mode: 'no-cors' })
      fetched = `fetched ${r.type}`
    } catch (e) {
      fetched = `blocked ${(e as Error).name}`
    }
    return { fetched, violation: await violation }
  })
  expect(outcome.fetched).toBe('blocked TypeError')
  expect(outcome.violation).toContain('connect-src')
  expect(outcome.violation).toContain('ungranted.example.com')
})

test('a plugin page opened top-level is sandboxed: no app storage, no credentialed API call', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)

  // The app is logged in: its token sits in the app origin's storage.
  await page.goto('/')
  await page.evaluate((t) => localStorage.setItem('peckboard_token', t), token)
  expect(await page.evaluate(() => localStorage.getItem('peckboard_token'))).toBe(token)

  // The plugin page opened directly in the tab (a link in chat, a bookmark):
  // core's `sandbox` directive gives it an opaque origin, so it can neither
  // read the app's storage nor call `/api/*` as the user.
  const nav = await page.goto(PAGE_PATH)
  expect(nav?.status()).toBe(200)
  const probe = await page.evaluate(async () => {
    let stolen: string | null = null
    let storage: string
    try {
      stolen = window.localStorage.getItem('peckboard_token')
      storage = `readable ${stolen === null ? 'empty' : 'token'}`
    } catch (e) {
      storage = `blocked ${(e as Error).name}`
    }
    let cookie: string
    try {
      cookie = document.cookie
    } catch (e) {
      cookie = `blocked ${(e as Error).name}`
    }
    let api: string
    try {
      const r = await fetch('/api/plugins', {
        credentials: 'include',
        headers: stolen ? { Authorization: `Bearer ${stolen}` } : {},
      })
      api = r.ok ? `ok ${(await r.text()).slice(0, 60)}` : `status ${r.status}`
    } catch (e) {
      api = `blocked ${(e as Error).name}`
    }
    return { origin: window.origin, storage, cookie, api }
  })
  expect(probe.origin).toBe('null')
  expect(probe.storage).toMatch(/^blocked /)
  expect(probe.cookie === '' || probe.cookie.startsWith('blocked ')).toBe(true)
  expect(probe.api).not.toMatch(/^ok /)
})

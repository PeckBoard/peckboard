import { test, expect, type APIRequestContext } from '../harness'

/**
 * Core's Content-Security-Policy on plugin pages (A7, `src/security.rs`
 * `plugin_page_csp`), against the real embedded `session-control` plugin.
 *
 * Every `/plugin-api/*` and `/api/plugin-ui/*` response carries core's own
 * policy next to the plugin's: it limits only where a page may connect,
 * load media from, frame and post forms (`connect-src 'self'` plus the
 * manifest's `ui.connect` origins, none for session-control), and leaves
 * `script-src` / `style-src` to the plugin, so the Orchestrators page's
 * inline script still runs. A `fetch` from the page to an origin it was not
 * granted is blocked by the browser. The page iframe has no `allow-popups`
 * (session-control does not ask for `ui.popups`).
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

  // The page response: the plugin's own policy and core's connect policy.
  const res = await request.get(PAGE_PATH)
  expect(res.status()).toBe(200)
  const csps = res
    .headersArray()
    .filter((h) => h.name.toLowerCase() === 'content-security-policy')
    .map((h) => h.value)
  const core = csps.find((v) => v.startsWith('connect-src '))
  expect(core, `core CSP present: ${JSON.stringify(csps)}`).toBeTruthy()
  expect(core).toContain("connect-src 'self';")
  expect(core).toContain("object-src 'none'")
  expect(core).toContain("base-uri 'none'")
  expect(core).toContain("form-action 'self'")
  expect(core).not.toContain('script-src')
  expect(res.headers()['x-frame-options']).toBeUndefined()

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

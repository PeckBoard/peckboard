import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Plugin pages hold their own ticket-authed WebSocket — no polling at all.
 *
 * The page asks its parent for a one-time, plugin-scoped ticket (postMessage;
 * the JWT never enters the sandboxed iframe), redeems it on /ws/plugin-ui,
 * and core streams that plugin's data-change notifications (identifiers
 * only). The page has NO fallback poll, so an orchestrator created BEHIND
 * the page's back (direct API call, not through its UI) can only appear via
 * that socket — which is exactly what the first test asserts. The second
 * test locks the refusals: no ticket minting without auth, no socket for a
 * bogus ticket.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

async function authenticate(request: APIRequestContext) {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return { Authorization: `Bearer ${token}` }
}

async function loginUi(page: Page, baseURL: string) {
  await page.goto(baseURL)
  const username = page.getByLabel('Username')
  await Promise.race([
    username.waitFor({ state: 'visible', timeout: 10_000 }).catch(() => {}),
    page
      .locator('.rail')
      .waitFor({ state: 'visible', timeout: 10_000 })
      .catch(() => {}),
  ])
  if (await username.isVisible().catch(() => false)) {
    await username.fill(E2E_USER)
    await page.getByLabel('Password').fill(E2E_PASS)
    await page.getByRole('button', { name: /sign in/i }).click()
  }
  await expect(page.locator('.rail')).toBeVisible()
}

test('plugin page picks up an API-side change via pushed plugin-data event', async ({
  page,
  baseURL,
  request,
}) => {
  test.setTimeout(120_000)
  expect(baseURL).toBeTruthy()
  const auth = await authenticate(request)

  const catalogRes = await request.get('/api/plugins', { headers: auth })
  const catalog = catalogRes.ok() ? await catalogRes.json() : { plugins: [] }
  test.skip(
    !JSON.stringify(catalog).includes('session-control'),
    'embedded session-control component did not load — see the server log (it is built into the binary from peck-plugins-components/session-control.wasm)',
  )

  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-push-'))
  const folderRes = await request.post('/api/folders', {
    headers: auth,
    data: { name: `e2e-push-${Date.now()}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  const folder = (await folderRes.json()) as { id: string }

  const markerName = `Initial list ${Date.now()}`
  const marker = await request.post('/api/plugin-ui/session-control/orchestrators', {
    headers: auth,
    data: { name: markerName, folder_id: folder.id, goal: 'Identify the initial snapshot' },
  })
  expect(marker.ok(), await marker.text()).toBeTruthy()
  let listResponses = 0
  page.on('response', (response) => {
    if (
      response.ok() &&
      response.request().method() === 'GET' &&
      new URL(response.url()).pathname === '/api/plugin-ui/session-control/orchestrators'
    ) {
      listResponses++
    }
  })
  await loginUi(page, baseURL!)
  await page.getByTestId('plugin-sidebar-session-control-orchestrators').click()
  const frame = page.frameLocator('[data-testid="plugin-fullpage-frame"]')

  await expect(frame.getByTestId('orch-new')).toBeVisible({ timeout: 20_000 })
  await expect(
    frame.locator('[data-testid="orch-card"]').filter({ hasText: markerName }),
  ).toBeVisible({ timeout: 20_000 })
  // The initial list and the socket-open catch-up both read the server.
  // Create the new row only after neither response can contain it.
  await expect.poll(() => listResponses, { timeout: 20_000 }).toBeGreaterThanOrEqual(2)

  // The next refresh must come from the notification for the new row.
  const name = `Pushed into view ${Date.now()}`
  const created = await request.post('/api/plugin-ui/session-control/orchestrators', {
    headers: auth,
    data: { name, folder_id: folder.id, goal: 'Prove push refresh works' },
  })
  expect(created.ok(), `create orchestrator failed: ${await created.text()}`).toBeTruthy()

  const card = frame.locator('[data-testid="orch-card"]', { hasText: name })
  await expect(card).toBeVisible({ timeout: 20_000 })
})

test('plugin WS tickets: unauthed mint and bogus ticket are refused', async ({
  page,
  baseURL,
  request,
}) => {
  expect(baseURL).toBeTruthy()

  // Minting a ticket requires a logged-in user.
  const unauthed = await request.post('/api/plugin-ws/ticket', {
    data: { plugin_id: 'session-control' },
  })
  expect(unauthed.status()).toBe(401)

  // A garbage ticket never upgrades — the handshake is refused before any
  // socket exists, so the browser reports close without open.
  await page.goto(baseURL!)
  const outcome = await page.evaluate(
    () =>
      new Promise((resolve) => {
        const proto = location.protocol === 'https:' ? 'wss:' : 'ws:'
        const ws = new WebSocket(`${proto}//${location.host}/ws/plugin-ui?ticket=bogus`)
        ws.onopen = () => resolve('open')
        ws.onclose = () => resolve('refused')
        setTimeout(() => resolve('timeout'), 8000)
      }),
  )
  expect(outcome).toBe('refused')
})

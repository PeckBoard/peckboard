import { test, expect, type APIRequestContext, type Page } from '../harness'
import { createHash } from 'node:crypto'
import { createServer, type IncomingMessage, type Server } from 'node:http'

/**
 * Settings → Marketplace → Website account: "Sign in with your PeckBoard" on the hosted sites.
 * The public hub is a stub on the port the server's
 * PECKBOARD_SKILLS_INDEX_URL points at (the same one skills.spec.ts and
 * assistant-presets.spec.ts use). It answers `/api/challenge`,
 * `/api/register` and the `/api/web/*` routes, and records whether each
 * request carried the signed `X-Peck-*` headers (it does not verify the
 * signature; the Rust test does).
 *
 * Covers: Register now in "This PeckBoard"; type a code → see who is asking
 * → approve → one session per site is listed → end one → End all; a bad or
 * unknown code is explained under the field; the `?code=` deep link
 * prefills and checks but never approves.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const STUB_PORT = Number(process.env.PECKBOARD_E2E_SKILLS_PORT ?? '4447')

const GOOD_CODE = 'ABCD-2345'
const LINK_CODE = 'WXYZ-6789'
const SITE = 'skills.peckboard.com'
const OTHER_SITE = 'assistant.peckboard.com'
const BROWSER = 'Firefox on Linux'
const KEY_ID = '1a2b3c4d5e6f7a8b'
const HANDLE = 'k-1a2b3c4d'

type Seen = { method: string; path: string; signed: boolean }

// GOOD_CODE's sign-in has a browser key; the server computes its
// fingerprint and sends it back with the approval.
const BROWSER_KEY = `B${'A'.repeat(86)}`
const FINGERPRINT = createHash('sha256')
  .update(`peckboard-browser-key-v1\nes256\n${BROWSER_KEY}`)
  .digest('hex')
  .slice(0, 16)
  .match(/.{4}/g)!
  .join(' ')

interface HubState {
  seen: Seen[]
  approved: Set<string>
  sessions: { id: string; site: string; browser: string; created_at: string }[]
}

const hub: HubState = { seen: [], approved: new Set(), sessions: [] }

function isSigned(req: IncomingMessage): boolean {
  return ['x-peck-key', 'x-peck-nonce', 'x-peck-signature'].every(
    (h) => typeof req.headers[h] === 'string' && (req.headers[h] as string).length > 0,
  )
}

function json(res: import('node:http').ServerResponse, status: number, body: unknown) {
  res.statusCode = status
  res.setHeader('Content-Type', 'application/json')
  res.end(JSON.stringify(body))
}

const norm = (c: string) => decodeURIComponent(c).toUpperCase().replace(/-/g, '')

function startHubStub(): Promise<Server> {
  const server = createServer((req, res) => {
    const url = (req.url ?? '/').split('?')[0]
    const method = req.method ?? 'GET'
    if (url.endsWith('/index.json')) return json(res, 200, { schema: 1, skills: [], groups: [] })
    if (url.endsWith('/api/challenge'))
      return json(res, 200, { nonce: `n-${Date.now()}`, expires_in: 60, pow_difficulty: 0 })
    if (url.endsWith('/api/register') && method === 'POST') {
      const signed = isSigned(req)
      hub.seen.push({ method, path: '/api/register', signed })
      if (!signed) return json(res, 401, { error: 'unsigned', code: 'bad_signature' })
      return json(res, 200, {
        key_id: KEY_ID,
        handle: HANDLE,
        registered_at: new Date().toISOString(),
        banned: false,
      })
    }

    const web = url.match(/\/api\/web\/(.*)$/)
    if (!web) return json(res, 404, { error: 'not found', code: 'not_found' })
    const signed = isSigned(req)
    hub.seen.push({ method, path: `/api/web/${web[1]}`, signed })
    if (!signed) return json(res, 401, { error: 'unsigned', code: 'bad_signature' })

    const now = new Date()
    const later = new Date(now.getTime() + 30 * 24 * 3600 * 1000).toISOString()
    let m: RegExpMatchArray | null
    if ((m = web[1].match(/^login\/([^/]+)$/)) && method === 'GET') {
      const code = norm(m[1])
      const known = [norm(GOOD_CODE), norm(LINK_CODE)]
      if (!known.includes(code) || hub.approved.has(code))
        return json(res, 404, { error: 'unknown code', code: 'not_found' })
      return json(res, 200, {
        code: `${code.slice(0, 4)}-${code.slice(4)}`,
        site: SITE,
        browser: BROWSER,
        started_at: now.toISOString(),
        expires_at: new Date(now.getTime() + 600_000).toISOString(),
        browser_key: code === norm(GOOD_CODE) ? { alg: 'es256', public_key: BROWSER_KEY } : null,
      })
    }
    if ((m = web[1].match(/^login\/([^/]+)\/approve$/)) && method === 'POST') {
      const code = norm(m[1])
      let body = ''
      req.on('data', (chunk) => (body += chunk))
      req.on('end', () => {
        if (hub.approved.has(code)) return json(res, 409, { error: 'used', code: 'already_used' })
        const shown = (JSON.parse(body || '{}') as { browser_key_fingerprint?: string | null })
          .browser_key_fingerprint
        if ((shown ?? null) !== (code === norm(GOOD_CODE) ? FINGERPRINT : null))
          return json(res, 409, { error: 'other key', code: 'key_mismatch' })
        hub.approved.add(code)
        // One sign-in, one session per site the browser visits.
        for (const site of [SITE, OTHER_SITE]) {
          hub.sessions.unshift({
            id: `ws-${code.toLowerCase()}-${site.split('.')[0]}`,
            site,
            browser: BROWSER,
            created_at: now.toISOString(),
          })
        }
        return json(res, 200, {
          expires_at: later,
          key_id: KEY_ID,
          handle: HANDLE,
          approval_id: 'a'.repeat(24),
        })
      })
      return
    }
    if (web[1] === 'sessions' && method === 'GET') {
      return json(res, 200, {
        sessions: hub.sessions.map((s) => ({
          ...s,
          last_seen_at: s.created_at,
          expires_at: later,
        })),
      })
    }
    if (web[1] === 'sessions' && method === 'DELETE') {
      hub.sessions = []
      res.statusCode = 204
      return res.end()
    }
    if ((m = web[1].match(/^sessions\/([^/]+)$/)) && method === 'DELETE') {
      const id = m[1]
      const before = hub.sessions.length
      hub.sessions = hub.sessions.filter((s) => s.id !== id)
      if (hub.sessions.length === before)
        return json(res, 404, { error: 'not yours', code: 'not_found' })
      res.statusCode = 204
      return res.end()
    }
    return json(res, 404, { error: 'not found', code: 'not_found' })
  })
  return new Promise((resolve) => server.listen(STUB_PORT, '127.0.0.1', () => resolve(server)))
}

async function login(request: APIRequestContext): Promise<string> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  return ((await res.json()) as { token: string }).token
}

async function openWebsites(page: Page, token: string, query = '', route = 'website-account') {
  await page.addInitScript((t) => localStorage.setItem('peckboard_token', t), token)
  await page.goto(`/settings/${route}${query}`)
  await expect(page.getByTestId('marketplace-account')).toBeVisible({ timeout: 10_000 })
  await expect(page.getByTestId('websites-section')).toBeVisible()
}

test.describe('website sign-in', () => {
  let stub: Server

  test.beforeAll(async () => {
    stub = await startHubStub()
  })

  test.afterAll(async () => {
    stub.closeAllConnections()
    await new Promise<void>((resolve) => stub.close(() => resolve()))
  })

  test.beforeEach(() => {
    hub.seen = []
    hub.approved = new Set()
    hub.sessions = []
  })

  // First in the file: a fresh server has not registered yet. (Approving a
  // sign-in registers too, so a retry may find it registered already.)
  test('register this PeckBoard from Settings → Website account', async ({ request, page }) => {
    const token = await login(request)
    await openWebsites(page, token)
    const identity = page.getByTestId('websites-identity')
    await expect(identity).toBeVisible()

    const none = page.getByTestId('websites-identity-none')
    const handle = page.getByTestId('websites-identity-handle')
    await expect(none.or(handle)).toBeVisible()
    if (await none.isVisible()) {
      await expect(none).toContainText('has not introduced itself to the PeckBoard websites yet')
      await page.getByTestId('websites-register').click()
      await expect
        .poll(() => hub.seen.filter((s) => s.path === '/api/register').map((s) => s.signed))
        .toEqual([true])
    }
    await expect(handle).toHaveText(HANDLE)
    await expect(page.getByTestId('websites-identity-id')).toHaveText(KEY_ID)
    await expect(none).toHaveCount(0)

    // The server keeps the record: a reload shows it without asking the hub.
    const before = hub.seen.length
    await page.reload()
    await expect(page.getByTestId('websites-identity-handle')).toHaveText(HANDLE)
    expect(hub.seen.slice(before).some((s) => s.path === '/api/register')).toBe(false)
  })

  test('check a code, approve it, end one session, then end them all', async ({
    request,
    page,
  }) => {
    const token = await login(request)
    await openWebsites(page, token)
    await expect(page.getByTestId('websites-sessions-empty')).toBeVisible()
    await expect(page.getByTestId('websites-end-all')).toHaveCount(0)

    // Nothing typed: the button is off and says why.
    await expect(page.getByTestId('websites-check')).toBeDisabled()
    await expect(page.getByTestId('websites-check-reason')).toHaveText(
      'Type the code the website shows.',
    )

    // Typed lower case without the dash: shown as XXXX-XXXX.
    await page.getByTestId('websites-code-input').fill('abcd2345')
    await expect(page.getByTestId('websites-code-input')).toHaveValue(GOOD_CODE)
    await page.getByTestId('websites-check').click()

    await expect(page.getByTestId('websites-who-site')).toHaveText(SITE)
    await expect(page.getByTestId('websites-who-browser')).toHaveText(BROWSER)
    await expect(page.getByTestId('websites-who-key')).toHaveText(FINGERPRINT)
    await expect(page.getByTestId('websites-approve-warning')).toContainText(
      'Only approve a code that you see in your own browser.',
    )
    // Checking approved nothing.
    expect(hub.approved.size).toBe(0)

    await page.getByTestId('websites-approve').click()
    await expect(page.getByTestId('websites-approved')).toContainText(
      'Signed in. Go back to the website.',
    )
    expect(hub.approved.has(GOOD_CODE.replace('-', ''))).toBe(true)
    // Approving leaves this PeckBoard registered.
    await expect(page.getByTestId('websites-identity-handle')).toHaveText(HANDLE)

    // One sign-in, one session per site, each row named by its site.
    const skillsRow = page.getByTestId('websites-session-ws-abcd2345-skills')
    const assistantRow = page.getByTestId('websites-session-ws-abcd2345-assistant')
    await expect(skillsRow).toContainText(SITE)
    await expect(assistantRow).toContainText(OTHER_SITE)
    await expect(page.getByTestId('websites-end-all')).toBeVisible()

    // End one session from its row.
    await page.getByTestId('websites-end-ws-abcd2345-assistant').click()
    await page.getByTestId('websites-end-confirm').click()
    await expect(assistantRow).toHaveCount(0)
    await expect(skillsRow).toBeVisible()
    // "End all" stays while any session is left.
    await expect(page.getByTestId('websites-end-all')).toBeVisible()

    // The browser visits another site; after a reload, End all ends both.
    hub.sessions.unshift({
      id: 'ws-abcd2345-team',
      site: 'team.peckboard.com',
      browser: BROWSER,
      created_at: new Date().toISOString(),
    })
    await page.reload()
    await expect(page.getByTestId('websites-session-ws-abcd2345-team')).toContainText(
      'team.peckboard.com',
    )
    await expect(skillsRow).toBeVisible()
    await page.getByTestId('websites-end-all').click()
    await page.getByTestId('websites-end-all-confirm').click()
    await expect(page.getByTestId('websites-sessions-empty')).toBeVisible()
    expect(hub.sessions).toEqual([])

    // Every hub request carried the signed headers.
    expect(hub.seen.length).toBeGreaterThan(0)
    expect(hub.seen.every((s) => s.signed)).toBe(true)
    expect(hub.seen.map((s) => `${s.method} ${s.path}`)).toEqual(
      expect.arrayContaining([
        `GET /api/web/login/${GOOD_CODE}`,
        `POST /api/web/login/${GOOD_CODE}/approve`,
        'GET /api/web/sessions',
        'DELETE /api/web/sessions/ws-abcd2345-assistant',
        'DELETE /api/web/sessions',
      ]),
    )
  })

  test('an unknown or malformed code is explained under the field', async ({ request, page }) => {
    const token = await login(request)
    await openWebsites(page, token)

    // Too short: refused in the browser, with the reason by the button.
    await page.getByTestId('websites-code-input').fill('ABC')
    await expect(page.getByTestId('websites-check')).toBeDisabled()
    await expect(page.getByTestId('websites-check-reason')).toHaveText(
      'A code has 8 letters or digits.',
    )

    // Well formed but unknown to the hub.
    await page.getByTestId('websites-code-input').fill('QQQQ-1111')
    await page.getByTestId('websites-check').click()
    await expect(page.getByTestId('websites-code-error')).toHaveText(
      "That code isn't valid any more. Start again on the website.",
    )
    await expect(page.getByTestId('websites-who')).toHaveCount(0)

    // A malformed code sent straight to the API never reaches the hub.
    const before = hub.seen.length
    const res = await request.get('/api/hub-web/login/AB!D-12', {
      headers: { Authorization: `Bearer ${token}` },
    })
    expect(res.status()).toBe(400)
    expect(hub.seen.length).toBe(before)
  })

  test('the ?code= link prefills and checks, but does not approve', async ({ request, page }) => {
    const token = await login(request)
    await page.clock.install()
    // The old /settings/websites link still lands here, and the code carries
    // over (the page drops `?code=` from the address once it has read it).
    await openWebsites(page, token, `?code=${LINK_CODE.toLowerCase()}`, 'websites')
    await expect(page).toHaveURL(/\/settings\/website-account/)

    await expect(page.getByTestId('websites-code-input')).toHaveValue(LINK_CODE)
    await expect(page.getByTestId('websites-who-site')).toHaveText(SITE)
    await expect(page.getByTestId('websites-approve')).toBeEnabled()
    // Give a stray auto-approve time to happen, then prove it didn't.
    await page.clock.runFor(500)
    expect(hub.approved.size).toBe(0)
    expect(hub.seen.some((s) => s.path.endsWith('/approve'))).toBe(false)

    await page.getByTestId('websites-cancel').click()
    await expect(page.getByTestId('websites-who')).toHaveCount(0)
    await expect(page.getByTestId('websites-code-input')).toHaveValue('')
  })
})

import { test, expect, type APIRequestContext, type Page } from '../harness'
import { createServer, type IncomingMessage, type Server } from 'node:http'

/**
 * Settings → Marketplace → Requests: a request arrives while the page is
 * open and shows up without a reload (the `hub-web-install-requests` /
 * `marketplace-requests` WS events), the nav badge counts it, Accept does it
 * in that step, and the row leaves and the badge drops, again without a
 * reload.
 *
 * The hub is a stub on the port PECKBOARD_SKILLS_INDEX_URL points at (as in
 * hub-web-install.spec.ts): the public catalog with one skill, `/api/register`
 * and the signed install-request routes.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const STUB_PORT = Number(process.env.PECKBOARD_E2E_SKILLS_PORT ?? '4447')

const SKILL = 'tidy-commits'
const REQ = 'd4d4d4d4d4d4d4d4d4d4d4d4'

const SKILL_MD = [
  '---',
  `name: ${SKILL}`,
  'description: Keep commits small and explained',
  'version: 1.0.0',
  'tags: []',
  'groups: []',
  '---',
  'Write one change per commit, with a message that says why.',
  '',
].join('\n')

const SKILLS_INDEX = {
  schema: 1,
  skills: [
    {
      name: SKILL,
      description: 'Keep commits small and explained',
      tags: [],
      groups: [],
      versions: ['1.0.0'],
      latest: '1.0.0',
    },
  ],
  groups: [],
}

const hub: { pending: { id: string; kind: 'skill'; name: string }[]; results: string[] } = {
  pending: [],
  results: [],
}

function signed(req: IncomingMessage): boolean {
  return ['x-peck-key', 'x-peck-nonce', 'x-peck-signature'].every(
    (h) => typeof req.headers[h] === 'string',
  )
}

function json(res: import('node:http').ServerResponse, status: number, body: unknown) {
  res.statusCode = status
  res.setHeader('Content-Type', 'application/json')
  res.end(JSON.stringify(body))
}

function startHubStub(): Promise<Server> {
  const server = createServer((req, res) => {
    const url = (req.url ?? '/').split('?')[0]
    const method = req.method ?? 'GET'
    if (url.endsWith('/assistants/index.json')) return json(res, 200, { schema: 1, skills: [] })
    if (url.endsWith('/index.json')) return json(res, 200, SKILLS_INDEX)
    if (url.endsWith(`/skills/${SKILL}/1.0.0/SKILL.md`)) {
      res.setHeader('Content-Type', 'text/markdown')
      return res.end(SKILL_MD)
    }
    if (url.endsWith('/api/challenge'))
      return json(res, 200, { nonce: `n-${Date.now()}`, expires_in: 60, pow_difficulty: 0 })
    let body = ''
    req.on('data', (c: Buffer) => (body += c.toString()))
    req.on('end', () => {
      if (!signed(req)) return json(res, 401, { error: 'unsigned', code: 'bad_signature' })
      if (url.endsWith('/api/register') && method === 'POST') {
        return json(res, 200, {
          key_id: '2b3c4d5e6f7a8b9c',
          handle: 'k-2b3c4d5e',
          registered_at: new Date().toISOString(),
          banned: false,
        })
      }
      const m = url.match(/\/api\/web\/install-requests(?:\/([^/]+)\/result)?$/)
      if (!m) return json(res, 404, { error: 'not found', code: 'not_found' })
      if (!m[1] && method === 'GET') {
        return json(res, 200, {
          requests: hub.pending.map((p) => ({
            ...p,
            version: '1.0.0',
            site: 'skills.peckboard.com',
            browser: 'Firefox on Linux',
            created_at: new Date().toISOString(),
          })),
        })
      }
      if (m[1] && method === 'POST') {
        hub.pending = hub.pending.filter((p) => p.id !== m[1])
        hub.results.push(`${m[1]}:${(JSON.parse(body || '{}') as { result?: string }).result}`)
        res.statusCode = 204
        return res.end()
      }
      return json(res, 404, { error: 'not found', code: 'not_found' })
    })
  })
  return new Promise((resolve) => server.listen(STUB_PORT, '127.0.0.1', () => resolve(server)))
}

async function login(request: APIRequestContext): Promise<Record<string, string>> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return { Authorization: `Bearer ${token}` }
}

async function openRequests(page: Page, auth: Record<string, string>) {
  const token = auth.Authorization.slice('Bearer '.length)
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
    localStorage.setItem(
      'peckboard_voice_prefs',
      JSON.stringify({ autoListen: false, thinkingCue: false, thinkingFiller: false }),
    )
  }, token)
  await page.goto('/settings/requests')
  await expect(page.getByTestId('marketplace-requests')).toBeVisible({ timeout: 10_000 })
}

test.describe('Marketplace requests inbox', () => {
  let stub: Server

  test.beforeAll(async ({ request }) => {
    stub = await startHubStub()
    const auth = await login(request)
    const reg = await request.post('/api/hub-web/register', { headers: auth })
    expect(reg.ok(), `register failed: ${await reg.text()}`).toBeTruthy()
  })

  test.afterAll(async () => {
    stub.closeAllConnections()
    await new Promise<void>((resolve) => stub.close(() => resolve()))
  })

  test('a request arrives live, Accept installs it, the row and badge go', async ({
    request,
    page,
  }) => {
    hub.pending = []
    hub.results = []
    const auth = await login(request)
    // Nothing of an earlier run installed.
    const skills = (await (await request.get('/api/skills', { headers: auth })).json()) as {
      skills: { id: string; name: string; source_id: string | null }[]
    }
    for (const s of skills.skills.filter((s) => s.name === SKILL && s.source_id)) {
      await request.delete(`/api/skills/${s.id}/subscription`, { headers: auth })
    }

    await openRequests(page, auth)
    await expect(page.getByTestId('requests-empty')).toBeVisible()
    await expect(page.getByTestId('settings-requests-badge')).toHaveCount(0)

    // The website asks; the server's next check of the hub (here made by
    // another client) picks it up and tells open pages.
    hub.pending = [{ id: REQ, kind: 'skill', name: SKILL }]
    const check = await request.get('/api/hub-web/install-requests', { headers: auth })
    expect(check.ok(), await check.text()).toBeTruthy()

    const row = page.getByTestId(`request-install-${REQ}`)
    await expect(row).toBeVisible({ timeout: 15_000 })
    await expect(row).toContainText(SKILL)
    await expect(row).toContainText('skills.peckboard.com')
    await expect(page.getByTestId('settings-requests-badge')).toHaveText('1')
    await expect(page.getByTestId('requests-tab-waiting')).toContainText('1')
    // A notice says something new arrived.
    await expect(page.getByTestId('marketplace-notice').first()).toContainText('New request')

    await page.getByTestId(`request-accept-${REQ}`).click()
    await expect(row).toHaveCount(0)
    await expect(page.getByTestId('settings-requests-badge')).toHaveCount(0)
    await expect(page.getByTestId('requests-empty')).toBeVisible()
    await expect(page.getByTestId('marketplace-notice').last()).toContainText(
      'Installed. The website already shows it.',
    )
    expect(hub.results).toEqual([`${REQ}:installed`])

    // History lists it, and it is installed.
    await page.getByTestId('requests-tab-history').click()
    await expect(page.getByTestId('requests-history')).toContainText(SKILL)
    const after = (await (await request.get('/api/skills', { headers: auth })).json()) as {
      skills: { name: string; source_id: string | null }[]
    }
    expect(after.skills.some((s) => s.name === SKILL && s.source_id)).toBe(true)
  })

  test('old Websites and Skills links land on the Marketplace pages', async ({ request, page }) => {
    const auth = await login(request)
    await openRequests(page, auth)
    await page.goto('/settings/websites')
    await expect(page.getByTestId('marketplace-account')).toBeVisible()
    await expect(page).toHaveURL(/\/settings\/website-account$/)
    await page.goto('/settings/skills')
    await expect(page.getByTestId('marketplace-installed')).toBeVisible()
    await expect(page).toHaveURL(/\/settings\/installed$/)
    await page.goto(`/settings/skills?subscribe=${SKILL}`)
    await expect(page.getByTestId('marketplace-browse')).toBeVisible()
  })
})

import { test, expect, type APIRequestContext, type Page } from '../harness'
import { createServer, type IncomingMessage, type Server } from 'node:http'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Settings → Websites → "Requested from the Websites": a visitor pressed
 * "Install to my PeckBoard" on a hub site; this PeckBoard picks the request
 * up, shows what it would install (read from its own public source), and
 * installs it only when an admin presses Install. Declining tells the site.
 *
 * The hub is a stub on the port the server's PECKBOARD_SKILLS_INDEX_URL
 * points at (as in hub-web-signin.spec.ts). It serves the public catalog
 * (one skill, one assistant preset, their documents), `/api/challenge`,
 * `/api/register` and the signed install-request routes, and records
 * whether each signed request carried the `X-Peck-*` headers (the Rust test
 * verifies the signature itself).
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const STUB_PORT = Number(process.env.PECKBOARD_E2E_SKILLS_PORT ?? '4447')

const SKILL = 'tidy-commits'
const SKILL_TEXT = 'Write one change per commit, with a message that says why.'
const PRESET = 'release-manager'
const PRESET_TITLE = 'Release Manager'
const PRESET_JOB = 'You look after releases and keep the changelog honest.'

const SKILL_REQ = 'a1a1a1a1a1a1a1a1a1a1a1a1'
const PRESET_REQ = 'b2b2b2b2b2b2b2b2b2b2b2b2'
const DECLINE_REQ = 'c3c3c3c3c3c3c3c3c3c3c3c3'

const SKILL_MD = [
  '---',
  `name: ${SKILL}`,
  'description: Keep commits small and explained',
  'version: 1.0.0',
  'tags: []',
  'groups: []',
  '---',
  SKILL_TEXT,
  '',
].join('\n')

const PRESET_MD = [
  '---',
  `name: ${PRESET}`,
  'description: Keeps the release train moving',
  'version: 1.0.0',
  'tags: []',
  'groups: []',
  'kind: assistant',
  '---',
  '---',
  `title: ${PRESET_TITLE}`,
  'assistant_name: Rel',
  'color: "#10b981"',
  '---',
  PRESET_JOB,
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

const PRESETS_INDEX = {
  schema: 1,
  skills: [
    {
      name: PRESET,
      description: 'Keeps the release train moving',
      tags: [],
      groups: [],
      versions: ['1.0.0'],
      latest: '1.0.0',
      title: PRESET_TITLE,
      assistant_name: 'Rel',
      color: '#10b981',
    },
  ],
  groups: [],
}

type Seen = { method: string; path: string; signed: boolean }
type Pending = { id: string; kind: 'skill' | 'assistant'; name: string }

const hub: { seen: Seen[]; pending: Pending[]; results: [string, string][] } = {
  seen: [],
  pending: [],
  results: [],
}

function pendingReq(id: string, kind: 'skill' | 'assistant', name: string): Pending {
  return { id, kind, name }
}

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

function text(res: import('node:http').ServerResponse, body: string) {
  res.setHeader('Content-Type', 'text/markdown')
  res.end(body)
}

function startHubStub(): Promise<Server> {
  const server = createServer((req, res) => {
    const url = (req.url ?? '/').split('?')[0]
    const method = req.method ?? 'GET'
    if (url.endsWith('/assistants/index.json')) return json(res, 200, PRESETS_INDEX)
    if (url.endsWith('/index.json')) return json(res, 200, SKILLS_INDEX)
    if (url.endsWith(`/skills/${SKILL}/1.0.0/SKILL.md`)) return text(res, SKILL_MD)
    if (url.endsWith(`/assistants/${PRESET}/1.0.0/ASSISTANT.md`)) return text(res, PRESET_MD)
    if (url.endsWith('/api/challenge'))
      return json(res, 200, { nonce: `n-${Date.now()}`, expires_in: 60, pow_difficulty: 0 })

    const signed = isSigned(req)
    let body = ''
    req.on('data', (c: Buffer) => (body += c.toString()))
    req.on('end', () => {
      if (url.endsWith('/api/register') && method === 'POST') {
        hub.seen.push({ method, path: '/api/register', signed })
        if (!signed) return json(res, 401, { error: 'unsigned', code: 'bad_signature' })
        return json(res, 200, {
          key_id: '1a2b3c4d5e6f7a8b',
          handle: 'k-1a2b3c4d',
          registered_at: new Date().toISOString(),
          banned: false,
        })
      }
      const m = url.match(/\/api\/web\/install-requests(?:\/([^/]+)\/result)?$/)
      if (!m) return json(res, 404, { error: 'not found', code: 'not_found' })
      hub.seen.push({ method, path: url.slice(url.indexOf('/api/')), signed })
      if (!signed) return json(res, 401, { error: 'unsigned', code: 'bad_signature' })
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
        const result = (JSON.parse(body || '{}') as { result?: string }).result ?? ''
        if (!['installed', 'declined'].includes(result))
          return json(res, 400, { error: 'bad result', code: 'bad_request' })
        const before = hub.pending.length
        hub.pending = hub.pending.filter((p) => p.id !== m[1])
        if (hub.pending.length === before)
          return json(res, 404, { error: 'no such request', code: 'not_found' })
        hub.results.push([m[1], result])
        res.statusCode = 204
        return res.end()
      }
      return json(res, 404, { error: 'not found', code: 'not_found' })
    })
  })
  return new Promise((resolve) => server.listen(STUB_PORT, '127.0.0.1', () => resolve(server)))
}

type Auth = { token: string; auth: Record<string, string> }

async function login(request: APIRequestContext): Promise<Auth> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return { token, auth: { Authorization: `Bearer ${token}` } }
}

/** Nothing of an earlier attempt installed: the skill and the preset. */
async function uninstall(request: APIRequestContext, auth: Record<string, string>) {
  const skills = (await (await request.get('/api/skills', { headers: auth })).json()) as {
    skills: { id: string; name: string; source_id: string | null }[]
  }
  for (const s of skills.skills.filter((s) => s.name === SKILL && s.source_id)) {
    await request.delete(`/api/skills/${s.id}/subscription`, { headers: auth })
  }
  const presets = (await (
    await request.get('/api/assistant-presets', { headers: auth })
  ).json()) as {
    presets: { id: string; slug: string | null; origin: string }[]
  }
  for (const p of presets.presets.filter((p) => p.slug === PRESET && p.origin !== 'builtin')) {
    await request.delete(`/api/assistant-presets/${p.id}`, { headers: auth })
  }
}

async function openWebsites(page: Page, token: string) {
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
    localStorage.setItem(
      'peckboard_voice_prefs',
      JSON.stringify({ autoListen: false, thinkingCue: false, thinkingFiller: false }),
    )
  }, token)
  await page.goto('/settings/websites')
  await expect(page.getByTestId('websites-section')).toBeVisible({ timeout: 10_000 })
}

test.describe('website install requests', () => {
  let stub: Server

  test.beforeAll(async ({ request }) => {
    stub = await startHubStub()
    // Requests are only ever asked for once this PeckBoard is registered.
    const { auth } = await login(request)
    const reg = await request.post('/api/hub-web/register', { headers: auth })
    expect(reg.ok(), `register failed: ${await reg.text()}`).toBeTruthy()
  })

  test.afterAll(async () => {
    stub.closeAllConnections()
    await new Promise<void>((resolve) => stub.close(() => resolve()))
  })

  test.beforeEach(async ({ request }) => {
    hub.seen = []
    hub.pending = []
    hub.results = []
    const { auth } = await login(request)
    await uninstall(request, auth)
  })

  test('read a skill request, install it, and find it under Settings → Skills', async ({
    request,
    page,
  }) => {
    const { token } = await login(request)
    hub.pending = [pendingReq(SKILL_REQ, 'skill', SKILL)]
    await openWebsites(page, token)

    const row = page.getByTestId(`websites-request-${SKILL_REQ}`)
    await expect(row).toContainText('Skill')
    await expect(row).toContainText(SKILL)
    await expect(row).toContainText('skills.peckboard.com')
    await expect(row).toContainText('Firefox on Linux')
    await expect(page.getByTestId('settings-websites-badge')).toHaveText('1 waiting')

    // Read it: the text this PeckBoard fetched from its public source.
    await page.getByTestId(`websites-request-read-${SKILL_REQ}`).click()
    const reader = page.getByTestId('websites-request-reader')
    await expect(reader.getByTestId('websites-request-reader-text')).toContainText(SKILL_TEXT)
    await expect(reader.getByTestId('websites-request-reader-description')).toHaveText(
      'Keep commits small and explained',
    )
    // Reading installed nothing.
    expect(hub.results).toEqual([])

    await reader.getByTestId('websites-request-reader-install').click()
    await expect(reader).toHaveCount(0)
    await expect(page.getByTestId(`websites-request-note-${SKILL_REQ}`)).toContainText(
      `Installed the skill “${SKILL}”. It is under Settings → Skills`,
    )
    await expect(row).toHaveCount(0)
    await expect(page.getByTestId('websites-requests-empty')).toContainText(
      'Nothing is waiting from the websites.',
    )
    await expect(page.getByTestId('settings-websites-badge')).toHaveCount(0)
    expect(hub.results).toEqual([[SKILL_REQ, 'installed']])

    await page.getByTestId('settings-nav-skills').click()
    await expect(page.getByTestId(`skill-row-${SKILL}`).first()).toBeVisible()

    expect(hub.seen.every((s) => s.signed)).toBe(true)
    expect(hub.seen.map((s) => `${s.method} ${s.path}`)).toEqual(
      expect.arrayContaining([
        'GET /api/web/install-requests',
        `POST /api/web/install-requests/${SKILL_REQ}/result`,
      ]),
    )
  })

  test('install an assistant preset; it is under Start from', async ({ request, page }) => {
    const { token, auth } = await login(request)
    hub.pending = [pendingReq(PRESET_REQ, 'assistant', PRESET)]
    await openWebsites(page, token)

    const row = page.getByTestId(`websites-request-${PRESET_REQ}`)
    await expect(row).toContainText('Assistant preset')
    await page.getByTestId(`websites-request-read-${PRESET_REQ}`).click()
    const reader = page.getByTestId('websites-request-reader')
    await expect(reader.getByRole('heading', { name: PRESET_TITLE })).toBeVisible()
    await expect(reader.getByTestId('websites-request-reader-text')).toHaveText(PRESET_JOB)
    await reader.getByRole('button', { name: 'Close' }).click()
    await expect(reader).toHaveCount(0)

    // Install straight from the row.
    await page.getByTestId(`websites-request-install-${PRESET_REQ}`).click()
    await expect(page.getByTestId(`websites-request-note-${PRESET_REQ}`)).toContainText(
      `Added the assistant preset “${PRESET_TITLE}”. It is under “Start from”`,
    )
    expect(hub.results).toEqual([[PRESET_REQ, 'installed']])

    // An assistant's voice session needs a folder to live in.
    const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-hubweb-'))
    await request.post('/api/folders', {
      headers: auth,
      data: { name: `hubweb-${path.basename(folderPath)}`, path: folderPath },
    })
    const voice = await request.post('/api/voice/session', {
      headers: auth,
      data: { model: 'mock:happy-path' },
    })
    expect(voice.ok(), await voice.text()).toBeTruthy()
    const presets = (await (
      await request.get('/api/assistant-presets', { headers: auth })
    ).json()) as {
      presets: { id: string; slug: string | null; origin: string }[]
    }
    const added = presets.presets.find((p) => p.slug === PRESET && p.origin === 'public')
    expect(added, 'the preset is in the gallery').toBeTruthy()

    await page.goto('/assistant')
    await expect(page.getByTestId('assistant-page')).toBeVisible({ timeout: 10_000 })
    await page.getByTestId('assistant-switcher').click()
    await page.getByTestId('assistant-add').click()
    const dialog = page.getByTestId('assistant-dialog')
    await expect(dialog.getByTestId(`assistant-template-${added!.id}`)).toContainText(PRESET_TITLE)
  })

  test('decline a request: the website is told and nothing is installed', async ({
    request,
    page,
  }) => {
    const { token, auth } = await login(request)
    await openWebsites(page, token)
    // Nothing waiting yet: a quiet line, and a way to check again.
    await expect(page.getByTestId('websites-requests-empty')).toContainText(
      'Nothing is waiting from the websites.',
    )
    await expect(page.getByTestId('websites-requests-section')).toHaveCount(0)

    hub.pending = [pendingReq(DECLINE_REQ, 'skill', SKILL)]
    await page.getByTestId('websites-requests-refresh').click()
    const row = page.getByTestId(`websites-request-${DECLINE_REQ}`)
    await expect(row).toBeVisible()

    await page.getByTestId(`websites-request-decline-${DECLINE_REQ}`).click()
    await expect(page.getByTestId(`websites-request-note-${DECLINE_REQ}`)).toContainText(
      'Declined. skills.peckboard.com has been told; nothing was installed.',
    )
    await expect(row).toHaveCount(0)
    expect(hub.results).toEqual([[DECLINE_REQ, 'declined']])

    const skills = (await (await request.get('/api/skills', { headers: auth })).json()) as {
      skills: { name: string; source_id: string | null }[]
    }
    expect(skills.skills.some((s) => s.name === SKILL && s.source_id)).toBe(false)
  })
})

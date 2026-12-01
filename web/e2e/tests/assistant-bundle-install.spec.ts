import { test, expect, type APIRequestContext, type Page } from '../harness'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { randomBytes } from 'node:crypto'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Installing an assistant preset that brings skills and memory: one
 * confirmation (Add assistant → Browse more… → Team → Use) lists the new
 * assistant (renameable), each part, and what this server can't get.
 *  - Member: the preset's skill and memory live in a team this server is
 *    in (a real team made against the e2e team hub, its repo linked to it);
 *    "Install all" adds the assistant with the skill attached and the notes
 *    in its memory.
 *  - Non-member: the parts belong to a team this server is not in; they show
 *    as "Not included", and the assistant installs without them.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const HUB = process.env.PECKBOARD_E2E_TEAM_HUB ?? ''
const NOTE_A = 'The living room lamp is called sofa.'
const NOTE_B = 'Reminders are read out at eight in the morning.'

type Auth = { token: string; auth: Record<string, string> }
type AssistantRow = { id: string; name: string; is_default: boolean; session_id: string | null }
type Source = { id: string; kind: string; name: string }

async function authenticate(request: APIRequestContext): Promise<Auth> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  const auth = { Authorization: `Bearer ${token}` }
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-bundle-inst-'))
  const folderRes = await request.post('/api/folders', {
    headers: auth,
    data: { name: `bundle-inst-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  return { token, auth }
}

async function listAssistants(request: APIRequestContext, auth: Record<string, string>) {
  const res = await request.get('/api/assistants', { headers: auth })
  expect(res.ok()).toBeTruthy()
  return ((await res.json()) as { assistants: AssistantRow[] }).assistants
}

/** Only the default assistant, so the assistant limit can't get in the way. */
async function resetAssistants(request: APIRequestContext, auth: Record<string, string>) {
  const voice = await request.post('/api/voice/session', {
    headers: auth,
    data: { model: 'mock:happy-path' },
  })
  expect(voice.ok(), await voice.text()).toBeTruthy()
  for (const a of await listAssistants(request, auth)) {
    if (!a.is_default) await request.delete(`/api/assistants/${a.id}`, { headers: auth })
  }
}

function doc(front: string[], body: string): string {
  return ['---', ...front, '---', body, ''].join('\n')
}

/** A team repository with one preset that requires a skill and a memory
 *  item from `teamId`, and those two parts. */
function makeBundleRepo(slug: string, skill: string, memory: string, teamId: string): string {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-bundle-inst-team-'))
  const bare = path.join(root, 'team.git')
  const work = path.join(root, 'work')
  const git = (cwd: string, ...args: string[]) =>
    execFileSync('git', ['-c', 'user.name=e2e', '-c', 'user.email=e2e@example.invalid', ...args], {
      cwd,
      stdio: 'pipe',
    })
  git(root, 'init', '--bare', '--initial-branch=main', bare)
  git(root, 'clone', bare, work)
  const put = (rel: string, text: string) => {
    mkdirSync(path.dirname(path.join(work, rel)), { recursive: true })
    writeFileSync(path.join(work, rel), text)
  }
  put(
    `assistants/${slug}/1.0.0/ASSISTANT.md`,
    doc(
      [
        `name: ${slug}`,
        'description: Runs the house scenes',
        'version: 1.0.0',
        'tags: []',
        'groups: []',
        'kind: assistant',
      ],
      doc(
        [
          'title: Home Helper',
          'assistant_name: Hestia',
          'color: "#f59e0b"',
          'requires:',
          `  - "skill ${skill} 1.0.0 team:${teamId}"`,
          `  - "memory ${memory} 1.0.0 team:${teamId}"`,
        ],
        'You look after the house scenes.',
      ),
    ),
  )
  put(
    `skills/${skill}/1.0.0/SKILL.md`,
    doc(
      [
        `name: ${skill}`,
        'description: Builds scenes from one sentence',
        'version: 1.0.0',
        'tags: []',
        'groups: []',
      ],
      'Turn one sentence into a scene.',
    ),
  )
  put(
    `memory/${memory}/1.0.0/MEMORY.md`,
    doc(
      [
        `name: ${memory}`,
        'description: How the house is set up',
        'version: 1.0.0',
        'tags: []',
        'groups: []',
        'kind: memory',
      ],
      `- fact: ${NOTE_A}\n- preference: ${NOTE_B}`,
    ),
  )
  git(work, 'checkout', '-B', 'main')
  git(work, 'add', '.')
  git(work, 'commit', '-m', 'init')
  git(work, 'push', 'origin', 'main')
  return bare
}

async function addSource(
  request: APIRequestContext,
  auth: Record<string, string>,
  repo: string,
  name: string,
  teamId: string | null,
) {
  const res = await request.post('/api/skill-sources', {
    headers: auth,
    data: { kind: 'team', name, url: `file://${repo}` },
  })
  expect(res.ok(), await res.text()).toBeTruthy()
  const list = await request.get('/api/skill-sources', { headers: auth })
  const body = (await list.json()) as Source[] | { sources: Source[] }
  const source = (Array.isArray(body) ? body : body.sources).find((s) => s.name === name)!
  if (teamId) {
    const link = await request.put(`/api/skill-sources/${source.id}/team`, {
      headers: auth,
      data: { team_id: teamId },
    })
    expect(link.ok(), await link.text()).toBeTruthy()
  }
  const sync = await request.post(`/api/skill-sources/${source.id}/sync`, { headers: auth })
  expect(sync.ok(), await sync.text()).toBeTruthy()
  return source
}

/** Add assistant → Browse more… → Team → the preset → Use. */
async function startFromTeamPreset(page: Page, token: string, slug: string) {
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
    localStorage.setItem(
      'peckboard_voice_prefs',
      JSON.stringify({ autoListen: false, thinkingCue: false, thinkingFiller: false }),
    )
  }, token)
  await page.goto('/assistant')
  await expect(page.getByTestId('assistant-page')).toBeVisible({ timeout: 10_000 })
  await page.getByTestId('assistant-switcher').click()
  await page.getByTestId('assistant-add').click()
  await expect(page.getByTestId('assistant-dialog')).toBeVisible()
  await page.getByTestId('assistant-presets-browse').click()
  const browser = page.getByTestId('assistant-preset-browser')
  await browser.getByTestId('assistant-preset-tab-team').click()
  await browser.getByTestId(`assistant-preset-row-${slug}`).click()
  await page.getByTestId('assistant-preset-detail-use').click()
  const confirm = page.getByTestId('bundle-install')
  await expect(confirm).toBeVisible({ timeout: 15_000 })
  return confirm
}

test('install a team bundle: the assistant, its skill and its memory', async ({
  page,
  request,
}) => {
  test.skip(!HUB, 'no team hub binary (built by scripts/build-local-release.sh)')
  const { token, auth } = await authenticate(request)
  await resetAssistants(request, auth)
  const run = Date.now().toString(36)
  const slug = `e2e-home-helper-${run}`
  const skill = `e2e-home-scenes-${run}`
  const memory = `e2e-home-memory-${run}`
  const made = await request.post('/api/teams', {
    headers: auth,
    data: { name: `Home Team ${run}`, label: 'e2e server' },
  })
  expect(made.ok(), await made.text()).toBeTruthy()
  const team = (await made.json()) as { id: string }
  const repo = makeBundleRepo(slug, skill, memory, team.id)
  await addSource(request, auth, repo, `e2e-bundle-inst-${run}`, team.id)

  const confirm = await startFromTeamPreset(page, token, slug)
  await expect(confirm).toContainText('Home Helper')
  await expect(confirm.getByTestId('bundle-install-name')).toHaveValue('Hestia')
  const skillRow = confirm.getByTestId(`bundle-install-part-${skill}`)
  await expect(skillRow).toHaveAttribute('data-status', 'new')
  await expect(skillRow).toContainText('will be installed')
  const memRow = confirm.getByTestId(`bundle-install-part-${memory}`)
  await expect(memRow).toHaveAttribute('data-status', 'new')
  await expect(memRow).toContainText('2 notes')
  // Everything can be read first.
  await confirm.getByTestId('bundle-install-read').locator('summary').click()
  const reading = confirm.getByTestId('bundle-reading')
  await expect(reading).toContainText('You look after the house scenes.')
  await expect(reading).toContainText('Turn one sentence into a scene.')
  await expect(reading).toContainText(NOTE_B)

  const name = `Hestia ${run.slice(-3).replace(/\d/g, 'x')}`
  await confirm.getByTestId('bundle-install-name').fill(name)
  await confirm.getByTestId('bundle-install-submit').click()
  await expect(confirm).toHaveCount(0, { timeout: 30_000 })
  await expect(page.getByTestId('assistant-dialog')).toHaveCount(0)

  const created = (await listAssistants(request, auth)).find((a) => a.name === name)!
  expect(created, 'the assistant was added').toBeTruthy()
  const skills = await request.get(`/api/assistants/${created.id}/skills`, { headers: auth })
  const resolved = ((await skills.json()) as { resolved: { name: string }[] }).resolved
  expect(resolved.map((s) => s.name)).toEqual([skill])
  const mem = await request.get(`/api/sessions/${created.session_id}/memories`, { headers: auth })
  const memText = JSON.stringify(await mem.json())
  expect(memText).toContain(NOTE_A)
  expect(memText).toContain(NOTE_B)
})

test('a bundle whose parts belong to another team installs without them', async ({
  page,
  request,
}) => {
  const { token, auth } = await authenticate(request)
  await resetAssistants(request, auth)
  const run = Date.now().toString(36)
  const slug = `e2e-guest-helper-${run}`
  const skill = `e2e-guest-scenes-${run}`
  const memory = `e2e-guest-memory-${run}`
  // A team id this server has never been in.
  const stranger = randomBytes(16).toString('hex')
  const repo = makeBundleRepo(slug, skill, memory, stranger)
  await addSource(request, auth, repo, `e2e-bundle-guest-${run}`, null)

  const confirm = await startFromTeamPreset(page, token, slug)
  for (const part of [skill, memory]) {
    const row = confirm.getByTestId(`bundle-install-part-${part}`)
    await expect(row).toHaveAttribute('data-status', 'not_included')
    await expect(row).toContainText('Not included · Team members only')
  }
  await expect(confirm.getByTestId('bundle-install-submit')).toHaveText('Install')
  const name = `Guest ${run.slice(-3).replace(/\d/g, 'y')}`
  await confirm.getByTestId('bundle-install-name').fill(name)
  await confirm.getByTestId('bundle-install-submit').click()
  await expect(confirm).toHaveCount(0, { timeout: 30_000 })

  const created = (await listAssistants(request, auth)).find((a) => a.name === name)!
  expect(created, 'the assistant was added').toBeTruthy()
  const skills = await request.get(`/api/assistants/${created.id}/skills`, { headers: auth })
  expect(((await skills.json()) as { resolved: unknown[] }).resolved).toEqual([])
})

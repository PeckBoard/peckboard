import { test, expect, type APIRequestContext, type Page } from '../harness'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Publishing an assistant with its skills and memory (Assistant dialog →
 * Publish…), shared with a team:
 *  - the team is made through the app against the real team hub the
 *    Playwright config starts; its skill source is a local bare git repo
 *    behind a file:// url, linked to the team with Settings → Marketplace →
 *    Installed → Sources → "Belongs to team";
 *  - the wizard defaults the local skill and the memory to that team, lists
 *    every note with the one holding a phone number unticked, checks, and
 *    publishes: the skill, the memory (without the phone note) and the
 *    preset, whose `requires:` lines point at the team, land in the repo.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const HUB = process.env.PECKBOARD_E2E_TEAM_HUB ?? ''
const PLAIN_NOTE = 'The weekly review happens on Friday afternoons.'
const PHONE_NOTE = "Dana's phone is +44 7700 900123."
const JOB = 'You keep the team checklist short and up to date.'

test.skip(!HUB, 'no team hub binary (built by scripts/build-local-release.sh)')

type Auth = { token: string; auth: Record<string, string> }
type AssistantRow = { id: string; name: string; is_default: boolean; session_id: string | null }
type Source = { id: string; kind: string; name: string; team_id?: string | null }

async function authenticate(request: APIRequestContext): Promise<Auth> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  const auth = { Authorization: `Bearer ${token}` }
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-bundle-pub-'))
  const folderRes = await request.post('/api/folders', {
    headers: auth,
    data: { name: `bundle-pub-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  return { token, auth }
}

async function listSources(request: APIRequestContext, auth: Record<string, string>) {
  const res = await request.get('/api/skill-sources', { headers: auth })
  expect(res.ok(), await res.text()).toBeTruthy()
  const body = (await res.json()) as Source[] | { sources: Source[] }
  return Array.isArray(body) ? body : body.sources
}

const git = (cwd: string, ...args: string[]) =>
  execFileSync('git', ['-c', 'user.name=e2e', '-c', 'user.email=e2e@example.invalid', ...args], {
    cwd,
    encoding: 'utf8',
    stdio: 'pipe',
  })

/** An empty team repository (one README commit on `main`). */
function makeTeamRepo(): string {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-bundle-pub-team-'))
  const bare = path.join(root, 'team.git')
  const work = path.join(root, 'work')
  git(root, 'init', '--bare', '--initial-branch=main', bare)
  git(root, 'clone', bare, work)
  writeFileSync(path.join(work, 'README.md'), 'e2e team skills\n')
  git(work, 'checkout', '-B', 'main')
  git(work, 'add', '.')
  git(work, 'commit', '-m', 'init')
  git(work, 'push', 'origin', 'main')
  return bare
}

/** The default assistant with a job, one local skill and two notes (one
 *  with a phone number). */
async function seedAssistant(
  request: APIRequestContext,
  auth: Record<string, string>,
  skill: string,
) {
  const voice = await request.post('/api/voice/session', {
    headers: auth,
    data: { model: 'mock:happy-path' },
  })
  expect(voice.ok(), await voice.text()).toBeTruthy()
  const list = await request.get('/api/assistants', { headers: auth })
  const def = ((await list.json()) as { assistants: AssistantRow[] }).assistants.find(
    (a) => a.is_default,
  )!
  expect(def.session_id).toBeTruthy()
  const patched = await request.patch(`/api/assistants/${def.id}`, {
    headers: auth,
    data: { job: JOB },
  })
  expect(patched.ok(), await patched.text()).toBeTruthy()

  const made = await request.post('/api/skills', {
    headers: auth,
    data: { name: skill, description: 'Keep checklists short', body: 'Write short checklists.' },
  })
  expect(made.ok(), await made.text()).toBeTruthy()
  const row = (await made.json()) as { id: string; version: string }
  const put = await request.put(`/api/assistants/${def.id}/skills`, {
    headers: auth,
    data: { skills: [row.id] },
  })
  expect(put.ok(), await put.text()).toBeTruthy()

  // Only these two notes.
  const mem = await request.get(`/api/sessions/${def.session_id}/memories`, { headers: auth })
  for (const m of ((await mem.json()) as { memories: { id: string }[] }).memories) {
    await request.delete(`/api/sessions/${def.session_id}/memories/${m.id}`, { headers: auth })
  }
  await request.delete(`/api/voice/memory?assistant=${def.id}`, { headers: auth })
  const item = await request.post('/api/memory-items', {
    headers: auth,
    data: {
      name: `${skill}-notes`,
      description: 'Seed notes',
      notes: [
        { category: 'fact', text: PLAIN_NOTE },
        { category: 'fact', text: PHONE_NOTE },
      ],
    },
  })
  expect(item.status(), await item.text()).toBe(201)
  const { id: itemId } = (await item.json()) as { id: string }
  const installed = await request.post(`/api/memory-items/${itemId}/install`, {
    headers: auth,
    data: { assistant_id: def.id },
  })
  expect(installed.ok(), await installed.text()).toBeTruthy()
  // The item itself is not part of what is published.
  await request.delete(`/api/memory-items/${itemId}`, { headers: auth })
  return { def, skillVersion: row.version }
}

async function openPage(page: Page, token: string, url: string) {
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
    localStorage.setItem(
      'peckboard_voice_prefs',
      JSON.stringify({ autoListen: false, thinkingCue: false, thinkingFiller: false }),
    )
  }, token)
  await page.goto(url)
}

test('publish an assistant with its skill and memory to a team', async ({ page, request }) => {
  const { token, auth } = await authenticate(request)
  const run = Date.now().toString(36)
  const skill = `e2e-checklist-${run}`
  const { def, skillVersion } = await seedAssistant(request, auth, skill)

  // A team of this server's own, and a team repository for it.
  const teamName = `Bundle Team ${run}`
  const made = await request.post('/api/teams', {
    headers: auth,
    data: { name: teamName, label: 'e2e server' },
  })
  expect(made.ok(), await made.text()).toBeTruthy()
  const team = (await made.json()) as { id: string; state: string }
  expect(team.state).toBe('member')
  const repo = makeTeamRepo()
  const sourceName = `e2e-bundle-pub-${run}`
  const added = await request.post('/api/skill-sources', {
    headers: auth,
    data: { kind: 'team', name: sourceName, url: `file://${repo}` },
  })
  expect(added.ok(), await added.text()).toBeTruthy()

  // Link it: Sources → Belongs to team.
  await openPage(page, token, '/settings/installed')
  await page.getByTestId('installed-open-sources').click()
  const select = page.getByTestId(`skill-source-team-${sourceName}`)
  await expect(select).toBeVisible()
  await expect(select).toHaveValue('')
  await select.selectOption({ label: teamName })
  await expect(select).toHaveValue(team.id)
  const linked = (await listSources(request, auth)).find((s) => s.name === sourceName)!
  expect(linked.team_id).toBe(team.id)

  // The wizard, from the assistant's dialog.
  await page.goto('/assistant')
  await expect(page.getByTestId('assistant-page')).toBeVisible({ timeout: 10_000 })
  await page.getByTestId('assistant-switcher').click()
  await page.getByTestId('assistant-edit').click()
  const dialog = page.getByTestId('assistant-dialog')
  await dialog.getByTestId('assistant-publish').click()
  const wizard = page.getByTestId('bundle-publish')
  await expect(wizard.getByTestId('bundle-step-where')).toBeVisible()

  // Where: a team, and what it does.
  await wizard.getByTestId('bundle-scope-team').click()
  await wizard.getByTestId('bundle-team').selectOption(team.id)
  await wizard.getByTestId('bundle-summary').fill('Keeps the team checklist tidy')
  await wizard.getByTestId('bundle-publish-next').click()

  // Parts: the local skill and the memory go to the team by default.
  await expect(wizard.getByTestId('bundle-step-parts')).toBeVisible()
  await expect(wizard.getByTestId(`bundle-choice-${skill}-team:${team.id}`)).toHaveAttribute(
    'aria-checked',
    'true',
  )
  await expect(wizard.getByTestId(`bundle-choice-memory-team:${team.id}`)).toHaveAttribute(
    'aria-checked',
    'true',
  )
  // Everyone isn't offered for a team assistant.
  await expect(wizard.getByTestId(`bundle-choice-${skill}-public`)).toHaveCount(0)
  await expect(wizard).toContainText('not part of what is published')

  // For everyone: the notes can go there too, but only when picked.
  await wizard.getByTestId('bundle-publish-back').click()
  await wizard.getByTestId('bundle-scope-public').click()
  await wizard.getByTestId('bundle-publish-next').click()
  const memoryPublic = wizard.getByTestId('bundle-choice-memory-public')
  await expect(memoryPublic).toBeEnabled()
  await expect(memoryPublic).toHaveAttribute('aria-checked', 'false')
  // The only linked team is the default; with several, nothing is guessed.
  const teams = await wizard.locator('[data-testid^="bundle-choice-memory-team:"]').count()
  const fallback = teams > 1 ? 'private' : `team:${team.id}`
  await expect(wizard.getByTestId(`bundle-choice-memory-${fallback}`)).toHaveAttribute(
    'aria-checked',
    'true',
  )
  await wizard.getByTestId('bundle-publish-back').click()
  await wizard.getByTestId('bundle-scope-team').click()
  await wizard.getByTestId('bundle-publish-next').click()
  await wizard.getByTestId('bundle-publish-next').click()

  // Memory: every note, the phone number unticked and saying why.
  await expect(wizard.getByTestId('bundle-step-memory')).toBeVisible()
  const flagged = wizard.locator('[data-flagged="true"]')
  await expect(flagged).toHaveCount(1)
  await expect(flagged).toContainText(PHONE_NOTE)
  await expect(flagged).toContainText('Phone number')
  await expect(flagged.locator('input[type="checkbox"]')).not.toBeChecked()
  const plain = wizard.locator('.memory-export-row', { hasText: PLAIN_NOTE })
  await expect(plain.locator('input[type="checkbox"]')).toBeChecked()
  await wizard.getByTestId('bundle-publish-next').click()

  // Check: who gets what, no problems, then publish.
  await expect(wizard.getByTestId('bundle-check-ok')).toBeVisible({ timeout: 30_000 })
  const summary = wizard.getByTestId('bundle-check-summary')
  await expect(summary).toContainText(teamName)
  await expect(summary).toContainText(skill)
  await expect(summary).toContainText('Memory (1 note)')
  await wizard.getByTestId('bundle-check-read').locator('summary').click()
  await expect(wizard.getByTestId('bundle-check-read')).toContainText(JOB)
  await expect(wizard.getByTestId('bundle-check-read')).toContainText('Write short checklists.')
  await wizard.getByTestId('bundle-publish-submit').click()
  await expect(wizard.getByTestId('bundle-publish-done')).toContainText(teamName, {
    timeout: 30_000,
  })
  await expect(wizard.getByTestId('bundle-publish-published')).toContainText(skill)

  // What landed in the team repository.
  const files = git(repo, 'ls-tree', '-r', '--name-only', 'main').split('\n')
  const skillDoc = git(repo, 'show', `main:skills/${skill}/${skillVersion}/SKILL.md`)
  expect(skillDoc).toContain('Write short checklists.')
  const memoryPath = files.find((f) => f.startsWith('memory/') && f.endsWith('/MEMORY.md'))!
  expect(memoryPath, files.join('\n')).toBeTruthy()
  const memoryDoc = git(repo, 'show', `main:${memoryPath}`)
  expect(memoryDoc).toContain(PLAIN_NOTE)
  expect(memoryDoc).not.toContain('7700')
  const presetPath = files.find((f) => f.startsWith('assistants/') && f.endsWith('ASSISTANT.md'))!
  expect(presetPath, files.join('\n')).toBeTruthy()
  const presetDoc = git(repo, 'show', `main:${presetPath}`)
  expect(presetDoc).toContain(JOB)
  expect(presetDoc).toContain(`skill ${skill} ${skillVersion} team:${team.id}`)
  expect(presetDoc).toMatch(new RegExp(`memory \\S+-memory \\S+ team:${team.id}`))
  expect(presetDoc).toContain('Keeps the team checklist tidy')

  await wizard.getByTestId('bundle-publish-close').click()
  await expect(wizard).toHaveCount(0)
  // Leave the default assistant without the run's skill for other specs.
  await request.put(`/api/assistants/${def.id}/skills`, { headers: auth, data: { skills: [] } })
})

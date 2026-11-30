import { test, expect, type APIRequestContext, type Page } from '../harness'
import { createServer, type Server } from 'node:http'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Assistant presets — the "Start from" gallery of the Add assistant dialog,
 * beyond the built-ins:
 *  - "Save as preset…" keeps the job being written as a private preset; it
 *    joins Start from with a "Private" tag at once, and an assistant made
 *    from it gets that job and records the preset;
 *  - a private preset is edited and deleted from the preset browser (Mine);
 *  - the Team and Public tabs list catalog presets (a team repository is a
 *    local bare git repo behind a file:// url; the public catalog is a stub
 *    on the port the server's PECKBOARD_SKILLS_INDEX_URL points at, the same
 *    one skills.spec.ts uses); a job can be read before it is used, and
 *    "Use" adds the preset to the gallery and fills the form;
 *  - a private preset is shared with a team repository and lands in it.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const STUB_PORT = Number(process.env.PECKBOARD_E2E_SKILLS_PORT ?? '4447')

const PUBLIC_SLUG = 'release-manager'
const PUBLIC_JOB = 'You look after releases.'
const TEAM_SLUG = 'standup-host'
const TEAM_JOB = 'You run the morning standup and keep it short.'

function assistantDoc(slug: string, title: string, name: string, job: string): string {
  return [
    '---',
    `name: ${slug}`,
    `description: ${title} for the e2e catalog`,
    'version: 1.0.0',
    'tags: []',
    'groups: []',
    'kind: assistant',
    '---',
    '---',
    `title: ${title}`,
    `assistant_name: ${name}`,
    'color: "#10b981"',
    '---',
    job,
    '',
  ].join('\n')
}

const PUBLIC_INDEX = {
  schema: 1,
  skills: [
    {
      name: PUBLIC_SLUG,
      description: 'Keeps the release train moving',
      tags: [],
      groups: [],
      versions: ['1.0.0'],
      latest: '1.0.0',
      title: 'Release Manager',
      assistant_name: 'Rel',
      color: '#10b981',
      author: 'alice',
    },
  ],
  groups: [],
}

/** The public catalog: an empty skills index (the source's own URL) and the
 *  presets next to it under `assistants/`. */
function startPublicStub(): Promise<Server> {
  const server = createServer((req, res) => {
    const url = (req.url ?? '/').split('?')[0]
    if (url.endsWith('/assistants/index.json')) {
      res.setHeader('Content-Type', 'application/json')
      res.end(JSON.stringify(PUBLIC_INDEX))
      return
    }
    if (url.endsWith('/index.json')) {
      res.setHeader('Content-Type', 'application/json')
      res.end(JSON.stringify({ schema: 1, skills: [], groups: [] }))
      return
    }
    if (url.endsWith(`/assistants/${PUBLIC_SLUG}/1.0.0/ASSISTANT.md`)) {
      res.setHeader('Content-Type', 'text/markdown')
      res.end(assistantDoc(PUBLIC_SLUG, 'Release Manager', 'Rel', PUBLIC_JOB))
      return
    }
    res.statusCode = 404
    res.end('not found')
  })
  return new Promise((resolve) => server.listen(STUB_PORT, '127.0.0.1', () => resolve(server)))
}

type Auth = { token: string; auth: Record<string, string> }

async function authenticate(request: APIRequestContext): Promise<Auth> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  const auth = { Authorization: `Bearer ${token}` }
  // An assistant's voice session needs a folder to live in.
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-presets-'))
  const folderRes = await request.post('/api/folders', {
    headers: auth,
    data: { name: `presets-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  return { token, auth }
}

type Preset = { id: string; slug: string | null; title: string; job: string | null }
type AssistantRow = {
  id: string
  name: string
  job: string
  is_default: boolean
  template: string | null
}

async function listAssistants(request: APIRequestContext, auth: Record<string, string>) {
  const res = await request.get('/api/assistants', { headers: auth })
  expect(res.ok()).toBeTruthy()
  return ((await res.json()) as { assistants: AssistantRow[] }).assistants
}

/** Only the default assistant and no presets of this install's own, so the
 *  assistant limit and leftovers of an earlier run can't get in the way. */
async function resetState(request: APIRequestContext, auth: Record<string, string>) {
  const voice = await request.post('/api/voice/session', {
    headers: auth,
    data: { model: 'mock:happy-path' },
  })
  expect(voice.ok(), await voice.text()).toBeTruthy()
  for (const a of await listAssistants(request, auth)) {
    if (!a.is_default) await request.delete(`/api/assistants/${a.id}`, { headers: auth })
  }
  const res = await request.get('/api/assistant-presets', { headers: auth })
  expect(res.ok(), await res.text()).toBeTruthy()
  for (const p of ((await res.json()) as { presets: Preset[] }).presets) {
    await request.delete(`/api/assistant-presets/${p.id}`, { headers: auth })
  }
  // Team sources of an earlier attempt publish the same slug: one row each
  // would make the row test ids ambiguous.
  for (const s of await listSources(request, auth)) {
    if (s.name.startsWith('e2e-preset-team-')) {
      await request.delete(`/api/skill-sources/${s.id}`, { headers: auth })
    }
  }
}

async function createPreset(
  request: APIRequestContext,
  auth: Record<string, string>,
  title: string,
  job: string,
): Promise<Preset> {
  const res = await request.post('/api/assistant-presets', {
    headers: auth,
    data: { title, summary: 'Made by the e2e spec', name: 'Pip', color: '#8b5cf6', job },
  })
  expect(res.status(), await res.text()).toBe(201)
  return (await res.json()) as Preset
}

type Source = { id: string; kind: string; name: string }

async function listSources(request: APIRequestContext, auth: Record<string, string>) {
  const res = await request.get('/api/skill-sources', { headers: auth })
  expect(res.ok(), `list sources failed: ${await res.text()}`).toBeTruthy()
  const body = (await res.json()) as Source[] | { sources: Source[] }
  return Array.isArray(body) ? body : body.sources
}

/** A team repository the server can clone and push to: a bare origin
 *  seeded with one preset on `main`. */
function makeTeamRepo(): string {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-presets-team-'))
  const bare = path.join(root, 'team.git')
  const work = path.join(root, 'work')
  const git = (cwd: string, ...args: string[]) =>
    execFileSync('git', ['-c', 'user.name=e2e', '-c', 'user.email=e2e@example.invalid', ...args], {
      cwd,
      stdio: 'pipe',
    })
  git(root, 'init', '--bare', '--initial-branch=main', bare)
  git(root, 'clone', bare, work)
  const dir = path.join(work, 'assistants', TEAM_SLUG, '1.0.0')
  mkdirSync(dir, { recursive: true })
  writeFileSync(
    path.join(dir, 'ASSISTANT.md'),
    assistantDoc(TEAM_SLUG, 'Standup Host', 'Sam', TEAM_JOB),
  )
  git(work, 'checkout', '-B', 'main')
  git(work, 'add', '.')
  git(work, 'commit', '-m', 'init')
  git(work, 'push', 'origin', 'main')
  return bare
}

/** Adds a team source on a fresh repository and syncs it, so its clone (and
 *  the preset in it) is there before the UI reads it. */
async function addTeamSource(request: APIRequestContext, auth: Record<string, string>) {
  const repo = makeTeamRepo()
  const name = `e2e-preset-team-${Date.now()}`
  const res = await request.post('/api/skill-sources', {
    headers: auth,
    data: { kind: 'team', name, url: `file://${repo}` },
  })
  expect(res.ok(), `add team source failed: ${await res.text()}`).toBeTruthy()
  const source = (await listSources(request, auth)).find((s) => s.name === name)!
  const sync = await request.post(`/api/skill-sources/${source.id}/sync`, { headers: auth })
  expect(sync.ok(), `team sync failed: ${await sync.text()}`).toBeTruthy()
  return { repo, name, id: source.id }
}

async function openAddDialog(page: Page, token: string) {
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
  const dialog = page.getByTestId('assistant-dialog')
  await expect(dialog).toBeVisible()
  return dialog
}

async function openBrowser(page: Page) {
  await page.getByTestId('assistant-presets-browse').click()
  const browser = page.getByTestId('assistant-preset-browser')
  await expect(browser).toBeVisible()
  return browser
}

async function rowMenu(page: Page, key: string) {
  const row = page.locator('.list-view-row', {
    has: page.getByTestId(`assistant-preset-row-${key}`),
  })
  await row.locator('.list-view-menu').click()
}

test.describe('assistant presets', () => {
  let stub: Server

  test.beforeAll(async ({ request }) => {
    stub = await startPublicStub()
    // The public source was seeded at boot, before this stub listened.
    const { auth } = await authenticate(request)
    const pub = (await listSources(request, auth)).find((s) => s.kind === 'public')
    expect(pub, 'public skill source seeded at boot').toBeTruthy()
    await request.post(`/api/skill-sources/${pub!.id}/sync`, { headers: auth })
  })

  test.afterAll(async () => {
    stub.closeAllConnections()
    await new Promise<void>((resolve) => stub.close(() => resolve()))
  })

  test('save a job as a preset, then start a new assistant from it', async ({ request, page }) => {
    const { token, auth } = await authenticate(request)
    await resetState(request, auth)
    const job = `You keep the e2e garden tidy, run ${Date.now()}.`

    const dialog = await openAddDialog(page, token)
    // No job yet: the action is off and says why.
    await expect(dialog.getByTestId('assistant-save-preset')).toBeDisabled()
    await expect(dialog.getByTestId('assistant-save-preset-reason')).toHaveText('Write a job first')
    await dialog.getByTestId('assistant-name').fill('Gardy')
    await dialog.getByTestId('assistant-job').fill(job)
    await dialog.getByTestId('assistant-save-preset').click()

    const editor = page.getByTestId('assistant-preset-editor')
    await expect(editor).toBeVisible()
    // Prefilled from the form.
    await expect(editor.getByTestId('assistant-preset-name')).toHaveValue('Gardy')
    await expect(editor.getByTestId('assistant-preset-job')).toHaveValue(job)
    // A title is required, and the field says so.
    await editor.getByTestId('assistant-preset-save').click()
    await expect(editor.getByTestId('assistant-preset-title-error')).toBeVisible()
    await editor.getByTestId('assistant-preset-title').fill('Gardener')
    await editor.getByTestId('assistant-preset-summary').fill('Keeps things tidy')
    await editor.getByTestId('assistant-preset-save').click()
    await expect(editor).toHaveCount(0)
    await expect(dialog.getByTestId('assistant-save-preset-done')).toContainText('Gardener')

    // It is in Start from at once, tagged Private.
    const presets = (await (
      await request.get('/api/assistant-presets', { headers: auth })
    ).json()) as {
      presets: Preset[]
    }
    const saved = presets.presets.find((p) => p.title === 'Gardener')!
    expect(saved, 'the preset was saved').toBeTruthy()
    const card = dialog.getByTestId(`assistant-template-${saved.id}`)
    await expect(card).toBeVisible()
    await expect(dialog.getByTestId(`assistant-template-origin-${saved.id}`)).toHaveText('Private')
    await page.keyboard.press('Escape')
    await expect(dialog).toHaveCount(0)

    // A new assistant made from it has its job and records it.
    const again = await openAddDialog(page, token)
    await again.getByTestId(`assistant-template-${saved.id}`).click()
    await expect(again.getByTestId('assistant-job')).toHaveValue(job)
    await expect(again.getByTestId('assistant-name')).toHaveValue('Gardy')
    await again.getByTestId('assistant-save').click()
    await expect(again).toHaveCount(0)
    const made = (await listAssistants(request, auth)).find((a) => a.name === 'Gardy')!
    expect(made.job).toBe(job)
    expect(made.template).toBe(saved.slug)
  })

  test('edit and delete a private preset from the browser', async ({ request, page }) => {
    const { token, auth } = await authenticate(request)
    await resetState(request, auth)
    const preset = await createPreset(request, auth, 'Note Taker', 'You take the notes.')
    const key = preset.slug ?? preset.id

    const dialog = await openAddDialog(page, token)
    const browser = await openBrowser(page)
    await expect(browser.getByTestId('assistant-preset-tab-mine')).toHaveAttribute(
      'aria-selected',
      'true',
    )
    await browser.getByTestId(`assistant-preset-row-${key}`).click()
    const detail = page.getByTestId('assistant-preset-detail')
    await expect(detail.getByTestId('assistant-preset-detail-job')).toHaveText(
      'You take the notes.',
    )
    await detail.getByTestId('assistant-preset-detail-edit').click()

    const editor = page.getByTestId('assistant-preset-editor')
    await expect(editor.getByTestId('assistant-preset-title')).toHaveValue('Note Taker')
    await editor.getByTestId('assistant-preset-title').fill('Minute Keeper')
    await editor.getByTestId('assistant-preset-job').fill('You keep the minutes.')
    await editor.getByTestId('assistant-preset-save').click()
    await expect(editor).toHaveCount(0)
    await expect(browser.getByTestId(`assistant-preset-row-${key}`)).toContainText('Minute Keeper')
    // The gallery behind the browser follows.
    await expect(dialog.getByTestId(`assistant-template-${preset.id}`)).toContainText(
      'Minute Keeper',
    )

    // Delete asks first.
    await rowMenu(page, key)
    await page.getByTestId(`assistant-preset-delete-${key}`).click()
    const confirm = page.getByTestId('assistant-preset-delete-confirm')
    await expect(confirm).toContainText('Minute Keeper')
    await confirm.getByTestId('confirm-dialog-confirm').click()
    await expect(confirm).toHaveCount(0)
    await expect(browser.getByTestId(`assistant-preset-row-${key}`)).toHaveCount(0)
    await expect(browser.getByTestId('assistant-preset-empty')).toBeVisible()
    await expect(dialog.getByTestId(`assistant-template-${preset.id}`)).toHaveCount(0)
  })

  test('browse the team and public catalogs, read a job, and use a preset', async ({
    request,
    page,
  }) => {
    const { token, auth } = await authenticate(request)
    await resetState(request, auth)
    const team = await addTeamSource(request, auth)

    const dialog = await openAddDialog(page, token)
    const browser = await openBrowser(page)

    // Team: the repository's preset, with its source; read its job first.
    await browser.getByTestId('assistant-preset-tab-team').click()
    const teamRow = browser.getByTestId(`assistant-preset-row-${TEAM_SLUG}`)
    await expect(teamRow).toBeVisible()
    await expect(
      browser.locator('.list-view-row', {
        has: page.getByTestId(`assistant-preset-row-${TEAM_SLUG}`),
      }),
    ).toContainText(team.name)
    await teamRow.click()
    const detail = page.getByTestId('assistant-preset-detail')
    await expect(detail.getByTestId('assistant-preset-detail-job')).toHaveText(TEAM_JOB)
    await page.keyboard.press('Escape')
    await expect(detail).toHaveCount(0)

    // Public: by its author; Use adds it, fills the form and closes.
    await browser.getByTestId('assistant-preset-tab-public').click()
    const pubRow = browser.getByTestId(`assistant-preset-row-${PUBLIC_SLUG}`)
    await expect(pubRow).toBeVisible()
    // `has` is resolved inside each row, so it takes a page-rooted locator.
    await expect(
      browser.locator('.list-view-row', {
        has: page.getByTestId(`assistant-preset-row-${PUBLIC_SLUG}`),
      }),
    ).toContainText('by alice')
    // A search that matches nothing says so.
    await browser.getByTestId('assistant-preset-search').fill('zzz-no-such-preset')
    await expect(browser.getByTestId('assistant-preset-nomatch')).toBeVisible()
    await browser.getByTestId('assistant-preset-search').fill('release')
    await pubRow.click()
    await expect(detail.getByTestId('assistant-preset-detail-job')).toHaveText(PUBLIC_JOB)
    await detail.getByTestId('assistant-preset-detail-use').click()
    await expect(browser).toHaveCount(0)
    await expect(dialog.getByTestId('assistant-job')).toHaveValue(PUBLIC_JOB)
    await expect(dialog.getByTestId('assistant-name')).toHaveValue('Rel')

    // It is in the gallery now, tagged Public, and the catalog says so.
    const added = (
      (await (await request.get('/api/assistant-presets', { headers: auth })).json()) as {
        presets: Preset[]
      }
    ).presets.find((p) => p.slug === PUBLIC_SLUG)!
    expect(added, 'the public preset was added').toBeTruthy()
    await expect(dialog.getByTestId(`assistant-template-origin-${added.id}`)).toHaveText('Public')
    const again = await openBrowser(page)
    await again.getByTestId('assistant-preset-tab-public').click()
    await expect(again.getByTestId(`assistant-preset-added-${PUBLIC_SLUG}`)).toBeVisible()
    await again.getByTestId('assistant-preset-tab-mine').click()
    await expect(again.getByTestId(`assistant-preset-row-${PUBLIC_SLUG}`)).toBeVisible()
    await page.keyboard.press('Escape')

    // Saving the assistant records the preset's slug.
    await dialog.getByTestId('assistant-save').click()
    await expect(dialog).toHaveCount(0)
    const made = (await listAssistants(request, auth)).find((a) => a.name === 'Rel')!
    expect(made.template).toBe(PUBLIC_SLUG)
    expect(made.job).toBe(PUBLIC_JOB)
  })

  test('share a private preset with a team repository', async ({ request, page }) => {
    const { token, auth } = await authenticate(request)
    await resetState(request, auth)
    const team = await addTeamSource(request, auth)
    const preset = await createPreset(request, auth, 'Changelog Writer', 'You write the changelog.')
    const key = preset.slug ?? preset.id

    await openAddDialog(page, token)
    const browser = await openBrowser(page)
    await rowMenu(page, key)
    await page.getByTestId(`assistant-preset-share-${key}`).click()

    const modal = page.getByTestId('assistant-preset-share-modal')
    await expect(modal).toContainText('Share Changelog Writer')
    await modal
      .getByTestId('assistant-preset-share-target')
      .selectOption({ label: `${team.name} (team)` })
    await modal.getByTestId('assistant-preset-share-submit').click()
    const result = modal.getByTestId('assistant-preset-share-result')
    await expect(result).toContainText(`Shared with ${team.name}.`)
    const repoPath = (await result.locator('code').textContent())!.trim()
    expect(repoPath).toContain(`assistants/${preset.slug}/`)
    const pushed = execFileSync('git', ['--git-dir', team.repo, 'show', `main:${repoPath}`], {
      encoding: 'utf8',
    })
    expect(pushed).toContain('You write the changelog.')
    await modal.getByTestId('assistant-preset-share-close').click()
    await expect(modal).toHaveCount(0)
    await expect(browser).toBeVisible()
  })
})

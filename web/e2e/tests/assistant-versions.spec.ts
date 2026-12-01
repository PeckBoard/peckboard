import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Versions of an assistant installed from a preset (Assistant dialog →
 * Versions), with a private preset so no hub is needed:
 *  - a newer version shows a banner; the review keeps the job edited here,
 *    adds only the new note, and leaves a kept copy behind;
 *  - deleting asks for the name and keeps the memory as a private memory
 *    item unless told otherwise.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const OLD_NOTE = 'The garden lights are called the path pair.'
const NEW_NOTE = 'Sunset scenes start twenty minutes early.'
const MY_JOB = 'Never wake anyone before half past seven.'

type Auth = { token: string; auth: Record<string, string> }
type AssistantRow = {
  id: string
  name: string
  job: string
  is_default: boolean
  session_id: string | null
  update_available?: string | null
}

async function authenticate(request: APIRequestContext): Promise<Auth> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  const auth = { Authorization: `Bearer ${token}` }
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-versions-'))
  const folderRes = await request.post('/api/folders', {
    headers: auth,
    data: { name: `versions-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  const voice = await request.post('/api/voice/session', {
    headers: auth,
    data: { model: 'mock:happy-path' },
  })
  expect(voice.ok(), await voice.text()).toBeTruthy()
  return { token, auth }
}

async function roster(request: APIRequestContext, auth: Record<string, string>) {
  const res = await request.get('/api/assistants', { headers: auth })
  expect(res.ok(), await res.text()).toBeTruthy()
  return ((await res.json()) as { assistants: AssistantRow[] }).assistants
}

async function publish(
  request: APIRequestContext,
  auth: Record<string, string>,
  id: string,
  note: string,
  changes: string[],
) {
  const res = await request.post(`/api/assistants/${id}/publish`, {
    headers: auth,
    data: {
      scope: 'private',
      summary: 'Looks after the house',
      skills: [],
      memory: { scope: 'private', notes: [{ category: 'fact', text: note }] },
      changes,
    },
  })
  expect(res.ok(), await res.text()).toBeTruthy()
  return ((await res.json()) as { preset: { name: string; version: string } }).preset
}

/** A publisher assistant, its private preset, and an assistant installed
 *  from it. */
async function seed(request: APIRequestContext, auth: Record<string, string>, tag: string) {
  const made = await request.post('/api/assistants', {
    headers: auth,
    data: { name: `Maker ${tag}`, job: 'You look after the house.' },
  })
  expect(made.ok(), await made.text()).toBeTruthy()
  const maker = (await made.json()) as AssistantRow
  const preset = await publish(request, auth, maker.id, OLD_NOTE, [])
  const name = `Quill ${tag}`
  const installed = await request.post('/api/assistant-presets/install', {
    headers: auth,
    data: {
      source_id: null,
      name: preset.name,
      version: preset.version,
      assistant_name: name,
      choices: {},
    },
  })
  expect(installed.ok(), await installed.text()).toBeTruthy()
  const { assistant_id } = (await installed.json()) as { assistant_id: string }
  return { maker, preset, name, id: assistant_id }
}

async function cleanUp(request: APIRequestContext, auth: Record<string, string>, ids: string[]) {
  for (const id of ids) await request.delete(`/api/assistants/${id}`, { headers: auth })
}

/** The Assistant page, talking to `name`, with its edit dialog open. */
async function openDialog(page: Page, token: string, name: string) {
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
  await page.getByTestId(`assistant-switch-${name}`).click()
  await expect(page.getByTestId('assistant-switcher-name')).toHaveText(name)
  await page.getByTestId('assistant-switcher').click()
  await page.getByTestId('assistant-edit').click()
  const dialog = page.getByTestId('assistant-dialog')
  await expect(dialog).toBeVisible()
  return dialog
}

test('update from the banner keeps my job, adds the new note and keeps a copy', async ({
  page,
  request,
}) => {
  const { token, auth } = await authenticate(request)
  const { maker, name, id } = await seed(request, auth, `u${Date.now() % 100000}`)

  // My edit here, then a newer version of the preset.
  const edited = await request.patch(`/api/assistants/${id}`, {
    headers: auth,
    data: { job: MY_JOB },
  })
  expect(edited.ok(), await edited.text()).toBeTruthy()
  const patched = await request.patch(`/api/assistants/${maker.id}`, {
    headers: auth,
    data: { job: 'You look after the house and check sunset times.' },
  })
  expect(patched.ok(), await patched.text()).toBeTruthy()
  const next = await publish(request, auth, maker.id, NEW_NOTE, [])

  const dialog = await openDialog(page, token, name)
  await dialog.getByTestId('assistant-tab-versions').click()
  await expect(dialog.getByTestId('assistant-versions-installed')).toContainText('edited here')
  await expect(dialog.getByTestId('assistant-update-banner')).toContainText(next.version)
  await expect(dialog.getByTestId(`assistant-version-switch-${next.version}`)).toHaveText('Review')
  await dialog.getByTestId('assistant-update-review').click()

  const update = page.getByTestId('assistant-update')
  await expect(update.getByTestId('assistant-update-job')).toHaveValue('mine')
  await expect(update.getByTestId('assistant-update-job-diff')).toContainText('sunset times')
  await expect(update).toContainText(NEW_NOTE)
  await update.getByTestId('assistant-update-apply').click()
  await expect(update).toBeHidden()

  await expect(dialog.getByTestId('assistant-versions-done')).toContainText(next.version)
  await expect(dialog.getByTestId('assistant-versions-installed')).toContainText(next.version)
  await expect(dialog.getByTestId('assistant-update-banner')).toHaveCount(0)
  await expect(dialog.getByTestId('assistant-backup')).toHaveCount(1)

  const row = (await roster(request, auth)).find((a) => a.id === id)!
  expect(row.job).toBe(MY_JOB)
  const mem = await request.get(`/api/sessions/${row.session_id}/memories`, { headers: auth })
  const notes = ((await mem.json()) as { memories: { content: string }[] }).memories.map(
    (m) => m.content,
  )
  expect(notes).toEqual(expect.arrayContaining([OLD_NOTE, NEW_NOTE]))

  // The wizard starts from the last publish.
  await cleanUp(request, auth, [id])
  await page.goto('/assistant')
  const makerDialog = await openDialog(page, token, maker.name)
  await makerDialog.getByTestId('assistant-tab-versions').click()
  await makerDialog.getByTestId('assistant-publish-version').click()
  const wizard = page.getByTestId('bundle-publish')
  // Private: no changelog is kept, so none is asked for.
  await expect(wizard.getByTestId('bundle-changes')).toHaveCount(0)
  await expect(wizard.getByTestId('bundle-summary')).toHaveValue('Looks after the house')
  await cleanUp(request, auth, [maker.id])
})

test('delete asks for the name and keeps the memory as a private item', async ({
  page,
  request,
}) => {
  const { token, auth } = await authenticate(request)
  const { maker, name, id } = await seed(request, auth, `d${Date.now() % 100000}`)

  const dialog = await openDialog(page, token, name)
  await dialog.getByTestId('assistant-delete').click()
  const confirm = page.getByTestId('assistant-delete-confirm')
  await expect(confirm).toContainText(`Delete ${name}?`)
  await expect(confirm.getByTestId('assistant-delete-memory')).not.toBeChecked()
  const go = confirm.getByTestId('confirm-dialog-confirm')
  await expect(go).toBeDisabled()
  await confirm.getByTestId('assistant-delete-name').fill(name)
  await go.click()
  await expect(confirm).toBeHidden()
  await expect(page.getByTestId('assistant-page-notice-voice')).toContainText(
    'Its memory is kept as',
  )

  expect((await roster(request, auth)).some((a) => a.id === id)).toBe(false)
  const items = await request.get('/api/memory-items', { headers: auth })
  expect(await items.text()).toContain(`${name} memory`)
  await cleanUp(request, auth, [maker.id])
})

import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Skills and memory on an assistant (Assistant dialog → Skills / Memory):
 *  - a skill is attached from the searchable picker of installed skills,
 *    shows with its Private tag, is what `GET /api/assistants/{id}/skills`
 *    returns, and is removed again;
 *  - notes installed from a memory item show in the Memory tab, and Export
 *    lists every note with the one holding a phone number flagged and
 *    unticked, so the saved memory item leaves it out.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const SKILL = 'e2e-plain-words'
const ITEM = 'e2e-home-notes'
const PLAIN_NOTE = 'Living room lights are three bulbs called sofa, window and shelf.'
const PHONE_NOTE = "Dana's phone is +44 7700 900123."

type Auth = { token: string; auth: Record<string, string> }
type AssistantRow = { id: string; name: string; is_default: boolean; session_id: string | null }

async function authenticate(request: APIRequestContext): Promise<Auth> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  const auth = { Authorization: `Bearer ${token}` }
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-bundles-'))
  const folderRes = await request.post('/api/folders', {
    headers: auth,
    data: { name: `bundles-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  return { token, auth }
}

/** The default assistant with a conversation, no skills, no notes, no
 *  memory items and the e2e skill installed. */
async function resetState(request: APIRequestContext, auth: Record<string, string>) {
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
  const put = await request.put(`/api/assistants/${def.id}/skills`, {
    headers: auth,
    data: { skills: [] },
  })
  expect(put.ok(), await put.text()).toBeTruthy()
  const mem = await request.get(`/api/sessions/${def.session_id}/memories`, { headers: auth })
  for (const m of ((await mem.json()) as { memories: { id: string }[] }).memories) {
    await request.delete(`/api/sessions/${def.session_id}/memories/${m.id}`, { headers: auth })
  }
  await request.delete(`/api/voice/memory?assistant=${def.id}`, { headers: auth })
  const items = await request.get('/api/memory-items', { headers: auth })
  for (const i of ((await items.json()) as { items: { id: string }[] }).items) {
    await request.delete(`/api/memory-items/${i.id}`, { headers: auth })
  }
  const skills = await request.get('/api/skills', { headers: auth })
  const body = (await skills.json()) as { skills?: { id: string; name: string }[] }
  if (!(body.skills ?? []).some((s) => s.name === SKILL)) {
    const made = await request.post('/api/skills', {
      headers: auth,
      data: { name: SKILL, description: 'Write in plain words', body: 'Write plainly.' },
    })
    expect(made.ok(), await made.text()).toBeTruthy()
  }
  return def
}

async function openEdit(page: Page, token: string) {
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
  await page.getByTestId('assistant-edit').click()
  const dialog = page.getByTestId('assistant-dialog')
  await expect(dialog).toBeVisible()
  return dialog
}

test('a skill is attached to an assistant from its installed skills', async ({ page, request }) => {
  const { token, auth } = await authenticate(request)
  const def = await resetState(request, auth)

  const dialog = await openEdit(page, token)
  await dialog.getByTestId('assistant-tab-skills').click()
  await expect(dialog.getByTestId('assistant-skills-empty')).toBeVisible()
  await dialog.getByTestId('assistant-skill-add').click()
  await page.getByTestId('assistant-skill-add-search').fill('plain')
  await page.getByTestId(`assistant-skill-add-option-${SKILL}`).click()

  const row = dialog.getByTestId(`assistant-skill-${SKILL}`)
  await expect(row).toBeVisible()
  await expect(row).toContainText('Private')
  await expect(dialog.getByTestId('assistant-tab-skills')).toContainText('1')

  // Saved on the assistant's conversation.
  const res = await request.get(`/api/assistants/${def.id}/skills`, { headers: auth })
  const saved = (await res.json()) as { skills: string[]; resolved: { name: string }[] }
  expect(saved.resolved.map((s) => s.name)).toEqual([SKILL])

  // The memory summary sends you to the Memory tab.
  await dialog.getByTestId('assistant-memory-open').click()
  await expect(dialog.getByTestId('assistant-memory-tab')).toBeVisible()
  await dialog.getByTestId('assistant-tab-skills').click()

  await dialog.getByTestId(`assistant-skill-remove-${SKILL}`).click()
  await expect(dialog.getByTestId('assistant-skills-empty')).toBeVisible()
  const after = await request.get(`/api/assistants/${def.id}/skills`, { headers: auth })
  expect(((await after.json()) as { skills: string[] }).skills).toEqual([])
})

test('exporting memory leaves a note with a phone number unticked', async ({ page, request }) => {
  const { token, auth } = await authenticate(request)
  const def = await resetState(request, auth)

  // Notes installed from a memory item: they never expire and carry where
  // they came from.
  const made = await request.post('/api/memory-items', {
    headers: auth,
    data: {
      name: ITEM,
      description: 'How the house is set up',
      notes: [
        { category: 'fact', text: PLAIN_NOTE },
        { category: 'fact', text: PHONE_NOTE },
      ],
    },
  })
  expect(made.status(), await made.text()).toBe(201)
  const item = (await made.json()) as { id: string }
  const installed = await request.post(`/api/memory-items/${item.id}/install`, {
    headers: auth,
    data: { assistant_id: def.id },
  })
  expect(installed.ok(), await installed.text()).toBeTruthy()
  expect(((await installed.json()) as { added: number }).added).toBe(2)

  const dialog = await openEdit(page, token)
  await dialog.getByTestId('assistant-tab-memory').click()
  const list = dialog.getByTestId('assistant-memory-list')
  await expect(list).toContainText(PLAIN_NOTE)
  await expect(list).toContainText(PHONE_NOTE)

  await dialog.getByTestId('assistant-memory-export').click()
  const exportDialog = page.getByTestId('memory-export-dialog')
  await expect(exportDialog).toBeVisible()
  const flagged = exportDialog.locator('[data-flagged="true"]')
  await expect(flagged).toHaveCount(1)
  await expect(flagged).toContainText(PHONE_NOTE)
  await expect(flagged).toContainText('Phone number')
  await expect(flagged.locator('input[type="checkbox"]')).not.toBeChecked()
  const plain = exportDialog.locator('.memory-export-row', { hasText: PLAIN_NOTE })
  await expect(plain.locator('input[type="checkbox"]')).toBeChecked()
  await expect(exportDialog.getByTestId('memory-export-reason')).toContainText('1 note left out')

  await exportDialog.getByTestId('memory-export-title').fill('Home basics')
  await exportDialog.getByTestId('memory-export-save').click()
  await expect(exportDialog.getByTestId('memory-export-done')).toContainText('1 note')

  const items = await request.get('/api/memory-items', { headers: auth })
  const all = (await items.json()) as {
    items: { title: string; notes: { text: string }[] }[]
  }
  const exported = all.items.find((i) => i.title === 'Home basics')!
  expect(exported.notes.map((n) => n.text)).toEqual([PLAIN_NOTE])
})

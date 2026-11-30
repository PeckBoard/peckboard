import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Several named assistants on the Assistant page (`/assistant`):
 *  - the page starts on the default assistant, shown in the switcher chip;
 *  - "Add assistant…" opens a dialog with ready-made jobs; a template fills
 *    the name and job, and the new assistant becomes the one talked to,
 *    with its own voice session;
 *  - a name already in use is refused at the field, before saving;
 *  - switching back and forth asks the server for that assistant's topics;
 *  - an assistant can be renamed and deleted; deleting returns to the
 *    default one, which itself cannot be deleted;
 *  - a switch that fails leaves the user on the previous assistant, says
 *    so, and what is typed next goes to that previous assistant;
 *  - an assistant deleted elsewhere while it is being talked to: the page
 *    moves to the default one and says so;
 *  - a name the matcher listens for ("Team") or one that sounds like
 *    another assistant's ("No-va" next to "Nova") is refused at the field.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

interface AssistantRow {
  id: string
  name: string
  job: string
  is_default: boolean
  session_id: string | null
  template: string | null
}

async function authenticate(request: APIRequestContext) {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  const authHeader = { Authorization: `Bearer ${token}` }
  // A voice session needs a folder to live in.
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-assistants-'))
  const folderRes = await request.post('/api/folders', {
    headers: authHeader,
    data: { name: `assistants-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  return { token, authHeader }
}

async function listAssistants(
  request: APIRequestContext,
  authHeader: Record<string, string>,
): Promise<AssistantRow[]> {
  const res = await request.get('/api/assistants', { headers: authHeader })
  expect(res.ok()).toBeTruthy()
  return ((await res.json()) as { assistants: AssistantRow[] }).assistants
}

async function openMenu(page: Page) {
  await page.getByTestId('assistant-switcher').click()
}
/** The default assistant on `model`, and no other assistant but a fresh
 *  "Nova". Returns both, and the default's voice session. */
async function defaultAndNova(
  request: APIRequestContext,
  authHeader: Record<string, string>,
  model: string,
) {
  const first = await request.post('/api/voice/session', { headers: authHeader, data: { model } })
  expect(first.ok(), await first.text()).toBeTruthy()
  const defaultSession = ((await first.json()) as { session_id: string }).session_id
  for (const a of await listAssistants(request, authHeader)) {
    if (!a.is_default) await request.delete(`/api/assistants/${a.id}`, { headers: authHeader })
  }
  const created = await request.post('/api/assistants', {
    headers: authHeader,
    data: { name: 'Nova' },
  })
  expect(created.status(), await created.text()).toBe(201)
  const nova = (await created.json()) as AssistantRow
  const def = (await listAssistants(request, authHeader)).find((a) => a.is_default)!
  return { def, nova, defaultSession }
}

async function openAssistantPage(page: Page, token: string) {
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
  }, token)
  await page.goto('/assistant')
  await expect(page.getByTestId('assistant-page')).toBeVisible({ timeout: 10_000 })
}

/** The store's errors and notices are shown in the transcript drawer
 *  (`voice-error`), which starts closed. */
async function openTranscript(page: Page) {
  const drawer = page.getByTestId('assistant-transcript')
  if ((await drawer.getAttribute('data-open')) !== 'true') {
    await page.getByTestId('assistant-transcript-toggle').click()
  }
  await expect(drawer).toHaveAttribute('data-open', 'true')
  return drawer
}

async function userTexts(
  request: APIRequestContext,
  authHeader: Record<string, string>,
  sessionId: string,
): Promise<string[]> {
  const res = await request.get(`/api/sessions/${sessionId}/events?limit=200`, {
    headers: authHeader,
  })
  expect(res.ok()).toBeTruthy()
  const events = (await res.json()) as { kind: string; data: { text?: unknown } }[]
  return events.filter((e) => e.kind === 'user').map((e) => String(e.data.text ?? ''))
}

test('add, switch between, rename and delete assistants', async ({ request, page }) => {
  const { token, authHeader } = await authenticate(request)

  // The default assistant on a mock model, so nothing reaches a real CLI.
  const first = await request.post('/api/voice/session', {
    headers: authHeader,
    data: { model: 'mock:happy-path' },
  })
  expect(first.ok(), await first.text()).toBeTruthy()
  const defaultSession = ((await first.json()) as { session_id: string }).session_id

  // Leftovers from an earlier run of this spec on the same server.
  for (const a of await listAssistants(request, authHeader)) {
    if (!a.is_default) {
      await request.delete(`/api/assistants/${a.id}`, { headers: authHeader })
    }
  }

  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
  }, token)
  await page.goto('/assistant')
  await expect(page.getByTestId('assistant-page')).toBeVisible({ timeout: 10_000 })
  const chipName = page.getByTestId('assistant-switcher-name')
  const defaultName = (await listAssistants(request, authHeader)).find((a) => a.is_default)!.name
  await expect(chipName).toHaveText(defaultName)

  // Add one from the Coder template.
  await openMenu(page)
  await page.getByTestId('assistant-add').click()
  const dialog = page.getByTestId('assistant-dialog')
  await expect(dialog).toBeVisible()
  await dialog.getByTestId('assistant-template-coder').click()
  await expect(dialog.getByTestId('assistant-name')).toHaveValue('Dev')
  await expect(dialog.getByTestId('assistant-job')).not.toHaveValue('')
  await dialog.getByTestId('assistant-name').fill('Nova')
  await dialog.getByTestId('assistant-save').click()
  await expect(dialog).toBeHidden()
  // The new assistant is the one being talked to, with its own session.
  await expect(chipName).toHaveText('Nova')
  let nova: AssistantRow | undefined
  await expect
    .poll(async () => {
      nova = (await listAssistants(request, authHeader)).find((a) => a.name === 'Nova')
      return nova?.session_id ?? null
    })
    .not.toBeNull()
  expect(nova!.template).toBe('coder')
  expect(nova!.session_id).not.toBe(defaultSession)

  // A name already in use is refused at the field.
  await openMenu(page)
  await page.getByTestId('assistant-add').click()
  await dialog.getByTestId('assistant-name').fill('nova')
  await dialog.getByTestId('assistant-name').blur()
  await expect(dialog.getByTestId('assistant-name-error')).toContainText('already called')
  await expect(dialog.getByTestId('assistant-save')).toBeDisabled()
  await expect(dialog.getByTestId('assistant-dialog-reason')).toContainText('already called')
  await dialog.getByRole('button', { name: 'Cancel' }).click()
  await expect(dialog).toBeHidden()

  // Switching asks the server for that assistant's own topics.
  const defaultId = (await listAssistants(request, authHeader)).find((a) => a.is_default)!.id
  const topicsForDefault = page.waitForRequest(
    (r) => r.url().includes('/api/voice/topics') && r.url().includes(`assistant=${defaultId}`),
  )
  await openMenu(page)
  await page.getByTestId(`assistant-switch-${defaultName}`).click()
  await expect(chipName).toHaveText(defaultName)
  await topicsForDefault
  const topicsForNova = page.waitForRequest(
    (r) => r.url().includes('/api/voice/topics') && r.url().includes(`assistant=${nova!.id}`),
  )
  await openMenu(page)
  await page.getByTestId('assistant-switch-Nova').click()
  await expect(chipName).toHaveText('Nova')
  await topicsForNova

  // Rename.
  await openMenu(page)
  await page.getByTestId('assistant-edit').click()
  await expect(dialog.getByTestId('assistant-name')).toHaveValue('Nova')
  await dialog.getByTestId('assistant-name').fill('Max')
  await dialog.getByTestId('assistant-save').click()
  await expect(dialog).toBeHidden()
  await expect(chipName).toHaveText('Max')

  // Delete: back to the default assistant, and its session is gone.
  await openMenu(page)
  await page.getByTestId('assistant-edit').click()
  await dialog.getByTestId('assistant-delete').click()
  const confirm = page.getByTestId('assistant-delete-confirm')
  await expect(confirm).toContainText('Delete Max?')
  await confirm.getByTestId('confirm-dialog-confirm').click()
  await expect(chipName).toHaveText(defaultName)
  // The page moves to the default assistant first, then deletes.
  await expect(confirm).toBeHidden()
  await expect
    .poll(async () => (await listAssistants(request, authHeader)).map((a) => a.name))
    .toEqual([defaultName])
  const gone = await request.get(`/api/sessions/${nova!.session_id}`, { headers: authHeader })
  expect(gone.status()).toBe(404)

  // The default assistant offers no Delete, and the API refuses it too.
  await openMenu(page)
  await page.getByTestId('assistant-edit').click()
  await expect(dialog.getByTestId('assistant-delete')).toHaveCount(0)
  await dialog.getByRole('button', { name: 'Cancel' }).click()
  const refused = await request.delete(`/api/assistants/${defaultId}`, { headers: authHeader })
  expect(refused.status()).toBe(409)
})

test('a switch that fails keeps the previous assistant, says so, and sends nothing to the new one', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const { def, nova, defaultSession } = await defaultAndNova(request, authHeader, 'mock:echo')

  // Opening Nova's conversation fails; everything else reaches the server.
  await page.route('**/api/voice/session', async (route) => {
    const body = route.request().postDataJSON() as { assistant?: string } | null
    if (body?.assistant === nova.id) {
      await route.fulfill({ status: 500, json: { error: 'session store offline' } })
    } else {
      await route.continue()
    }
  })

  await openAssistantPage(page, token)
  const chipName = page.getByTestId('assistant-switcher-name')
  await expect(chipName).toHaveText(def.name)

  await openMenu(page)
  await page.getByTestId('assistant-switch-Nova').click()
  const drawer = await openTranscript(page)
  const error = drawer.getByTestId('voice-error')
  await expect(error).toContainText("Couldn't switch to Nova: session store offline.")
  await expect(error).toContainText(`Still talking to ${def.name}.`)
  await expect(chipName).toHaveText(def.name)

  // What is typed next goes to the assistant the page says it is talking to.
  await drawer.getByTestId('assistant-text-input').fill('still for the first one')
  await drawer.getByTestId('voice-type-send').click()
  await expect
    .poll(async () => userTexts(request, authHeader, defaultSession))
    .toContain('still for the first one')
  // Nothing was posted to Nova's conversation (she has one from the start).
  const novaNow = (await listAssistants(request, authHeader)).find((a) => a.id === nova.id)!
  if (novaNow.session_id) {
    expect(await userTexts(request, authHeader, novaNow.session_id)).not.toContain(
      'still for the first one',
    )
  }

  await request.delete(`/api/assistants/${nova.id}`, { headers: authHeader })
})

test('an assistant deleted elsewhere while active: the page moves to the default one and says so', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const { def, nova } = await defaultAndNova(request, authHeader, 'mock:echo')

  await openAssistantPage(page, token)
  const chipName = page.getByTestId('assistant-switcher-name')
  await expect(chipName).toHaveText(def.name)
  await openMenu(page)
  await page.getByTestId('assistant-switch-Nova').click()
  await expect(chipName).toHaveText('Nova')
  await expect
    .poll(
      async () =>
        (await listAssistants(request, authHeader)).find((a) => a.id === nova.id)?.session_id ??
        null,
    )
    .not.toBeNull()

  // Deleted from somewhere else (another tab, an agent): not by this page.
  const deleted = await request.delete(`/api/assistants/${nova.id}`, { headers: authHeader })
  expect(deleted.ok(), await deleted.text()).toBeTruthy()

  await expect(chipName).toHaveText(def.name, { timeout: 20_000 })
  const drawer = await openTranscript(page)
  await expect(drawer.getByTestId('voice-error')).toContainText(
    `Nova was deleted. Now talking to ${def.name}.`,
  )
})

test('a reserved name and a name that sounds like another are refused at the field', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const { nova } = await defaultAndNova(request, authHeader, 'mock:happy-path')

  await openAssistantPage(page, token)
  await openMenu(page)
  // The roster (with Nova) has loaded before the dialog checks against it.
  await expect(page.getByTestId('assistant-switch-Nova')).toBeVisible()
  await page.getByTestId('assistant-add').click()
  const dialog = page.getByTestId('assistant-dialog')
  const nameInput = dialog.getByTestId('assistant-name')
  const nameError = dialog.getByTestId('assistant-name-error')

  // "Team" is what addresses every assistant in room mode.
  await nameInput.fill('Team')
  await nameInput.blur()
  await expect(nameError).toContainText('is a word the assistants listen for')
  await expect(dialog.getByTestId('assistant-save')).toBeDisabled()
  await expect(dialog.getByTestId('assistant-dialog-reason')).toContainText('listen for')

  // "No-va" is "Nova" once spoken.
  await nameInput.fill('No-va')
  await nameInput.blur()
  await expect(nameError).toContainText('sounds the same as Nova')
  await expect(dialog.getByTestId('assistant-save')).toBeDisabled()

  // A name that is neither is accepted by the field.
  await nameInput.fill('Atlas')
  await nameInput.blur()
  await expect(nameError).toHaveCount(0)
  await expect(dialog.getByTestId('assistant-save')).toBeEnabled()
  await dialog.getByRole('button', { name: 'Cancel' }).click()
  await expect(dialog).toBeHidden()

  await request.delete(`/api/assistants/${nova.id}`, { headers: authHeader })
})

// ── Scheduled tasks and their assistant ──────────────────────────────────

interface TaskRow {
  id: string
  name: string
  target?: string | null
  assistant_id?: string | null
}

async function newFolder(request: APIRequestContext, authHeader: Record<string, string>) {
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-assistant-tasks-'))
  const res = await request.post('/api/folders', {
    headers: authHeader,
    data: { name: `assistant-tasks-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(res.ok(), `create folder failed: ${await res.text()}`).toBeTruthy()
  return ((await res.json()) as { id: string }).id
}

async function taskByName(
  request: APIRequestContext,
  authHeader: Record<string, string>,
  name: string,
): Promise<TaskRow | undefined> {
  const res = await request.get('/api/repeating-tasks', { headers: authHeader })
  expect(res.ok()).toBeTruthy()
  return ((await res.json()) as TaskRow[]).find((t) => t.name === name)
}

async function openRepeatingTasks(page: Page, token: string) {
  await page.addInitScript((t) => {
    localStorage.setItem('peckboard_token', t)
  }, token)
  await page.goto('/repeating-tasks')
  await expect(page.getByRole('heading', { name: 'Repeating Tasks' })).toBeVisible()
}

test('a scheduled task is created for a chosen assistant, reopens on it, and can be moved to another', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const { def, nova } = await defaultAndNova(request, authHeader, 'mock:echo')
  const folderId = await newFolder(request, authHeader)
  const taskName = `nova digest ${Date.now()}`
  let taskId: string | undefined

  try {
    await openRepeatingTasks(page, token)
    await page.getByRole('button', { name: /new task/i }).click()
    await expect(page.getByRole('heading', { name: /new repeating task/i })).toBeVisible()
    await page.getByPlaceholder(/daily project sweep/i).fill(taskName)
    await page.locator('#repeating-task-folder').selectOption({ value: folderId })
    await page.getByTestId('repeating-task-target').selectOption('assistant')

    // Two assistants: the form asks which one, the default first and marked.
    const picker = page.getByTestId('repeating-task-assistant')
    await expect(picker).toBeVisible()
    await expect(picker.locator('option').first()).toHaveText(`${def.name} (default)`)
    await expect(picker).toHaveValue(def.id)
    await picker.selectOption(nova.id)
    await page.locator('#repeating-task-prompt').fill('Read me the digest.')
    await page.getByRole('button', { name: /create task/i }).click()
    await expect(page.getByRole('heading', { name: /new repeating task/i })).toHaveCount(0)

    await expect
      .poll(async () => (await taskByName(request, authHeader, taskName))?.assistant_id ?? null)
      .toBe(nova.id)
    taskId = (await taskByName(request, authHeader, taskName))!.id

    // Saving opens the task, which says whose it is; editing shows the same.
    await expect(page.getByRole('heading', { name: taskName })).toBeVisible()
    await expect(page.getByTestId('repeating-task-detail-assistant')).toHaveText('Nova')
    await page.getByRole('button', { name: 'Edit', exact: true }).click()
    await expect(page.getByRole('heading', { name: /edit repeating task/i })).toBeVisible()
    await expect(picker).toHaveValue(nova.id)

    // Move it to the other (the default) assistant.
    await picker.selectOption(def.id)
    await page.getByRole('button', { name: 'Save', exact: true }).click()
    await expect(page.getByRole('heading', { name: /edit repeating task/i })).toHaveCount(0)
    // The default assistant is stored as "no assistant named".
    await expect
      .poll(async () => {
        const owner = (await taskByName(request, authHeader, taskName))?.assistant_id ?? null
        return owner === null || owner === def.id
      })
      .toBe(true)
    await expect(page.getByTestId('repeating-task-detail-assistant')).toHaveText(def.name)
    await page.getByRole('button', { name: 'Edit', exact: true }).click()
    await expect(picker).toHaveValue(def.id)
    await page.getByRole('button', { name: 'Cancel' }).click()
  } finally {
    if (taskId) await request.delete(`/api/repeating-tasks/${taskId}`, { headers: authHeader })
    await request.delete(`/api/assistants/${nova.id}`, { headers: authHeader })
  }
})

test('deleting an assistant says its scheduled task moves to the default one, and it does', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const { def, nova } = await defaultAndNova(request, authHeader, 'mock:echo')
  const folderId = await newFolder(request, authHeader)
  const taskName = `nova handover ${Date.now()}`
  const created = await request.post('/api/repeating-tasks', {
    headers: authHeader,
    data: {
      name: taskName,
      folder_id: folderId,
      prompt: 'Say the weather.',
      schedule_kind: 'daily',
      schedule_value: { hour: 9, minute: 0 },
      target: 'assistant',
      assistant_id: nova.id,
    },
  })
  expect(created.ok(), `create task failed: ${await created.text()}`).toBeTruthy()
  const task = (await created.json()) as TaskRow
  expect(task.assistant_id).toBe(nova.id)

  try {
    await openAssistantPage(page, token)
    const chipName = page.getByTestId('assistant-switcher-name')
    await openMenu(page)
    await page.getByTestId('assistant-switch-Nova').click()
    await expect(chipName).toHaveText('Nova')

    await openMenu(page)
    await page.getByTestId('assistant-edit').click()
    await page.getByTestId('assistant-dialog').getByTestId('assistant-delete').click()
    const confirm = page.getByTestId('assistant-delete-confirm')
    // What is lost, and what moves.
    await expect(confirm).toContainText('conversation, topics and memory are deleted')
    await expect(confirm).toContainText('Its 1 scheduled task')
    await expect(confirm).toContainText(`to ${def.name}.`)
    await confirm.getByTestId('confirm-dialog-confirm').click()
    await expect(confirm).toBeHidden()
    await expect(chipName).toHaveText(def.name)

    // The task now belongs to the default assistant.
    await expect
      .poll(async () => {
        const row = await taskByName(request, authHeader, taskName)
        return row ? (row.assistant_id ?? null) : 'gone'
      })
      .toBeNull()
    // And the page says what the server moved.
    const drawer = await openTranscript(page)
    await expect(drawer.getByTestId('voice-error')).toContainText(
      `Nova was deleted. Its 1 scheduled task moved to ${def.name}.`,
    )
  } finally {
    await request.delete(`/api/repeating-tasks/${task.id}`, { headers: authHeader })
    await request.delete(`/api/assistants/${nova.id}`, { headers: authHeader })
  }
})

test('with one assistant the scheduled-task form has no Assistant field', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const first = await request.post('/api/voice/session', {
    headers: authHeader,
    data: { model: 'mock:echo' },
  })
  expect(first.ok(), await first.text()).toBeTruthy()
  for (const a of await listAssistants(request, authHeader)) {
    if (!a.is_default) await request.delete(`/api/assistants/${a.id}`, { headers: authHeader })
  }
  const def = (await listAssistants(request, authHeader)).find((a) => a.is_default)!

  await openRepeatingTasks(page, token)
  // The form loads the roster when it opens; wait for it before judging.
  const roster = page.waitForResponse(
    (r) => new URL(r.url()).pathname === '/api/assistants' && r.request().method() === 'GET',
  )
  await page.getByRole('button', { name: /new task/i }).click()
  await expect(page.getByRole('heading', { name: /new repeating task/i })).toBeVisible()
  await roster
  await page.getByTestId('repeating-task-target').selectOption('assistant')

  await expect(page.getByTestId('repeating-task-assistant')).toHaveCount(0)
  // The help names the one assistant there is.
  await expect(
    page.getByText(`${def.name} performs the prompt at a quiet moment and speaks the result.`),
  ).toBeVisible()
  await page.getByRole('button', { name: 'Cancel' }).click()
})

import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync, readFileSync } from 'node:fs'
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
 *    another assistant's ("No-va" next to "Nova") is refused at the field;
 *  - what goes wrong is said ON THE PAGE, with the transcript drawer closed:
 *    a conversation that cannot be opened, a turn that ends in an error;
 *  - with several assistants the status names the one being talked to, and
 *    a switch nobody clicked (call by name) is announced;
 *  - a hand-off waiting for an assistant shows as "From <sender>" in its
 *    switcher row;
 *  - on a phone a long name never pushes the chips under the status.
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

/** The transcript drawer, which starts closed: the typed fallback lives in
 *  it. Errors and notices are on the page itself, not only in here. */
async function openTranscript(page: Page) {
  const drawer = page.getByTestId('assistant-transcript')
  if ((await drawer.getAttribute('data-open')) !== 'true') {
    await page.getByTestId('assistant-transcript-toggle').click()
  }
  await expect(drawer).toHaveAttribute('data-open', 'true')
  return drawer
}

/** No auto-opened microphone and no thinking sounds: the status rests on
 *  "Ready", and no microphone error can replace the message under test. */
async function quietVoice(page: Page) {
  await page.addInitScript(() => {
    localStorage.setItem(
      'peckboard_voice_prefs',
      JSON.stringify({ autoListen: false, thinkingCue: false, thinkingFiller: false }),
    )
  })
}

/** A session's MCP token, from the config its agent was spawned with. */
async function mcpTokenOf(sessionId: string): Promise<string> {
  const cfgPath = path.join(process.env.PECKBOARD_E2E_DATA_DIR!, 'worker-mcp', `${sessionId}.json`)
  let raw = ''
  await expect
    .poll(() => {
      try {
        raw = readFileSync(cfgPath, 'utf8')
        return true
      } catch {
        return false
      }
    })
    .toBe(true)
  const cfg = JSON.parse(raw) as {
    mcpServers: { peckboard: { headers: { Authorization: string } } }
  }
  return cfg.mcpServers.peckboard.headers.Authorization.replace(/^Bearer /, '')
}

/** Leave the shared default voice session idle, on a model that answers,
 *  with an empty transcript. */
async function restDefaultVoice(request: APIRequestContext, authHeader: Record<string, string>) {
  const voice = await request.post('/api/voice/session', {
    headers: authHeader,
    data: { model: 'mock:echo' },
  })
  const { session_id } = (await voice.json()) as { session_id: string }
  await request.post(`/api/sessions/${session_id}/cancel`, { headers: authHeader })
  await request.post(`/api/sessions/${session_id}/clear`, { headers: authHeader })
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
  await confirm.getByTestId('assistant-delete-name').fill('Max')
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
  // Said on the page itself: the transcript drawer is still closed.
  await expect(page.getByTestId('assistant-transcript')).toHaveAttribute('data-open', 'false')
  const error = page.getByTestId('assistant-page-error')
  await expect(error).toContainText("Couldn't switch to Nova: session store offline.")
  await expect(error).toContainText(`Still talking to ${def.name}.`)
  const drawer = await openTranscript(page)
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
  await expect(page.getByTestId('assistant-page-notice-voice')).toContainText(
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
    await expect(confirm).toContainText('conversation and topics are deleted')
    await expect(confirm).toContainText('Its 1 scheduled task')
    await expect(confirm).toContainText(`to ${def.name}.`)
    await confirm.getByTestId('assistant-delete-name').fill('Nova')
    await confirm.getByTestId('confirm-dialog-confirm').click()
    await expect(confirm).toBeHidden()
    await expect(chipName).toHaveText(def.name)

    // The page says what the server moved (a notice: it clears itself).
    await expect(page.getByTestId('assistant-page-notice-voice')).toContainText(
      `Nova was deleted. Its 1 scheduled task moved to ${def.name}.`,
    )
    // And the task now belongs to the default assistant.
    await expect
      .poll(async () => {
        const row = await taskByName(request, authHeader, taskName)
        return row ? (row.assistant_id ?? null) : 'gone'
      })
      .toBeNull()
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

// ── What is happening, said on the page ──────────────────────────────────

test('a conversation that cannot be opened says so on the page, and the error can be dismissed', async ({
  request,
  page,
}) => {
  const { token } = await authenticate(request)
  await page.route('**/api/voice/session', async (route) => {
    await route.fulfill({ status: 500, json: { error: 'session store offline' } })
  })
  await quietVoice(page)
  await openAssistantPage(page, token)

  // The transcript drawer was never opened.
  await expect(page.getByTestId('assistant-transcript')).toHaveAttribute('data-open', 'false')
  const error = page.getByTestId('assistant-page-error')
  await expect(error).toContainText('session store offline')
  await expect(error).toHaveAttribute('role', 'alert')
  // No endless "Loading…" where the model would be.
  await expect(page.getByTestId('assistant-model')).toContainText('No model')

  await page.getByTestId('assistant-page-error-dismiss').click()
  await expect(error).toHaveCount(0)
})

test('a turn that ends in an error says so on the page, and the status goes back to Ready', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const first = await request.post('/api/voice/session', {
    headers: authHeader,
    data: { model: 'mock:crash' },
  })
  expect(first.ok(), await first.text()).toBeTruthy()
  // One assistant only: the status is the bare state, with no name.
  for (const a of await listAssistants(request, authHeader)) {
    if (!a.is_default) await request.delete(`/api/assistants/${a.id}`, { headers: authHeader })
  }

  try {
    await quietVoice(page)
    await openAssistantPage(page, token)
    const status = page.getByTestId('assistant-status-label')
    await expect(status).toHaveText('Ready')

    const drawer = await openTranscript(page)
    await drawer.getByTestId('assistant-text-input').fill('please answer')
    await drawer.getByTestId('voice-type-send').click()
    // Close the drawer again: the page itself must say what happened.
    await page.getByTestId('assistant-transcript-toggle').click()
    await expect(drawer).toHaveAttribute('data-open', 'false')

    const error = page.getByTestId('assistant-page-error')
    await expect(error).toContainText("couldn't answer", { timeout: 20_000 })
    await expect(error).toContainText('mock scenario crash')
    // Not stuck on "Thinking".
    await expect(status).toHaveText('Ready')
    await expect(page.getByTestId('assistant-status-dot')).not.toHaveAttribute(
      'data-state',
      'thinking',
    )
    // The transcript keeps the same line.
    await openTranscript(page)
    await expect(drawer.getByTestId('voice-line-status').last()).toContainText("couldn't answer")
  } finally {
    await restDefaultVoice(request, authHeader)
  }
})

test('with two assistants the status names the active one, and a call by name is announced', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const { def, nova } = await defaultAndNova(request, authHeader, 'mock:echo')

  try {
    await quietVoice(page)
    await openAssistantPage(page, token)
    const chipName = page.getByTestId('assistant-switcher-name')
    await expect(chipName).toHaveText(def.name)
    const status = page.getByTestId('assistant-status-label')
    await expect(status).toHaveText(`${def.name} · Ready`)
    await expect(page.getByTestId('assistant-status')).toHaveAttribute('role', 'status')

    // Only the name is said: nothing is sent, Nova is the one listening now.
    const drawer = await openTranscript(page)
    await drawer.getByTestId('assistant-text-input').fill('hey Nova')
    await drawer.getByTestId('voice-type-send').click()
    await expect(chipName).toHaveText('Nova')
    // The transcript is open, so the voice panel in it says it (the page
    // shows the same notice only while the transcript is closed).
    const notice = drawer.getByTestId('voice-notice')
    await expect(notice).toContainText('Now talking to Nova.')
    await expect(notice).toHaveAttribute('role', 'status')
    await expect(status).toHaveText('Nova · Ready')
  } finally {
    await request.delete(`/api/assistants/${nova.id}`, { headers: authHeader })
  }
})

test("a hand-off waiting for an assistant shows who it is from in that assistant's switcher row", async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  // The sender needs a live turn for its MCP token: `mock:block` keeps one.
  const { def, nova, defaultSession } = await defaultAndNova(request, authHeader, 'mock:block')
  const opened = await request.post('/api/voice/session', {
    headers: authHeader,
    data: { model: 'mock:echo', assistant: nova.id },
  })
  expect(opened.ok(), await opened.text()).toBeTruthy()
  const novaSession = ((await opened.json()) as { session_id: string }).session_id

  try {
    const go = await request.post(`/api/sessions/${defaultSession}/message`, {
      headers: authHeader,
      data: { text: 'hello' },
    })
    expect(go.ok(), await go.text()).toBeTruthy()
    const mcpToken = await mcpTokenOf(defaultSession)
    // Nova owes a reply: her gate holds what arrives instead of starting it.
    const held = await request.post('/api/voice/activity', {
      headers: authHeader,
      data: { session_id: novaSession, state: 'sent' },
    })
    expect(held.status()).toBe(204)

    const call = await request.post('/mcp', {
      headers: { Authorization: `Bearer ${mcpToken}` },
      data: {
        jsonrpc: '2.0',
        id: 1,
        method: 'tools/call',
        params: {
          name: 'assistant_handoff',
          arguments: { name: 'Nova', task: 'check the build' },
        },
      },
    })
    expect(call.ok(), await call.text()).toBeTruthy()
    const callBody = (await call.json()) as { result?: { isError?: boolean } }
    expect(callBody.result?.isError, JSON.stringify(callBody)).toBeFalsy()

    // The queue shows it as a scheduled item that names its sender…
    const queue = await request.get(`/api/voice/queue?assistant=${nova.id}`, {
      headers: authHeader,
    })
    const items = ((await queue.json()) as { items: { kind: string; source_name: string }[] }).items
    expect(items).toHaveLength(1)
    expect(items[0]).toMatchObject({ kind: 'scheduled', source_name: def.name })
    // …and the roster says what it is.
    const row = (await listAssistants(request, authHeader)).find((a) => a.id === nova.id) as
      | (AssistantRow & { waiting_items?: { summary: string; from: string | null }[] })
      | undefined
    expect(row?.waiting_items).toEqual([{ summary: 'check the build', from: def.name }])

    await quietVoice(page)
    await openAssistantPage(page, token)
    // The bare count on the chip says what it counts.
    await expect(page.getByTestId('assistant-switcher-waiting')).toHaveAttribute(
      'aria-label',
      '1 update waiting for Nova',
    )
    await openMenu(page)
    const novaRow = page.getByTestId('assistant-switch-Nova')
    await expect(novaRow).toContainText('1 update waiting')
    await expect(novaRow).toContainText(`From ${def.name}: check the build`)
  } finally {
    // Deleting Nova would hand the task to the default assistant: let Nova
    // take it first, so nothing is left to start in another spec.
    await request.post(`/api/voice/queue/next?assistant=${nova.id}`, { headers: authHeader })
    await request.delete(`/api/assistants/${nova.id}`, { headers: authHeader })
    await restDefaultVoice(request, authHeader)
  }
})

test('on a phone a 24-character assistant name never puts the chips over the status', async ({
  request,
  page,
}) => {
  const LONG_NAME = 'Bartholomew Longname Esq'
  expect(LONG_NAME).toHaveLength(24)
  const { token, authHeader } = await authenticate(request)
  const { nova } = await defaultAndNova(request, authHeader, 'mock:echo')
  const created = await request.post('/api/assistants', {
    headers: authHeader,
    data: { name: LONG_NAME },
  })
  expect(created.status(), await created.text()).toBe(201)
  const long = (await created.json()) as AssistantRow

  try {
    await page.setViewportSize({ width: 380, height: 800 })
    await quietVoice(page)
    await openAssistantPage(page, token)
    await openMenu(page)
    await page.getByTestId(`assistant-switch-${LONG_NAME}`).click()
    const status = page.getByTestId('assistant-status-label')
    await expect(status).toContainText(LONG_NAME)
    await expect(status).toContainText('Ready')

    const box = async (testId: string) => {
      const b = await page.getByTestId(testId).boundingBox()
      expect(b, `${testId} has no box`).not.toBeNull()
      return b!
    }
    const overlaps = (
      a: { x: number; y: number; width: number; height: number },
      b: { x: number; y: number; width: number; height: number },
    ) => a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height

    const label = await box('assistant-status-label')
    expect(label.x).toBeGreaterThanOrEqual(0)
    expect(label.x + label.width).toBeLessThanOrEqual(380)
    for (const chip of ['assistant-switcher', 'assistant-model', 'assistant-upcoming-toggle']) {
      const c = await box(chip)
      expect(overlaps(label, c), `${chip} overlaps the status label`).toBe(false)
      // And none runs off the screen.
      expect(c.x, `${chip} starts off-screen`).toBeGreaterThanOrEqual(0)
      expect(c.x + c.width, `${chip} ends off-screen`).toBeLessThanOrEqual(380)
    }
    // The Listen button keeps its corner, clear of the chips' row.
    const listen = await box('assistant-listen')
    expect(overlaps(listen, await box('assistant-switcher'))).toBe(false)
  } finally {
    await request.delete(`/api/assistants/${long.id}`, { headers: authHeader })
    await request.delete(`/api/assistants/${nova.id}`, { headers: authHeader })
  }
})

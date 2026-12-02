import { test, expect, type Page, type APIRequestContext } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

const until = new Date(Date.now() + 60 * 60_000).toISOString()
const availability = { available: true, reason: null, message: null, retry_at: null }
const models = [
  {
    id: 'mock:echo',
    display_name: 'Exhausted account',
    availability: {
      ...availability,
      available: false,
      reason: 'rate_limit',
      message: 'Credit balance exhausted',
      retry_at: until,
    },
  },
  { id: 'mock:happy-path', display_name: 'Available replacement', availability },
  { id: 'mock:happy-path@backup', display_name: 'Backup account', availability },
]
const defaults = {
  automatic_failover: false,
  scope: 'same_provider',
  hidden_models: [] as string[],
  disabled_providers: [] as string[],
  disabled_accounts: [] as string[],
  equivalence_groups: [] as string[][],
}

async function login(request: APIRequestContext, page: Page) {
  const response = await request.post('/api/auth/login', {
    data: { username: 'e2e-user', password: 'e2e-password-1234' },
  })
  expect(response.ok()).toBeTruthy()
  const { token } = (await response.json()) as { token: string }
  await page.addInitScript((value) => localStorage.setItem('peckboard_token', value), token)
  return { Authorization: `Bearer ${token}` }
}

async function catalog(page: Page) {
  await page.route('**/api/models', (route) =>
    route.fulfill({
      json: {
        models,
        providers: [{ id: 'mock', display_name: 'Mock', configured: true, models }],
      },
    }),
  )
}

test('availability settings save scope, searchable rules and groups; failures remain visible', async ({
  page,
  request,
}) => {
  await login(request, page)
  await catalog(page)
  let settings = structuredClone(defaults)
  let rejectSave = true
  await page.route('**/api/settings/model-availability', async (route) => {
    if (route.request().method() === 'PUT') {
      if (rejectSave)
        return route.fulfill({
          status: 503,
          json: { error: 'Could not save settings. Try again.' },
        })
      settings = route.request().postDataJSON() as typeof settings
      return route.fulfill({ status: 204 })
    }
    await route.fulfill({ json: settings })
  })
  await page.route('**/api/models/availability-history', (route) =>
    route.fulfill({
      json: {
        history: [
          {
            session_id: 'fixture-session',
            model: 'mock:echo',
            kind: 'quota',
            reason: 'Credit balance exhausted',
            occurred_at: new Date().toISOString(),
            retry_at: until,
            attempt: 1,
          },
        ],
      },
    }),
  )
  await page.goto('/settings/providers')
  const section = page.getByTestId('model-availability-section')
  await expect(section).toBeVisible()
  await expect(page.getByLabel('Automatically switch unavailable models')).not.toBeChecked()
  await expect(page.getByLabel('Automatic switch scope')).toHaveValue('same_provider')
  await expect(section).toContainText('Credit balance exhausted')
  await expect(section).toContainText('Retry after')
  await page.getByLabel('Automatically switch unavailable models').check()
  await page.getByLabel('Automatic switch scope').selectOption('equivalent_providers')
  await page.getByTestId('equivalent-models').click()
  await page.getByTestId('equivalent-models-search').fill('echo')
  await page.getByTestId('equivalent-models-option-mock:echo').click()
  await expect(page.getByRole('button', { name: 'Add group', exact: true })).toBeDisabled()
  await page.getByTestId('equivalent-models').click()
  await page.getByTestId('equivalent-models-search').fill('happy')
  await page.getByTestId('equivalent-models-option-mock:happy-path').click()
  await page.getByRole('button', { name: 'Add group', exact: true }).click()
  await page.getByText('Unavailable models and accounts', { exact: true }).click()
  await page.getByTestId('disabled-accounts').click()
  await page.getByTestId('disabled-accounts-option-mock@backup').click()
  await page.getByTestId('save-model-availability').click()
  await expect(section.getByRole('alert')).toContainText('Could not save settings')
  rejectSave = false
  await page.getByTestId('save-model-availability').click()
  await expect(section).toContainText('Availability settings saved.')
  expect(settings).toMatchObject({
    automatic_failover: true,
    scope: 'equivalent_providers',
    disabled_accounts: ['mock@backup'],
    equivalence_groups: [['mock:echo', 'mock:happy-path']],
  })
  await page.reload()
  await expect(page.getByLabel('Automatically switch unavailable models')).toBeChecked()
  await expect(section).toContainText('mock:echo → mock:happy-path')
  await page.setViewportSize({ width: 390, height: 844 })
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
  ).toBeTruthy()
})

test('an exhausted turn offers eligible replacements, shows recovery errors, and announces automatic switches', async ({
  page,
  request,
}) => {
  const headers = await login(request, page)
  const folderResponse = await request.post('/api/folders', {
    headers,
    data: {
      name: 'availability-ui',
      path: mkdtempSync(path.join(tmpdir(), 'peckboard-availability-ui-')),
    },
  })
  const folder = (await folderResponse.json()) as { id: string }
  const response = await request.post('/api/sessions', {
    headers,
    data: { folder_id: folder.id, name: 'Exhausted credit', model: 'mock:echo' },
  })
  expect(response.ok()).toBeTruthy()
  const session = (await response.json()) as { id: string }
  try {
    await catalog(page)
    const now = Date.now()
    let automatic = false
    await page.route(`**/api/sessions/${session.id}/events*`, (route) =>
      route.fulfill({
        json: [
          {
            id: 'failure',
            seq: 1,
            ts: now,
            kind: 'provider-unavailable',
            data: {
              model: 'mock:echo',
              kind: 'quota',
              reason: 'Credit balance exhausted',
              retry_at: until,
            },
          },
          {
            id: 'parked',
            seq: 2,
            ts: now + 1,
            kind: 'limit-parked',
            data: { model: 'mock:echo', until, reason: 'Credit balance exhausted' },
          },
          ...(automatic
            ? [
                {
                  id: 'switched',
                  seq: 3,
                  ts: now + 2,
                  kind: 'model-failover',
                  data: { from: 'mock:echo', to: 'mock:happy-path', trigger: 'before_dispatch' },
                },
              ]
            : []),
        ],
      }),
    )
    await page.route(`**/api/sessions/${session.id}/recovery-preview?*`, (route) =>
      route.fulfill({
        json: { tokens: 1200, est_cost_usd: 0.02, context_window: 200000, fits: true },
      }),
    )
    let rejectSwitch = true
    let selected: unknown
    await page.route(`**/api/sessions/${session.id}/recover`, (route) => {
      selected = route.request().postDataJSON()
      return rejectSwitch
        ? route.fulfill({
            status: 409,
            json: { error: 'Replacement became unavailable. Choose another model.' },
          })
        : route.fulfill({ json: { ...session, model: 'mock:happy-path' } })
    })
    await page.goto(`/sessions/${session.id}`)
    await expect(page.getByTestId('chat-model-unavailable')).toContainText(
      'Credit balance exhausted',
    )
    const replacements = page.getByTestId('available-replacement')
    await replacements.click()
    await page.getByTestId('available-replacement-search').fill('replacement')
    await expect(page.getByTestId('available-replacement-option-mock:echo')).toHaveCount(0)
    await page.getByTestId('available-replacement-option-mock:happy-path').click()
    await page.getByRole('button', { name: 'Switch model…', exact: true }).click()
    const dialog = page.getByTestId('unavailable-switch-confirm')
    await expect(dialog).toContainText('1,200')
    await dialog.getByRole('button', { name: 'Send transcript & switch' }).click()
    await expect(dialog).toContainText('Replacement became unavailable')
    rejectSwitch = false
    await dialog.getByRole('button', { name: 'Send transcript & switch' }).click()
    await expect(page.getByText('Model switched to Available replacement.')).toBeVisible()
    expect(selected).toMatchObject({ model: 'mock:happy-path' })
    automatic = true
    await page.reload()
    await expect(page.getByTestId('chat-model-failover')).toContainText(
      'Automatically switched from mock:echo to mock:happy-path.',
    )
    await expect(page.getByTestId('unavailable-model-switch')).toHaveCount(0)
    automatic = false
    await page.route(`**/api/sessions/${session.id}`, (route) =>
      route.fulfill({
        json: {
          ...session,
          model: 'mock:echo',
          is_worker: true,
          project_id: 'project-fixture',
          card_id: 'card-fixture',
        },
      }),
    )
    await page.reload()
    const restart = page.getByTestId('unavailable-worker-restart')
    await expect(restart).toContainText('starts a fresh conversation')
    await expect(restart.getByRole('link')).toHaveAttribute(
      'href',
      '/projects/project-fixture?card=card-fixture',
    )
    await expect(page.getByRole('button', { name: 'Force switch', exact: true })).toHaveCount(0)
  } finally {
    await request.delete(`/api/sessions/${session.id}`, { headers })
  }
})

type StoredEvent = { kind: string; seq: number; data: Record<string, unknown> }

async function sessionEvents(
  request: APIRequestContext,
  headers: Record<string, string>,
  id: string,
) {
  const response = await request.get(`/api/sessions/${id}/events?limit=1000`, { headers })
  expect(response.ok()).toBeTruthy()
  return (await response.json()) as StoredEvent[]
}

async function seedAvailabilitySession(
  request: APIRequestContext,
  headers: Record<string, string>,
) {
  const folder = await request.post('/api/folders', {
    headers,
    data: {
      name: 'availability-api',
      path: mkdtempSync(path.join(tmpdir(), 'peckboard-availability-api-')),
    },
  })
  expect(folder.ok()).toBeTruthy()
  const { id: folderId } = (await folder.json()) as { id: string }
  const response = await request.post('/api/sessions', {
    headers,
    data: { folder_id: folderId, name: 'Unavailable account', model: 'mock:echo@blocked' },
  })
  expect(response.ok()).toBeTruthy()
  return ((await response.json()) as { id: string }).id
}

test('real availability settings persist and a disabled account can recover its transcript through the UI', async ({
  page,
  request,
}) => {
  const headers = await login(request, page)
  const originalResponse = await request.get('/api/settings/model-availability', { headers })
  expect(originalResponse.ok()).toBeTruthy()
  const original = await originalResponse.json()
  let sessionId: string | undefined
  try {
    const reset = await request.put('/api/settings/model-availability', { headers, data: defaults })
    expect(reset.ok()).toBeTruthy()
    sessionId = await seedAvailabilitySession(request, headers)
    const id = sessionId
    const first = await request.post(`/api/sessions/${id}/message`, {
      headers,
      data: { text: 'Remember the violet lighthouse.' },
    })
    expect(first.ok()).toBeTruthy()
    await expect
      .poll(async () =>
        (await sessionEvents(request, headers, id)).some((event) => event.kind === 'agent-end'),
      )
      .toBeTruthy()

    await page.goto('/settings/providers')
    await page.getByLabel('Automatic switch scope').selectOption('equivalent_providers')
    await page.getByTestId('save-model-availability').click()
    await expect(page.getByTestId('model-availability-section')).toContainText(
      'Availability settings saved.',
    )
    await page.reload()
    await expect(page.getByLabel('Automatic switch scope')).toHaveValue('equivalent_providers')
    await expect(page.getByLabel('Automatically switch unavailable models')).not.toBeChecked()
    const saved = await request.get('/api/settings/model-availability', { headers })
    expect(await saved.json()).toMatchObject({
      automatic_failover: false,
      scope: 'equivalent_providers',
    })

    const hidden = await request.put('/api/settings/model-availability', {
      headers,
      data: { ...defaults, hidden_models: ['mock:echo@blocked'] },
    })
    expect(hidden.ok()).toBeTruthy()
    const hiddenSend = await request.post(`/api/sessions/${id}/message`, {
      headers,
      data: { text: 'This hidden model must not start.' },
    })
    expect(hiddenSend.ok()).toBeFalsy()
    const hiddenEvents = await sessionEvents(request, headers, id)
    expect(hiddenEvents.filter((event) => event.kind === 'agent-start')).toHaveLength(1)
    expect(hiddenEvents.filter((event) => event.kind === 'model-failover')).toHaveLength(0)
    const stillHidden = await request.get(`/api/sessions/${id}`, { headers })
    expect(await stillHidden.json()).toMatchObject({ model: 'mock:echo@blocked' })
    const block = await request.put('/api/settings/model-availability', {
      headers,
      data: { ...defaults, disabled_accounts: ['mock@blocked'] },
    })
    expect(block.ok()).toBeTruthy()
    const rejected = await request.post(`/api/sessions/${id}/message`, {
      headers,
      data: { text: 'Continue after the account became unavailable.' },
    })
    expect(rejected.ok()).toBeFalsy()
    const disabledEvents = await sessionEvents(request, headers, id)
    expect(disabledEvents.filter((event) => event.kind === 'agent-start')).toHaveLength(1)
    expect(disabledEvents.filter((event) => event.kind === 'model-failover')).toHaveLength(0)
    await page.goto(`/sessions/${id}`)
    await expect(page.getByTestId('chat-model-unavailable').last()).toContainText('disabled')
    await page.getByTestId('available-replacement').click()
    await page.getByTestId('available-replacement-search').fill('echo')
    await expect(page.getByTestId('available-replacement-option-mock:echo@blocked')).toHaveCount(0)
    await page.getByTestId('available-replacement-option-mock:echo').click()
    await page.getByRole('button', { name: 'Switch model…', exact: true }).click()
    const dialog = page.getByTestId('unavailable-switch-confirm')
    await expect(dialog.getByRole('button', { name: 'Send transcript & switch' })).toBeEnabled()
    await dialog.getByRole('button', { name: 'Send transcript & switch' }).click()
    await expect(dialog).toHaveCount(0)
    await expect
      .poll(async () => {
        const switched = await request.get(`/api/sessions/${id}`, { headers })
        return ((await switched.json()) as { model: string }).model
      })
      .toBe('mock:echo')
    const before = await sessionEvents(request, headers, id)
    expect(
      before.some((event) => event.kind === 'handover' && event.data.recovery === true),
    ).toBeTruthy()
    expect(before.filter((event) => event.kind === 'agent-start')).toHaveLength(1)
    const lastSeq = Math.max(...before.map((event) => event.seq))
    const continuation = await request.post(`/api/sessions/${id}/message`, {
      headers,
      data: { text: 'Continue with the saved context.' },
    })
    expect(continuation.ok()).toBeTruthy()
    await expect
      .poll(async () =>
        (await sessionEvents(request, headers, id)).some(
          (event) => event.seq > lastSeq && event.kind === 'agent-end',
        ),
      )
      .toBeTruthy()
    const after = await sessionEvents(request, headers, id)
    const reply = after
      .filter((event) => event.seq > lastSeq && event.kind === 'agent-text')
      .map((event) => String(event.data.text ?? ''))
      .join('')
    expect(reply).toContain('Recovery context')
    expect(reply).toContain('Remember the violet lighthouse.')
    expect(after.filter((event) => event.kind === 'agent-start')).toHaveLength(2)
  } finally {
    if (sessionId) await request.delete(`/api/sessions/${sessionId}`, { headers })
    const restored = await request.put('/api/settings/model-availability', {
      headers,
      data: original,
    })
    expect(restored.ok()).toBeTruthy()
  }
})

test('real automatic failover chooses the same model on an eligible account and sends one turn', async ({
  page,
  request,
}) => {
  const headers = await login(request, page)
  const response = await request.get('/api/settings/model-availability', { headers })
  expect(response.ok()).toBeTruthy()
  const original = await response.json()
  let sessionId: string | undefined
  try {
    const reset = await request.put('/api/settings/model-availability', { headers, data: defaults })
    expect(reset.ok()).toBeTruthy()
    sessionId = await seedAvailabilitySession(request, headers)
    const id = sessionId
    const enabled = await request.put('/api/settings/model-availability', {
      headers,
      data: { ...defaults, automatic_failover: true, disabled_accounts: ['mock@blocked'] },
    })
    expect(enabled.ok()).toBeTruthy()
    await page.goto(`/sessions/${id}`)
    const message = 'Send this request exactly once.'
    const sent = await request.post(`/api/sessions/${id}/message`, {
      headers,
      data: { text: message },
    })
    expect(sent.ok(), `Dispatch returned ${sent.status()}: ${await sent.text()}`).toBeTruthy()
    await expect
      .poll(async () =>
        (await sessionEvents(request, headers, id)).some((event) => event.kind === 'agent-end'),
      )
      .toBeTruthy()
    await page.reload()
    await expect(page.getByTestId('chat-model-failover')).toContainText(
      'Automatically switched from mock:echo@blocked to mock:echo.',
    )
    await expect(page.getByTestId('chat-model-failover')).toContainText('before the turn started')
    const events = await sessionEvents(request, headers, id)
    expect(events.filter((event) => event.kind === 'model-failover')).toHaveLength(1)
    expect(
      events.filter((event) => event.kind === 'user' && event.data.text === message),
    ).toHaveLength(1)
    expect(events.filter((event) => event.kind === 'agent-start')).toHaveLength(1)
    expect(events.filter((event) => event.kind === 'tool-start')).toHaveLength(0)
    const finalSession = await request.get(`/api/sessions/${id}`, { headers })
    expect(await finalSession.json()).toMatchObject({ model: 'mock:echo' })
  } finally {
    if (sessionId) await request.delete(`/api/sessions/${sessionId}`, { headers })
    const restored = await request.put('/api/settings/model-availability', {
      headers,
      data: original,
    })
    expect(restored.ok()).toBeTruthy()
  }
})

test('real manual recovery removes the parked old-account retry before its hold is cleared', async ({
  page,
  request,
}) => {
  const headers = await login(request, page)
  const originalResponse = await request.get('/api/settings/model-availability', { headers })
  expect(originalResponse.ok()).toBeTruthy()
  const original = await originalResponse.json()
  let sessionId: string | undefined
  const oldModel = 'mock:echo@blocked'
  const notice = "You've hit your weekly limit · resets in 120s"
  const queued = async (id: string) => {
    const response = await request.get(`/api/sessions/${id}/queue`, { headers })
    expect(response.ok()).toBeTruthy()
    return (
      (await response.json()) as {
        messages: { id: number; text: string; model: string | null }[]
      }
    ).messages
  }
  try {
    const reset = await request.put('/api/settings/model-availability', { headers, data: defaults })
    expect(reset.ok()).toBeTruthy()
    sessionId = await seedAvailabilitySession(request, headers)
    const id = sessionId
    const first = await request.post(`/api/sessions/${id}/message`, {
      headers,
      data: { text: 'Keep the turquoise notebook context.' },
    })
    expect(first.ok()).toBeTruthy()
    await expect
      .poll(async () =>
        (await sessionEvents(request, headers, id)).some((event) => event.kind === 'agent-end'),
      )
      .toBeTruthy()
    const limited = await request.post(`/api/sessions/${id}/message`, {
      headers,
      data: { text: notice },
    })
    expect(limited.ok()).toBeTruthy()
    await expect
      .poll(async () =>
        (await sessionEvents(request, headers, id)).some((event) => event.kind === 'limit-parked'),
      )
      .toBeTruthy()
    const parked = await queued(id)
    expect(parked).toHaveLength(1)
    expect(parked[0]).toMatchObject({ model: oldModel, text: notice })

    await page.goto(`/sessions/${id}`)
    await expect(page.getByTestId('chat-limit-parked')).toBeVisible()
    await page.getByTestId('available-replacement').click()
    await page.getByTestId('available-replacement-search').fill('happy')
    await page.getByTestId('available-replacement-option-mock:happy-path').click()
    await page.getByRole('button', { name: 'Switch model…', exact: true }).click()
    const confirm = page.getByTestId('unavailable-switch-confirm')
    await expect(confirm.getByRole('button', { name: 'Send transcript & switch' })).toBeEnabled()
    await confirm.getByRole('button', { name: 'Send transcript & switch' }).click()
    await expect(page.getByTestId('unavailable-switch-confirm')).toHaveCount(0)
    await expect
      .poll(async () => {
        const response = await request.get(`/api/sessions/${id}`, { headers })
        return ((await response.json()) as { model: string }).model
      })
      .toBe('mock:happy-path')
    const afterSwitchQueue = await queued(id)
    expect(afterSwitchQueue.some((message) => message.id === parked[0].id)).toBe(false)
    expect(afterSwitchQueue).toEqual([])
    const afterSwitch = await sessionEvents(request, headers, id)
    const handover = afterSwitch.findLast((event) => event.kind === 'handover')
    expect(handover?.data.recovery).toBe(true)
    expect(String(handover?.data.doc)).toContain('Keep the turquoise notebook context.')
    expect(afterSwitch.filter((event) => event.kind === 'agent-start')).toHaveLength(2)

    // This route synchronously releases due parks and drains their queues.
    // Clearing the old hold must not resurrect its already-retired retry.
    const cleared = await request.post('/api/provider-limits/clear', {
      headers,
      data: { model: oldModel },
    })
    expect(cleared.ok()).toBeTruthy()
    expect(await queued(id)).toEqual([])
    const afterClear = await sessionEvents(request, headers, id)
    expect(afterClear.filter((event) => event.kind === 'agent-start')).toHaveLength(2)
    expect(
      afterClear.filter((event) => event.kind === 'user' && event.data.text === notice),
    ).toHaveLength(1)

    const lastSeq = Math.max(...afterClear.map((event) => event.seq))
    const continued = await request.post(`/api/sessions/${id}/message`, {
      headers,
      data: { text: 'Continue once on the replacement.' },
    })
    expect(continued.ok()).toBeTruthy()
    await expect
      .poll(async () =>
        (await sessionEvents(request, headers, id)).some(
          (event) => event.seq > lastSeq && event.kind === 'agent-end',
        ),
      )
      .toBeTruthy()
    const finished = await sessionEvents(request, headers, id)
    expect(finished.filter((event) => event.kind === 'agent-start')).toHaveLength(3)
    expect(
      finished.filter((event) => event.kind === 'user' && event.data.text === notice),
    ).toHaveLength(1)
    const current = await request.get(`/api/sessions/${id}`, { headers })
    expect(await current.json()).toMatchObject({ model: 'mock:happy-path' })
    expect(await queued(id)).toEqual([])
  } finally {
    if (sessionId) await request.delete(`/api/sessions/${sessionId}`, { headers })
    const cleared = await request.post('/api/provider-limits/clear', {
      headers,
      data: { model: oldModel },
    })
    expect(cleared.ok()).toBeTruthy()
    const restored = await request.put('/api/settings/model-availability', {
      headers,
      data: original,
    })
    expect(restored.ok()).toBeTruthy()
  }
})

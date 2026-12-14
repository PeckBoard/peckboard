import { test, expect, type APIRequestContext, type Page } from '../harness'

/**
 * UI e2e for the per-plugin limits in Settings → Plugins (the plugin's
 * details modal): calls at once and the time limit per call.
 *
 * `/api/plugins` reports each approved plugin's `limits`; Save and Reset
 * send `PUT /api/plugins/{id}/limits` with both keys (`null`: the default)
 * and show the plugin the server answers with. Both endpoints are mocked so
 * each state is deterministic; the server side (ranges, restart, grant
 * storage) is covered by the Rust tests.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

async function authenticate(request: APIRequestContext): Promise<string> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return token
}

async function loadAppAt(page: Page, token: string, route: string) {
  await page.addInitScript((injectedToken) => {
    localStorage.setItem('peckboard_token', injectedToken)
  }, token)
  await page.goto(route)
}

type Json = Record<string, unknown>

interface Limits {
  calls_at_once: number
  call_deadline_secs: number
  default_calls_at_once: number
  default_call_deadline_secs: number
  plugin_calls_at_once: number
  plugin_call_deadline_secs: number
  set_calls_at_once: number | null
  set_call_deadline_secs: number | null
  max_calls_at_once: number
  max_call_deadline_secs: number
}

/** A plugin that asks for 2 calls at once and 30 s per call. */
function defaultLimits(over: Partial<Limits> = {}): Limits {
  return {
    calls_at_once: 5,
    call_deadline_secs: 120,
    default_calls_at_once: 5,
    default_call_deadline_secs: 120,
    plugin_calls_at_once: 2,
    plugin_call_deadline_secs: 30,
    set_calls_at_once: null,
    set_call_deadline_secs: null,
    max_calls_at_once: 16,
    max_call_deadline_secs: 610,
    ...over,
  }
}

function grant(): Json {
  return {
    capabilities: ['store'],
    network: { hosts: [], origin_settings: [], loopback: false, lan: false },
    exec_programs: [],
    paths: [],
    ssh_hosts: [],
    secrets: [],
    concurrency: null,
    allow_unsandboxed: false,
  }
}

function plugin(limits: Limits): Json {
  return {
    name: 'demo',
    description: 'Keeps notes.',
    version: '1.0.0',
    sha256: 'a'.repeat(64),
    repository: '',
    hooks: [],
    permissions: ['store'],
    granted: ['store'],
    status: 'approved',
    request: grant(),
    grant: grant(),
    embedded: false,
    error: null,
    limits,
  }
}

interface LimitsPut {
  calls_at_once: number | null
  call_deadline_secs: number | null
}

/**
 * Mock the catalog with one approved plugin and its limits endpoint.
 * `answer` decides each PUT's response (default: the limits applied).
 */
async function mockPlugin(
  page: Page,
  initial: Limits,
  answer?: (body: LimitsPut) => { status: number; body: Json },
) {
  let limits = initial
  const puts: LimitsPut[] = []
  await page.route('**/api/plugins', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugins: [], ui_panels: [], wasm_plugins: [plugin(limits)] }),
    })
  })
  await page.route('**/api/plugins/demo/limits', async (route) => {
    const body = route.request().postDataJSON() as LimitsPut
    puts.push(body)
    const res = answer?.(body)
    if (res) {
      await route.fulfill({
        status: res.status,
        contentType: 'application/json',
        body: JSON.stringify(res.body),
      })
      return
    }
    limits = {
      ...limits,
      calls_at_once: body.calls_at_once ?? limits.default_calls_at_once,
      call_deadline_secs: body.call_deadline_secs ?? limits.default_call_deadline_secs,
      set_calls_at_once: body.calls_at_once,
      set_call_deadline_secs: body.call_deadline_secs,
    }
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugin: plugin(limits) }),
    })
  })
  return puts
}

async function openLimits(page: Page, token: string) {
  await loadAppAt(page, token, '/plugins')
  const row = page.getByTestId('wasm-plugin-demo')
  await expect(row).toBeVisible({ timeout: 10_000 })
  await row.getByTestId('wasm-plugin-open-demo').click()
  const block = page.getByTestId('plugin-limits')
  await expect(block).toBeVisible()
  return block
}

test('the Limits block shows the values in force and what the plugin asks for', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  await mockPlugin(page, defaultLimits())
  const block = await openLimits(page, token)

  await expect(block.getByTestId('plugin-limits-calls')).toHaveValue('5')
  await expect(block.getByTestId('plugin-limits-deadline')).toHaveValue('120')
  await expect(block.getByLabel('Calls at once')).toHaveAttribute('max', '16')
  await expect(block.getByLabel('Time limit per call (seconds)')).toHaveAttribute('max', '610')
  await expect(block).toContainText('The plugin asks for 2. Default: 5.')
  await expect(block).toContainText('The plugin asks for 30 s. Default: 120 s.')
  // Nothing changed, nothing set by the operator.
  await expect(block.getByTestId('plugin-limits-save')).toBeDisabled()
  await expect(block.getByTestId('plugin-limits-reset')).toBeDisabled()
  await expect(block.getByTestId('plugin-limits-calls-set')).toHaveCount(0)
  // The default 5 is above the plugin's own 2, but it is the default the
  // owner chose for every plugin: no warning for it.
  await expect(block.getByTestId('plugin-limits-warning')).toHaveCount(0)
  // Above the default: warned.
  await block.getByTestId('plugin-limits-calls').fill('6')
  await expect(block.getByTestId('plugin-limits-warning')).toContainText(
    'This plugin was built for 2 calls at a time.',
  )
})

test('saving more calls warns and sends the number, the default as null', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const puts = await mockPlugin(page, defaultLimits({ plugin_calls_at_once: 5 }))
  const block = await openLimits(page, token)
  await expect(block.getByTestId('plugin-limits-warning')).toHaveCount(0)

  await block.getByTestId('plugin-limits-calls').fill('8')
  await expect(block.getByTestId('plugin-limits-warning')).toContainText(
    'More can make it act twice on the same data.',
  )
  await block.getByTestId('plugin-limits-save').click()
  await expect.poll(() => puts.length).toBe(1)
  expect(puts[0]).toEqual({ calls_at_once: 8, call_deadline_secs: null })

  // The block shows the server's answer.
  await expect(block.getByTestId('plugin-limits-calls')).toHaveValue('8')
  await expect(block.getByTestId('plugin-limits-calls-set')).toBeVisible()
  await expect(block.getByTestId('plugin-limits-deadline-set')).toHaveCount(0)
  await expect(block.getByTestId('plugin-limits-reset')).toBeEnabled()
  await expect(block.getByTestId('plugin-limits-save')).toBeDisabled()
})

test('a value out of range disables Save and says why', async ({ request, page }) => {
  const token = await authenticate(request)
  const puts = await mockPlugin(page, defaultLimits())
  const block = await openLimits(page, token)
  const calls = block.getByTestId('plugin-limits-calls')
  const save = block.getByTestId('plugin-limits-save')

  for (const bad of ['0', '17']) {
    await calls.fill(bad)
    await expect(save).toBeDisabled()
    await expect(block.getByTestId('plugin-limits-error')).toHaveText(
      'Enter a whole number from 1 to 16',
    )
  }
  await calls.fill('6')
  await expect(block.getByTestId('plugin-limits-error')).toHaveCount(0)
  await expect(save).toBeEnabled()

  await block.getByTestId('plugin-limits-deadline').fill('611')
  await expect(save).toBeDisabled()
  await expect(block.getByTestId('plugin-limits-error')).toHaveText(
    'Enter a whole number from 1 to 610',
  )
  expect(puts).toHaveLength(0)
})

test('Reset to default sends both as null', async ({ request, page }) => {
  const token = await authenticate(request)
  const puts = await mockPlugin(
    page,
    defaultLimits({
      calls_at_once: 3,
      call_deadline_secs: 60,
      set_calls_at_once: 3,
      set_call_deadline_secs: 60,
    }),
  )
  const block = await openLimits(page, token)
  await expect(block.getByTestId('plugin-limits-calls-set')).toBeVisible()
  await expect(block.getByTestId('plugin-limits-deadline-set')).toBeVisible()

  await block.getByTestId('plugin-limits-reset').click()
  await expect.poll(() => puts.length).toBe(1)
  expect(puts[0]).toEqual({ calls_at_once: null, call_deadline_secs: null })
  await expect(block.getByTestId('plugin-limits-calls')).toHaveValue('5')
  await expect(block.getByTestId('plugin-limits-deadline')).toHaveValue('120')
  await expect(block.getByTestId('plugin-limits-reset')).toBeDisabled()
  await expect(block.getByTestId('plugin-limits-calls-set')).toHaveCount(0)
})

test('a refused save shows the server error', async ({ request, page }) => {
  const token = await authenticate(request)
  const puts = await mockPlugin(page, defaultLimits(), () => ({
    status: 400,
    body: { error: 'calls_at_once must be from 1 to 16' },
  }))
  const block = await openLimits(page, token)

  await block.getByTestId('plugin-limits-deadline').fill('300')
  await block.getByTestId('plugin-limits-save').click()
  await expect.poll(() => puts.length).toBe(1)
  expect(puts[0]).toEqual({ calls_at_once: null, call_deadline_secs: 300 })
  await expect(block.getByTestId('plugin-limits-error')).toHaveText(
    'calls_at_once must be from 1 to 16',
  )
  // The typed value stays, so the operator can correct it.
  await expect(block.getByTestId('plugin-limits-deadline')).toHaveValue('300')
})

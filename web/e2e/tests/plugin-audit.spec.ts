import { test, expect, type APIRequestContext, type Page } from '../harness'

/**
 * UI e2e for a plugin's audit log and its instance statistics (Settings →
 * Plugins → a plugin's details). The audit viewer pages
 * `GET /api/plugins/{id}/audit` newest first with the `next_before` cursor
 * and filters by outcome; the details show the instance pool (calls at
 * once, instances alive / started) instead of the old wasm counters.
 * Catalog and audit endpoints are mocked; the server side is covered by
 * `tests/plugin_grants.rs::a_denied_call_is_audited_and_paged_by_the_audit_api`.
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

function entry(id: number, outcome: 'allowed' | 'denied') {
  return {
    id,
    plugin_id: 'demo',
    call_id: `call-${id}`,
    hook: 'mcp.tool.invoke',
    import: outcome === 'denied' ? 'http#request' : 'exec#exec',
    capability: outcome === 'denied' ? 'http' : 'exec',
    outcome,
    detail:
      outcome === 'denied' ? `host 'evil-${id}.example' is not granted` : `ran git (call ${id})`,
    at_ms: Date.UTC(2026, 11, 13, 10, 0, id),
  }
}

test('audit log pages, filters by outcome, and details show instance stats', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  await page.route('**/api/plugins', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        plugins: [],
        ui_panels: [],
        wasm_plugins: [
          {
            name: 'demo',
            description: 'Demo plugin.',
            version: '1.0.0',
            repository: '',
            hooks: ['mcp.tool.invoke'],
            permissions: ['http', 'exec'],
            granted: ['http', 'exec'],
            status: 'approved',
            embedded: false,
            error: null,
            stats: {
              calls: 42,
              errors: 3,
              pool_size: 4,
              instances_live: 3,
              instances_busy: 1,
              instances_created: 5,
              busy_ms: 1834,
              last_call_ms: 12,
              last_call_at: '2026-12-13T10:00:00Z',
              component_bytes: 215018,
            },
          },
        ],
      }),
    })
  })

  const asked: URLSearchParams[] = []
  await page.route('**/api/plugins/demo/audit*', async (route) => {
    const q = new URL(route.request().url()).searchParams
    asked.push(q)
    const outcome = q.get('outcome')
    const before = q.get('before')
    let body
    if (outcome === 'denied') {
      body = { plugin_id: 'demo', entries: [entry(9, 'denied')], next_before: null }
    } else if (outcome === 'allowed') {
      body = { plugin_id: 'demo', entries: [], next_before: null }
    } else if (before === '8') {
      body = { plugin_id: 'demo', entries: [entry(7, 'allowed')], next_before: null }
    } else {
      body = {
        plugin_id: 'demo',
        entries: [entry(9, 'denied'), entry(8, 'allowed')],
        next_before: 8,
      }
    }
    await route.fulfill({ contentType: 'application/json', body: JSON.stringify(body) })
  })

  await loadAppAt(page, token, '/plugins')
  const row = page.getByTestId('wasm-plugin-demo')
  await expect(row).toBeVisible({ timeout: 10_000 })
  await expect(row.getByTestId('wasm-plugin-usage')).toContainText('42 calls')
  await expect(row.getByTestId('wasm-plugin-usage')).toContainText('1/4 running')

  await row.getByTestId('wasm-plugin-open-demo').click()
  const details = page.getByTestId('plugin-details-demo')
  await expect(details).toBeVisible()
  const usage = details.getByTestId('plugin-usage')
  await expect(usage).toContainText('Calls at once')
  await expect(usage).toContainText('1 of 4')
  await expect(usage).toContainText('Instances alive')
  await expect(usage).toContainText('Instances started')
  await expect(usage).not.toContainText('Wasm size')

  await details.getByTestId('wasm-plugin-audit-demo').click()
  const audit = page.getByTestId('plugin-audit')
  await expect(audit).toBeVisible()
  const entries = audit.getByTestId('plugin-audit-entry')
  await expect(entries).toHaveCount(2)
  await expect(entries.nth(0)).toHaveAttribute('data-outcome', 'denied')
  await expect(entries.nth(0)).toContainText('Refused')
  await expect(entries.nth(0)).toContainText("host 'evil-9.example' is not granted")
  await expect(entries.nth(0)).toContainText('Connect to the internet')
  await expect(entries.nth(1)).toContainText('Allowed')
  await page.screenshot({ path: 'e2e/test-results/plugin-audit.png' })

  // Older entries come from the cursor.
  await audit.getByTestId('plugin-audit-more').click()
  await expect(entries).toHaveCount(3)
  await expect(audit.getByTestId('plugin-audit-more')).toHaveCount(0)
  expect(asked.at(-1)?.get('before')).toBe('8')

  // Refused only.
  await audit.getByTestId('plugin-audit-filter').selectOption('denied')
  await expect(entries).toHaveCount(1)
  await expect(entries.nth(0)).toHaveAttribute('data-outcome', 'denied')
  expect(asked.at(-1)?.get('outcome')).toBe('denied')

  // Allowed only: none.
  await audit.getByTestId('plugin-audit-filter').selectOption('allowed')
  await expect(audit.getByTestId('plugin-audit-empty')).toContainText('No recorded calls')
})

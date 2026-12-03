import { test, expect, type APIRequestContext, type Page } from '../harness'

/**
 * Codex (CLI) provider registration surface.
 *
 * The codex builtin registers at startup, so with no CLI configured the
 * catalog must still show the provider, a Settings → Providers visibility
 * toggle, and its plugin entry with the settings schema. Codex models are
 * account-scoped only (`codex:<model>@<acct>`, see `codex-accounts.spec.ts`):
 * the catalog never lists a bare `codex:<model>`. Real turns need a
 * signed-in `codex` CLI and are not exercised here — see the live smoke on
 * the provider e2e card.
 *
 * Missing-CLI install-prompt UX lives in `codex-cli-install.spec.ts`.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

async function authenticate(request: APIRequestContext) {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return { token, authHeader: { Authorization: `Bearer ${token}` } }
}

async function loadAppAt(page: Page, token: string, route: string) {
  await page.addInitScript((injectedToken) => {
    localStorage.setItem('peckboard_token', injectedToken)
  }, token)
  await page.goto(route)
}

test('codex provider is registered with seed models and settings surface', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)

  // /api/models: provider present, no bare (non-account) codex model.
  const modelsRes = await request.get('/api/models', { headers: authHeader })
  expect(modelsRes.ok()).toBeTruthy()
  const models = (await modelsRes.json()) as {
    providers: Array<{ id: string; display_name: string; models: Array<{ id: string }> }>
    models: Array<{ id: string }>
  }
  const codex = models.providers.find((p) => p.id === 'codex')
  expect(codex, 'codex provider missing from /api/models').toBeTruthy()
  expect(codex!.display_name).toBe('Codex (CLI)')
  const bare = models.models.filter((m) => m.id.startsWith('codex:') && !m.id.includes('@'))
  expect(bare.map((m) => m.id)).toEqual([])

  // /api/plugins: builtin entry carries the settings schema keys.
  const pluginsRes = await request.get('/api/plugins', { headers: authHeader })
  expect(pluginsRes.ok()).toBeTruthy()
  const plugins = (await pluginsRes.json()) as {
    plugins: Array<{ id: string; settings_schema: { fields: Array<{ key: string }> } }>
  }
  const plugin = plugins.plugins.find((p) => p.id === 'codex')
  expect(plugin, 'codex plugin missing from /api/plugins').toBeTruthy()
  const keys = plugin!.settings_schema.fields.map((f) => f.key)
  for (const key of ['cli_path', 'discover_models', 'additional_models']) {
    expect(keys, `codex settings schema missing ${key}`).toContain(key)
  }

  // Settings → Providers: "Hide from pickers" rendered and off by default.
  await loadAppAt(page, token, '/')
  await expect(page.locator('.rail-brand')).toBeVisible({ timeout: 10_000 })
  await page.locator('.rail-avatar').click()
  const menu = page.locator('.user-menu-dropdown')
  await expect(menu).toBeVisible()
  await menu.getByRole('menuitem', { name: 'Settings' }).click()
  const settingsPage = page.getByTestId('settings-page')
  await expect(settingsPage).toBeVisible()
  await settingsPage.getByTestId('settings-nav-providers').click()
  await expect(settingsPage.getByTestId('provider-setup')).toBeVisible({ timeout: 30_000 })
  const toggle = settingsPage.getByTestId('provider-toggle-codex')
  await expect(toggle).toBeVisible()
  await expect(toggle).not.toBeChecked()
})

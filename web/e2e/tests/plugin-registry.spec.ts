import { test, expect, type APIRequestContext, type Page } from '../harness'

/**
 * UI e2e for the Plugin Registry page (Settings → Plugins → "Browse
 * plugins"): two tabs (Plugins / Repositories), search, install, and
 * repository add/remove. Driven against mocked Peckboard endpoints (the
 * stub convention used by the other plugin specs); backend
 * resolve/aggregate/install logic is covered by Rust tests.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'
const REPO_URL = 'https://raw.githubusercontent.com/PeckBoard/plugins/main/registry.json'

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

/** Stand up the mocked registry endpoints with mutable repo/install state. */
async function mockRegistry(page: Page) {
  const state = {
    installed: false,
    repos: [{ url: REPO_URL, label: 'PeckBoard/plugins', removable: true, ok: true }] as Array<{
      url: string
      label: string
      removable: boolean
      ok: boolean
    }>,
    lastInstall: null as { id?: string; repository?: string } | null,
    lastAdd: null as { repository?: string } | null,
    lastRemove: null as { url?: string } | null,
  }

  // Settings → Plugins: once installed, the demo plugin shows up there
  // awaiting approval — the destination the registry links to.
  await page.route('**/api/plugins', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        plugins: [],
        ui_panels: [],
        wasm_plugins: state.installed
          ? [
              {
                name: 'demo',
                description: 'A demo plugin from the registry.',
                version: '1.0.0',
                repository: REPO_URL,
                hooks: ['http.request.before'],
                permissions: ['http', 'store'],
                status: 'pending',
                request: {
                  capabilities: ['http', 'store'],
                  network: {
                    hosts: ['api.example.com'],
                    origin_settings: [],
                    loopback: false,
                    lan: false,
                  },
                  exec_programs: [],
                  paths: [],
                  ssh_hosts: [],
                  secrets: [],
                  concurrency: null,
                  allow_unsandboxed: false,
                },
              },
            ]
          : [],
      }),
    })
  })

  await page.route('**/api/plugins/registry', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        repositories: state.repos,
        plugins: [
          {
            id: 'demo',
            name: 'Demo Plugin',
            description: 'A demo plugin from the registry.',
            author: 'PeckBoard',
            version: '1.0.0',
            hooks: ['http.request.before'],
            permissions: ['http', 'store'],
            repository: REPO_URL,
            repository_label: 'PeckBoard/plugins',
            installed: state.installed,
            installed_status: state.installed ? 'pending' : null,
            installed_permissions: state.installed ? ['http', 'store'] : null,
          },
        ],
      }),
    })
  })

  await page.route('**/api/plugins/registry/install', async (route) => {
    state.lastInstall = route.request().postDataJSON()
    state.installed = true
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugin: { name: 'demo', hooks: [], status: 'pending' } }),
    })
  })

  await page.route('**/api/plugins/repositories', async (route) => {
    const method = route.request().method()
    if (method === 'POST') {
      const body = route.request().postDataJSON() as { repository?: string }
      state.lastAdd = body
      const url = `https://raw.githubusercontent.com/${body.repository}/main/registry.json`
      state.repos.push({ url, label: body.repository ?? '', removable: true, ok: true })
      await route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({ repository: { url, label: body.repository, removable: true } }),
      })
    } else if (method === 'DELETE') {
      const body = route.request().postDataJSON() as { url?: string }
      state.lastRemove = body
      state.repos = state.repos.filter((r) => r.url !== body.url)
      await route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({ removed: body.url }),
      })
    } else {
      await route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({ repositories: state.repos }),
      })
    }
  })

  return state
}

test('browse → search → install from the registry page', async ({ request, page, baseURL }) => {
  expect(baseURL).toBeTruthy()
  const token = await authenticate(request)
  const state = await mockRegistry(page)

  await loadAppAt(page, token, '/plugins')
  await expect(page.getByTestId('plugins-section')).toBeVisible({ timeout: 10_000 })

  // Available plugins is its OWN page now — not duplicated in the modal.
  await expect(page.getByTestId('registry-plugin-demo')).toHaveCount(0)

  await page.getByTestId('browse-plugins').click()
  await expect(page.getByTestId('plugin-registry-panel')).toBeVisible()

  // Plugins tab is default; the entry is listed.
  const row = page.getByTestId('registry-plugin-demo')
  await expect(row).toBeVisible()
  await expect(row).toContainText('Demo Plugin')

  // The row is thin — full details (description, hooks) live in a modal.
  await page.getByTestId('registry-open-demo').click()
  const detail = page.getByTestId('registry-detail-modal')
  await expect(detail).toBeVisible()
  await expect(detail).toContainText('A demo plugin from the registry.')
  await expect(detail.locator('[data-hook="http.request.before"]')).toBeVisible()
  // The capability ask is on screen BEFORE the download, in plain words.
  await expect(detail.getByTestId('registry-detail-permissions')).toBeVisible()
  await expect(detail.locator('[data-capability="store"]')).toContainText('Keep its own data')
  await expect(detail.locator('[data-capability="http"]')).toContainText('Connect to the internet')
  await detail.getByRole('button', { name: 'Close' }).click()
  await expect(detail).toHaveCount(0)

  // Search filters.
  await page.getByTestId('registry-search').fill('zzz-no-match')
  await expect(page.getByTestId('registry-plugin-demo')).toHaveCount(0)
  await page.getByTestId('registry-search').fill('demo')
  await expect(page.getByTestId('registry-plugin-demo')).toBeVisible()

  // Install posts id + source repository, reports the state it's really in
  // (loaded but inert), and opens the consent dialog at once.
  await page.getByTestId('registry-install-demo').click()
  const consent = page.getByTestId('plugin-consent')
  await expect(consent).toBeVisible()
  await expect(consent.getByTestId('plugin-consent-name')).toHaveText('demo')
  await expect(consent.locator('[data-param="host:api.example.com"]')).toBeVisible()
  await consent.getByTestId('plugin-consent-later').click()
  await expect(consent).toHaveCount(0)
  await expect(page.getByTestId('registry-install-demo')).toHaveText('Awaiting approval')
  await expect(page.getByTestId('registry-install-demo')).toBeDisabled()
  expect(state.lastInstall?.id).toBe('demo')
  expect(state.lastInstall?.repository).toBe(REPO_URL)
})

test('registry detail shows capabilities up front and leads to consent', async ({
  request,
  page,
  baseURL,
}) => {
  expect(baseURL).toBeTruthy()
  const token = await authenticate(request)
  await mockRegistry(page)

  await loadAppAt(page, token, '/plugins')
  await expect(page.getByTestId('plugins-section')).toBeVisible({ timeout: 10_000 })
  await page.getByTestId('browse-plugins').click()
  await expect(page.getByTestId('plugin-registry-panel')).toBeVisible()

  await page.getByTestId('registry-open-demo').click()
  const detail = page.getByTestId('registry-detail-modal')
  await expect(detail).toBeVisible()

  // Capabilities + the plain-language risk line, above an offered Install.
  await expect(detail.getByTestId('registry-detail-permissions')).toBeVisible()
  await expect(detail.locator('[data-capability="store"]')).toContainText('Keep its own data')
  await expect(detail.getByTestId('registry-permissions-note')).toContainText('PeckBoard/plugins')
  await expect(detail.getByTestId('registry-modal-install-demo')).toHaveText('Install')

  // Installing keeps the detail open underneath, stops claiming the plugin
  // is running, and opens consent on top; "Later" puts it off.
  await detail.getByTestId('registry-modal-install-demo').click()
  const consent = page.getByTestId('plugin-consent')
  await expect(consent).toBeVisible()
  await consent.getByTestId('plugin-consent-later').click()
  await expect(consent).toHaveCount(0)
  await expect(detail.getByTestId('registry-modal-install-demo')).toHaveText('Awaiting approval')
  await expect(detail.getByTestId('registry-awaiting-approval')).toBeVisible()

  // "Review access" reopens the consent dialog for it.
  await detail.getByTestId('registry-open-plugin-settings').click()
  await expect(detail).toHaveCount(0)
  await expect(consent).toBeVisible()
  await expect(consent.getByTestId('plugin-consent-name')).toHaveText('demo')
})
test('registry page marks the rail entry current; back exits Settings', async ({
  request,
  page,
  baseURL,
}) => {
  expect(baseURL).toBeTruthy()
  const token = await authenticate(request)
  await mockRegistry(page)

  await loadAppAt(page, token, '/plugins')
  const section = page.getByTestId('plugins-section')
  await expect(section).toBeVisible({ timeout: 10_000 })

  // Open the registry tab from the Plugins settings page.
  await page.getByTestId('browse-plugins').click()
  await expect(page.getByTestId('plugin-registry-panel')).toBeVisible()

  // The persistent settings rail lists both plugin pages and marks the
  // open one; the Back button exits Settings entirely on desktop.
  await expect(page.getByTestId('settings-nav-plugins')).toBeVisible()
  await expect(page.getByTestId('settings-nav-registry')).toHaveAttribute('aria-current', 'true')
  await page.locator('.settings-back').click()
  await expect(page.getByTestId('plugin-registry-panel')).toHaveCount(0)
  await expect(page.getByTestId('settings-page')).toHaveCount(0)
})
/**
 * Mock a registry with two already-installed plugins that each have a newer
 * version on offer: one the running Peckboard is compatible with (upgradable),
 * one gated behind a future Peckboard (blocked). Installing the upgradable one
 * bumps its installed version so the row settles to "Installed".
 */
async function mockUpgradeRegistry(page: Page) {
  const state = {
    upgradableInstalled: '1.0.0',
    upgradableLatest: '1.1.0',
    lastInstall: null as { id?: string } | null,
  }

  await page.route('**/api/plugins', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugins: [], ui_panels: [], wasm_plugins: [] }),
    })
  })

  await page.route('**/api/plugins/registry', async (route) => {
    const upgradeAvailable = state.upgradableInstalled !== state.upgradableLatest
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        peckboard_version: '0.1.0',
        repositories: [{ url: REPO_URL, label: 'PeckBoard/plugins', removable: true, ok: true }],
        plugins: [
          {
            id: 'upgradable',
            name: 'Upgradable',
            description: 'A newer compatible version is available.',
            author: 'PeckBoard',
            version: state.upgradableLatest,
            hooks: ['mcp.tool.invoke'],
            repository: REPO_URL,
            repository_label: 'PeckBoard/plugins',
            installed: true,
            installed_version: state.upgradableInstalled,
            min_peckboard: null,
            compatible: true,
            upgrade_available: upgradeAvailable,
          },
          {
            id: 'blocked',
            name: 'Blocked',
            description: 'A newer version needs a newer Peckboard.',
            author: 'PeckBoard',
            version: '3.0.0',
            hooks: ['mcp.tool.invoke'],
            repository: REPO_URL,
            repository_label: 'PeckBoard/plugins',
            installed: true,
            installed_version: '2.0.0',
            min_peckboard: '99.0.0',
            compatible: false,
            upgrade_available: true,
          },
        ],
      }),
    })
  })

  await page.route('**/api/plugins/registry/install', async (route) => {
    state.lastInstall = route.request().postDataJSON() as { id?: string }
    if (state.lastInstall?.id === 'upgradable') {
      state.upgradableInstalled = state.upgradableLatest
    }
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugin: { name: 'upgradable', hooks: [], status: 'pending' } }),
    })
  })

  return state
}

test('upgrades a compatible plugin and blocks an incompatible one', async ({
  request,
  page,
  baseURL,
}) => {
  expect(baseURL).toBeTruthy()
  const token = await authenticate(request)
  const state = await mockUpgradeRegistry(page)

  await loadAppAt(page, token, '/plugin-registry')
  await expect(page.getByTestId('plugin-registry-panel')).toBeVisible({ timeout: 10_000 })

  // Compatible newer version → an enabled "Upgrade to vX" + "Update available".
  const upgradeBtn = page.getByTestId('registry-install-upgradable')
  await expect(upgradeBtn).toHaveText('Upgrade to v1.1.0')
  await expect(upgradeBtn).toHaveAttribute('data-action', 'upgrade')
  await expect(upgradeBtn).toBeEnabled()
  await expect(page.getByTestId('registry-update-badge-upgradable')).toBeVisible()

  // Incompatible newer version → disabled, and it names the required version.
  const blockedBtn = page.getByTestId('registry-install-blocked')
  await expect(blockedBtn).toHaveAttribute('data-action', 'incompatible')
  await expect(blockedBtn).toBeDisabled()
  await expect(blockedBtn).toContainText('99.0.0')

  // Upgrading posts the id, re-fetches, and the row settles to Installed with
  // the "Update available" badge gone.
  await upgradeBtn.click()
  await expect(page.getByTestId('registry-install-upgradable')).toHaveText('Installed')
  await expect(page.getByTestId('registry-install-upgradable')).toBeDisabled()
  await expect(page.getByTestId('registry-update-badge-upgradable')).toHaveCount(0)
  expect(state.lastInstall?.id).toBe('upgradable')
})

test('repositories tab adds and removes a repository', async ({ request, page, baseURL }) => {
  expect(baseURL).toBeTruthy()
  const token = await authenticate(request)
  const state = await mockRegistry(page)

  await loadAppAt(page, token, '/plugin-registry')
  await expect(page.getByTestId('plugin-registry-panel')).toBeVisible({ timeout: 10_000 })

  await page.getByTestId('registry-tab-repositories').click()
  // Seeded default repo is present.
  await expect(page.getByTestId('registry-repo-0')).toContainText('PeckBoard/plugins')

  // Add a repo by slug.
  await page.getByTestId('registry-repo-input').fill('octo/cat')
  await page.getByTestId('registry-repo-add').click()
  await expect(page.getByTestId('registry-repo-1')).toContainText('octo/cat')
  expect(state.lastAdd?.repository).toBe('octo/cat')

  // Remove it.
  await page.getByTestId('registry-repo-remove-1').click()
  await expect(page.getByTestId('registry-repo-1')).toHaveCount(0)
  expect(state.lastRemove?.url).toContain('octo/cat')
})

/** Not mocked: the server itself fails to reach the repository. */
test('a repository that cannot be reached says why', async ({ request, page, baseURL }) => {
  expect(baseURL).toBeTruthy()
  const token = await authenticate(request)
  const headers = { authorization: `Bearer ${token}` }
  // Nothing listens on port 1.
  const url = 'http://127.0.0.1:1/registry-v2.json'
  const added = await request.post('/api/plugins/repositories', {
    headers,
    data: { repository: url },
  })
  expect(added.ok(), await added.text()).toBeTruthy()
  try {
    await loadAppAt(page, token, '/plugin-registry')
    await page.getByTestId('registry-tab-repositories').click()
    const row = page.locator(`[data-repo-url="${url}"]`)
    await expect(row).toContainText('Unreachable', { timeout: 30_000 })
    await expect(row).toContainText(/refused.*\(tried 3 times\)/i)
  } finally {
    await request.delete('/api/plugins/repositories', { headers, data: { url } })
  }
})

/**
 * Aggregate Browse: wasm plugins and MCP server templates in one searchable
 * view — kind chips, category dropdown, tag chips — and the MCP add flow
 * that prefills the Settings → MCP Servers editor and persists via PUT.
 */
async function mockAggregateRegistry(page: Page) {
  const state = {
    mcpServers: [] as unknown[],
    lastPut: null as {
      servers?: { name: string; command: string; args: string[] }[]
    } | null,
  }

  await page.route('**/api/plugins', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugins: [], ui_panels: [], wasm_plugins: [] }),
    })
  })

  await page.route('**/api/settings/mcp-servers', async (route) => {
    if (route.request().method() === 'PUT') {
      state.lastPut = route.request().postDataJSON()
      state.mcpServers = state.lastPut?.servers ?? []
      await route.fulfill({ status: 204, body: '' })
    } else {
      await route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({
          servers: state.mcpServers,
          supported_providers: ['claude', 'codex', 'cursor', 'grok', 'ollama'],
        }),
      })
    }
  })

  await page.route('**/api/plugins/registry', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        repositories: [{ url: REPO_URL, label: 'PeckBoard/plugins', removable: true, ok: true }],
        plugins: [
          {
            id: 'demo',
            name: 'Demo Plugin',
            description: 'A demo plugin from the registry.',
            author: 'PeckBoard',
            version: '1.0.0',
            hooks: ['http.request.before'],
            tags: ['git', 'code-review'],
            category: 'dev-tools',
            repository: REPO_URL,
            repository_label: 'PeckBoard/plugins',
            installed: false,
          },
        ],
        mcp_servers: [
          {
            id: 'playwright',
            name: 'Playwright',
            description: 'Browser automation for agents.',
            author: 'Microsoft',
            homepage: 'https://example.com/playwright-mcp',
            transport: 'stdio',
            command: 'npx',
            args: ['@playwright/mcp@latest'],
            env: [],
            url: '',
            headers: [],
            setup_note: '',
            tags: ['browser', 'testing'],
            category: 'dev-tools',
            repository: REPO_URL,
            repository_label: 'PeckBoard/plugins',
            compatible: true,
          },
          {
            id: 'github',
            name: 'GitHub',
            description: 'Official GitHub MCP server.',
            author: 'GitHub',
            homepage: 'https://example.com/github-mcp',
            transport: 'http',
            command: '',
            args: [],
            env: [],
            url: 'https://api.githubcopilot.com/mcp/',
            headers: [{ key: 'Authorization', value: '' }],
            setup_note: 'Set the Authorization header to: Bearer YOUR_TOKEN.',
            tags: ['github', 'issues'],
            category: 'integrations',
            repository: REPO_URL,
            repository_label: 'PeckBoard/plugins',
            compatible: true,
          },
        ],
      }),
    })
  })

  return state
}

test('aggregate browse: kind/category/tag filters and the MCP add flow', async ({
  request,
  page,
  baseURL,
}) => {
  expect(baseURL).toBeTruthy()
  const token = await authenticate(request)
  const state = await mockAggregateRegistry(page)

  await loadAppAt(page, token, '/plugin-registry')
  await expect(page.getByTestId('plugin-registry-panel')).toBeVisible({ timeout: 10_000 })

  // Both kinds listed; the count reflects the full catalog.
  await expect(page.getByTestId('registry-plugin-demo')).toBeVisible()
  await expect(page.getByTestId('registry-mcp-playwright')).toBeVisible()
  await expect(page.getByTestId('registry-mcp-github')).toBeVisible()
  await expect(page.getByTestId('registry-result-count')).toHaveText('3 of 3 shown')

  // Kind chips narrow to one side.
  await page.getByTestId('registry-kind-plugins').click()
  await expect(page.getByTestId('registry-mcp-playwright')).toHaveCount(0)
  await expect(page.getByTestId('registry-plugin-demo')).toBeVisible()
  await page.getByTestId('registry-kind-mcp').click()
  await expect(page.getByTestId('registry-plugin-demo')).toHaveCount(0)
  await expect(page.getByTestId('registry-mcp-playwright')).toBeVisible()
  await page.getByTestId('registry-kind-all').click()

  // Category dropdown (options populated from the data).
  await page.getByTestId('registry-filter-category').selectOption('integrations')
  await expect(page.getByTestId('registry-mcp-github')).toBeVisible()
  await expect(page.getByTestId('registry-mcp-playwright')).toHaveCount(0)
  await expect(page.getByTestId('registry-plugin-demo')).toHaveCount(0)

  // Tags live behind a searchable dropdown (no tag wall); picking one
  // narrows the list and shows a removable active-tag chip.
  await page.getByTestId('registry-clear-filters').click()
  await page.getByTestId('registry-tag-filter').click()
  await page.getByTestId('registry-tag-browser').click()
  await expect(page.getByTestId('registry-result-count')).toHaveText('1 of 3 shown')
  await expect(page.getByTestId('registry-mcp-playwright')).toBeVisible()
  await expect(page.getByTestId('registry-active-tag-browser')).toBeVisible()
  await page.getByTestId('registry-clear-filters').click()

  // Search hits tags too.
  await page.getByTestId('registry-search').fill('code-review')
  await expect(page.getByTestId('registry-plugin-demo')).toBeVisible()
  await expect(page.getByTestId('registry-mcp-github')).toHaveCount(0)
  await page.getByTestId('registry-clear-filters').click()

  // Row → details modal: a tag chip inside applies the filter and closes.
  await page.getByTestId('registry-open-demo').click()
  const pluginDetail = page.getByTestId('registry-detail-modal')
  await expect(pluginDetail).toBeVisible()
  await expect(pluginDetail).toContainText('A demo plugin from the registry.')
  await pluginDetail.getByTestId('registry-detail-tag-git').click()
  await expect(pluginDetail).toHaveCount(0)
  await expect(page.getByTestId('registry-result-count')).toHaveText('1 of 3 shown')
  await page.getByTestId('registry-clear-filters').click()

  // MCP details modal: config, setup note, and Add from the modal opens
  // the prefilled editor.
  await page.getByTestId('registry-open-mcp-github').click()
  const mcpDetail = page.getByTestId('registry-detail-modal')
  await expect(mcpDetail).toBeVisible()
  await expect(mcpDetail).toContainText('https://api.githubcopilot.com/mcp/')
  await expect(mcpDetail).toContainText('Set the Authorization header to: Bearer YOUR_TOKEN.')
  await mcpDetail.getByTestId('registry-modal-add-mcp-github').click()
  await expect(mcpDetail).toHaveCount(0)
  const editor = page.getByTestId('mcp-server-modal')
  await expect(editor).toBeVisible()
  await expect(page.getByTestId('mcp-field-name')).toHaveValue('github')
  await editor.getByRole('button', { name: 'Cancel' }).click()
  await expect(editor).toHaveCount(0)
  await page.screenshot({ path: 'e2e/test-results/registry-browse.png', fullPage: true })

  // ── MCP add flow: prefilled editor → PUT → row flips to Added ────
  await page.getByTestId('registry-add-mcp-playwright').click()
  const modal = page.getByTestId('mcp-server-modal')
  await expect(modal).toBeVisible()
  await expect(page.getByTestId('mcp-field-name')).toHaveValue('playwright')
  await expect(page.getByTestId('mcp-field-command')).toHaveValue('npx')
  await page.getByTestId('mcp-server-save').click()
  await expect(modal).toHaveCount(0)
  expect(state.lastPut?.servers?.[0]?.name).toBe('playwright')
  expect(state.lastPut?.servers?.[0]?.args).toEqual(['@playwright/mcp@latest'])
  const addBtn = page.getByTestId('registry-add-mcp-playwright')
  await expect(addBtn).toHaveText('Added')
  await expect(addBtn).toBeDisabled()
})

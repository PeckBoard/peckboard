import { test, expect, type APIRequestContext, type Page } from '../harness'

/**
 * UI e2e for the plugin consent dialog (replaces the old approval prompt).
 *
 * `/api/plugins` reports each component plugin's `request` (everything its
 * manifest asks for, with hosts / programs / paths / SSH hosts / secrets),
 * `previous_grant` on an update, `declarations` and, when it runs programs,
 * `enforcement`. The dialog lists every capability in plain words with its
 * parameters, lets the operator narrow the grant, and POSTs the narrowed
 * grant to `/api/plugins/{id}/grants`. The catalog and the grant endpoint
 * are mocked so each state is deterministic; the server side (grant checks,
 * update rules) is covered by `tests/plugin_grants.rs`.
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

/** Everything a fairly demanding plugin asks for. */
function richRequest(): Json {
  return {
    capabilities: [
      'store',
      'settings',
      'secrets',
      'http',
      'exec',
      'exec-network',
      'paths',
      'ssh',
      'ssh-keys',
      'sessions-read',
    ],
    network: {
      hosts: ['api.example.com', '*.cdn.example.com'],
      origin_settings: ['base_url'],
      loopback: false,
      lan: true,
    },
    exec_programs: ['git', 'rg'],
    paths: [{ prefix: '~/notes', mode: 'read-write' }],
    ssh_hosts: ['*'],
    secrets: ['api_token'],
    concurrency: null,
    allow_unsandboxed: false,
  }
}

function richDeclarations(): Json {
  return {
    mcp_tools: ['search_notes'],
    public_routes: ['POST /plugin-api/hook'],
    authed_routes: ['GET /api/plugin-ui/demo/'],
    ui_items: 2,
    ui_connect: ['https://api.example.com'],
    ui_popups: false,
    schedules: [['sync', 300]],
    concurrency: 4,
    memory_mib: 128,
    deadline_secs: 15,
  }
}

function enforcement(sandbox: boolean): Json {
  return {
    sandbox,
    platform: 'linux',
    abi: sandbox ? 4 : 0,
    not_enforced: sandbox
      ? [
          {
            part: 'abstract-unix',
            description: 'Programs can reach abstract Unix sockets of other programs.',
          },
        ]
      : [],
    limits: [
      { limit: 'process-list', description: 'Programs can see the list of running processes.' },
    ],
  }
}

function plugin(over: Json): Json {
  return {
    name: 'demo',
    description: 'Searches your notes and syncs them.',
    version: '1.2.0',
    repository: '',
    hooks: ['mcp.tool.invoke', 'schedule.fire'],
    permissions: (richRequest().capabilities as string[]).slice(),
    granted: [],
    status: 'pending',
    request: richRequest(),
    grant: null,
    previous_grant: null,
    declarations: richDeclarations(),
    enforcement: enforcement(true),
    embedded: false,
    error: null,
    ...over,
  }
}

/** Mock the catalog with `plugins` and record every grant POST. */
async function mockCatalog(page: Page, plugins: () => Json[], onGrant?: (body: Json) => void) {
  const posts: Json[] = []
  await page.route('**/api/plugins', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugins: [], ui_panels: [], wasm_plugins: plugins() }),
    })
  })
  await page.route('**/api/plugins/*/grants', async (route) => {
    const body = route.request().postDataJSON() as Json
    posts.push(body)
    onGrant?.(body)
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugin: { name: 'demo', status: 'approved' } }),
    })
  })
  return posts
}

test('consent lists capabilities in plain words and sends a narrowed grant', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  let status = 'pending'
  const posts = await mockCatalog(
    page,
    () => [plugin({ status })],
    () => {
      status = 'approved'
    },
  )
  await loadAppAt(page, token, '/')

  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await expect(dialog.getByTestId('plugin-consent-name')).toHaveText('demo')

  // Each capability in plain words, with its parameters.
  const caps = dialog.getByTestId('consent-capabilities')
  await expect(caps.locator('[data-capability="http"]')).toContainText('Connect to the internet')
  await expect(caps.locator('[data-param="host:api.example.com"]')).toBeVisible()
  await expect(caps.locator('[data-param="host:*.cdn.example.com"]')).toContainText(
    'any host under cdn.example.com',
  )
  await expect(caps.locator('[data-param="origin:base_url"]')).toContainText('base_url')
  await expect(caps.locator('[data-param="lan"]')).toContainText('your local network')
  await expect(caps.locator('[data-param="program:git"]')).toBeVisible()
  await expect(caps.locator('[data-param="program:rg"]')).toBeVisible()
  await expect(caps.locator('[data-param="path:~/notes"]')).toBeVisible()
  await expect(caps.locator('[data-param="ssh:*"]')).toContainText('any host')
  await expect(caps.locator('[data-param="secret:api_token"]')).toBeVisible()
  await expect(dialog.getByTestId('consent-all-folders')).toContainText('all folders')

  // What this system does not enforce, and what is always true.
  await expect(dialog.getByTestId('consent-not-enforced')).toContainText(
    'Not enforced on this system',
  )
  await expect(dialog.getByTestId('consent-not-enforced')).toContainText('abstract Unix sockets')
  await expect(dialog.getByTestId('consent-limits')).toContainText('list of running processes')
  // A sandbox exists here: no "allow unsandboxed" tick box.
  await expect(dialog.getByTestId('consent-allow-unsandboxed')).toHaveCount(0)

  // What it adds.
  const decl = dialog.getByTestId('consent-declarations')
  await expect(decl.getByTestId('consent-public-routes')).toContainText('POST /plugin-api/hook')
  await expect(decl.getByTestId('consent-ui-connect')).toContainText('https://api.example.com')
  await expect(decl.getByTestId('consent-schedules')).toContainText('every 5 min')

  // Narrow: drop a host, drop programs (their refinement goes with them),
  // read-only notes, fewer calls at once.
  await expect(dialog.getByTestId('consent-narrowed')).toHaveCount(0)
  await caps.locator('[data-param="host:*.cdn.example.com"] input').uncheck()
  await dialog.getByTestId('consent-cap-exec').uncheck()
  await expect(dialog.getByTestId('consent-cap-exec-network')).toBeDisabled()
  await expect(dialog.getByTestId('consent-cap-exec-network')).not.toBeChecked()
  await dialog.getByTestId('consent-path-mode-~/notes').selectOption('read')
  await dialog.getByTestId('consent-concurrency').selectOption('2')
  await expect(dialog.getByTestId('consent-narrowed')).toBeVisible()

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect(dialog).toHaveCount(0)
  expect(posts).toHaveLength(1)
  const body = posts[0] as { decision: string; grant: Json }
  expect(body.decision).toBe('grant')
  const g = body.grant as {
    capabilities: string[]
    network: { hosts: string[]; lan: boolean; origin_settings: string[] }
    exec_programs: string[]
    paths: { prefix: string; mode: string }[]
    ssh_hosts: string[]
    concurrency: number
    allow_unsandboxed: boolean
  }
  expect(g.capabilities).not.toContain('exec')
  expect(g.capabilities).not.toContain('exec-network')
  expect(g.capabilities).toContain('http')
  expect(g.network.hosts).toEqual(['api.example.com'])
  expect(g.network.origin_settings).toEqual(['base_url'])
  expect(g.network.lan).toBe(true)
  expect(g.exec_programs).toEqual([])
  expect(g.paths).toEqual([{ prefix: '~/notes', mode: 'read' }])
  expect(g.ssh_hosts).toEqual(['*'])
  expect(g.concurrency).toBe(2)
  expect(g.allow_unsandboxed).toBe(false)
  await page.screenshot({ path: 'e2e/test-results/plugin-consent.png' })
})

test('consent can deny, and a refused grant keeps the dialog open', async ({ request, page }) => {
  const token = await authenticate(request)
  const posts = await mockCatalog(page, () => [plugin({})])
  // A refused grant: the server says the grant exceeds the request.
  await page.route('**/api/plugins/demo/grants', async (route) => {
    const body = route.request().postDataJSON() as Json
    posts.push(body)
    if (body.decision === 'grant') {
      await route.fulfill({
        status: 400,
        contentType: 'application/json',
        body: JSON.stringify({ error: "grant exceeds the request: program 'sh' is not requested" }),
      })
    } else {
      await route.fulfill({
        contentType: 'application/json',
        body: JSON.stringify({ plugin: { name: 'demo', status: 'denied' } }),
      })
    }
  })
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect(dialog.getByTestId('plugin-consent-error')).toContainText('is not requested')
  await expect(dialog).toBeVisible()

  await dialog.getByTestId('plugin-consent-deny').click()
  await expect(dialog).toHaveCount(0)
  expect(posts.map((p) => p.decision)).toEqual(['grant', 'deny'])
})

test('an update that asks for more shows the difference', async ({ request, page }) => {
  const token = await authenticate(request)
  const previous = richRequest() as {
    capabilities: string[]
    network: { hosts: string[] }
  }
  previous.capabilities = previous.capabilities.filter((c) => c !== 'ssh' && c !== 'ssh-keys')
  previous.network.hosts = ['api.example.com']
  const posts = await mockCatalog(page, () => [
    plugin({ status: 'update_pending', version: '2.0.0', previous_grant: previous }),
  ])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await expect(dialog).toContainText('asks for more access')

  const diff = dialog.getByTestId('consent-difference')
  await expect(diff).toContainText('New in This Version')
  await expect(diff.locator('[data-diff="cap:ssh"]')).toContainText('Connect over SSH')
  await expect(diff.locator('[data-diff="cap:ssh-keys"]')).toContainText('Use your SSH keys')
  await expect(diff.locator('[data-diff="host:*.cdn.example.com"]')).toBeVisible()
  await expect(diff.locator('[data-diff="cap:http"]')).toHaveCount(0)
  // The same items carry a "New" tag in the full list.
  await expect(dialog.locator('[data-capability="ssh"] .consent-new').first()).toBeVisible()
  await expect(dialog.locator('[data-capability="http"] > label .consent-new')).toHaveCount(0)
  await page.screenshot({ path: 'e2e/test-results/plugin-consent-update.png' })

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect.poll(() => posts.length).toBe(1)
  expect((posts[0].grant as { capabilities: string[] }).capabilities).toContain('ssh')
})

test('without a sandbox, programs need the full-access tick box', async ({ request, page }) => {
  const token = await authenticate(request)
  const posts = await mockCatalog(page, () => [
    plugin({ enforcement: enforcement(false), declarations: richDeclarations() }),
  ])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const enforce = dialog.getByTestId('consent-enforcement')
  await expect(enforce).toContainText('has no sandbox')
  const tick = dialog.getByTestId('consent-allow-unsandboxed')
  await expect(tick).not.toBeChecked()
  await tick.check()
  await dialog.getByTestId('plugin-consent-allow').click()
  await expect.poll(() => posts.length).toBe(1)
  expect((posts[0].grant as { allow_unsandboxed: boolean }).allow_unsandboxed).toBe(true)
})

test('a legacy plugin updates in one click and opens consent', async ({ request, page }) => {
  const token = await authenticate(request)
  let installed = false
  let installBody: Json | null = null
  await mockCatalog(page, () => [
    installed
      ? plugin({ name: 'old-tool' })
      : {
          name: 'old-tool',
          description: 'Built for the old plugin runtime; install the new version.',
          version: '',
          repository: '',
          hooks: [],
          permissions: [],
          granted: [],
          status: 'legacy',
          request: null,
          grant: null,
          previous_grant: null,
          declarations: null,
          enforcement: null,
          embedded: false,
          error: null,
        },
  ])
  await page.route('**/api/plugins/registry/install', async (route) => {
    installBody = route.request().postDataJSON() as Json
    installed = true
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugin: { name: 'old-tool', status: 'pending' } }),
    })
  })
  await loadAppAt(page, token, '/plugins')
  const row = page.getByTestId('wasm-plugin-old-tool')
  await expect(row).toBeVisible({ timeout: 10_000 })
  await expect(row).toHaveAttribute('data-status', 'legacy')
  await expect(row).toContainText('Needs update')
  await page.screenshot({ path: 'e2e/test-results/plugin-legacy-row.png' })

  await row.getByTestId('wasm-plugin-update-old-tool').click()
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible()
  await expect(dialog.getByTestId('plugin-consent-name')).toHaveText('old-tool')
  // Searched every repository: no repository pinned.
  expect(installBody).toEqual({ id: 'old-tool' })
  await expect(row).toHaveAttribute('data-status', 'pending')
})

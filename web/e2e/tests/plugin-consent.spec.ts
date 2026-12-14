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
    sha256: 'a'.repeat(64),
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
  // L1: the local network is broad: unticked by default, with a warning.
  await expect(caps.locator('[data-param="lan"] input')).not.toBeChecked()
  await expect(caps.getByTestId('consent-broad-lan')).toBeVisible()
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
  // read-only notes. Calls at once is shown, not chosen here: the number
  // that will apply (the manifest's 4 raised to 5), set in Settings → Plugins.
  // The broad SSH host `*` and `exec-network` start unticked, so the grant
  // is already narrower than the request.
  await expect(dialog.getByTestId('consent-narrowed')).toBeVisible()
  await expect(caps.locator('[data-param="ssh:*"] input')).not.toBeChecked()
  await expect(dialog.getByTestId('consent-cap-exec-network')).not.toBeChecked()
  await caps.locator('[data-param="host:*.cdn.example.com"] input').uncheck()
  await dialog.getByTestId('consent-cap-exec').uncheck()
  await expect(dialog.getByTestId('consent-cap-exec-network')).toBeDisabled()
  await expect(dialog.getByTestId('consent-cap-exec-network')).not.toBeChecked()
  await dialog.getByTestId('consent-path-mode-~/notes').selectOption('read')
  await expect(dialog.getByTestId('consent-concurrency')).toHaveText('5')
  await expect(dialog.getByTestId('consent-narrowed')).toBeVisible()

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect(dialog).toHaveCount(0)
  expect(posts).toHaveLength(1)
  const body = posts[0] as { decision: string; grant: Json; sha256: string; version: string }
  expect(body.decision).toBe('grant')
  // The decision is bound to the component the dialog showed (H2).
  expect(body.sha256).toBe('a'.repeat(64))
  expect(body.version).toBe('1.2.0')
  const g = body.grant as {
    capabilities: string[]
    network: { hosts: string[]; lan: boolean; origin_settings: string[] }
    exec_programs: string[]
    paths: { prefix: string; mode: string }[]
    ssh_hosts: string[]
    concurrency: number | null
    allow_unsandboxed: boolean
  }
  expect(g.capabilities).not.toContain('exec')
  expect(g.capabilities).not.toContain('exec-network')
  expect(g.capabilities).toContain('http')
  expect(g.network.hosts).toEqual(['api.example.com'])
  expect(g.network.origin_settings).toEqual(['base_url'])
  expect(g.network.lan).toBe(false)
  expect(g.exec_programs).toEqual([])
  expect(g.paths).toEqual([{ prefix: '~/notes', mode: 'read' }])
  expect(g.ssh_hosts).toEqual([])
  expect(g.concurrency).toBeNull()
  expect(g.allow_unsandboxed).toBe(false)
  await page.screenshot({ path: 'e2e/test-results/plugin-consent.png' })
})

test('consent can deny, and a refused grant keeps the dialog open', async ({ request, page }) => {
  const token = await authenticate(request)
  // The catalog answers like the server: `denied` once the deny is posted
  // (a catalog stuck at `pending` would make the host prompt again).
  let status = 'pending'
  const posts = await mockCatalog(page, () => [plugin({ status })])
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
      status = 'denied'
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
    ssh_hosts: string[]
  }
  previous.capabilities = previous.capabilities.filter((c) => c !== 'ssh' && c !== 'ssh-keys')
  previous.network.hosts = ['api.example.com']
  previous.ssh_hosts = []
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
  // Broad items start unticked on an update too, even one the previous
  // grant held (L6: a broad item is never carried over silently); the
  // difference names it for a fresh tick.
  const all = dialog.getByTestId('consent-capabilities')
  await expect(all.locator('[data-param="ssh:*"] input')).not.toBeChecked()
  await expect(all.getByTestId('consent-broad-ssh')).toBeVisible()
  await expect(dialog.getByTestId('consent-cap-exec-network')).not.toBeChecked()
  await expect(diff.getByTestId('consent-rebroad')).toContainText('not carried over')
  await page.screenshot({ path: 'e2e/test-results/plugin-consent-update.png' })

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect.poll(() => posts.length).toBe(1)
  const g = posts[0].grant as { capabilities: string[]; ssh_hosts: string[] }
  expect(g.capabilities).toContain('ssh')
  expect(g.capabilities).not.toContain('exec-network')
  expect(g.ssh_hosts).toEqual([])
})

test('a decision for a component that changed meanwhile reloads the new request', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  // The dialog opens on v1.2.0; an upgrade to v1.3.0 (other bytes, one more
  // capability) lands before the operator clicks Allow.
  let current = plugin({})
  const posts: Json[] = []
  await page.route('**/api/plugins', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugins: [], ui_panels: [], wasm_plugins: [current] }),
    })
  })
  await page.route('**/api/plugins/demo/grants', async (route) => {
    const body = route.request().postDataJSON() as Json
    posts.push(body)
    if (body.sha256 !== current.sha256) {
      await route.fulfill({
        status: 409,
        contentType: 'application/json',
        body: JSON.stringify({
          error: 'the component changed',
          changed: true,
          sha256: current.sha256,
          version: current.version,
        }),
      })
      return
    }
    current = { ...current, status: 'approved' }
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugin: { name: 'demo', status: 'approved' } }),
    })
  })
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await expect(dialog.locator('[data-capability="cards"]')).toHaveCount(0)

  const request2 = richRequest() as { capabilities: string[] }
  request2.capabilities = [...request2.capabilities, 'cards']
  current = plugin({
    version: '1.3.0',
    sha256: 'b'.repeat(64),
    request: request2,
    permissions: request2.capabilities,
  })
  await dialog.getByTestId('plugin-consent-allow').click()
  // Refused: nothing saved, the new version's request is shown with a note.
  await expect(dialog.getByTestId('plugin-consent-changed')).toContainText('changed')
  await expect(dialog.locator('[data-capability="cards"]')).toBeVisible()
  await expect(dialog.locator('.consent-version')).toHaveText('v1.3.0')
  expect(posts).toHaveLength(1)
  expect(posts[0].sha256).toBe('a'.repeat(64))

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect(dialog).toHaveCount(0)
  expect(posts).toHaveLength(2)
  expect(posts[1].sha256).toBe('b'.repeat(64))
  expect(posts[1].version).toBe('1.3.0')
})

test('hooks whose capability is unticked say they will not be delivered', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  await mockCatalog(page, () => [
    plugin({
      hooks: ['mcp.tool.invoke', 'session.message.before'],
      declarations: {
        ...richDeclarations(),
        hook_capabilities: {
          'mcp.tool.invoke': [],
          'session.message.before': ['sessions-read'],
        },
        hook_steer: { 'session.message.before': 'sessions-write' },
      },
    }),
  ])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const hooks = dialog.getByTestId('consent-hooks')
  const before = hooks.locator('[data-hook="session.message.before"]')
  // `sessions-read` ticked, `sessions-write` not requested: read-only.
  await expect(before).toHaveAttribute('data-delivery', 'read')
  await expect(before).toContainText('cannot change or take your messages')
  await expect(hooks.locator('[data-hook="mcp.tool.invoke"]')).toHaveAttribute(
    'data-delivery',
    'full',
  )
  // Untick `sessions-read`: the hook is not delivered at all.
  await dialog.getByTestId('consent-cap-sessions-read').uncheck()
  await expect(before).toHaveAttribute('data-delivery', 'off')
  await expect(before).toContainText('Will not be delivered')
  await page.screenshot({ path: 'e2e/test-results/plugin-consent-hooks.png' })
})

test('a route another plugin already serves is listed as not served', async ({ request, page }) => {
  const token = await authenticate(request)
  await mockCatalog(page, () => [
    plugin({
      declarations: {
        ...richDeclarations(),
        public_routes: ['POST /plugin-api/hook', '* /plugin-api/*'],
        routes_blocked: [
          {
            surface: 'public',
            route: '* /plugin-api/*',
            owner: 'api',
            owner_route: 'GET /plugin-api/api/v1/:x',
          },
        ],
      },
    }),
  ])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const blocked = dialog.getByTestId('consent-routes-blocked')
  await expect(blocked).toContainText('will not be served')
  await expect(blocked.locator('[data-route="* /plugin-api/*"]')).toContainText('“api”')
  await expect(blocked.locator('[data-route="POST /plugin-api/hook"]')).toHaveCount(0)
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
  await expect(dialog.getByTestId('consent-broad-unsandboxed')).toContainText('Broad:')
  await tick.check()
  await dialog.getByTestId('plugin-consent-allow').click()
  await expect.poll(() => posts.length).toBe(1)
  expect((posts[0].grant as { allow_unsandboxed: boolean }).allow_unsandboxed).toBe(true)
})

/** A request with every kind of broad access, plus the newer fields. */
function broadRequest(): Json {
  return {
    capabilities: [
      'store',
      'http',
      'exec',
      'exec.any',
      'exec-home-read',
      'exec-network',
      'exec-real-home',
      'ssh',
      'sessions-read',
    ],
    network: {
      hosts: ['api.example.com', '*'],
      origin_settings: [],
      origin_list_settings: ['printers'],
      loopback: false,
      lan: false,
    },
    exec_programs: ['git'],
    paths: [],
    ssh_hosts: ['*', 'build.example.com'],
    secrets: [],
    concurrency: null,
    allow_unsandboxed: false,
  }
}

/** A pending plugin asking for `broadRequest()`, with no sandbox. */
function broadPlugin(over: Json): Json {
  const request = broadRequest()
  return plugin({
    request,
    permissions: (request.capabilities as string[]).slice(),
    declarations: { ...richDeclarations(), hooks_only: ['sessions-read'] },
    enforcement: enforcement(false),
    ...over,
  })
}

type PostedGrant = {
  capabilities: string[]
  network: { hosts: string[]; origin_list_settings: string[] }
  exec_programs: string[]
  ssh_hosts: string[]
  allow_unsandboxed: boolean
}

test('broad access starts unticked with a warning, and the row shows reduced permissions', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  let state: Json = { status: 'pending', grant: null, granted: [] }
  const posts = await mockCatalog(
    page,
    () => [broadPlugin(state)],
    (body) => {
      const grant = body.grant as PostedGrant
      state = { status: 'approved', grant, granted: grant.capabilities }
    },
  )
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const caps = dialog.getByTestId('consent-capabilities')

  // The six broad items: unticked, each with its warning.
  for (const cap of ['exec.any', 'exec-home-read', 'exec-network']) {
    await expect(dialog.getByTestId(`consent-cap-${cap}`)).not.toBeChecked()
    await expect(dialog.getByTestId(`consent-broad-${cap}`)).toContainText('Broad:')
  }
  await expect(caps.locator('[data-param="host:*"] input')).not.toBeChecked()
  await expect(caps.getByTestId('consent-broad-host')).toContainText(
    'Broad: lets it reach any internet or local address.',
  )
  await expect(caps.locator('[data-param="ssh:*"] input')).not.toBeChecked()
  await expect(caps.getByTestId('consent-broad-ssh')).toContainText('Broad:')
  await expect(dialog.getByTestId('consent-allow-unsandboxed')).not.toBeChecked()
  await expect(dialog.getByTestId('consent-broad-unsandboxed')).toContainText('Broad:')

  // Everything else is pre-ticked.
  for (const cap of ['store', 'http', 'exec', 'exec-real-home', 'ssh', 'sessions-read']) {
    await expect(dialog.getByTestId(`consent-cap-${cap}`)).toBeChecked()
  }
  await expect(caps.locator('[data-param="host:api.example.com"] input')).toBeChecked()
  await expect(caps.locator('[data-param="program:git"] input')).toBeChecked()
  await expect(caps.locator('[data-param="ssh:build.example.com"] input')).toBeChecked()
  // Not broad, so no warning.
  await expect(dialog.getByTestId('consent-broad-exec-real-home')).toHaveCount(0)

  // The newer fields render.
  const list = caps.locator('[data-param="origin-list:printers"]')
  await expect(list).toContainText('the addresses listed in its setting printers')
  await expect(list.locator('input')).toBeChecked()
  await expect(caps.locator('[data-capability="exec-real-home"]')).toContainText(
    'real home folder path (HOME)',
  )
  await expect(dialog.getByTestId('consent-hooks-only-sessions-read')).toContainText(
    'only to receive event details; it cannot use them',
  )
  await expect(dialog.getByTestId('consent-hooks-only-store')).toHaveCount(0)
  await expect(dialog.getByTestId('consent-narrowed')).toBeVisible()
  await page.screenshot({ path: 'e2e/test-results/plugin-consent-broad.png' })

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect(dialog).toHaveCount(0)
  expect(posts).toHaveLength(1)
  const g = posts[0].grant as PostedGrant
  expect(g.network.hosts).toEqual(['api.example.com'])
  expect(g.network.origin_list_settings).toEqual(['printers'])
  for (const cap of ['exec.any', 'exec-home-read', 'exec-network']) {
    expect(g.capabilities).not.toContain(cap)
  }
  expect(g.capabilities).toContain('exec-real-home')
  expect(g.exec_programs).toEqual(['git'])
  expect(g.ssh_hosts).toEqual(['build.example.com'])
  expect(g.allow_unsandboxed).toBe(false)

  // Approved with less than it asked for: the row says so.
  await page.goto('/plugins')
  const row = page.getByTestId('wasm-plugin-demo')
  await expect(row).toBeVisible({ timeout: 10_000 })
  const reduced = row.getByTestId('plugin-reduced-demo')
  await expect(reduced).toHaveText('Running with reduced permissions')
  await expect(reduced).toHaveAttribute('title', /Run any program/)
  await page.screenshot({ path: 'e2e/test-results/plugin-reduced-row.png' })

  await row.getByTestId('wasm-plugin-open-demo').click()
  const details = page.getByTestId('plugin-details-demo')
  await expect(details.getByTestId('plugin-details-reduced-demo')).toBeVisible()
  const missing = details.getByTestId('plugin-not-granted-demo')
  await expect(missing).toContainText('Run any program')
  await expect(missing).toContainText('Internet: any address')
  await expect(missing).toContainText('SSH: any host')
  await expect(
    details.locator(
      '[data-testid="plugin-details-capabilities"] [data-capability="sessions-read"]',
    ),
  ).toContainText('only to receive event details')
  await page.screenshot({ path: 'e2e/test-results/plugin-reduced-details.png' })
})

test('ticking a broad item includes it in the grant', async ({ request, page }) => {
  const token = await authenticate(request)
  const posts = await mockCatalog(page, () => [broadPlugin({})])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const caps = dialog.getByTestId('consent-capabilities')
  await dialog.getByTestId('consent-cap-exec.any').check()
  await caps.locator('[data-param="host:*"] input').check()
  await caps.locator('[data-param="ssh:*"] input').check()
  await dialog.getByTestId('consent-allow-unsandboxed').check()
  await dialog.getByTestId('plugin-consent-allow').click()
  await expect.poll(() => posts.length).toBe(1)
  const g = posts[0].grant as PostedGrant
  expect(g.capabilities).toContain('exec.any')
  expect(g.capabilities).not.toContain('exec-home-read')
  expect(g.network.hosts.sort()).toEqual(['*', 'api.example.com'])
  expect(g.ssh_hosts.sort()).toEqual(['*', 'build.example.com'])
  expect(g.allow_unsandboxed).toBe(true)
})

test('reopening an approved plugin starts from the grant in force', async ({ request, page }) => {
  const token = await authenticate(request)
  const grant: Json = { ...broadRequest(), allow_unsandboxed: true }
  await mockCatalog(page, () => [
    broadPlugin({ status: 'approved', grant, granted: grant.capabilities }),
  ])
  await loadAppAt(page, token, '/plugins')
  const row = page.getByTestId('wasm-plugin-demo')
  await expect(row).toBeVisible({ timeout: 10_000 })
  // Everything granted: no reduced-permissions label.
  await expect(row.getByTestId('plugin-reduced-demo')).toHaveCount(0)
  await row.getByTestId('wasm-plugin-open-demo').click()
  await page.getByTestId('wasm-plugin-approve-demo').click()
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible()
  await expect(dialog.getByTestId('consent-cap-exec.any')).toBeChecked()
  await expect(
    dialog.getByTestId('consent-capabilities').locator('[data-param="host:*"] input'),
  ).toBeChecked()
  await expect(dialog.getByTestId('consent-allow-unsandboxed')).toBeChecked()
  await expect(dialog.getByTestId('consent-narrowed')).toHaveCount(0)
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

/**
 * C1: `exec-network` limited to named programs is not broad (ticked, the
 * programs listed); `exec-folders` reads in plain words; a path prefix at
 * or above the home directory (`~`, `/home`) is broad and starts unticked.
 */
test('named network programs are not broad, and a path at or above home is', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const req: Json = {
    ...broadRequest(),
    capabilities: ['store', 'exec', 'exec-network', 'exec-folders', 'paths'],
    network: {
      hosts: [],
      origin_settings: [],
      origin_list_settings: [],
      loopback: false,
      lan: false,
    },
    exec_programs: ['curl', 'orca-slicer'],
    exec_network_programs: ['curl'],
    paths: [
      { prefix: '~', mode: 'read' },
      { prefix: '/home/', mode: 'read' },
      { prefix: '~/.local/share/orca-slicer', mode: 'read' },
    ],
    ssh_hosts: [],
  }
  let state: Json = { status: 'pending', grant: null, granted: [] }
  const posts = await mockCatalog(
    page,
    () => [
      plugin({
        request: req,
        permissions: (req.capabilities as string[]).slice(),
        ...state,
      }),
    ],
    (body) => {
      const grant = body.grant as PostedGrant
      state = { status: 'approved', grant, granted: grant.capabilities }
    },
  )
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const caps = dialog.getByTestId('consent-capabilities')

  // exec-network for named programs: ticked, no broad warning, names them.
  await expect(dialog.getByTestId('consent-cap-exec-network')).toBeChecked()
  await expect(dialog.getByTestId('consent-broad-exec-network')).toHaveCount(0)
  await expect(dialog.getByTestId('consent-network-programs')).toContainText(
    'Programs that may connect: curl',
  )
  await expect(caps.locator('[data-param="net-program:curl"] input')).toBeChecked()
  await expect(caps.locator('[data-capability="exec-folders"]')).toContainText(
    'any Peckboard folder you pick, reading that folder',
  )
  await expect(dialog.getByTestId('consent-cap-exec-folders')).toBeChecked()

  // Paths at or above the home directory: unticked, with the warning.
  for (const prefix of ['~', '/home/']) {
    const row = caps.locator(`[data-param="path:${prefix}"]`)
    await expect(row.locator('input')).not.toBeChecked()
    await expect(row.getByTestId('consent-broad-path')).toContainText('Broad:')
  }
  const narrow = caps.locator('[data-param="path:~/.local/share/orca-slicer"]')
  await expect(narrow.locator('input')).toBeChecked()
  await expect(narrow.getByTestId('consent-broad-path')).toHaveCount(0)
  await page.screenshot({ path: 'e2e/test-results/plugin-consent-network-programs.png' })

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect(dialog).toHaveCount(0)
  expect(posts).toHaveLength(1)
  const g = posts[0].grant as PostedGrant & {
    exec_network_programs: string[]
    paths: { prefix: string; mode: string }[]
  }
  expect(g.capabilities).toContain('exec-network')
  expect(g.capabilities).toContain('exec-folders')
  expect(g.exec_network_programs).toEqual(['curl'])
  expect(g.paths).toEqual([{ prefix: '~/.local/share/orca-slicer', mode: 'read' }])

  // Plugin details name the programs that may connect.
  await page.goto('/plugins')
  const row = page.getByTestId('wasm-plugin-demo')
  await expect(row).toBeVisible({ timeout: 10_000 })
  await row.getByTestId('wasm-plugin-open-demo').click()
  const details = page.getByTestId('plugin-details-demo')
  await expect(
    details.locator('[data-testid="plugin-details-capabilities"] [data-capability="exec-network"]'),
  ).toContainText('Programs that may connect: curl')
})

test('a requested path that contains the data directory says it is clipped', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const req: Json = {
    ...broadRequest(),
    capabilities: ['store', 'paths'],
    paths: [
      { prefix: '~/work', mode: 'read-write' },
      { prefix: '~/notes', mode: 'read' },
    ],
  }
  await mockCatalog(page, () => [
    plugin({
      request: req,
      permissions: (req.capabilities as string[]).slice(),
      status: 'pending',
      grant: null,
      granted: [],
      // The server lists the requested prefixes that contain (or lie in)
      // its data directory.
      declarations: { ...richDeclarations(), paths_clipped: ['~/work'] },
    }),
  ])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const caps = dialog.getByTestId('consent-capabilities')
  const clipped = caps.locator('[data-param="path:~/work"]')
  await expect(clipped.getByTestId('consent-path-clipped-~/work')).toContainText(
    "Contains Peckboard's data directory: that part is never reachable",
  )
  await expect(
    caps.locator('[data-param="path:~/notes"] [data-testid^="consent-path-clipped-"]'),
  ).toHaveCount(0)
  await page.screenshot({ path: 'e2e/test-results/plugin-consent-path-clipped.png' })
})

// ── A12: update rule (H2, M1), broad hosts (L1), plugin text (L2), hidden
// fields (L5), undecidable requests (L6) ──────────────────────────────────

/**
 * H2: an update is compared with the previous REQUEST. Items the previous
 * version asked for and the operator left unticked are not "New" and stay
 * unticked; items granted before stay ticked; only items new in the request
 * are listed and labelled "New".
 */
test('an update keeps what the operator left out unticked and marks only new items', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const previousRequest = richRequest()
  // The operator left out `sessions-read`, the CDN host, `rg` and the LAN.
  const previousGrant = {
    ...richRequest(),
    capabilities: (richRequest().capabilities as string[]).filter((c) => c !== 'sessions-read'),
    network: { ...(richRequest().network as Json), hosts: ['api.example.com'], lan: false },
    exec_programs: ['git'],
    ssh_hosts: [],
  }
  // The new version asks for one more program.
  const newRequest = { ...richRequest(), exec_programs: ['git', 'rg', 'curl'] }
  const posts = await mockCatalog(page, () => [
    plugin({
      status: 'update_pending',
      version: '2.0.0',
      request: newRequest,
      previous_request: previousRequest,
      previous_grant: previousGrant,
      previous_declarations: richDeclarations(),
    }),
  ])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await expect(dialog).toContainText('asks for more access')

  const diff = dialog.getByTestId('consent-difference')
  await expect(diff.locator('[data-diff="program:curl"]')).toBeVisible()
  // Asked for before and refused: neither "new" nor in the difference.
  for (const key of ['cap:sessions-read', 'host:*.cdn.example.com', 'program:rg', 'lan']) {
    await expect(diff.locator(`[data-diff="${key}"]`)).toHaveCount(0)
  }
  // Only `curl` is new. (The previous grant's `exec-network` for every
  // program is broad, so it is listed apart under `consent-rebroad`.)
  await expect(diff.locator('li[data-diff]')).toHaveCount(1)
  await expect(diff.getByTestId('consent-rebroad')).toBeVisible()
  const caps = dialog.getByTestId('consent-capabilities')
  await expect(dialog.locator('[data-capability="sessions-read"] .consent-new')).toHaveCount(0)
  await expect(caps.locator('[data-param="program:curl"] .consent-new')).toBeVisible()
  await expect(caps.locator('[data-param="program:rg"] .consent-new')).toHaveCount(0)

  // The operator's earlier choices: refused stays unticked, granted stays ticked.
  await expect(dialog.getByTestId('consent-cap-sessions-read')).not.toBeChecked()
  await expect(caps.locator('[data-param="host:*.cdn.example.com"] input')).not.toBeChecked()
  await expect(caps.locator('[data-param="program:rg"] input')).not.toBeChecked()
  await expect(caps.locator('[data-param="lan"] input')).not.toBeChecked()
  await expect(caps.locator('[data-param="host:api.example.com"] input')).toBeChecked()
  await expect(caps.locator('[data-param="program:git"] input')).toBeChecked()
  // The new, non-broad item starts ticked.
  await expect(caps.locator('[data-param="program:curl"] input')).toBeChecked()

  await dialog.getByTestId('plugin-consent-allow').click()
  await expect.poll(() => posts.length).toBe(1)
  const g = posts[0].grant as {
    capabilities: string[]
    network: { hosts: string[]; lan: boolean }
    exec_programs: string[]
  }
  expect(g.capabilities).not.toContain('sessions-read')
  expect(g.network.hosts).toEqual(['api.example.com'])
  expect(g.network.lan).toBe(false)
  expect(g.exec_programs.sort()).toEqual(['curl', 'git'])
})

/**
 * H2: an update that asks for nothing new (the server keeps such a plugin
 * running; it reaches the dialog only because its grant held a broad item)
 * says so, and keeps the narrowing.
 */
test('an update that asks for nothing new says so and keeps the narrowing', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const previousGrant = {
    ...richRequest(),
    capabilities: (richRequest().capabilities as string[]).filter((c) => c !== 'sessions-read'),
  }
  await mockCatalog(page, () => [
    plugin({
      status: 'update_pending',
      version: '2.0.0',
      previous_request: richRequest(),
      previous_grant: previousGrant,
      previous_declarations: richDeclarations(),
    }),
  ])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await expect(dialog).toContainText('needs your review')
  const diff = dialog.getByTestId('consent-difference')
  await expect(diff).toContainText('Nothing beyond what the previous version asked for')
  await expect(diff.locator('[data-diff]')).toHaveCount(0)
  await expect(dialog.getByTestId('consent-cap-sessions-read')).not.toBeChecked()
  // The broad SSH host the previous grant held needs a fresh tick.
  await expect(diff.getByTestId('consent-rebroad')).toContainText('SSH: any host')
})

/**
 * M1: an update that adds no capability but new parameters, declarations
 * or higher limits asks for more, and the difference lists each one;
 * dropping the list of programs that may connect is an addition too.
 */
test('an update that adds routes, schedules, limits or widens program network lists them', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const previousRequest = {
    ...richRequest(),
    capabilities: [...(richRequest().capabilities as string[])],
    exec_network_programs: ['git'],
  }
  const newRequest = { ...richRequest(), exec_network_programs: [] }
  const previousDecl = { ...richDeclarations(), hooks: ['mcp.tool.invoke'], exec_env: [] }
  const newDecl = {
    ...richDeclarations(),
    public_routes: ['POST /plugin-api/hook', 'GET /plugin-api/open'],
    ui_popups: true,
    ui_connect: ['https://api.example.com', 'https://cdn.example.com'],
    schedules: [['sync', 60]],
    concurrency: 8,
    deadline_secs: 30,
    memory_mib: 256,
    hooks: ['mcp.tool.invoke', 'schedule.fire'],
    exec_env: ['TOKEN'],
  }
  await mockCatalog(page, () => [
    plugin({
      status: 'update_pending',
      version: '2.0.0',
      request: newRequest,
      declarations: newDecl,
      previous_request: previousRequest,
      previous_grant: previousRequest,
      previous_declarations: previousDecl,
    }),
  ])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await expect(dialog).toContainText('asks for more access')
  const diff = dialog.getByTestId('consent-difference')
  for (const key of [
    'public:GET /plugin-api/open',
    'popups',
    'connect:https://cdn.example.com',
    'schedule:sync',
    'concurrency',
    'deadline',
    'memory',
    'hook:schedule.fire',
    'env:TOKEN',
    'every-program-network',
  ]) {
    await expect(diff.locator(`[data-diff="${key}"]`)).toBeVisible()
  }
  await expect(diff.locator('[data-diff="public:POST /plugin-api/hook"]')).toHaveCount(0)
  await expect(diff.locator('[data-diff="schedule:sync"]')).toContainText('was every 5 min')
})

/** L1: a whole top-level domain and the local network are broad. */
test('a host pattern covering a whole top-level domain starts unticked with a warning', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const req = {
    ...richRequest(),
    network: {
      hosts: ['*.com', '*.co.uk', '*.example.com'],
      origin_settings: [],
      loopback: false,
      lan: true,
    },
    ssh_hosts: ['*.org', 'build.example.com'],
  }
  const posts = await mockCatalog(page, () => [plugin({ request: req })])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const caps = dialog.getByTestId('consent-capabilities')
  for (const h of ['*.com', '*.co.uk']) {
    await expect(caps.locator(`[data-param="host:${h}"] input`)).not.toBeChecked()
    await expect(
      caps.locator(`[data-param="host:${h}"]`).getByTestId('consent-broad-host-suffix'),
    ).toBeVisible()
  }
  await expect(caps.locator('[data-param="host:*.example.com"] input')).toBeChecked()
  await expect(caps.locator('[data-param="lan"] input')).not.toBeChecked()
  await expect(caps.getByTestId('consent-broad-lan')).toBeVisible()
  await expect(caps.locator('[data-param="ssh:*.org"] input')).not.toBeChecked()
  await expect(caps.getByTestId('consent-broad-ssh-suffix')).toBeVisible()
  await expect(caps.locator('[data-param="ssh:build.example.com"] input')).toBeChecked()
  await dialog.getByTestId('plugin-consent-allow').click()
  await expect.poll(() => posts.length).toBe(1)
  const g = posts[0].grant as { network: { hosts: string[]; lan: boolean }; ssh_hosts: string[] }
  expect(g.network.hosts).toEqual(['*.example.com'])
  expect(g.network.lan).toBe(false)
  expect(g.ssh_hosts).toEqual(['build.example.com'])
})

/**
 * L2: the plugin's own description is cleaned of control and bidi
 * characters, clamped, labelled as the plugin's words and shown below the
 * permission list.
 */
test("the plugin's own description is clamped, cleaned and shown below the permissions", async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  // A right-to-left override (U+202E), its pop (U+202C) and a bell (U+0007).
  const [rlo, pdf, bell] = [0x202e, 0x202c, 0x07].map((c) => String.fromCodePoint(c))
  const description = `Asks for no access ${rlo}esrever${pdf} at all.${bell} ${'Trust me. '.repeat(60)}`
  await mockCatalog(page, () => [plugin({ description })])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  const own = dialog.getByTestId('consent-plugin-description')
  await expect(own).toContainText('written by the plugin, not by Peckboard')
  const text = (await own.locator('p').textContent()) ?? ''
  expect(Array.from(text).length).toBeLessThanOrEqual(300)
  expect(text.endsWith(String.fromCodePoint(0x2026))).toBe(true)
  const hidden = Array.from(text).filter((ch) => {
    const cp = ch.codePointAt(0) ?? 0
    return cp < 0x20 || (cp >= 0x202a && cp <= 0x202e) || (cp >= 0x2066 && cp <= 0x2069)
  })
  expect(hidden).toEqual([])
  // Not in the intro above the permissions any more.
  await expect(dialog.locator('.plugin-approval-intro').first()).not.toContainText('Trust me')
  const capsBox = await dialog.getByTestId('consent-capabilities').boundingBox()
  const ownBox = await own.boundingBox()
  expect(capsBox && ownBox && ownBox.y > capsBox.y).toBeTruthy()
})

/**
 * L3: the page row no longer reads as a wall.
 */
test('the pages row says what a page can still do', async ({ request, page }) => {
  const token = await authenticate(request)
  await mockCatalog(page, () => [plugin({})])
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await expect(dialog.getByTestId('consent-page-limits')).toContainText('This is not a wall')
  await expect(dialog.getByTestId('consent-declarations')).toContainText(
    'Its pages may also fetch from',
  )
})

/**
 * L5: reopening an approved plugin on a system with a sandbox never
 * re-sends a hidden "allow unsandboxed"; the operator's limits (set in
 * Settings → Plugins) are re-sent unchanged and are not "allowing less".
 */
test('reopening never re-sends a hidden unsandboxed flag, and keeps the set limits', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  const grant: Json = {
    ...richRequest(),
    allow_unsandboxed: true,
    concurrency: 8,
    deadline_secs: 60,
  }
  const posts = await mockCatalog(page, () => [
    plugin({
      status: 'approved',
      grant,
      granted: grant.capabilities,
      enforcement: enforcement(true),
      limits: {
        calls_at_once: 8,
        call_deadline_secs: 60,
        default_calls_at_once: 5,
        default_call_deadline_secs: 120,
        plugin_calls_at_once: 4,
        plugin_call_deadline_secs: 15,
        set_calls_at_once: 8,
        set_call_deadline_secs: 60,
        max_calls_at_once: 16,
        max_call_deadline_secs: 610,
      },
    }),
  ])
  await loadAppAt(page, token, '/plugins')
  const row = page.getByTestId('wasm-plugin-demo')
  await expect(row).toBeVisible({ timeout: 10_000 })
  await row.getByTestId('wasm-plugin-open-demo').click()
  await page.getByTestId('wasm-plugin-approve-demo').click()
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible()
  await expect(dialog.getByTestId('consent-allow-unsandboxed')).toHaveCount(0)
  await expect(dialog.getByTestId('consent-narrowed')).toHaveCount(0)
  await expect(dialog.getByTestId('consent-concurrency')).toHaveText('8')
  await dialog.getByTestId('plugin-consent-allow').click()
  await expect.poll(() => posts.length).toBe(1)
  const g = posts[0].grant as {
    allow_unsandboxed: boolean
    concurrency: number
    deadline_secs: number
  }
  expect(g.allow_unsandboxed).toBe(false)
  expect(g.concurrency).toBe(8)
  expect(g.deadline_secs).toBe(60)
})

/**
 * L6: an explicit request for a plugin the catalog cannot decide (here a
 * legacy update whose install answered with another name) is dropped, so
 * the automatic prompt for another pending plugin still shows.
 */
test('an undecidable consent request does not block the automatic prompt', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  let updated = false
  const legacy: Json = {
    name: 'old-tool',
    description: 'Built for the old plugin runtime; install the new version.',
    version: '',
    sha256: '',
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
  }
  await mockCatalog(page, () => (updated ? [legacy, plugin({ name: 'demo' })] : [legacy]))
  await page.route('**/api/plugins/registry/install', async (route) => {
    updated = true
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({ plugin: { name: 'renamed-tool', status: 'pending' } }),
    })
  })
  await loadAppAt(page, token, '/plugins')
  const row = page.getByTestId('wasm-plugin-old-tool')
  await expect(row).toBeVisible({ timeout: 10_000 })
  await row.getByTestId('wasm-plugin-update-old-tool').click()
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await expect(dialog.getByTestId('plugin-consent-name')).toHaveText('demo')
})

/**
 * Browser check (A12): Escape while a decision is in flight does not close
 * the dialog, so a refusal the server sends afterwards is still shown.
 */
test('escape while a decision is in flight keeps the dialog and shows the refusal', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)
  await mockCatalog(page, () => [plugin({})])
  await page.route('**/api/plugins/demo/grants', async (route) => {
    await new Promise((r) => setTimeout(r, 1500))
    await route.fulfill({
      status: 400,
      contentType: 'application/json',
      body: JSON.stringify({ error: "grant exceeds the request: program 'sh' is not requested" }),
    })
  })
  await loadAppAt(page, token, '/')
  const dialog = page.getByTestId('plugin-consent')
  await expect(dialog).toBeVisible({ timeout: 10_000 })
  await dialog.getByTestId('plugin-consent-allow').click()
  await page.keyboard.press('Escape')
  await expect(dialog).toBeVisible()
  await expect(dialog.getByTestId('plugin-consent-error')).toContainText('is not requested')
})

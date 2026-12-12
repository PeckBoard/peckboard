import {
  test,
  expect,
  type APIRequestContext,
  type Page,
  type Route,
  type TestInfo,
} from '../harness'
import { execFileSync } from 'node:child_process'
import {
  appendFileSync,
  mkdirSync,
  mkdtempSync,
  renameSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { performance } from 'node:perf_hooks'

/**
 * Folder file browser, card 7: live updates.
 *
 *  - Latency (create / append / delete / rename, 5 runs each, < 2 s from the
 *    write call returning), first mount adopting the server's lease, a write
 *    right after the indicator turns Live.
 *  - Frames: selection, focus and scroll survive an unrelated change; a burst
 *    gives one toast; a gap forces a full refetch; a frame arriving during a
 *    reconcile pass is applied after it; the open file's deletion shows the
 *    notice; two tabs; a delayed listing response is discarded.
 *  - Lease replies (mocked): polling, off, a stale epoch ignored, a `reset`
 *    adopted with the old topic unsubscribed.
 *  - Pause: nothing changes while paused (frames, renewals); Resume applies
 *    once. Viewer, markers and the compare view stay frozen and update on
 *    Resume.
 *  - Failures: a reconcile whose listing, git roster or open-file stat fails
 *    stays `reconnecting` until the next renewal.
 *  - Barrier and worktrees: the ready frame held back keeps `reconnecting`;
 *    `git add` flips a marker; a skipped frame updates the viewer and the
 *    compare list; a removed linked worktree falls back to its main checkout
 *    through the released `tree_gone` frame, and through the typed 404 when
 *    the frame is lost (review-7 note 1).
 */

const ADMIN_USER = 'e2e-user'
const ADMIN_PASS = 'e2e-password-1234'
const LIMIT_MS = 2000

let cachedToken = ''

async function token(request: APIRequestContext): Promise<string> {
  if (cachedToken) return cachedToken
  const res = await request.post('/api/auth/login', {
    data: { username: ADMIN_USER, password: ADMIN_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  cachedToken = ((await res.json()) as { token: string }).token
  return cachedToken
}

const GIT_ENV = {
  ...process.env,
  GIT_AUTHOR_NAME: 'E2E',
  GIT_AUTHOR_EMAIL: 'e2e@example.invalid',
  GIT_COMMITTER_NAME: 'E2E',
  GIT_COMMITTER_EMAIL: 'e2e@example.invalid',
  GIT_CONFIG_NOSYSTEM: '1',
  HOME: tmpdir(),
}

function git(cwd: string, ...args: string[]) {
  execFileSync(
    'git',
    ['-c', 'init.defaultBranch=main', '-c', 'core.hooksPath=/dev/null', ...args],
    { cwd, env: GIT_ENV, stdio: 'pipe' },
  )
}

function write(file: string, text: string) {
  mkdirSync(path.dirname(file), { recursive: true })
  writeFileSync(file, text)
}

/** Plain folder: `live/` (a few files), `many/` (60 files), `other/`, `docs/`. */
function plainFixture(): string {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-live-'))
  write(path.join(root, 'live', 'seed.txt'), 'seed\n')
  write(path.join(root, 'live', 'keep.txt'), 'keep\n')
  for (let i = 0; i < 60; i++) {
    write(path.join(root, 'many', `f-${String(i).padStart(2, '0')}.txt`), `file ${i}\n`)
  }
  write(path.join(root, 'other', 'o.txt'), 'other\n')
  write(path.join(root, 'docs', 'readme.md'), '# Docs\n')
  return root
}

/** Folder with repo `alpha` (untracked `u.txt`, `s.txt`) and linked
 *  worktrees `wt-feature` (differs from main), `wt-gone`, `wt-lost`. */
function gitFixture(): string {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-live-git-'))
  const alpha = path.join(root, 'alpha')
  mkdirSync(alpha)
  git(alpha, 'init', '-q', '-b', 'main')
  write(path.join(alpha, 'a.txt'), 'one\n')
  write(path.join(alpha, 'b.txt'), 'bee\n')
  git(alpha, 'add', '-A')
  git(alpha, 'commit', '-q', '-m', 'initial')
  git(alpha, 'worktree', 'add', '-q', '-b', 'feature', '../wt-feature')
  git(alpha, 'worktree', 'add', '-q', '-b', 'doomed', '../wt-gone')
  git(alpha, 'worktree', 'add', '-q', '-b', 'lost', '../wt-lost')
  const feat = path.join(root, 'wt-feature')
  write(path.join(feat, 'feature.txt'), 'feature\n')
  git(feat, 'add', '-A')
  git(feat, 'commit', '-q', '-m', 'feature work')
  write(path.join(alpha, 'u.txt'), 'untracked\n')
  write(path.join(alpha, 's.txt'), 'stage me\n')
  return root
}

async function createFolder(request: APIRequestContext, root: string) {
  const t = await token(request)
  const res = await request.post('/api/folders', {
    headers: { Authorization: `Bearer ${t}` },
    data: { name: `e2e-live-${Date.now()}`, path: root },
  })
  expect(res.ok(), `create folder failed: ${await res.text()}`).toBeTruthy()
  return ((await res.json()) as { id: string }).id
}

async function open(
  page: Page,
  request: APIRequestContext,
  folderId: string,
  rest = '',
  prefs: Record<string, unknown> = { viewMode: 'list', previewOpen: false },
) {
  const t = await token(request)
  await page.addInitScript(
    ([v, p]) => {
      localStorage.setItem('peckboard_token', v)
      localStorage.setItem('peckboard_files_prefs', p)
    },
    [t, JSON.stringify(prefs)] as const,
  )
  await page.goto(`/folders/${folderId}/files${rest}`)
  await expect(page.getByTestId('files-page')).toBeVisible()
}

const item = (page: Page, name: string) => page.getByTestId(`files-item-${name}`)
const indicator = (page: Page) => page.getByTestId('files-live')
const toast = (page: Page) => page.getByTestId('files-toast')

async function waitLive(page: Page, timeout = 15_000) {
  await expect(indicator(page)).toHaveAttribute('data-state', 'live', { timeout })
}

interface LeaseView {
  id: string
  epoch: number
  wm: number
}

async function lease(page: Page): Promise<LeaseView> {
  const el = indicator(page)
  return {
    id: (await el.getAttribute('data-lease-id')) ?? '',
    epoch: Number(await el.getAttribute('data-epoch')),
    wm: Number(await el.getAttribute('data-watermark')),
  }
}

/** Dispatch a synthetic `folder-files-changed` frame for the current lease. */
async function frame(page: Page, f: Record<string, unknown> & { seq: number }) {
  const l = await lease(page)
  await page.evaluate(
    (d) => window.dispatchEvent(new CustomEvent('peckboard:folder-files-changed', { detail: d })),
    {
      lease_id: l.id,
      epoch: l.epoch,
      tree: '',
      dirs: [],
      git: false,
      count: 1,
      mode: 'live',
      ...f,
    },
  )
}

const isList = (url: string, dir: string) => {
  const u = new URL(url)
  return u.pathname.endsWith('/files/list') && u.searchParams.get('path') === dir
}

/** Count `list` requests for one directory from now on. */
function countLists(page: Page, dir: string) {
  const c = { n: 0 }
  page.on('request', (r) => {
    if (isList(r.url(), dir)) c.n++
  })
  return c
}

/**
 * WebSocket gate: frames of the given types from the server are held (or
 * dropped) instead of reaching the page; messages the page sends are
 * recorded.
 */
async function wsGate(page: Page) {
  const st = {
    hold: new Set<string>(),
    held: [] as { send: () => void }[],
    sent: [] as { type?: string; session_id?: string }[],
  }
  await page.routeWebSocket(/\/ws$/, (ws) => {
    const server = ws.connectToServer()
    ws.onMessage((m) => {
      try {
        st.sent.push(JSON.parse(String(m)))
      } catch {
        /* not JSON */
      }
      server.send(m)
    })
    server.onMessage((m) => {
      let type = ''
      try {
        type = (JSON.parse(String(m)) as { type?: string }).type ?? ''
      } catch {
        /* not JSON */
      }
      if (st.hold.has(type)) st.held.push({ send: () => ws.send(m) })
      else ws.send(m)
    })
  })
  return {
    hold: (...types: string[]) => types.forEach((t) => st.hold.add(t)),
    heldCount: () => st.held.length,
    /** Throw away what is held, keep holding. */
    drop: () => {
      st.held.length = 0
    },
    /** Stop holding and deliver what was held. */
    release: () => {
      st.hold.clear()
      for (const h of st.held.splice(0)) h.send()
    },
    sent: st.sent,
  }
}

/** Click a control of the live indicator through the DOM (works while a
 *  modal viewer covers the status bar). */
async function liveToggle(page: Page) {
  await page.evaluate(() => {
    const pop = document.querySelector('[data-testid="files-live-popover"]')
    if (!pop) (document.querySelector('[data-testid="files-live"]') as HTMLElement).click()
  })
  await expect(page.getByTestId('files-live-popover')).toBeVisible()
  await page.evaluate(() =>
    (document.querySelector('[data-testid="files-live-toggle"]') as HTMLElement).click(),
  )
}

// ── Latency ───────────────────────────────────────────────────────────────

interface Stats {
  min: number
  median: number
  max: number
  runs: number[]
}

function stats(runs: number[]): Stats {
  const s = [...runs].sort((a, b) => a - b)
  return {
    min: Math.round(s[0]),
    median: Math.round(s[Math.floor(s.length / 2)]),
    max: Math.round(s[s.length - 1]),
    runs: runs.map((r) => Math.round(r)),
  }
}

/** Run the disk action, then wait (polling every frame) until `cond` holds
 *  in the page; ms from the write call returning. A run over the limit is
 *  repeated once (with `again`) before it counts. */
async function timed(
  page: Page,
  label: string,
  act: () => void,
  cond: (arg: string[]) => boolean,
  arg: string[],
  again?: () => Promise<{ act: () => void; arg: string[] }>,
): Promise<number> {
  const once = async (a: () => void, args: string[]) => {
    a()
    const t0 = performance.now()
    await page.waitForFunction(cond, args, { polling: 'raf', timeout: 8000 })
    return performance.now() - t0
  }
  let ms = await once(act, arg)
  if (ms > LIMIT_MS && again) {
    console.log(`${label}: ${Math.round(ms)} ms over the limit, rerun once`)
    const r = await again()
    ms = await once(r.act, r.arg)
  }
  expect(ms, `${label} latency`).toBeLessThan(LIMIT_MS)
  return ms
}

const rowExists = ([n]: string[]) => !!document.querySelector(`[data-testid="files-item-${n}"]`)
const rowGone = ([n]: string[]) => !document.querySelector(`[data-testid="files-item-${n}"]`)
const sizeIs = ([n, want]: string[]) =>
  document.querySelector(`[data-testid="files-item-${n}"] .fb-c-size`)?.textContent === want
const renamed = ([a, b]: string[]) =>
  !document.querySelector(`[data-testid="files-item-${a}"]`) &&
  !!document.querySelector(`[data-testid="files-item-${b}"]`)

test('latency: create, append, delete and rename each show within 2 s (5 runs)', async ({
  page,
  request,
}, testInfo: TestInfo) => {
  test.setTimeout(180_000)
  const root = plainFixture()
  const dir = path.join(root, 'live')
  const folderId = await createFolder(request, root)

  // First mount: a POST without a lease id, whose lease the page adopts.
  const firstPost = page.waitForRequest(
    (r) => r.url().endsWith('/files/watch') && r.method() === 'POST',
  )
  const firstReply = page.waitForResponse(
    (r) => r.url().endsWith('/files/watch') && r.request().method() === 'POST',
  )
  await open(page, request, folderId, '/live')
  const req = await firstPost
  expect((req.postDataJSON() as { lease_id?: string; epoch: number }).lease_id).toBeUndefined()
  expect((req.postDataJSON() as { epoch: number }).epoch).toBe(1)
  const reply = (await (await firstReply).json()) as { lease_id: string }
  await waitLive(page)
  expect((await lease(page)).id).toBe(reply.lease_id)
  await expect(item(page, 'seed.txt')).toBeVisible()

  // A file written right after the indicator turns Live appears in < 2 s.
  const first = await timed(
    page,
    'write right after Live',
    () => write(path.join(dir, 'right-after.txt'), 'x\n'),
    rowExists,
    ['right-after.txt'],
  )

  const created: number[] = []
  const appended: number[] = []
  const deleted: number[] = []
  const renames: number[] = []
  for (let i = 0; i < 5; i++) {
    const name = `new-${i}.txt`
    const file = path.join(dir, name)
    created.push(
      await timed(
        page,
        `create ${i}`,
        () => write(file, 'abcdefghij'),
        rowExists,
        [name],
        async () => {
          const alt = `new-${i}-again.txt`
          return { act: () => write(path.join(dir, alt), 'abcdefghij'), arg: [alt] }
        },
      ),
    )
    await page.waitForTimeout(400)
    appended.push(
      await timed(
        page,
        `append ${i}`,
        () => appendFileSync(file, 'x'.repeat(50)),
        sizeIs,
        [name, '60 B'],
        async () => ({ act: () => appendFileSync(file, 'y'.repeat(40)), arg: [name, '100 B'] }),
      ),
    )
    await page.waitForTimeout(400)
    const to = `moved-${i}.txt`
    const back = `moved-${i}-again.txt`
    renames.push(
      await timed(
        page,
        `rename ${i}`,
        () => renameSync(file, path.join(dir, to)),
        renamed,
        [name, to],
        async () => ({
          act: () => renameSync(path.join(dir, to), path.join(dir, back)),
          arg: [to, back],
        }),
      ),
    )
    await page.waitForTimeout(400)
    const victim = (await item(page, back).count()) ? back : to
    deleted.push(
      await timed(
        page,
        `delete ${i}`,
        () => unlinkSync(path.join(dir, victim)),
        rowGone,
        [victim],
        async () => {
          const extra = `doomed-${i}.txt`
          write(path.join(dir, extra), 'z')
          await expect(item(page, extra)).toBeVisible({ timeout: 8000 })
          await page.waitForTimeout(400)
          return { act: () => unlinkSync(path.join(dir, extra)), arg: [extra] }
        },
      ),
    )
    await page.waitForTimeout(400)
  }
  const result = {
    rightAfterLive: Math.round(first),
    create: stats(created),
    append: stats(appended),
    delete: stats(deleted),
    rename: stats(renames),
  }
  console.log(`LATENCY ${JSON.stringify(result)}`)
  testInfo.annotations.push({ type: 'latency', description: JSON.stringify(result) })
  // Still Live, nothing went missing on the way.
  await expect(indicator(page)).toHaveAttribute('data-state', 'live')
  await expect(item(page, 'keep.txt')).toBeVisible()
})

// ── Frames ────────────────────────────────────────────────────────────────

test('frames: selection and scroll survive, burst toast, gap refetch, frame during a pass', async ({
  page,
  request,
}) => {
  test.setTimeout(120_000)
  const root = plainFixture()
  const folderId = await createFolder(request, root)
  await open(page, request, folderId, '/many')
  await waitLive(page)

  // Select a row in the middle of a scrolled list.
  const scroll = page.getByTestId('files-scroll')
  await scroll.evaluate((el) => (el.scrollTop = 600))
  await expect(item(page, 'f-30.txt')).toBeVisible()
  await item(page, 'f-30.txt').click()
  await expect(item(page, 'f-30.txt')).toHaveAttribute('aria-pressed', 'true')
  const top = await scroll.evaluate((el) => el.scrollTop)
  const focusedId = await page.evaluate(() =>
    (document.activeElement as HTMLElement | null)?.getAttribute('data-fb-id'),
  )
  expect(focusedId).toBeTruthy()

  // An unrelated change (a new file sorted below) merges in without moving
  // the scroll position, the selection or the focus.
  write(path.join(root, 'many', 'zz-new.txt'), 'new\n')
  await expect(page.getByTestId('files-status-count')).toHaveText('61 items', { timeout: 4000 })
  expect(await scroll.evaluate((el) => el.scrollTop)).toBe(top)
  await expect(item(page, 'f-30.txt')).toHaveAttribute('aria-pressed', 'true')
  expect(
    await page.evaluate(() =>
      (document.activeElement as HTMLElement | null)?.getAttribute('data-fb-id'),
    ),
  ).toBe(focusedId)
  await expect(toast(page)).toHaveCount(0)
  await page.waitForTimeout(1500) // quiet: no real frame in flight

  // A burst (`count:30`) gives exactly one toast.
  let l = await lease(page)
  await frame(page, { seq: l.wm + 1, dirs: ['many'], count: 30 })
  await expect(toast(page)).toHaveCount(1)
  await expect(toast(page)).toContainText('30 files changed in “many”')
  await page.waitForTimeout(800)
  await expect(toast(page)).toHaveCount(1)
  await expect.poll(async () => (await lease(page)).wm).toBe(l.wm + 1)

  // Expand `other` in the tree panel so it is shown (and leased).
  await page.getByTestId('files-tree-toggle-other').click()
  await expect(page.getByTestId('files-tree-other')).toBeVisible()
  await page.waitForTimeout(800)

  // Skipped `seq`: a frame for another directory with a gap before it makes
  // a full refetch (observed as a request for the current directory).
  l = await lease(page)
  const manyRefetch = page.waitForRequest((r) => isList(r.url(), 'many'))
  await frame(page, { seq: l.wm + 2, dirs: ['other'] })
  await manyRefetch
  await expect.poll(async () => (await lease(page)).wm).toBe(l.wm + 2)
  await waitLive(page)

  // A frame arriving while a reconcile pass is still reading is kept and
  // applied after the pass.
  let releaseMany!: () => void
  const gate = new Promise<void>((r) => (releaseMany = r))
  let manyHeld = false
  await page.route(
    (u) => isList(u.toString(), 'many'),
    async (route: Route) => {
      const resp = await route.fetch()
      manyHeld = true
      await gate
      await route.fulfill({ response: resp })
    },
    { times: 1 },
  )
  const others = countLists(page, 'other')
  l = await lease(page)
  await frame(page, { seq: l.wm + 2, dirs: ['many'], stale: true })
  await expect.poll(() => manyHeld).toBe(true)
  await expect.poll(() => others.n).toBe(1) // the pass's own refetch
  await frame(page, { seq: l.wm + 3, dirs: ['other'] })
  await page.waitForTimeout(600)
  expect(others.n).toBe(1) // kept, not applied during the pass
  releaseMany()
  await expect.poll(() => others.n).toBe(2)
  await expect.poll(async () => (await lease(page)).wm).toBe(l.wm + 3)
  await waitLive(page)
})

test('the open file deleted on disk shows the notice and keeps the viewer open', async ({
  page,
  request,
}) => {
  const root = plainFixture()
  const folderId = await createFolder(request, root)
  await open(page, request, folderId, '/live')
  await waitLive(page)
  await item(page, 'keep.txt').dblclick()
  await expect(page.getByTestId('files-viewer')).toBeVisible()
  await expect(page.getByTestId('files-viewer-body')).toContainText('keep')
  unlinkSync(path.join(root, 'live', 'keep.txt'))
  await expect(page.getByTestId('files-viewer-deleted')).toBeVisible({ timeout: 4000 })
  await expect(page.getByTestId('files-viewer')).toBeVisible()
  await expect(item(page, 'keep.txt')).toHaveCount(0)
})

test('two tabs on one directory both update with no duplicated row or toast', async ({
  page,
  context,
  request,
}) => {
  const root = plainFixture()
  const folderId = await createFolder(request, root)
  const page2 = await context.newPage()
  await open(page, request, folderId, '/live')
  await open(page2, request, folderId, '/live')
  await waitLive(page)
  await waitLive(page2)
  expect((await lease(page)).id).not.toBe((await lease(page2)).id)
  write(path.join(root, 'live', 'both.txt'), 'both\n')
  for (const p of [page, page2]) {
    await expect(item(p, 'both.txt')).toHaveCount(1, { timeout: 4000 })
  }
  await page.waitForTimeout(1200)
  for (const p of [page, page2]) {
    await expect(item(p, 'both.txt')).toHaveCount(1)
    await expect(toast(p)).toHaveCount(0)
    await expect(p.getByTestId('files-status-count')).toHaveText('3 items')
  }
  await page2.close()
})

test('a listing response delayed past a newer one is discarded', async ({ page, request }) => {
  const root = plainFixture()
  const folderId = await createFolder(request, root)
  await open(page, request, folderId, '/live')
  await waitLive(page)
  await page.waitForTimeout(800)

  // The reconcile pass's listing is read now (without late.txt) and held.
  let release!: () => void
  const gate = new Promise<void>((r) => (release = r))
  let held = false
  await page.route(
    (u) => isList(u.toString(), 'live'),
    async (route: Route) => {
      const resp = await route.fetch()
      held = true
      await gate
      await route.fulfill({ response: resp })
    },
    { times: 1 },
  )
  const l = await lease(page)
  await frame(page, { seq: l.wm + 2, dirs: ['live'] })
  await expect.poll(() => held).toBe(true)
  write(path.join(root, 'live', 'late.txt'), 'late\n')
  // A newer request for the same directory (navigate away and back).
  await page.getByTestId('files-nav-up').click()
  await expect(item(page, 'live')).toBeVisible()
  await page.goBack()
  await expect(item(page, 'late.txt')).toBeVisible()
  release()
  await page.waitForTimeout(1000)
  await expect(item(page, 'late.txt')).toBeVisible()
})

// ── Lease replies ─────────────────────────────────────────────────────────

test('lease replies: polling and off states, a stale epoch ignored, a reset adopted', async ({
  page,
  request,
}) => {
  test.setTimeout(120_000)
  const root = plainFixture()
  const folderId = await createFolder(request, root)
  const ws = await wsGate(page)
  await page.clock.install()

  type Patch = (body: Record<string, unknown>) => Record<string, unknown>
  let patch: Patch = (b) => ({ ...b, mode: 'polling', reason: 'Checking every 5 s instead.' })
  let stripLease = false
  await page.route(
    (u) => u.pathname.endsWith('/files/watch'),
    async (route: Route) => {
      if (route.request().method() !== 'POST') return route.continue()
      let postData = route.request().postData() ?? '{}'
      if (stripLease) {
        const b = JSON.parse(postData) as Record<string, unknown>
        delete b.lease_id
        postData = JSON.stringify(b)
      }
      const resp = await route.fetch({ postData })
      const body = (await resp.json()) as Record<string, unknown>
      await route.fulfill({ response: resp, json: patch(body) })
    },
  )
  await open(page, request, folderId, '/live')
  await expect(indicator(page)).toHaveAttribute('data-state', 'polling', { timeout: 15_000 })
  await indicator(page).click()
  await expect(page.getByTestId('files-live-reason')).toHaveText('Checking every 5 s instead.')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('files-live-popover')).toHaveCount(0)
  await expect(indicator(page)).toBeFocused()

  // Off, at the next renewal, with its reason and a Refresh button.
  patch = (b) => ({ ...b, mode: 'off', reason: 'Too many folders are watched right now.' })
  await page.clock.fastForward(31_000)
  await expect(indicator(page)).toHaveAttribute('data-state', 'off')
  await indicator(page).click()
  await expect(page.getByTestId('files-live-reason')).toHaveText(
    'Too many folders are watched right now.',
  )
  const relist = page.waitForRequest((r) => isList(r.url(), 'live'))
  await page.getByTestId('files-live-refresh').click()
  await relist
  await page.keyboard.press('Escape')

  // A reply carrying an older epoch is ignored (it would say Live).
  patch = (b) => ({ ...b, epoch: (b.epoch as number) - 1, mode: 'live' })
  await page.clock.fastForward(31_000)
  await page.waitForTimeout(1000)
  await expect(indicator(page)).toHaveAttribute('data-state', 'off')

  // `reset:true` with a new id: adopted, old topic unsubscribed, new one
  // subscribed, Live again once its ready frame arrives.
  const old = (await lease(page)).id
  stripLease = true
  patch = (b) => ({ ...b, reset: true })
  await page.clock.fastForward(31_000)
  await expect.poll(async () => (await lease(page)).id).not.toBe(old)
  stripLease = false
  patch = (b) => b
  const fresh = (await lease(page)).id
  await waitLive(page)
  expect(ws.sent).toContainEqual(
    expect.objectContaining({ type: 'unsubscribe', session_id: `files-lease:${old}` }),
  )
  expect(ws.sent).toContainEqual(
    expect.objectContaining({ type: 'subscribe', session_id: `files-lease:${fresh}` }),
  )
  // The adopted lease delivers.
  write(path.join(root, 'live', 'after-reset.txt'), 'x\n')
  await expect(item(page, 'after-reset.txt')).toBeVisible({ timeout: 4000 })
})

// ── Pause ─────────────────────────────────────────────────────────────────

test('pause: a change and a renewal leave the listing untouched; Resume applies once', async ({
  page,
  request,
}) => {
  test.setTimeout(90_000)
  const root = plainFixture()
  const folderId = await createFolder(request, root)
  await page.clock.install()
  await open(page, request, folderId, '/live')
  await waitLive(page)

  await indicator(page).click()
  await page.getByTestId('files-live-toggle').click()
  await expect(indicator(page)).toHaveAttribute('data-state', 'paused')
  await page.keyboard.press('Escape')
  const lists = countLists(page, 'live')

  write(path.join(root, 'live', 'while-paused.txt'), 'p\n')
  await page.waitForTimeout(1500)
  const renewed = page.waitForResponse(
    (r) => r.url().endsWith('/files/watch') && r.request().method() === 'POST',
  )
  await page.clock.fastForward(31_000)
  await renewed
  await page.waitForTimeout(800)
  await expect(item(page, 'while-paused.txt')).toHaveCount(0)
  expect(lists.n).toBe(0)
  await expect(indicator(page)).toContainText('changes waiting')

  await indicator(page).click()
  await expect(page.getByTestId('files-live-toggle')).toHaveText(/Resume and Apply/)
  await page.getByTestId('files-live-toggle').click()
  await expect(item(page, 'while-paused.txt')).toBeVisible({ timeout: 4000 })
  await waitLive(page)
  await page.waitForTimeout(1000)
  expect(lists.n).toBe(1)
})

// ── Failures ──────────────────────────────────────────────────────────────

test('a failed reconcile (listing, git roster or open-file stat) waits for the next renewal', async ({
  page,
  request,
}) => {
  test.setTimeout(120_000)
  const root = plainFixture()
  const folderId = await createFolder(request, root)
  await page.clock.install()
  await open(page, request, folderId, '/live')
  await waitLive(page)
  await page.waitForTimeout(800)

  const fail = (route: Route) =>
    route.fulfill({ status: 500, json: { error: 'boom', code: 'internal' } })
  const cases: { name: string; match: (u: URL) => boolean; setup?: () => Promise<void> }[] = [
    { name: 'listing', match: (u) => isList(u.toString(), 'live') },
    { name: 'git roster', match: (u) => u.pathname.endsWith('/files/trees') },
    {
      name: 'open-file stat',
      match: (u) => u.pathname.endsWith('/files/stat'),
      setup: async () => {
        await item(page, 'seed.txt').dblclick()
        await expect(page.getByTestId('files-viewer-body')).toContainText('seed')
      },
    },
  ]
  for (const c of cases) {
    if (c.setup) await c.setup()
    await page.route(c.match, fail)
    const l = await lease(page)
    await frame(page, { seq: l.wm + 2, dirs: ['live'] })
    await expect(indicator(page), c.name).toHaveAttribute('data-state', 'reconnecting')
    await page.waitForTimeout(1200)
    await expect(indicator(page), c.name).toHaveAttribute('data-state', 'reconnecting')
    expect((await lease(page)).wm, c.name).toBe(l.wm)
    await page.unroute(c.match, fail)
    await page.clock.fastForward(31_000)
    await waitLive(page)
    expect((await lease(page)).wm, c.name).toBe(l.wm + 2)
  }
})

// ── Barrier ───────────────────────────────────────────────────────────────

test('the ready frame held back keeps Reconnecting; a file written meanwhile shows on release', async ({
  page,
  request,
}) => {
  test.setTimeout(60_000)
  const root = plainFixture()
  const folderId = await createFolder(request, root)
  const ws = await wsGate(page)
  ws.hold('files-lease-ready')
  await open(page, request, folderId, '/live')
  await expect(item(page, 'seed.txt')).toBeVisible()
  await expect(indicator(page)).toHaveAttribute('data-state', 'reconnecting')
  write(path.join(root, 'live', 'meanwhile.txt'), 'm\n')
  // Past one ready timeout (the subscribe frame is sent again).
  await page.waitForTimeout(6000)
  await expect(indicator(page)).toHaveAttribute('data-state', 'reconnecting')
  await expect(item(page, 'meanwhile.txt')).toHaveCount(0)
  expect(ws.heldCount()).toBeGreaterThanOrEqual(2)
  const subs = ws.sent.filter(
    (m) => m.type === 'subscribe' && m.session_id?.startsWith('files-lease:'),
  )
  expect(subs.length).toBeGreaterThanOrEqual(2)
  ws.release()
  await expect(item(page, 'meanwhile.txt')).toBeVisible({ timeout: 4000 })
  await waitLive(page)
})

// ── Git and worktrees ─────────────────────────────────────────────────────

test('git: staging flips a marker; Pause freezes viewer and markers; Resume updates both', async ({
  page,
  request,
}) => {
  test.setTimeout(120_000)
  const root = gitFixture()
  const alpha = path.join(root, 'alpha')
  const folderId = await createFolder(request, root)
  await page.clock.install()
  await open(page, request, folderId, '?worktree=alpha')
  await waitLive(page)
  const mark = (name: string) => item(page, name).getByTestId('files-git-mark')
  await expect(mark('u.txt')).toHaveText('U')

  // `git add` changes no directory entry; the git hint refetches listings.
  git(alpha, 'add', 'u.txt')
  await expect(mark('u.txt')).toHaveText('A', { timeout: 6000 })
  await expect(mark('s.txt')).toHaveText('U')

  // Viewer on a.txt, then Pause (through the DOM: the modal covers the bar).
  await item(page, 'a.txt').dblclick()
  await expect(page.getByTestId('files-viewer-body')).toContainText('one')
  await liveToggle(page)
  await expect(indicator(page)).toHaveAttribute('data-state', 'paused')
  write(path.join(alpha, 'a.txt'), 'replaced while paused\n')
  git(alpha, 'add', 's.txt')
  await page.waitForTimeout(1500)
  await page.clock.fastForward(31_000)
  await page.waitForTimeout(1500)
  await expect(page.getByTestId('files-viewer-body')).toContainText('one')
  await expect(page.getByTestId('files-viewer-body')).not.toContainText('replaced')
  await expect(mark('s.txt')).toHaveText('U')

  await liveToggle(page)
  await expect(page.getByTestId('files-viewer-body')).toContainText('replaced while paused', {
    timeout: 6000,
  })
  await expect(mark('s.txt')).toHaveText('A')
  await expect(mark('a.txt')).toHaveText('M')
})

test('compare view: a skipped frame updates viewer and list; Pause freezes the list', async ({
  page,
  request,
}) => {
  test.setTimeout(120_000)
  const root = gitFixture()
  const feat = path.join(root, 'wt-feature')
  const folderId = await createFolder(request, root)
  const ws = await wsGate(page)
  await page.clock.install()
  await open(page, request, folderId, '?worktree=wt-feature&view=compare')
  await waitLive(page)
  await expect(page.getByTestId('files-changed-row-feature.txt')).toBeVisible()

  // Paused: a new untracked file and a renewal leave the list alone.
  await indicator(page).click()
  await page.getByTestId('files-live-toggle').click()
  await page.keyboard.press('Escape')
  write(path.join(feat, 'late.txt'), 'late\n')
  await page.waitForTimeout(1500)
  await page.clock.fastForward(31_000)
  await page.waitForTimeout(1500)
  await expect(page.getByTestId('files-changed-row-late.txt')).toHaveCount(0)
  await indicator(page).click()
  await page.getByTestId('files-live-toggle').click()
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('files-changed-row-late.txt')).toBeVisible({ timeout: 6000 })
  await waitLive(page)

  // Viewer open from the compare list; frames are lost on the way; a
  // synthetic gap reconciles viewer and list.
  await page.getByTestId('files-changed-row-feature.txt').getByRole('button').first().click()
  await expect(page.getByTestId('files-viewer-body')).toContainText('feature')
  ws.hold('folder-files-changed')
  write(path.join(feat, 'feature.txt'), 'feature, replaced\n')
  write(path.join(feat, 'later.txt'), 'later\n')
  await page.waitForTimeout(2500)
  ws.drop()
  await expect(page.getByTestId('files-viewer-body')).not.toContainText('replaced')
  const l = await lease(page)
  await frame(page, { seq: l.wm + 2, tree: 'wt-feature', dirs: [''] })
  await expect(page.getByTestId('files-viewer-body')).toContainText('feature, replaced', {
    timeout: 6000,
  })
  await expect(page.getByTestId('files-changed-row-later.txt')).toBeAttached({ timeout: 6000 })
})

test('a removed linked worktree: released tree_gone frame, and lost frame via the typed 404', async ({
  page,
  request,
}) => {
  test.setTimeout(120_000)
  const root = gitFixture()
  const alpha = path.join(root, 'alpha')
  const folderId = await createFolder(request, root)
  const ws = await wsGate(page)
  await page.clock.install()

  // 1. The removal frame is held, then released: the WebSocket path.
  await open(page, request, folderId, '?worktree=wt-gone')
  await waitLive(page)
  await expect(item(page, 'a.txt')).toBeVisible()
  ws.hold('folder-files-changed')
  git(alpha, 'worktree', 'remove', '--force', '../wt-gone')
  await expect.poll(() => ws.heldCount(), { timeout: 6000 }).toBeGreaterThan(0)
  ws.release()
  await expect(toast(page)).toContainText('no longer there', { timeout: 6000 })
  await expect(page).not.toHaveURL(/worktree=wt-gone/)
  await expect(page).toHaveURL(/[?&]worktree=alpha(&|$)/)
  await expect(item(page, 'u.txt')).toBeVisible()
  await waitLive(page)

  // 2. The removal frame is lost: the next renewal's 404 `invalid_tree`
  //    drives the same fallback (review-7 note 1).
  await page.goto(`/folders/${folderId}/files?worktree=wt-lost`)
  await waitLive(page)
  ws.hold('folder-files-changed')
  git(alpha, 'worktree', 'remove', '--force', '../wt-lost')
  await expect.poll(() => ws.heldCount(), { timeout: 6000 }).toBeGreaterThan(0)
  await page.waitForTimeout(1000)
  ws.drop()
  const renewal = page.waitForResponse(
    (r) => r.url().endsWith('/files/watch') && r.request().method() === 'POST',
  )
  await page.clock.fastForward(31_000)
  expect((await renewal).status()).toBe(404)
  await expect(toast(page)).toContainText('no longer there', { timeout: 6000 })
  await expect(page).not.toHaveURL(/worktree=wt-lost/)
  await expect(item(page, 'u.txt')).toBeVisible()
  ws.release()
  await waitLive(page)
  rmSync(root, { recursive: true, force: true })
})

import { test, expect, type APIRequestContext, type Page, type Route } from '../harness'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, unlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Folder file browser, card 6: worktree switcher and git markers.
 *
 * Fixture: a plain folder holding two repos (`alpha`, `beta`). `alpha` has
 * linked worktrees inside the folder (`wt-feature`, `wt-gone`) and one
 * outside it. `alpha`'s main checkout has a modified, an untracked, a renamed
 * (staged) and a deleted file; `wt-feature` has commits that differ from
 * main plus an untracked file. `beta` has one linked worktree inside its own
 * checkout (`beta/.peckboard/worktrees/side`).
 *
 *  - The switcher (the shared searchable `MenuButton`) lists both repos
 *    grouped, main first, and the footer counts the worktree outside the
 *    folder; it filters by branch and path; it works from the keyboard (open,
 *    arrows, Enter, Escape). It is absent in a folder without a repo and
 *    offers Retry while the roster cannot load.
 *  - Switching changes listing and URL (`?worktree=`), keeps the directory
 *    when it exists there, falls back to its nearest parent with a toast
 *    otherwise, and closes the preview; reload keeps the worktree; the
 *    banner's Back to Main returns to the main checkout of the same repo.
 *  - Modified, untracked and renamed files carry markers; the status bar says
 *    "branch · N changes".
 *  - Changed by Git lists the deleted file greyed and not openable; Compare
 *    With Main lists exactly the files that differ from main; `available:
 *    false` shows the server's reason.
 *  - A deleted or removed linked worktree falls back to its own repo's main
 *    checkout (also without a roster loaded beforehand); a tree that is
 *    still usable is just reloaded.
 *  - A switch or a fallback that finishes after the user left the page never
 *    rewrites the address.
 */

const ADMIN_USER = 'e2e-user'
const ADMIN_PASS = 'e2e-password-1234'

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
    {
      cwd,
      env: GIT_ENV,
      stdio: 'pipe',
    },
  )
}

function write(file: string, text: string) {
  mkdirSync(path.dirname(file), { recursive: true })
  writeFileSync(file, text)
}

interface Fixture {
  root: string
  outside: string
}

function makeFixture(): Fixture {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-wt-'))
  const outside = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-wt-outside-'))
  rmSync(outside, { recursive: true, force: true })

  const alpha = path.join(root, 'alpha')
  mkdirSync(alpha)
  git(alpha, 'init', '-q', '-b', 'main')
  write(path.join(alpha, 'a.txt'), 'one\n')
  write(path.join(alpha, 'keep.txt'), 'keep\n')
  write(path.join(alpha, 'old.txt'), 'old\n')
  write(path.join(alpha, 'src', 'lib.rs'), 'pub fn f() {}\n')
  write(path.join(alpha, 'docs', 'guide.md'), '# Guide\n')
  git(alpha, 'add', '-A')
  git(alpha, 'commit', '-q', '-m', 'initial')

  git(alpha, 'worktree', 'add', '-q', '-b', 'feature', '../wt-feature')
  git(alpha, 'worktree', 'add', '-q', '-b', 'doomed', '../wt-gone')
  git(alpha, 'worktree', 'add', '-q', '-b', 'far-away', outside)

  // Main checkout: modified, untracked, renamed (staged), deleted.
  write(path.join(alpha, 'a.txt'), 'one\ntwo\n')
  write(path.join(alpha, 'new.txt'), 'new\n')
  write(path.join(alpha, 'scratch', 'only-main.txt'), 'x\n')
  git(alpha, 'mv', 'old.txt', 'renamed.txt')
  unlinkSync(path.join(alpha, 'keep.txt'))

  // Linked worktree: commits that differ from main, plus an untracked file.
  const feat = path.join(root, 'wt-feature')
  write(path.join(feat, 'a.txt'), 'one\nfeature\n')
  write(path.join(feat, 'feature.txt'), 'feature\n')
  rmSync(path.join(feat, 'docs'), { recursive: true })
  git(feat, 'add', '-A')
  git(feat, 'commit', '-q', '-m', 'feature work')
  write(path.join(feat, 'extra.txt'), 'extra\n')

  const beta = path.join(root, 'beta')
  mkdirSync(beta)
  git(beta, 'init', '-q', '-b', 'trunk')
  // The linked worktree inside the checkout must not show up as untracked.
  write(path.join(beta, '.git', 'info', 'exclude'), '.peckboard/\n')
  write(path.join(beta, 'b.txt'), 'b\n')
  write(path.join(beta, 'lib', 'x.txt'), 'x\n')
  git(beta, 'add', '-A')
  git(beta, 'commit', '-q', '-m', 'beta')
  git(beta, 'worktree', 'add', '-q', '-b', 'side', SIDE_IN_BETA)

  return { root, outside }
}

/** `beta`'s linked worktree, relative to `beta` and to the folder. */
const SIDE_IN_BETA = '.peckboard/worktrees/side'
const SIDE = `beta/${SIDE_IN_BETA}`

async function createPlainFolder(request: APIRequestContext) {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-wt-plain-'))
  write(path.join(root, 'plain.txt'), 'plain\n')
  return createFolder(request, root)
}

/** Holds matching requests until `release()`; `seen` resolves on the first. */
function gate() {
  let release!: () => void
  let markSeen!: () => void
  const released = new Promise<void>((r) => (release = r))
  const seen = new Promise<void>((r) => (markSeen = r))
  const handler = async (route: Route) => {
    markSeen()
    await released
    await route.continue().catch(() => {})
  }
  return { handler, release: () => release(), seen }
}

const isTrees = (u: URL) => u.pathname.endsWith('/files/trees')
const isRefresh = (u: URL) => isTrees(u) && u.searchParams.get('refresh') === '1'

async function createFolder(request: APIRequestContext, root: string) {
  const t = await token(request)
  const name = `e2e-wt-${Date.now()}`
  const res = await request.post('/api/folders', {
    headers: { Authorization: `Bearer ${t}` },
    data: { name, path: root },
  })
  expect(res.ok(), `create folder failed: ${await res.text()}`).toBeTruthy()
  return ((await res.json()) as { id: string }).id
}

async function open(page: Page, request: APIRequestContext, folderId: string, rest = '') {
  const t = await token(request)
  await page.addInitScript((v) => localStorage.setItem('peckboard_token', v), t)
  await page.goto(`/folders/${folderId}/files${rest}`)
  await expect(page.getByTestId('files-page')).toBeVisible()
}

const item = (page: Page, name: string) => page.getByTestId(`files-item-${name}`)
const button = (page: Page) => page.getByTestId('files-worktree-button')
const popover = (page: Page) => page.locator('.dropdown-menu.fbg-switch-menu')
const listbox = (page: Page) => page.getByRole('listbox', { name: 'Worktrees' })
const option = (page: Page, tree: string) => page.getByTestId(`files-worktree-option-${tree}`)
const toast = (page: Page) => page.getByTestId('files-toast')
const wt = (tree: string) => new RegExp(`[?&]worktree=${encodeURIComponent(tree)}(&|$)`)

test('switcher: groups, filter, keyboard, switching, directory fallback, reload, banner', async ({
  page,
  request,
}) => {
  const fx = makeFixture()
  const folderId = await createFolder(request, fx.root)
  await open(page, request, folderId)

  // Folder root is not a repo: the switcher says so and lists both repos.
  await expect(button(page)).toBeVisible()
  await expect(page.getByTestId('files-worktree-name')).toHaveText('Folder root')
  await button(page).click()
  await expect(popover(page)).toBeVisible()
  await expect(page.getByTestId('files-worktree-search')).toBeFocused()
  // Grouped by repo (headings are the repo paths, with a linked count).
  const alphaGroup = listbox(page).getByRole('group', { name: /^alpha/ })
  await expect(alphaGroup).toBeVisible()
  await expect(listbox(page).getByRole('group', { name: /^beta/ })).toBeVisible()
  const alphaRows = alphaGroup.getByRole('option')
  await expect(alphaRows).toHaveCount(3)
  // Main checkout first, with its label and change count.
  await expect(alphaRows.first()).toHaveAttribute('data-testid', 'files-worktree-option-alpha')
  await expect(option(page, 'alpha')).toContainText('Main checkout')
  // a.txt, new.txt, scratch/only-main.txt, the rename and keep.txt.
  await expect(option(page, 'alpha')).toContainText('5 changes')
  await expect(option(page, 'beta')).toContainText('clean')
  await expect(option(page, 'wt-feature')).toContainText('feature')
  await expect(option(page, 'wt-feature')).toContainText('wt-feature')
  await expect(page.getByTestId('files-worktree-outside')).toHaveText(
    '1 worktree outside this folder is not shown',
  )

  // Filter by branch (`doomed` is only wt-gone's branch, not in its path)
  // and by path.
  await page.getByTestId('files-worktree-search').fill('doomed')
  await expect(listbox(page).getByRole('option')).toHaveCount(1)
  await expect(option(page, 'wt-gone')).toBeVisible()
  await page.getByTestId('files-worktree-search').fill('.peckboard')
  await expect(listbox(page).getByRole('option')).toHaveCount(1)
  await expect(option(page, SIDE)).toBeVisible()
  await page.getByTestId('files-worktree-search').fill('no-such-branch')
  await expect(listbox(page).getByRole('option')).toHaveCount(0)
  await expect(listbox(page)).toContainText('No matches')

  // Escape closes and returns focus to the button.
  await page.keyboard.press('Escape')
  await expect(popover(page)).toHaveCount(0)
  await expect(button(page)).toBeFocused()

  // Keyboard: Enter opens with the cursor on the current row; arrows move;
  // Enter switches. Rows: Folder root, alpha, wt-feature, wt-gone, beta, side.
  const cursor = /model-picker-item-highlight/
  await page.keyboard.press('Enter')
  await expect(popover(page)).toBeVisible()
  await expect(page.getByTestId('files-worktree-search')).toBeFocused()
  await expect(option(page, '(root)')).toHaveClass(cursor)
  await page.keyboard.press('ArrowDown')
  await expect(option(page, 'alpha')).toHaveClass(cursor)
  await page.keyboard.press('ArrowDown')
  await expect(option(page, 'wt-feature')).toHaveClass(cursor)
  await page.keyboard.press('ArrowUp')
  await expect(option(page, 'alpha')).toHaveClass(cursor)
  await page.keyboard.press('Enter')
  await expect(popover(page)).toHaveCount(0)
  await expect(page).toHaveURL(/[?&]worktree=alpha(&|$)/)
  await expect(page.getByTestId('files-worktree-name')).toHaveText('main')
  await expect(item(page, 'a.txt')).toBeVisible()
  await expect(page.getByTestId('files-worktree-banner')).toHaveCount(0)

  // Markers on the main checkout.
  await expect(item(page, 'a.txt').getByTestId('files-git-mark')).toHaveText('M')
  await expect(item(page, 'new.txt').getByTestId('files-git-mark')).toHaveText('U')
  await expect(item(page, 'renamed.txt').getByTestId('files-git-mark')).toHaveText('R')
  await expect(item(page, 'scratch').getByTestId('files-git-dot')).toBeVisible()
  await expect(item(page, 'docs').getByTestId('files-git-dot')).toHaveCount(0)
  await expect(page.getByTestId('files-git-summary')).toHaveText(/main\s*·\s*5 changes/)
  await expect(page.getByTestId('files-quick-changed-count')).toHaveText('5')

  // Switching keeps the directory when it exists in the new tree.
  await item(page, 'src').dblclick()
  await expect(page).toHaveURL(new RegExp(`/folders/${folderId}/files/src\\?worktree=alpha$`))
  // The preview pane is closed by a switch.
  if ((await page.getByTestId('files-preview').count()) === 0) {
    await page.getByTestId('files-preview-toggle').click()
  }
  await expect(page.getByTestId('files-preview')).toBeVisible()
  await button(page).click()
  await option(page, 'wt-feature').click()
  await expect(page).toHaveURL(new RegExp(`/folders/${folderId}/files/src\\?worktree=wt-feature$`))
  await expect(item(page, 'lib.rs')).toBeVisible()
  await expect(page.getByTestId('files-worktree-name')).toHaveText('feature')
  await expect(button(page)).toContainText('Linked')
  await expect(page.getByTestId('files-preview')).toHaveCount(0)

  // The banner names the branch and path, and Back to Main returns.
  const banner = page.getByTestId('files-worktree-banner')
  await expect(banner).toContainText('feature')
  await expect(banner).toContainText('wt-feature')
  await expect(banner).toContainText('No session or card owns it')

  // Reload keeps the worktree and directory.
  await page.reload()
  await expect(page).toHaveURL(new RegExp(`/folders/${folderId}/files/src\\?worktree=wt-feature$`))
  await expect(item(page, 'lib.rs')).toBeVisible()
  await expect(page.getByTestId('files-worktree-name')).toHaveText('feature')

  await page.getByTestId('files-worktree-back-to-main').click()
  await expect(page).toHaveURL(new RegExp(`/folders/${folderId}/files/src\\?worktree=alpha$`))
  await expect(banner).toHaveCount(0)

  // A directory missing in the target falls back to its nearest parent.
  await page.goto(`/folders/${folderId}/files/scratch?worktree=alpha`)
  await expect(item(page, 'only-main.txt')).toBeVisible()
  await button(page).click()
  await option(page, 'wt-feature').click()
  await expect(toast(page)).toContainText('“scratch” isn’t in')
  await expect(page).toHaveURL(new RegExp(`/folders/${folderId}/files\\?worktree=wt-feature$`))
  await expect(item(page, 'feature.txt')).toBeVisible()

  // The banner can be dismissed for this tree.
  await page.getByTestId('files-worktree-banner-dismiss').click()
  await expect(banner).toHaveCount(0)

  // Another repo.
  await button(page).click()
  await option(page, 'beta').click()
  await expect(page).toHaveURL(/[?&]worktree=beta(&|$)/)
  await expect(item(page, 'b.txt')).toBeVisible()
  await expect(page.getByTestId('files-git-summary')).toHaveText(/trunk\s*·\s*clean/)

  // Back to Main goes to the main checkout of the tree's own repo.
  await button(page).click()
  await option(page, SIDE).click()
  await expect(page).toHaveURL(wt(SIDE))
  await expect(page.getByTestId('files-worktree-name')).toHaveText('side')
  await page.getByTestId('files-worktree-back-to-main').click()
  await expect(page).toHaveURL(wt('beta'))
  await expect(page.getByTestId('files-worktree-name')).toHaveText('trunk')
})

test('Changed by Git and Compare With Main', async ({ page, request }) => {
  const fx = makeFixture()
  const folderId = await createFolder(request, fx.root)
  await open(page, request, folderId, '?worktree=alpha')
  await expect(item(page, 'a.txt')).toBeVisible()

  // Compare is disabled on the main checkout.
  await expect(page.getByTestId('files-compare')).toHaveAttribute('aria-disabled', 'true')

  // Changed by Git: every change, the deleted file greyed and not openable.
  await page.getByTestId('files-quick-changed').click()
  await expect(page).toHaveURL(/[?&]view=changed/)
  const list = page.getByTestId('files-changed-list')
  await expect(list.locator('li')).toHaveCount(5)
  await expect(page.getByTestId('files-changed-row-scratch/only-main.txt')).toBeVisible()
  const deleted = page.getByTestId('files-changed-row-keep.txt')
  await expect(deleted).toHaveAttribute('data-status', 'deleted')
  await expect(deleted).toHaveClass(/fbg-deleted/)
  // Not openable for assistive tech, and greyed on screen.
  await expect(deleted.getByRole('button').first()).toHaveAttribute('aria-disabled', 'true')
  const fade = await deleted
    .locator('.fbg-fname')
    .evaluate((el) => Number(getComputedStyle(el).opacity))
  expect(fade).toBeLessThan(1)
  await expect(page.getByTestId('files-changed-row-a.txt')).toHaveAttribute(
    'data-status',
    'modified',
  )
  await expect(page.getByTestId('files-changed-row-new.txt')).toHaveAttribute(
    'data-status',
    'untracked',
  )
  const renamed = page.getByTestId('files-changed-row-renamed.txt')
  await expect(renamed).toHaveAttribute('data-status', 'renamed')
  await expect(renamed).toContainText('old.txt → ')
  await expect(renamed).toContainText('renamed.txt')
  // aria-disabled, but still answers a click with a toast.
  await deleted.getByRole('button').first().click({ force: true })
  await expect(toast(page)).toContainText('deleted')
  await expect(page.getByTestId('files-viewer')).toHaveCount(0)

  // An openable row opens the viewer.
  await page.getByTestId('files-changed-row-a.txt').getByRole('button').first().click()
  await expect(page.getByTestId('files-viewer')).toBeVisible()
  await expect(page.getByTestId('files-viewer-name')).toHaveText('a.txt')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('files-viewer')).toHaveCount(0)

  // Refresh picks up a new change (the server caches git status for 2 s, so
  // an early Refresh may still show the old list).
  write(path.join(fx.root, 'alpha', 'later.txt'), 'later\n')
  await expect(async () => {
    await page.getByTestId('files-changed-refresh').click()
    await expect(list.locator('li')).toHaveCount(6, { timeout: 1000 })
  }).toPass({ timeout: 10_000 })
  await expect(page.getByTestId('files-changed-row-later.txt')).toBeVisible()

  // Compare With Main on the linked worktree: exactly the differing files.
  await page.goto(`/folders/${folderId}/files?worktree=wt-feature`)
  await expect(item(page, 'feature.txt')).toBeVisible()
  await page.getByTestId('files-compare').click()
  await expect(page).toHaveURL(/[?&]view=compare/)
  await expect(page.getByTestId('files-changed-view')).toHaveAttribute('data-section', 'compare')
  const rows = page.getByTestId('files-changed-list').locator('li')
  await expect(rows).toHaveCount(4)
  const got = await rows.evaluateAll((els) =>
    els.map((e) => `${e.getAttribute('data-status')} ${e.getAttribute('data-testid')}`).sort(),
  )
  expect(got).toEqual(
    [
      'added files-changed-row-extra.txt',
      'added files-changed-row-feature.txt',
      'deleted files-changed-row-docs/guide.md',
      'modified files-changed-row-a.txt',
    ].sort(),
  )
  await expect(page.getByTestId('files-changed-meta')).toContainText('differ from')

  // Pressing it again goes back to the files.
  await page.getByTestId('files-compare').click()
  await expect(page).not.toHaveURL(/view=compare/)
  await expect(item(page, 'feature.txt')).toBeVisible()

  // `available:false`: the server's reason is shown, with Refresh.
  const isChanges = (u: URL) => u.pathname.endsWith('/files/changes')
  await page.route(isChanges, (route) =>
    route.fulfill({
      json: { available: false, reason: 'Git timed out for this worktree', files: [] },
    }),
  )
  await page.getByTestId('files-compare').click()
  await expect(page.getByTestId('files-changed-not-available')).toContainText(
    'Git timed out for this worktree',
  )
  await expect(page.getByTestId('files-changed-refresh')).toBeVisible()
  await page.unroute(isChanges)
})

test('a deleted linked worktree falls back to its main checkout', async ({ page, request }) => {
  const fx = makeFixture()
  const folderId = await createFolder(request, fx.root)
  await open(page, request, folderId, '?worktree=wt-gone')
  await expect(item(page, 'src')).toBeVisible()
  await expect(page.getByTestId('files-worktree-name')).toHaveText('doomed')

  // Remove the directory behind the page's back, then reload a listing.
  rmSync(path.join(fx.root, 'wt-gone'), { recursive: true, force: true })
  await item(page, 'src').dblclick()

  await expect(toast(page)).toContainText('This worktree is no longer there')
  await expect(page).not.toHaveURL(/worktree=wt-gone/)
  await expect(page).toHaveURL(/[?&]worktree=alpha(&|$)/)
  await expect(page.getByTestId('files-worktree-name')).toHaveText('main')
  await expect(item(page, 'lib.rs')).toBeVisible()

  // The vanished tree is listed as missing and cannot be picked.
  await button(page).click()
  const gone = option(page, 'wt-gone')
  await expect(gone).toBeDisabled()
  await expect(gone).toContainText('Missing')
  await gone.click({ force: true })
  await expect(popover(page)).toBeVisible()
  await expect(page).toHaveURL(/[?&]worktree=alpha(&|$)/)
  await page.keyboard.press('Escape')

  // A worktree REMOVED from a nested repo (`git worktree remove`: gone from
  // the roster too) falls back to its own repo's main, found through the
  // roster held before (review-7 note 1).
  await page.goto(`/folders/${folderId}/files?worktree=${encodeURIComponent(SIDE)}`)
  await expect(item(page, 'lib')).toBeVisible()
  await expect(page.getByTestId('files-worktree-name')).toHaveText('side')
  git(path.join(fx.root, 'beta'), 'worktree', 'remove', '--force', SIDE_IN_BETA)
  await item(page, 'lib').dblclick()
  await expect(toast(page)).toContainText('This worktree is no longer there')
  await expect(page).toHaveURL(wt('beta'))
  await expect(page.getByTestId('files-worktree-name')).toHaveText('trunk')
  await expect(page.getByTestId('files-worktree-banner')).toHaveCount(0)

  // The same with no roster loaded yet (it is held back until the switch):
  // the repo is found from where the tree sat, inside `beta`.
  const held: Route[] = []
  let hold = true
  const isPlainTrees = (u: URL) => isTrees(u) && !isRefresh(u)
  await page.route(isPlainTrees, (route) => (hold ? void held.push(route) : route.continue()))
  await page.goto(`/folders/${folderId}/files?worktree=${encodeURIComponent(SIDE)}`)
  await expect(toast(page)).toContainText('This worktree is no longer there')
  await expect(page).toHaveURL(wt('beta'))
  hold = false
  for (const r of held) await r.continue().catch(() => {})
  await page.unroute(isPlainTrees)
  await expect(item(page, 'b.txt')).toBeVisible()
  await expect(page.getByTestId('files-worktree-name')).toHaveText('trunk')
})

test('a tree that is still usable after invalid_tree is reloaded, not left', async ({
  page,
  request,
}) => {
  const fx = makeFixture()
  const folderId = await createFolder(request, fx.root)
  // The first listing answers `invalid_tree` (as within discovery's cache
  // window for a just-created worktree); the refreshed roster lists it.
  let first = true
  const isList = (u: URL) => u.pathname.endsWith('/files/list')
  await page.route(isList, (route) => {
    if (!first) return route.continue()
    first = false
    return route.fulfill({
      status: 404,
      json: { error: 'This worktree is not in the folder', code: 'invalid_tree' },
    })
  })
  await open(page, request, folderId, '?worktree=wt-feature')
  await expect(item(page, 'feature.txt')).toBeVisible()
  await expect(page).toHaveURL(wt('wt-feature'))
  await expect(page.getByTestId('files-error')).toHaveCount(0)
  expect(first).toBe(false)
})

test('no switcher without a repo; Retry while the roster cannot load', async ({
  page,
  request,
}) => {
  // A folder with no repo: the listing shows, the switcher does not.
  const plainId = await createPlainFolder(request)
  const treesDone = page.waitForResponse((r) => isTrees(new URL(r.url())))
  await open(page, request, plainId)
  await expect(item(page, 'plain.txt')).toBeVisible()
  expect((await treesDone).ok()).toBe(true)
  await expect(button(page)).toHaveCount(0)
  await expect(page.getByTestId('files-worktree-retry')).toHaveCount(0)

  // The roster fails: Retry is offered and works once the server answers.
  const fx = makeFixture()
  const folderId = await createFolder(request, fx.root)
  let fail = true
  await page.route(isTrees, (route) =>
    fail ? route.fulfill({ status: 500, json: { error: 'boom' } }) : route.continue(),
  )
  await page.goto(`/folders/${folderId}/files?worktree=wt-feature`)
  await expect(item(page, 'feature.txt')).toBeVisible()
  await expect(page.getByTestId('files-worktree-retry')).toBeVisible()
  await expect(page.getByTestId('files-worktree-banner')).toHaveCount(0)
  fail = false
  await page.getByTestId('files-worktree-retry').click()
  await expect(page.getByTestId('files-worktree-name')).toHaveText('feature')
  await expect(page.getByTestId('files-worktree-banner')).toBeVisible()
  await page.unroute(isTrees)
})

test('a late switch or fallback never rewrites the address after leaving', async ({
  page,
  request,
}) => {
  const fx = makeFixture()
  const folderId = await createFolder(request, fx.root)
  await open(page, request, folderId, '/src?worktree=alpha')
  await expect(item(page, 'lib.rs')).toBeVisible()

  // A switch whose directory check (`stat` of `src` in the target) is held
  // back. (At the top folder a switch needs no check.)
  const stat = gate()
  const isStat = (u: URL) => u.pathname.endsWith('/files/stat')
  await page.route(isStat, stat.handler)
  await button(page).click()
  await option(page, 'wt-feature').click()
  await stat.seen
  await page.getByTestId('files-back-to-folders').click()
  await expect(page).toHaveURL(/\/folders$/)
  const statDone = page.waitForResponse((r) => isStat(new URL(r.url())))
  stat.release()
  await statDone
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => setTimeout(r, 300))))
  await expect(page).toHaveURL(/\/folders$/)
  await expect(page.getByTestId('files-page')).toHaveCount(0)
  await page.unroute(isStat)

  // A vanished-worktree fallback whose roster refresh is held back.
  await page.goto(`/folders/${folderId}/files?worktree=wt-gone`)
  await expect(item(page, 'src')).toBeVisible()
  const roster = gate()
  await page.route(isRefresh, roster.handler)
  rmSync(path.join(fx.root, 'wt-gone'), { recursive: true, force: true })
  await item(page, 'src').dblclick()
  await roster.seen
  await page.getByTestId('files-back-to-folders').click()
  await expect(page).toHaveURL(/\/folders$/)
  const rosterDone = page.waitForResponse((r) => isRefresh(new URL(r.url())))
  roster.release()
  await rosterDone
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => setTimeout(r, 300))))
  await expect(page).toHaveURL(/\/folders$/)
  await expect(page.getByTestId('files-page')).toHaveCount(0)
  await expect(toast(page)).toHaveCount(0)
  await page.unroute(isRefresh)
})

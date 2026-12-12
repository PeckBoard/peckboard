import { test, expect, type APIRequestContext, type Page } from '../harness'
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
 * main plus an untracked file.
 *
 *  - The switcher lists both repos grouped, main first, and the footer counts
 *    the worktree outside the folder; it filters by branch; it works from the
 *    keyboard (open, arrows, Enter, Escape).
 *  - Switching changes listing and URL (`?worktree=`), keeps the directory
 *    when it exists there, falls back to its nearest parent with a toast
 *    otherwise; reload keeps the worktree; the banner's Back to Main returns.
 *  - Modified, untracked and renamed files carry markers; the status bar says
 *    "branch · N changes".
 *  - Changed by Git lists the deleted file greyed and not openable; Compare
 *    With Main lists exactly the files that differ from main.
 *  - Deleting the selected linked worktree's directory and reloading the
 *    listing toasts and switches to the main checkout.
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
  write(path.join(beta, 'b.txt'), 'b\n')
  git(beta, 'add', '-A')
  git(beta, 'commit', '-q', '-m', 'beta')

  return { root, outside }
}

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
const popover = (page: Page) => page.getByTestId('files-worktree-popover')
const option = (page: Page, tree: string) => page.getByTestId(`files-worktree-option-${tree}`)
const toast = (page: Page) => page.getByTestId('files-toast')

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
  await expect(page.getByTestId('files-worktree-group-alpha')).toBeVisible()
  await expect(page.getByTestId('files-worktree-group-beta')).toBeVisible()
  const alphaRows = page.getByTestId('files-worktree-group-alpha').locator('[role="option"]')
  await expect(alphaRows).toHaveCount(3)
  // Main checkout first, with its pill and change count.
  await expect(alphaRows.first()).toHaveAttribute('data-testid', 'files-worktree-option-alpha')
  await expect(option(page, 'alpha')).toContainText('Main checkout')
  // a.txt, new.txt, scratch/only-main.txt, the rename and keep.txt.
  await expect(option(page, 'alpha').getByTestId('files-worktree-changes')).toHaveText('5 changes')
  await expect(option(page, 'beta').getByTestId('files-worktree-changes')).toHaveText('clean')
  await expect(option(page, 'wt-feature')).toContainText('feature')
  await expect(page.getByTestId('files-worktree-outside')).toHaveText(
    '1 worktree outside this folder is not shown',
  )

  // Filter by branch.
  await page.getByTestId('files-worktree-search').fill('feat')
  await expect(page.getByTestId('files-worktree-list').locator('[role="option"]')).toHaveCount(1)
  await expect(option(page, 'wt-feature')).toBeVisible()
  await page.getByTestId('files-worktree-search').fill('no-such-branch')
  await expect(page.getByTestId('files-worktree-empty')).toBeVisible()

  // Escape closes and returns focus to the button.
  await page.keyboard.press('Escape')
  await expect(popover(page)).toHaveCount(0)
  await expect(button(page)).toBeFocused()

  // Keyboard: Enter opens with the cursor on the current row; arrows move;
  // Enter switches. Rows: Folder root, alpha, wt-feature, wt-gone, beta.
  await page.keyboard.press('Enter')
  await expect(popover(page)).toBeVisible()
  await expect(page.getByTestId('files-worktree-search')).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(option(page, 'alpha')).toHaveAttribute('aria-selected', 'true')
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('ArrowUp')
  await expect(option(page, 'alpha')).toHaveAttribute('aria-selected', 'true')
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
  await button(page).click()
  await option(page, 'wt-feature').click()
  await expect(page).toHaveURL(new RegExp(`/folders/${folderId}/files/src\\?worktree=wt-feature$`))
  await expect(item(page, 'lib.rs')).toBeVisible()
  await expect(page.getByTestId('files-worktree-name')).toHaveText('feature')
  await expect(button(page)).toContainText('Linked')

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
  await expect(renamed).toContainText('old.txt → renamed.txt')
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
  await expect(gone).toHaveAttribute('aria-disabled', 'true')
  await expect(gone.getByTestId('files-worktree-state')).toHaveText('Missing')
  await gone.click({ force: true })
  await expect(popover(page)).toBeVisible()
  await expect(page).toHaveURL(/[?&]worktree=alpha(&|$)/)
})

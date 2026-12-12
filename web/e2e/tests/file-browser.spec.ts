import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync, mkdirSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Folder file browser (`/folders/<id>/files`), card 4: route, shell, listing.
 *
 *  - Admins open it from the folder row's "⋯" menu → Files.
 *  - Directory, search and section live in the URL: reload and browser Back
 *    restore them.
 *  - Folders open by double click and by Enter; the breadcrumb goes back.
 *  - Hidden files, sort by size, list view, search (hit, no result, Refresh).
 *  - Symlinks are listed but never opened; image thumbnails decode through
 *    media grants.
 *  - A non-admin sees "Admins Only", gets no menu entry, and the page makes
 *    no file API call.
 *  - At 380 px the folder panel opens as a sheet.
 *  - A listing answer that arrives after the user navigated elsewhere is
 *    never shown.
 */

const ADMIN_USER = 'e2e-user'
const ADMIN_PASS = 'e2e-password-1234'

// 1×1 PNG.
const PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==',
  'base64',
)

let cachedAuth: Record<string, string> | null = null
let cachedToken = ''

async function authenticate(request: APIRequestContext) {
  if (cachedAuth) return cachedAuth
  const res = await request.post('/api/auth/login', {
    data: { username: ADMIN_USER, password: ADMIN_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  cachedToken = token
  cachedAuth = { Authorization: `Bearer ${token}` }
  return cachedAuth
}

/** A folder tree: nested directories, a dot-file, a symlink, an image and
 *  30 files in `big/`. */
function makeTree(): string {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-files-'))
  mkdirSync(path.join(root, 'docs', 'guide'), { recursive: true })
  mkdirSync(path.join(root, 'src'))
  mkdirSync(path.join(root, 'big'))
  writeFileSync(path.join(root, 'docs', 'readme.md'), '# Docs\n')
  writeFileSync(path.join(root, 'docs', 'guide', 'deep.txt'), 'deep\n')
  writeFileSync(path.join(root, 'src', 'main.rs'), 'fn main() {}\n')
  writeFileSync(path.join(root, '.hidden-file'), 'secret\n')
  writeFileSync(path.join(root, 'small.txt'), 'x')
  writeFileSync(path.join(root, 'large.txt'), 'y'.repeat(10_000))
  writeFileSync(path.join(root, 'pic.png'), PNG)
  symlinkSync(path.join(root, 'src'), path.join(root, 'link-to-src'))
  for (let i = 1; i <= 30; i++) {
    const n = String(i).padStart(2, '0')
    writeFileSync(path.join(root, 'big', `file-${n}.txt`), 'z'.repeat(i * 10))
  }
  return root
}

async function createFolder(request: APIRequestContext, root: string, prefix: string) {
  const auth = await authenticate(request)
  const name = `${prefix}-${Date.now()}`
  const res = await request.post('/api/folders', { headers: auth, data: { name, path: root } })
  expect(res.ok(), `create folder failed: ${await res.text()}`).toBeTruthy()
  const folder = (await res.json()) as { id: string }
  return { id: folder.id, name }
}

async function loginUi(page: Page) {
  await page.goto('/')
  await page.getByLabel('Username').fill(ADMIN_USER)
  await page.getByLabel('Password').fill(ADMIN_PASS)
  await page.getByRole('button', { name: /sign in/i }).click()
  await expect(page.locator('.rail')).toBeVisible()
}

async function openAsAdmin(page: Page, request: APIRequestContext, folderId: string, rest = '') {
  await authenticate(request)
  await page.addInitScript((t) => localStorage.setItem('peckboard_token', t), cachedToken)
  await page.goto(`/folders/${folderId}/files${rest}`)
  await expect(page.getByTestId('files-page')).toBeVisible()
}

const item = (page: Page, name: string) => page.getByTestId(`files-item-${name}`)

test('open from the Folders menu, browse, reload, back, hidden, sort, list, search', async ({
  page,
  request,
}) => {
  const root = makeTree()
  const folder = await createFolder(request, root, 'e2e-files')

  await loginUi(page)
  await page.locator('.rail-btn[title="Folders"]').click()
  await expect(page).toHaveURL(/\/folders$/)
  const row = page.locator('.list-view-row', { has: page.getByTestId(`folder-row-${folder.name}`) })
  await row.getByRole('button', { name: 'Row menu' }).click()
  await page.getByRole('menuitem', { name: 'Files' }).click()

  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files$`))
  await expect(item(page, 'docs')).toBeVisible()
  await expect(item(page, 'big')).toBeVisible()
  await expect(item(page, 'small.txt')).toBeVisible()
  await expect(page.getByTestId('files-readonly')).toHaveText('Read-only')

  // Hidden files: off by default, then shown, then hidden again.
  await expect(item(page, '.hidden-file')).toHaveCount(0)
  await page.getByTestId('files-hidden-toggle').click()
  await expect(item(page, '.hidden-file')).toBeVisible()
  await page.getByTestId('files-hidden-toggle').click()
  await expect(item(page, '.hidden-file')).toHaveCount(0)

  // The image thumbnail decodes through a media grant.
  const thumb = item(page, 'pic.png').locator('img[data-testid="files-thumb"]')
  await expect(thumb).toBeVisible()
  await expect
    .poll(() => thumb.evaluate((img: HTMLImageElement) => img.complete && img.naturalWidth))
    .toBeGreaterThan(0)

  // The symlink is listed but cannot be opened.
  const link = item(page, 'link-to-src')
  await expect(link).toHaveAttribute('data-kind', 'symlink')
  await link.dblclick()
  await expect(page.getByTestId('files-toast')).toContainText('Link, not followed')
  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files$`))
  await expect(page.getByTestId('files-viewer')).toHaveCount(0)
  await expect(page.getByTestId('files-cmd-open')).toBeDisabled()

  // Enter a folder by double click.
  await item(page, 'docs').dblclick()
  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files/docs$`))
  await expect(item(page, 'readme.md')).toBeVisible()
  // ... and the next one by keyboard Enter.
  await item(page, 'guide').click()
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files/docs/guide$`))
  await expect(item(page, 'deep.txt')).toBeVisible()

  // Reload keeps the directory.
  await page.reload()
  await expect(item(page, 'deep.txt')).toBeVisible()
  await expect(page.getByTestId('files-crumb-docs/guide')).toHaveAttribute('aria-current', 'page')

  // Browser Back returns to the previous directory.
  await page.goBack()
  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files/docs$`))
  await expect(item(page, 'readme.md')).toBeVisible()

  // The breadcrumb goes back to the folder root.
  await page.getByTestId('files-crumb-root').click()
  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files$`))
  await expect(item(page, 'small.txt')).toBeVisible()

  // List view, sorted by size (largest first): folders stay on top.
  await page.getByTestId('files-view-list').click()
  await expect(page.getByTestId('files-list')).toBeVisible()
  await page.getByTestId('files-col-size').click()
  const names = async () =>
    page
      .locator('[data-testid="files-list"] [data-fb-index]')
      .evaluateAll((els) =>
        els.map((e) => e.getAttribute('data-testid')!.slice('files-item-'.length)),
      )
  // Folders first (by name, equal sizes), then files by size. The symlink's
  // size is its target's length, so only the three regular files are compared.
  const files = async () =>
    (await names()).filter((n) => ['large.txt', 'pic.png', 'small.txt'].includes(n))
  await expect.poll(async () => (await names()).slice(0, 3)).toEqual(['big', 'docs', 'src'])
  await expect.poll(files).toEqual(['large.txt', 'pic.png', 'small.txt'])
  await expect(page.getByTestId('files-col-size')).toHaveAttribute('data-sort-dir', 'descending')
  await page.getByTestId('files-col-size').click()
  await expect.poll(files).toEqual(['small.txt', 'pic.png', 'large.txt'])

  // Search: a hit anywhere in the tree, with its folder, then Refresh.
  await page.getByTestId('files-search').fill('deep')
  await expect(page).toHaveURL(/\?q=deep$/)
  await expect(page.getByTestId('files-results-meta')).toContainText('1 result')
  await expect(item(page, 'deep.txt')).toBeVisible()
  await expect(page.locator('.fb-c-loc', { hasText: 'docs/guide' })).toBeVisible()
  const refreshed = page.waitForRequest(
    (r) => r.url().includes('/files/search') && r.url().includes('q=deep'),
  )
  await page.getByTestId('files-results-refresh').click()
  await refreshed
  await expect(item(page, 'deep.txt')).toBeVisible()

  // No result.
  await page.getByTestId('files-search').fill('zzz-no-such-name')
  await expect(page.getByTestId('files-no-results')).toBeVisible()
  await expect(page.getByTestId('files-no-results')).toContainText('No Files Match')
  await page.getByTestId('files-clear-search').click()
  await expect(item(page, 'small.txt')).toBeVisible()
  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files$`))
})

test('the 30-file folder, Images, keyboard and the up button', async ({ page, request }) => {
  const root = makeTree()
  const folder = await createFolder(request, root, 'e2e-files-big')
  await openAsAdmin(page, request, folder.id, '/big')

  await expect(item(page, 'file-01.txt')).toBeVisible()
  await expect(page.getByTestId('files-status-count')).toHaveText('30 items')

  // Arrow keys move the selection inside the listing; Backspace goes up and
  // selects the folder we came from.
  await item(page, 'file-01.txt').click()
  await page.keyboard.press('ArrowRight')
  await expect(item(page, 'file-02.txt')).toHaveAttribute('aria-pressed', 'true')
  await page.keyboard.press('End')
  await expect(item(page, 'file-30.txt')).toHaveAttribute('aria-pressed', 'true')
  await expect(item(page, 'file-30.txt')).toBeFocused()
  await page.keyboard.press('Backspace')
  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files$`))
  await expect(item(page, 'big')).toHaveAttribute('aria-pressed', 'true')

  // `/` focuses search.
  await item(page, 'big').focus()
  await page.keyboard.press('/')
  await expect(page.getByTestId('files-search')).toBeFocused()

  // Images (Quick Access) lists the image from anywhere in the tree.
  await page.getByTestId('files-quick-images').click()
  await expect(page).toHaveURL(/\?view=images$/)
  await expect(item(page, 'pic.png')).toBeVisible()
  await expect(page.getByTestId('files-results-meta')).toContainText('Results don’t update live')
  await page.getByTestId('files-nav-up').click()
  await expect(page).toHaveURL(new RegExp(`/folders/${folder.id}/files$`))
})

test('a listing answer that arrives after navigating elsewhere is not shown', async ({
  page,
  request,
}) => {
  const root = makeTree()
  const folder = await createFolder(request, root, 'e2e-files-race')
  await openAsAdmin(page, request, folder.id)
  await expect(item(page, 'docs')).toBeVisible()

  await page.route(
    (url) => url.pathname.endsWith('/files/list') && url.searchParams.get('path') === 'docs',
    async (route) => {
      await new Promise((r) => setTimeout(r, 2500))
      await route.continue()
    },
  )
  const late = page.waitForResponse(
    (r) => r.url().includes('/files/list') && new URL(r.url()).searchParams.get('path') === 'docs',
  )

  await item(page, 'docs').dblclick()
  await expect(page).toHaveURL(new RegExp(`/files/docs$`))
  // Before docs answers, go to big through the folder panel.
  await page.getByTestId('files-tree-big').click()
  await expect(page).toHaveURL(new RegExp(`/files/big$`))
  await expect(item(page, 'file-01.txt')).toBeVisible()

  await late
  await page.waitForTimeout(300)
  await expect(page).toHaveURL(new RegExp(`/files/big$`))
  await expect(item(page, 'file-01.txt')).toBeVisible()
  await expect(item(page, 'readme.md')).toHaveCount(0)
  await expect(page.getByTestId('files-status-count')).toHaveText('30 items')
})

test('380 px: the folder panel opens as a sheet', async ({ page, request }) => {
  const root = makeTree()
  const folder = await createFolder(request, root, 'e2e-files-phone')
  await page.setViewportSize({ width: 380, height: 760 })
  await openAsAdmin(page, request, folder.id)
  await expect(item(page, 'docs')).toBeVisible()

  const panel = page.getByTestId('files-tree-panel')
  await expect(panel).not.toBeInViewport()
  await page.getByTestId('files-panel-toggle').click()
  await expect(panel).toHaveClass(/fb-sheet-open/)
  await expect(panel).toBeInViewport()
  await expect(page.getByTestId('files-tree-docs')).toBeVisible()
  // Picking a folder in the sheet navigates and closes it.
  await page.getByTestId('files-tree-docs').click()
  await expect(page).toHaveURL(new RegExp(`/files/docs$`))
  await expect(panel).not.toHaveClass(/fb-sheet-open/)
  // One tap opens a folder on phones.
  await item(page, 'guide').click()
  await expect(page).toHaveURL(new RegExp(`/files/docs/guide$`))
  // Three tiles per row.
  await expect(page.getByTestId('files-grid')).toHaveAttribute('data-columns', '3')
})

test('a non-admin sees "Admins Only", no menu entry, and no file request', async ({
  page,
  request,
}) => {
  const root = makeTree()
  const folder = await createFolder(request, root, 'e2e-files-member')
  const adminAuth = await authenticate(request)
  const username = `files-member-${Date.now()}`
  const password = 'files-password-1234'
  const created = await request.post('/api/users', {
    headers: adminAuth,
    data: { username, password, role: 'user' },
  })
  expect(created.ok(), `create user failed: ${await created.text()}`).toBeTruthy()
  const login = await request.post('/api/auth/login', { data: { username, password } })
  expect(login.ok()).toBeTruthy()
  const { token } = (await login.json()) as { token: string }

  const fileCalls: string[] = []
  page.on('request', (r) => {
    if (/\/api\/folders\/[^/]+\/files\//.test(r.url()) || r.url().includes('/api/folder-files/'))
      fileCalls.push(r.url())
  })
  await page.addInitScript((t) => localStorage.setItem('peckboard_token', t), token)

  await page.goto('/folders')
  const row = page.locator('.list-view-row', { has: page.getByTestId(`folder-row-${folder.name}`) })
  await expect(row).toBeVisible()
  await row.getByRole('button', { name: 'Row menu' }).click()
  await expect(page.getByRole('menuitem', { name: 'Repos' })).toBeVisible()
  await expect(page.getByRole('menuitem', { name: 'Files' })).toHaveCount(0)
  await page.keyboard.press('Escape')

  await page.goto(`/folders/${folder.id}/files`)
  await expect(page.getByTestId('files-admins-only')).toBeVisible()
  await expect(page.getByTestId('files-admins-only')).toContainText('Admins Only')
  await page.waitForTimeout(500)
  expect(fileCalls).toEqual([])
})

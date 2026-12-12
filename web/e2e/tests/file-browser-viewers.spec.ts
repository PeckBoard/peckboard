import { test, expect, type APIRequestContext, type Page } from '../harness'
import { copyFileSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  hexRows,
  languageOf,
  parseCsv,
  resolveRelative,
  splitLines,
} from '../../src/components/files/viewers/viewerUtil'

/**
 * Folder file browser, card 5: preview pane and viewers.
 *
 *  - Viewers by `stat.class`: image (decodes, prev / next), code (highlighted
 *    tokens, line numbers), Markdown (heading, relative image through a
 *    grant, no request to the remote image host, no raw HTML), CSV (a quoted
 *    multi-line field in one cell), zip (entry list), video (metadata,
 *    seeking sticks), audio (duration), PDF (pdf.js canvas with non-white
 *    pixels, "Page 1 of 1"), a 50 MB log (banner and first line within 2 s,
 *    Load More appends), a binary (hex, no text viewer), HTML (source, its
 *    script never runs).
 *  - Selecting B while A's stat is delayed never shows A's content under B.
 *  - Escape closes the viewer and focus returns to the item.
 *  - `contentController.revalidate()` (the viewer's "Check for changes"):
 *    a replaced file shows the new content, a deleted one the notice, a
 *    failing stat resolves false and keeps the old content.
 */

const ADMIN_USER = 'e2e-user'
const ADMIN_PASS = 'e2e-password-1234'
const FIXTURES = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'fixtures', 'files')
const REMOTE_HOST = 'remote-images.example.invalid'

let cachedToken = ''

async function authenticate(request: APIRequestContext) {
  if (cachedToken) return { Authorization: `Bearer ${cachedToken}` }
  const res = await request.post('/api/auth/login', {
    data: { username: ADMIN_USER, password: ADMIN_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  cachedToken = ((await res.json()) as { token: string }).token
  return { Authorization: `Bearer ${cachedToken}` }
}

function copyDir(from: string, to: string) {
  mkdirSync(to, { recursive: true })
  for (const e of readdirSync(from, { withFileTypes: true })) {
    if (e.isDirectory()) copyDir(path.join(from, e.name), path.join(to, e.name))
    else copyFileSync(path.join(from, e.name), path.join(to, e.name))
  }
}

/** The committed fixtures plus files the tests write themselves. */
function makeTree(): string {
  const root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-viewers-'))
  copyDir(FIXTURES, root)
  writeFileSync(path.join(root, 'notes.txt'), 'first version\nof the notes\n')
  return root
}

/** A 50 MB log with a recognisable first line. */
function writeBigLog(root: string): string {
  const file = path.join(root, 'server.log')
  const first = '2026-12-12T00:00:00Z INFO first line of the big log'
  const line = (i: number) =>
    `2026-12-12T00:00:${String(i % 60).padStart(2, '0')}Z INFO request ${String(i).padStart(7, '0')} served in 12 ms\n`
  const parts: string[] = [`${first}\n`]
  let size = parts[0].length
  let i = 1
  while (size < 50_000_000) {
    const l = line(i++)
    parts.push(l)
    size += l.length
  }
  writeFileSync(file, parts.join(''))
  return first
}

async function createFolder(request: APIRequestContext, root: string) {
  const auth = await authenticate(request)
  const name = `e2e-viewers-${Date.now()}`
  const res = await request.post('/api/folders', { headers: auth, data: { name, path: root } })
  expect(res.ok(), `create folder failed: ${await res.text()}`).toBeTruthy()
  return ((await res.json()) as { id: string }).id
}

async function openAsAdmin(page: Page, request: APIRequestContext, folderId: string) {
  await authenticate(request)
  await page.addInitScript((t) => localStorage.setItem('peckboard_token', t), cachedToken)
  await page.goto(`/folders/${folderId}/files`)
  await expect(page.getByTestId('files-page')).toBeVisible()
}

const item = (page: Page, name: string) => page.getByTestId(`files-item-${name}`)
const viewer = (page: Page) => page.getByTestId('files-viewer')

async function openFile(page: Page, name: string) {
  await item(page, name).dblclick()
  await expect(viewer(page)).toBeVisible()
  await expect(page.getByTestId('files-viewer-name')).toHaveText(name)
}

async function closeViewer(page: Page) {
  await page.keyboard.press('Escape')
  await expect(viewer(page)).toHaveCount(0)
}

// ── Pure helpers ──────────────────────────────────────────────────────────

test('viewer helpers: CSV, relative links, lines, hex, languages', () => {
  const csv = parseCsv('a,b\n1,"x\ny"\n2,"say ""hi"""\n')
  expect(csv.records).toEqual([
    ['a', 'b'],
    ['1', 'x\ny'],
    ['2', 'say "hi"'],
  ])
  expect(csv.cut).toBe(false)
  const partial = parseCsv('a,b\n1,2\n3,"unfinished', { complete: false })
  expect(partial.records).toEqual([
    ['a', 'b'],
    ['1', '2'],
  ])
  expect(partial.cut).toBe(true)
  expect(parseCsv('a\n1\n2\n3\n', { maxRecords: 2 })).toEqual({
    records: [['a'], ['1']],
    cut: true,
  })
  expect(parseCsv('x\ty\n1\t2', { delimiter: '\t' }).records).toEqual([
    ['x', 'y'],
    ['1', '2'],
  ])

  expect(resolveRelative('docs/README.md', 'images/a.png')).toBe('docs/images/a.png')
  expect(resolveRelative('docs/README.md', '../logo%20big.png?x=1#y')).toBe('logo big.png')
  expect(resolveRelative('README.md', '../outside.png')).toBeNull()
  expect(resolveRelative('README.md', 'https://example.com/a.png')).toBeNull()
  expect(resolveRelative('README.md', '//example.com/a.png')).toBeNull()
  expect(resolveRelative('README.md', '.git/config')).toBeNull()
  expect(resolveRelative('a/b/c.md', '/top.png')).toBe('top.png')

  expect(splitLines('one\ntwo\nthr', false)).toEqual({ lines: ['one', 'two'], rest: 'thr' })
  expect(splitLines('one\r\ntwo\n', true)).toEqual({ lines: ['one', 'two'], rest: '' })

  const rows = hexRows(new Uint8Array([0x41, 0x00, 0x7f, 0x20]), 16)
  expect(rows).toHaveLength(1)
  expect(rows[0].offset).toBe(16)
  expect(rows[0].cells.slice(0, 5)).toEqual(['41', '00', '7f', '20', null])
  expect(rows[0].ascii).toBe('A.. ')

  expect(languageOf('main.rs')).toEqual({ id: 'rust', label: 'Rust' })
  expect(languageOf('Dockerfile').id).toBe('dockerfile')
  expect(languageOf('notes.unknown').id).toBe('')
})

// ── Viewers ───────────────────────────────────────────────────────────────

test('image, code, Markdown, CSV and zip viewers', async ({ page, request }) => {
  const root = makeTree()
  const folderId = await createFolder(request, root)
  const remote: string[] = []
  page.on('request', (r) => {
    if (r.url().includes(REMOTE_HOST)) remote.push(r.url())
  })
  await openAsAdmin(page, request, folderId)

  // Image: decodes, prev / next among the folder's images, Escape returns focus.
  await openFile(page, 'sunset.png')
  const img = page.getByTestId('files-image')
  await expect
    .poll(() => img.evaluate((el: HTMLImageElement) => el.complete && el.naturalWidth))
    .toBeGreaterThan(0)
  await expect(page.getByTestId('files-image-counter')).toHaveText('2 of 2')
  await expect(page.getByTestId('files-image-zoom')).toHaveText(/\d+%/)
  await closeViewer(page)
  await expect(item(page, 'sunset.png')).toBeFocused()

  await openFile(page, 'sea.png')
  await expect(page.getByTestId('files-image-counter')).toHaveText('1 of 2')
  await page.getByRole('button', { name: 'Next image' }).first().click()
  await expect(page.getByTestId('files-viewer-name')).toHaveText('sunset.png')
  await expect
    .poll(() => page.getByTestId('files-image').evaluate((el: HTMLImageElement) => el.naturalWidth))
    .toBe(160)
  // Arrow keys work wherever focus is inside the viewer.
  await page.keyboard.press('ArrowLeft')
  await expect(page.getByTestId('files-viewer-name')).toHaveText('sea.png')
  await closeViewer(page)
  // Focus goes to the tile of the image last shown.
  await expect(item(page, 'sea.png')).toBeFocused()

  // Code: opened with Enter; highlighted tokens and line numbers.
  await item(page, 'main.rs').click()
  await page.keyboard.press('Enter')
  await expect(viewer(page)).toBeVisible()
  const code = page.getByTestId('files-code')
  await expect(code.locator('.hljs-keyword').first()).toBeVisible()
  expect(await code.locator('.hljs-keyword').count()).toBeGreaterThan(3)
  const gutter = await code.getByTestId('files-code-gutter').textContent()
  expect(gutter?.split('\n').slice(0, 3)).toEqual(['1', '2', '3'])
  expect(gutter?.split('\n')).toHaveLength(17)
  await expect(viewer(page)).toContainText('Rust')
  await closeViewer(page)

  // Markdown: heading, relative image through a grant, remote image never
  // requested, raw HTML not rendered.
  await openFile(page, 'README.md')
  const md = page.getByTestId('files-markdown')
  await expect(md.getByRole('heading', { level: 1 })).toHaveText('Viewer Fixture')
  const logo = md.locator('img[data-md-path="images/logo.png"]')
  await expect(logo).toBeVisible()
  await expect.poll(() => logo.evaluate((el: HTMLImageElement) => el.naturalWidth)).toBe(48)
  expect(await logo.getAttribute('src')).toMatch(/^\/api\/folder-files\/raw\//)
  await expect(md.locator(`a[data-remote-image*="${REMOTE_HOST}"]`)).toContainText('Remote picture')
  await expect(md.locator(`img[src*="${REMOTE_HOST}"]`)).toHaveCount(0)
  await expect(md.locator('b[data-fixture]')).toHaveCount(0)
  await viewer(page).getByRole('button', { name: 'Source', exact: true }).click()
  await expect(page.getByTestId('files-code')).toContainText('![Logo](images/logo.png)')
  await closeViewer(page)
  expect(remote).toEqual([])

  // CSV: the quoted multi-line field stays in one cell.
  await openFile(page, 'table.csv')
  const csv = page.getByTestId('files-csv')
  await expect(csv.locator('th').nth(3)).toHaveText('notes')
  const cell = csv.locator('tbody tr').nth(1).locator('td').nth(3)
  expect(await cell.evaluate((el) => el.textContent)).toBe('first line\nsecond line')
  await expect(csv.locator('tbody tr')).toHaveCount(4)
  await expect(csv.locator('tbody tr').nth(2).locator('td').nth(2)).toHaveText('Gamma, Inc.')
  await closeViewer(page)

  // Zip: the entry list.
  await openFile(page, 'bundle.zip')
  const zip = page.getByTestId('files-archive')
  await expect(zip).toContainText('README.txt')
  await expect(zip).toContainText('main.rs')
  await expect(zip).toContainText('values.csv')
  await expect(page.getByTestId('files-archive-note')).toContainText('entries')
  await closeViewer(page)

  rmSync(root, { recursive: true, force: true })
})

test('video, audio and PDF viewers', async ({ page, request }) => {
  const root = makeTree()
  const folderId = await createFolder(request, root)
  await openAsAdmin(page, request, folderId)

  // Video: metadata loads, a set currentTime sticks.
  await openFile(page, 'clip.mp4')
  const video = page.getByTestId('files-video')
  await expect
    .poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState), { timeout: 10_000 })
    .toBeGreaterThanOrEqual(1)
  await video.evaluate((el: HTMLVideoElement) => {
    el.currentTime = 1.2
  })
  await expect
    .poll(() => video.evaluate((el: HTMLVideoElement) => !el.seeking && el.currentTime))
    .toBeCloseTo(1.2, 1)
  await page.waitForTimeout(300)
  expect(await video.evaluate((el: HTMLVideoElement) => el.currentTime)).toBeCloseTo(1.2, 1)
  await closeViewer(page)

  // Audio: duration known.
  await openFile(page, 'chime.wav')
  const audio = page.getByTestId('files-audio')
  await expect
    .poll(() => audio.evaluate((el: HTMLAudioElement) => el.duration || 0), { timeout: 10_000 })
    .toBeGreaterThan(0)
  await closeViewer(page)

  // PDF: pdf.js draws the first page on a canvas (non-white pixels).
  const pdfErrors: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error' && /Content Security Policy|pdf/i.test(m.text())) {
      pdfErrors.push(m.text())
    }
  })
  await openFile(page, 'report.pdf')
  await expect(page.getByTestId('files-pdf-counter')).toHaveText('Page 1 of 1', {
    timeout: 15_000,
  })
  const canvas = page.getByTestId('files-pdf-canvas')
  await expect
    .poll(
      () =>
        canvas.evaluate((c: HTMLCanvasElement) => {
          const ctx = c.getContext('2d')
          if (!ctx || !c.width) return 0
          const d = ctx.getImageData(0, 0, c.width, c.height).data
          let dark = 0
          for (let i = 0; i < d.length; i += 4) {
            if (d[i] < 200 || d[i + 1] < 200 || d[i + 2] < 200) dark++
          }
          return dark
        }),
      { timeout: 15_000 },
    )
    .toBeGreaterThan(1000)
  await expect(page.getByRole('button', { name: 'Previous page' })).toBeDisabled()
  await expect(page.getByTestId('files-viewer-download')).toBeVisible()
  expect(pdfErrors).toEqual([])
  await closeViewer(page)

  rmSync(root, { recursive: true, force: true })
})

test('50 MB log, binary hex, HTML source', async ({ page, request }) => {
  const root = makeTree()
  const first = writeBigLog(root)
  const folderId = await createFolder(request, root)
  await openAsAdmin(page, request, folderId)

  // The log: banner and first line within 2 s, then Load More appends.
  const started = Date.now()
  await item(page, 'server.log').dblclick()
  await expect(page.getByTestId('files-text-banner')).toBeVisible({ timeout: 2000 })
  await expect(page.getByTestId('files-text')).toContainText(first, { timeout: 2000 })
  const elapsed = Date.now() - started
  test.info().annotations.push({ type: 'log-first-lines-ms', description: String(elapsed) })
  expect(elapsed).toBeLessThan(2000)
  // 50,000,000 bytes, shown in the same binary units as the listing.
  await expect(page.getByTestId('files-text-banner')).toContainText('File is 48 MB')
  const count = page.getByTestId('files-text-count')
  const before = Number((await count.textContent())?.replace(/\D+/g, '').slice(1))
  expect(before).toBeGreaterThan(1000)
  await page.getByTestId('files-text-more').click()
  await expect
    .poll(async () => Number((await count.textContent())?.replace(/\D+/g, '').slice(1)))
    .toBeGreaterThan(before * 1.5)
  await closeViewer(page)

  // The binary: hex, never a text viewer.
  await openFile(page, 'tool.bin')
  const hex = page.getByTestId('files-hex')
  await expect(hex).toContainText('7f 45 4c 46')
  await expect(hex).toContainText('00000000')
  await expect(page.getByTestId('files-text')).toHaveCount(0)
  await expect(page.getByTestId('files-code')).toHaveCount(0)
  await closeViewer(page)

  // HTML: shown as source, its script never runs.
  await openFile(page, 'page.html')
  await expect(page.getByTestId('files-source-note')).toContainText('never rendered')
  await expect(page.getByTestId('files-code')).toContainText('window.__fixtureScriptRan = true')
  expect(
    await page.evaluate(() => (window as { __fixtureScriptRan?: boolean }).__fixtureScriptRan),
  ).toBe(undefined)
  expect(await page.title()).not.toBe('SCRIPT RAN')
  await expect(page.locator('iframe')).toHaveCount(0)
  await closeViewer(page)

  rmSync(root, { recursive: true, force: true })
})

test("selecting B while A's stat is delayed never shows A under B", async ({ page, request }) => {
  const root = makeTree()
  const folderId = await createFolder(request, root)
  await openAsAdmin(page, request, folderId)

  let release: () => void = () => {}
  const held = new Promise<void>((r) => (release = r))
  await page.route(
    (u) => u.pathname.endsWith('/files/stat') && u.searchParams.get('path') === 'main.rs',
    async (route) => {
      await held
      await route.continue()
    },
  )

  await item(page, 'main.rs').click()
  await expect(page.getByTestId('files-preview-name')).toHaveText('main.rs')
  await item(page, 'README.md').click()
  await expect(page.getByTestId('files-preview-name')).toHaveText('README.md')
  await expect(page.getByTestId('files-preview-markdown')).toContainText('Viewer Fixture')

  // A's stat answers now; nothing of A may appear under B's name.
  release()
  await page.waitForTimeout(800)
  await expect(page.getByTestId('files-preview-name')).toHaveText('README.md')
  await expect(page.getByTestId('files-preview-code')).toHaveCount(0)
  await expect(page.getByTestId('files-preview-body')).not.toContainText('count_words')
  await expect(page.getByTestId('files-preview-markdown')).toContainText('Viewer Fixture')

  rmSync(root, { recursive: true, force: true })
})

test('revalidate: replaced, deleted, and a failing stat', async ({ page, request }) => {
  const root = makeTree()
  const folderId = await createFolder(request, root)
  await openAsAdmin(page, request, folderId)

  await openFile(page, 'notes.txt')
  const text = page.getByTestId('files-text')
  await expect(text).toContainText('first version')

  // Replaced on disk → new content and "Updated just now".
  writeFileSync(path.join(root, 'notes.txt'), 'second version, longer than before\nnew line\n')
  await page.getByTestId('files-viewer-refresh').click()
  await expect(text).toContainText('second version, longer than before')
  await expect(text).not.toContainText('first version')
  await expect(page.getByTestId('files-viewer-updated')).toHaveText('Updated just now')

  // The stat request fails (500) → resolves false, the old content stays.
  const isStat = (u: URL) => u.pathname.endsWith('/files/stat')
  await page.route(isStat, (route) =>
    route.fulfill({
      status: 500,
      contentType: 'application/json',
      body: JSON.stringify({ error: 'boom', code: 'internal' }),
    }),
  )
  writeFileSync(path.join(root, 'notes.txt'), 'third version\n')
  await page.getByTestId('files-viewer-refresh').click()
  await expect(page.getByTestId('files-toast')).toContainText('Could not check this file')
  await expect(text).toContainText('second version, longer than before')
  await expect(page.getByTestId('files-viewer-deleted')).toHaveCount(0)
  await page.unroute(isStat)

  // Deleted on disk → the notice with Close; the viewer stays open.
  rmSync(path.join(root, 'notes.txt'))
  await page.getByTestId('files-viewer-refresh').click()
  const notice = page.getByTestId('files-viewer-deleted')
  await expect(notice).toContainText('This file was deleted')
  await expect(viewer(page)).toBeVisible()
  await notice.getByRole('button', { name: 'Close' }).click()
  await expect(viewer(page)).toHaveCount(0)

  rmSync(root, { recursive: true, force: true })
})

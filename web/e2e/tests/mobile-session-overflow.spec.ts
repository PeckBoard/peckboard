import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * The session page on a phone (380×700):
 *
 *  - nothing pushes past the right edge. A long session name plus every
 *    toolbar chip (model, status, a 239k context badge, "Subagent panes")
 *    used to overflow the toolbar and drag the whole chat sideways; now the
 *    name ellipsizes, the chips scroll inside their own strip, and search +
 *    the session menu stay pinned on screen.
 *  - a question with 15 options scrolls inside the dialog: the question
 *    text and Submit stay in view while the options list scrolls, so the
 *    last option can be picked and submitted. (The panel used to be
 *    clipped at the viewport with nothing to scroll.)
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

test.use({ viewport: { width: 380, height: 700 }, hasTouch: true })

async function authenticate(request: APIRequestContext) {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return { token, authHeader: { Authorization: `Bearer ${token}` } }
}

async function seedSession(request: APIRequestContext, authHeader: Record<string, string>) {
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-mobile-overflow-'))
  const folderRes = await request.post('/api/folders', {
    headers: authHeader,
    data: { name: 'e2e-mobile-overflow', path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  const folder = (await folderRes.json()) as { id: string }
  const sessionRes = await request.post('/api/sessions', {
    headers: authHeader,
    data: {
      name: 'review: 0 · Contract: /api/live marketplace channels, a deliberately long session title',
      folder_id: folder.id,
    },
  })
  expect(sessionRes.ok(), `create session failed: ${await sessionRes.text()}`).toBeTruthy()
  return ((await sessionRes.json()) as { id: string }).id
}

async function plant(
  request: APIRequestContext,
  authHeader: Record<string, string>,
  sessionId: string,
  kind: string,
  data: Record<string, unknown>,
) {
  const res = await request.post(`/api/sessions/${sessionId}/events`, {
    headers: authHeader,
    data: { kind, data },
  })
  expect(res.ok(), `plant ${kind} failed: ${await res.text()}`).toBeTruthy()
}

async function loadAppAt(page: Page, token: string, route: string) {
  await page.addInitScript((injectedToken) => {
    localStorage.setItem('peckboard_token', injectedToken)
  }, token)
  await page.goto(route)
  await expect(page.locator('.chat-toolbar')).toBeVisible({ timeout: 10_000 })
}

test('no horizontal overflow on the session page with a long title and every chip', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const sessionId = await seedSession(request, authHeader)
  // A 239k context badge and a (finished) native subagent, which brings the
  // "Subagent panes" chip — the strip from the bug report.
  await plant(request, authHeader, sessionId, 'agent-usage', { contextTokens: 239_000 })
  await plant(request, authHeader, sessionId, 'agent-tool-start', {
    name: 'Agent',
    toolUseId: 'toolu_mobile_overflow',
    input: { description: 'Look around', subagent_type: 'general-purpose' },
  })
  await plant(request, authHeader, sessionId, 'agent-tool-end', {
    toolUseId: 'toolu_mobile_overflow',
    output: 'done',
  })
  await loadAppAt(page, token, `/sessions/${sessionId}`)

  const toggle = page.getByTestId('subagent-panes-toggle')
  await expect(toggle).toBeVisible()
  await expect(page.getByTestId('chat-toolbar-context')).toHaveText('239k ctx')
  // Same accessible name on every width, though phones show "Panes: …".
  await expect(toggle).toHaveAccessibleName(/^Subagent panes: (Auto|Off)$/)

  const overflow = () =>
    page.evaluate(() => {
      const vw = window.innerWidth
      const problems: string[] = []
      if (document.documentElement.scrollWidth > vw) {
        problems.push(`document scrollWidth ${document.documentElement.scrollWidth} > ${vw}`)
      }
      const describe = (el: Element) =>
        `${el.tagName.toLowerCase()}.${String(el.className).split(' ').join('.')}`
      // Every layout box from the page chrome up to <body> must fit and be
      // unscrolled sideways: an overflowing child once dragged the chat
      // column left (its overflow is clipped, so only scrollLeft shows it).
      for (const sel of ['.chat-toolbar', '.input-bar', '.chat-messages', '.tabbar']) {
        const start = document.querySelector(sel)
        if (!start) continue
        for (let el: Element | null = start; el && el !== document.body; el = el.parentElement) {
          const h = el as HTMLElement
          if (h.scrollLeft > 0)
            problems.push(`${describe(el)} scrolled sideways by ${h.scrollLeft}`)
          const ox = getComputedStyle(h).overflowX
          const scroller = ox === 'auto' || ox === 'scroll'
          if (!scroller && h.scrollWidth > h.clientWidth + 1) {
            problems.push(`${describe(el)} scrollWidth ${h.scrollWidth} > ${h.clientWidth}`)
          }
        }
      }
      // The toolbar's own items (the chips strip as one box) stay on screen.
      const toolbar = document.querySelector('.chat-toolbar')!
      for (const child of Array.from(toolbar.children)) {
        const r = child.getBoundingClientRect()
        if (r.width === 0) continue
        if (r.left < -0.5 || r.right > vw + 0.5) {
          problems.push(`${describe(child)} spans ${Math.round(r.left)}..${Math.round(r.right)}`)
        }
      }
      // Nothing on the session page (toolbar, banners, chat, composer) pokes
      // past either screen edge unless it sits in a sideways scroller that
      // itself fits (the chips strip, the tab strip, code blocks).
      const inFittingScroller = (el: Element) => {
        for (let a = el.parentElement; a && a !== document.body; a = a.parentElement) {
          const ox = getComputedStyle(a).overflowX
          if (ox === 'auto' || ox === 'scroll') {
            const r = a.getBoundingClientRect()
            return r.left >= -0.5 && r.right <= vw + 0.5
          }
        }
        return false
      }
      for (const el of Array.from(document.querySelectorAll('.chat-container *'))) {
        const r = el.getBoundingClientRect()
        // Skip empty boxes and screen-reader-only 1px regions.
        if (r.width <= 1 || r.height <= 1) continue
        if ((r.left < -0.5 || r.right > vw + 0.5) && !inFittingScroller(el)) {
          problems.push(`${describe(el)} spans ${Math.round(r.left)}..${Math.round(r.right)}`)
        }
      }
      return problems.slice(0, 15)
    })

  expect(await overflow()).toEqual([])

  // Search and the session menu are pinned inside the viewport...
  for (const id of ['chat-search-toggle', 'chat-toolbar-menu']) {
    const box = await page.getByTestId(id).boundingBox()
    expect(box, `${id} rendered`).toBeTruthy()
    expect(box!.x + box!.width).toBeLessThanOrEqual(380)
  }
  // ...the name ellipsizes rather than pushing...
  const name = page.locator('.chat-toolbar-name')
  expect(await name.evaluate((el) => getComputedStyle(el).textOverflow)).toBe('ellipsis')
  expect(await name.evaluate((el) => el.scrollWidth > el.clientWidth)).toBe(true)
  // ...and the chips strip scrolls sideways (with the edge fade) so the
  // last chip is reachable.
  const chips = page.getByTestId('chat-toolbar-chips')
  await expect(chips).toHaveAttribute('data-fade-end', 'true')
  await toggle.scrollIntoViewIfNeeded()
  const tbox = await toggle.boundingBox()
  expect(tbox!.x + tbox!.width).toBeLessThanOrEqual(380)
  await expect(chips).toHaveAttribute('data-fade-start', 'true')
  expect(await overflow()).toEqual([])
})

test('a question with 15 options scrolls; the last option and Submit are reachable', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const sessionId = await seedSession(request, authHeader)
  await loadAppAt(page, token, `/sessions/${sessionId}`)

  const labels = Array.from({ length: 15 }, (_, i) => `Option ${i + 1} with a longer label`)
  await plant(request, authHeader, sessionId, 'question', {
    questions: [
      {
        question: 'Which of these should the fix cover? Pick every one that applies.',
        header: 'Scope',
        multiSelect: true,
        options: labels,
        optionObjects: labels.map((label, i) => ({
          label,
          description: `What picking option ${i + 1} would do, spelled out in a full sentence.`,
        })),
      },
    ],
  })

  const modal = page.getByTestId('question-modal')
  await expect(modal).toBeVisible({ timeout: 10_000 })
  const submit = modal.getByRole('button', { name: 'Submit' })
  const question = modal.getByText('Which of these should the fix cover?')

  const inViewport = (loc: ReturnType<Page['locator']>) =>
    loc.evaluate((el) => {
      const r = el.getBoundingClientRect()
      return (
        r.top >= 0 && r.bottom <= window.innerHeight && r.left >= 0 && r.right <= window.innerWidth
      )
    })

  // The panel fits the screen; the question and the buttons are on it.
  await expect.poll(() => inViewport(modal)).toBe(true)
  expect(await inViewport(question)).toBe(true)
  expect(await inViewport(submit)).toBe(true)

  // The options list is the scroller (contained, so it never drags the page).
  const options = modal.locator('.question-options')
  const metrics = await options.evaluate((el) => ({
    overflowY: getComputedStyle(el).overflowY,
    overscroll: getComputedStyle(el).overscrollBehaviorY,
    scrollable: el.scrollHeight > el.clientHeight,
  }))
  expect(metrics).toEqual({ overflowY: 'auto', overscroll: 'contain', scrollable: true })

  // Scroll it the way a finger would (wheel/touch both scroll the list).
  const box = await options.boundingBox()
  await page.mouse.move(box!.x + box!.width / 2, box!.y + box!.height / 2)
  await page.mouse.wheel(0, 5000)
  await expect.poll(() => options.evaluate((el) => el.scrollTop)).toBeGreaterThan(0)

  const last = modal.getByRole('checkbox', { name: /Option 15 with a longer label/ })
  await expect.poll(() => inViewport(last)).toBe(true)
  await last.click()
  await expect(last).toBeChecked()

  // Still on screen after scrolling: the question and Submit.
  expect(await inViewport(question)).toBe(true)
  expect(await inViewport(submit)).toBe(true)
  await submit.click()
  await expect(modal).toHaveCount(0, { timeout: 10_000 })
  await expect(page.locator('.question-card.question-resolved')).toContainText(
    'Option 15 with a longer label',
    { timeout: 10_000 },
  )
})

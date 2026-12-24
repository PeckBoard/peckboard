import { test, expect } from '../harness'
import type { Page } from '@playwright/test'
import { existsSync } from 'node:fs'
import { componentMissing } from '../plugin-components'
import {
  FLEET_WASM,
  SERVER_BIN,
  Server,
  addFleetHost,
  expectScreen,
  freePort,
  login,
  spawnSshd,
  which,
} from './ssh-harness'

/**
 * Copying out of an SSH terminal on plain HTTP (no `navigator.clipboard`):
 * a Shift+drag native selection is copied on mouse-up through the
 * `execCommand('copy')` fallback; text tmux hands over as OSC 52 is copied
 * too, and when the browser refuses that write (no user gesture) the next
 * Ctrl+Shift+C copies it.
 */

const USER = 'term-copy-user'
const PASS = 'term-copy-password-1234'

type W = { __copied: string | null; __refuseCopy: boolean }

async function stubPlainHttpClipboard(page: Page) {
  await page.addInitScript(() => {
    const w = window as unknown as W
    w.__copied = null
    w.__refuseCopy = false
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined })
    const orig = document.execCommand.bind(document)
    document.execCommand = (command: string) => {
      if (command !== 'copy') return orig(command)
      if (w.__refuseCopy) return false
      const el = document.activeElement as HTMLTextAreaElement | null
      w.__copied = el && typeof el.value === 'string' ? el.value : null
      return true
    }
  })
}

const copied = (page: Page) => page.evaluate(() => (window as unknown as W).__copied)

test('terminal copy works without the clipboard API: native drag, OSC 52, refused OSC 52', async ({
  request,
  page,
}) => {
  test.setTimeout(120_000)
  test.skip(!existsSync(FLEET_WASM), componentMissing('ssh-fleet') ?? '')
  test.skip(!existsSync(SERVER_BIN), 'peckboard binary not built')
  test.skip(!which('tmux'), 'tmux not installed')
  const sshd = await spawnSshd()
  test.skip(!sshd, 'OpenSSH sshd/ssh-keygen not available')
  if (!sshd) return

  const server = new Server(await freePort(), USER, PASS)
  let terminalId = ''
  let token = ''
  try {
    await server.start()
    token = await login(request, server.base, USER, PASS)
    const label = await addFleetHost(request, server.base, token, sshd)

    await stubPlainHttpClipboard(page)
    await page.addInitScript((t) => localStorage.setItem('peckboard_token', t), token)
    await page.goto(`${server.base}/`)
    await page.getByTestId('rail-terminals').click()
    await page.getByTestId('terminal-new').click()
    const search = page.getByTestId('terminal-host-search')
    await expect(search).toBeVisible({ timeout: 10_000 })
    await search.fill(label.slice(0, 12))
    await search.press('Enter')
    const view = page.locator('[data-testid="terminal-view"]:visible')
    await expect(view).toBeVisible({ timeout: 10_000 })
    terminalId = (await view.getAttribute('data-terminal-id')) ?? ''
    await expect(view.getByTestId('terminal-pane')).toHaveAttribute('data-phase', 'live', {
      timeout: 20_000,
    })
    await page.locator(`[data-terminal-id="${terminalId}"] .xterm`).click()

    // ── Shift+drag: a native selection, copied on mouse-up ──────────────
    await page.keyboard.type('echo copy-$((40+2))-mark\n')
    await expectScreen(page, /^copy-42-mark/m, terminalId)
    const row = page
      .locator(`[data-terminal-id="${terminalId}"] .xterm-rows > div`)
      .filter({ hasText: /^copy-42-mark/ })
      .first()
    const box = await row.boundingBox()
    expect(box).toBeTruthy()
    if (!box) return
    const y = box.y + box.height / 2
    await page.keyboard.down('Shift')
    await page.mouse.move(box.x + 2, y)
    await page.mouse.down()
    await page.mouse.move(box.x + box.width / 2, y, { steps: 5 })
    await page.mouse.move(box.x + box.width - 2, y, { steps: 5 })
    await page.mouse.up()
    await page.keyboard.up('Shift')
    await expect.poll(() => copied(page)).toContain('copy-42-mark')

    // ── OSC 52 from the shell (tmux forwards it): copied ────────────────
    await page.keyboard.type(`printf '\\033]52;c;%s\\a' "$(printf osc-one | base64)"\n`)
    await expect.poll(() => copied(page)).toBe('osc-one')

    // ── The browser refuses the OSC 52 write: Ctrl+Shift+C copies it ────
    await page.evaluate(() => {
      ;(window as unknown as W).__refuseCopy = true
    })
    await page.keyboard.type(
      `printf '\\033]52;c;%s\\a' "$(printf osc-two | base64)"; echo sent-$((1+1))\n`,
    )
    await expectScreen(page, /^sent-2/m, terminalId)
    expect(await copied(page)).toBe('osc-one')
    await page.evaluate(() => {
      ;(window as unknown as W).__refuseCopy = false
    })
    await page.keyboard.press('Control+Shift+C')
    await expect.poll(() => copied(page)).toBe('osc-two')
  } finally {
    if (terminalId && token && server.child) {
      await request
        .delete(`${server.base}/api/terminals/${terminalId}`, {
          headers: { Authorization: `Bearer ${token}` },
        })
        .catch(() => {})
      await new Promise((r) => setTimeout(r, 1000))
    }
    await server.stop()
    sshd.child.kill()
  }
})

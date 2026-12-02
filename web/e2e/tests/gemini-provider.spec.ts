import { test, expect, type Page } from '../harness'
import { spawn, type ChildProcess } from 'node:child_process'
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { fileURLToPath } from 'node:url'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { SERVER_BIN, freePort, login } from './ssh-harness'

const ADMIN = 'gemini-admin'
const FIRST_PASS = 'gemini-first-password-1234'
const PASSWORD = 'gemini-second-password-5678'

// Real setup routes and provider runtime; only the vendor executables are fake.
// No Google account, network installer, or user's HOME is used.
let root: string
let home: string
let base: string
let child: ChildProcess
let stateFile: string
const fixture = fileURLToPath(new URL('../fixtures/gemini-cli.cjs', import.meta.url))

test.describe.configure({ mode: 'serial' })

test.beforeAll(async () => {
  root = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-gemini-'))
  home = path.join(root, 'home')
  const bin = path.join(root, 'bin')
  const data = path.join(root, 'data')
  for (const dir of [home, bin, data]) mkdirSync(dir)
  // The sandboxed installer can write HOME; shard TMPDIR may be outside /tmp.
  stateFile = path.join(home, 'state.json')
  writeFileSync(stateFile, JSON.stringify({ version: '99.9.9', installFails: true }))
  const fakeCli = path.join(root, 'gemini.cjs')
  writeFileSync(fakeCli, `#!${process.execPath}\n${readFileSync(fixture, 'utf8')}`)
  chmodSync(fakeCli, 0o755)
  const npm = path.join(bin, 'npm')
  writeFileSync(
    npm,
    `#!${process.execPath}
const fs = require('node:fs')
const path = require('node:path')
if (!process.argv.some((arg) => arg.startsWith('@google/gemini-cli'))) process.exit(2)
fs.writeFileSync(path.join(process.env.HOME, 'install-argv.json'), JSON.stringify(process.argv.slice(2)))
if (JSON.parse(fs.readFileSync(process.env.PECKBOARD_TEST_GEMINI_STATE, 'utf8')).installFails) {
  console.error('Gemini download failed. Try again.')
  process.exit(1)
}
console.log('Installing Gemini CLI')
setTimeout(() => {
  const dest = path.join(process.env.HOME, '.local', 'bin')
  fs.mkdirSync(dest, { recursive: true })
  fs.copyFileSync(${JSON.stringify(fakeCli)}, path.join(dest, 'gemini'))
  fs.chmodSync(path.join(dest, 'gemini'), 0o755)
  fs.writeFileSync(process.env.PECKBOARD_TEST_GEMINI_STATE, JSON.stringify({ version: '99.9.9' }))
  console.log('Gemini CLI installed')
}, 1800)
`,
  )
  chmodSync(npm, 0o755)
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    HOME: home,
    PATH: `${bin}:/usr/bin:/bin`,
    PECKBOARD_DATA_DIR: data,
    PECKBOARD_BOOTSTRAP_USERNAME: ADMIN,
    PECKBOARD_BOOTSTRAP_PASSWORD: FIRST_PASS,
    PECKBOARD_NO_RESUME: '1',
    PECKBOARD_TTS_DOWNLOAD: '0',
    PECKBOARD_TEST_GEMINI_STATE: stateFile,
  }
  delete env.PECKBOARD_PREINSTALL_PLUGINS
  delete env.GEMINI_API_KEY
  delete env.GOOGLE_API_KEY
  delete env.GOOGLE_APPLICATION_CREDENTIALS
  delete env.GEMINI_CLI_HOME
  const port = await freePort()
  base = `http://127.0.0.1:${port}`
  child = spawn(
    SERVER_BIN,
    ['--port', String(port), '--https-port', String(await freePort()), '--host', '127.0.0.1'],
    { env, stdio: 'ignore' },
  )
  await expect
    .poll(
      () =>
        fetch(`${base}/api/health`).then(
          (r) => r.ok,
          () => false,
        ),
      { timeout: 30_000 },
    )
    .toBe(true)
})

test.afterAll(async () => {
  if (child && child.exitCode === null) {
    const exited = new Promise((resolve) => child.once('exit', resolve))
    child.kill('SIGTERM')
    await Promise.race([exited, new Promise((resolve) => setTimeout(resolve, 10_000))])
    if (child.exitCode === null) child.kill('SIGKILL')
  }
  if (root) rmSync(root, { recursive: true, force: true })
})

async function checkLayouts(page: Page, surface: string, testId = 'provider-setup-gemini') {
  for (const width of [1280, 380]) {
    await page.setViewportSize({ width, height: 900 })
    for (const theme of ['light', 'dark']) {
      await page.evaluate((value) => {
        localStorage.setItem('peckboard_theme', value)
        document.documentElement.setAttribute('data-theme', value)
      }, theme)
      const row = page.getByTestId(testId)
      await row.scrollIntoViewIfNeeded()
      await expect(row).toBeVisible()
      if (
        testId === 'gemini-signin-modal' ||
        (width === 380 &&
          theme === 'dark' &&
          ['wizard ready', 'settings outdated'].includes(surface))
      ) {
        await page.screenshot({ path: test.info().outputPath(`${surface}-${width}-${theme}.png`) })
      }
      const bounds = await row.boundingBox()
      expect(bounds, `${surface} ${width}px ${theme}`).not.toBeNull()
      expect(bounds!.x).toBeGreaterThanOrEqual(0)
      expect(bounds!.x + bounds!.width).toBeLessThanOrEqual(width)
      expect(
        await row.evaluate((element) => element.scrollWidth <= element.clientWidth + 1),
        `${surface} Gemini row must fit at ${width}px in ${theme}`,
      ).toBe(true)
    }
  }
  await page.setViewportSize({ width: 1280, height: 900 })
}

test('Gemini installs, signs in, supplies model choices, and runs a resumable chat', async ({
  page,
  request,
}) => {
  test.setTimeout(180_000)
  const token = await login(request, base, ADMIN, FIRST_PASS)
  await page.addInitScript((value) => {
    if (!localStorage.getItem('peckboard_token')) localStorage.setItem('peckboard_token', value)
  }, token)
  await page.goto(base)
  await expect(page.getByTestId('setup-wizard')).toBeVisible()
  await page.getByTestId('setup-pw-current').fill(FIRST_PASS)
  await page.getByTestId('setup-pw-new').fill(PASSWORD)
  await page.getByTestId('setup-pw-confirm').fill(PASSWORD)
  await page.getByTestId('setup-next').click()
  const status = page.getByTestId('provider-setup-status-gemini')
  await expect(status).toHaveText('Not installed')
  await expect(page.getByTestId('provider-setup-plan-gemini')).toHaveText('Uses a Google account')
  await checkLayouts(page, 'wizard')
  await page.getByTestId('provider-setup-install-gemini').click()
  await expect(page.getByTestId('provider-setup-error-gemini')).toBeVisible({ timeout: 30_000 })
  await expect(page.getByTestId('provider-setup-install-gemini')).toHaveText('Retry install')
  writeFileSync(stateFile, JSON.stringify({ version: '99.9.9', installFails: false }))
  await page.getByTestId('provider-setup-install-gemini').click()
  await expect(status).toHaveText('Installing…')
  await expect(page.getByTestId('provider-setup-signin-gemini')).toBeVisible({ timeout: 30_000 })
  await expect(status).toContainText('99.9.9')

  const auth = { Authorization: `Bearer ${await login(request, base, ADMIN, PASSWORD)}` }
  await expect
    .poll(
      async () => {
        const installed = await request.get(`${base}/api/provider-setup/gemini`, { headers: auth })
        return installed.json()
      },
      { timeout: 30_000 },
    )
    .toMatchObject({ active: true, install_job: { succeeded: true } })

  await page.getByTestId('provider-setup-signin-gemini').click()
  await page.getByTestId('gemini-signin-start').click()
  await expect(page.getByTestId('gemini-signin-url')).toHaveAttribute(
    'href',
    'https://accounts.google.com/o/oauth2/v2/auth?client_id=gemini-e2e&state=fake',
  )
  await expect(page.getByTestId('gemini-signin-submit')).toBeDisabled()
  await checkLayouts(page, 'sign-in dialog', 'gemini-signin-modal')
  await page.getByTestId('gemini-signin-code').fill('gemini-test-code')
  const accepted = page.waitForResponse(
    (response) =>
      response.url() === `${base}/api/provider-setup/gemini/login/complete` &&
      response.request().method() === 'POST',
  )
  await page.getByTestId('gemini-signin-submit').click()
  expect((await accepted).status()).toBe(204)
  await expect(page.getByTestId('gemini-signin-done')).toBeVisible({ timeout: 30_000 })
  await page.getByTestId('gemini-signin-close').click()
  await expect(status).toContainText('✓ Ready')
  await expect(page.getByTestId('setup-no-provider-hint')).toHaveCount(0)
  await expect(page.getByTestId('setup-default-ai-name')).not.toHaveText('none yet')
  await page.getByTestId('setup-default-ai-change').click()
  await page.getByTestId('setup-default-model').click()
  await page.getByTestId('setup-default-model-option-gemini:flash').click()
  await expect(page.getByTestId('setup-default-ai-name')).toContainText('Flash')
  await checkLayouts(page, 'wizard ready')
  const models = await request.get(`${base}/api/models`, { headers: auth })
  expect(models.ok(), await models.text()).toBe(true)
  expect((await models.json()).models).toEqual(
    expect.arrayContaining([expect.objectContaining({ id: 'gemini:gemini-e2e-live' })]),
  )

  await page.getByTestId('setup-next').click()
  await page.getByTestId('setup-folder-use-default').click()
  await expect(page.getByTestId('setup-folder-done')).toBeVisible()
  await page.getByTestId('setup-next').click()
  await page.getByTestId('setup-finish').click()
  await expect(page.getByTestId('setup-wizard')).toBeHidden()
  await page.goto(`${base}/settings`)
  await page.getByTestId('settings-nav-providers').click()
  await expect(status).toContainText('✓ Ready')
  await expect(page.getByTestId('provider-toggle-gemini')).not.toBeChecked()
  await checkLayouts(page, 'settings')

  const folders = await request.get(`${base}/api/folders`, { headers: auth })
  const folder = ((await folders.json()) as { id: string }[])[0]
  const created = await request.post(`${base}/api/sessions`, {
    headers: auth,
    data: { name: 'Gemini browser test', folder_id: folder.id, model: 'gemini:flash' },
  })
  expect(created.ok(), await created.text()).toBe(true)
  const session = (await created.json()) as { id: string }
  await page.goto(`${base}/sessions/${session.id}`)
  await page.locator('.input-textarea').fill('Hello Gemini')
  await page.getByRole('button', { name: 'Send message', exact: true }).click()
  await expect(page.getByText('Hello from fake Gemini CLI.', { exact: true })).toBeVisible({
    timeout: 30_000,
  })
  await page.getByRole('button', { name: 'Send message', exact: true }).waitFor()
  await page.locator('.input-textarea').fill('Continue our conversation')
  await page.getByRole('button', { name: 'Send message', exact: true }).click()
  await expect(page.getByText('Gemini remembers this session.', { exact: true })).toBeVisible({
    timeout: 30_000,
  })
})

test('Gemini explains CLI and sign-in failures, then recovers through real setup routes', async ({
  page,
  request,
}) => {
  test.setTimeout(120_000)
  const token = await login(request, base, ADMIN, PASSWORD)
  writeFileSync(stateFile, JSON.stringify({ unavailable: true }))
  await page.addInitScript((value) => localStorage.setItem('peckboard_token', value), token)
  await page.goto(`${base}/settings`)
  await page.getByTestId('settings-nav-providers').click()
  const label = page.getByTestId('provider-setup-status-gemini')
  await expect(label).toContainText('Unavailable')
  await expect(page.getByTestId('provider-setup-reason-gemini')).toContainText(
    'did not answer `--version`',
  )
  await expect(page.getByTestId('provider-setup-signin-gemini')).toHaveCount(0)
  await expect(page.getByTestId('provider-setup-enable-gemini')).toHaveCount(0)
  await checkLayouts(page, 'settings unavailable')

  writeFileSync(stateFile, JSON.stringify({ outdated: true }))
  await page.getByTestId('provider-setup-recheck-gemini').click()
  await expect(label).toContainText('Update required')
  await expect(page.getByTestId('provider-setup-install-gemini')).toHaveText('Update CLI')
  await expect(page.getByTestId('provider-setup-enable-gemini')).toHaveCount(0)
  await checkLayouts(page, 'settings outdated')

  await page.getByTestId('provider-setup-install-gemini').click()
  await expect(label).toHaveText('Installing…')
  await expect(label).toContainText('✓ Ready', { timeout: 30_000 })

  rmSync(path.join(home, '.gemini', 'oauth_creds.json'))
  await page.reload()
  await page.getByTestId('settings-nav-providers').click()
  await page.getByTestId('provider-setup-signin-gemini').click()
  await page.getByTestId('gemini-signin-start').click()
  await page.getByTestId('gemini-signin-code').fill('x'.repeat(17_000))
  await page.getByTestId('gemini-signin-submit').click()
  await expect(page.getByTestId('gemini-signin-error')).toHaveText(
    'Authorization code is not valid.',
  )
  await page.getByTestId('gemini-signin-restart').click()
  await expect(page.getByTestId('gemini-signin-code')).toHaveValue('')
  await expect(page.getByTestId('gemini-signin-error')).toHaveCount(0)

  // Vendor rejection must reach both completion HTTP response and polled status.
  const rejectedCode = 'rejected-google-code-private'
  await page.getByTestId('gemini-signin-code').fill(rejectedCode)
  const completion = page.waitForResponse(
    (response) =>
      response.url() === `${base}/api/provider-setup/gemini/login/complete` &&
      response.request().method() === 'POST',
  )
  await page.getByTestId('gemini-signin-submit').click()
  const response = await completion
  expect(response.status()).toBe(400)
  const rejectedError = 'Gemini CLI rejected the authorization code. Start again.'
  expect(await response.json()).toEqual({ error: rejectedError })
  const error = page.getByTestId('gemini-signin-error')
  await expect(error).toHaveText(rejectedError)
  await expect(page.getByTestId('gemini-signin-waiting')).toHaveCount(0)
  await expect(page.getByTestId('gemini-signin-done')).toHaveCount(0)
  expect(await error.textContent()).not.toContain(rejectedCode)
  expect(await error.textContent()).not.toContain('invalid_grant')
  const headers = { Authorization: `Bearer ${token}` }
  const rejectedStatus = await request.get(`${base}/api/provider-setup/gemini`, { headers })
  expect(await rejectedStatus.json()).toMatchObject({
    signed_in: false,
    login_error: rejectedError,
  })
  await checkLayouts(page, 'rejected code', 'gemini-signin-modal')

  // A process that exits without a code must surface a terminal polling error.
  writeFileSync(stateFile, JSON.stringify({ loginExits: true }))
  await page.getByTestId('gemini-signin-restart').click()
  await expect(page.getByTestId('gemini-signin-code')).toHaveValue('')
  await expect(error).toHaveText(
    'Gemini CLI closed before sign-in could be verified. Start again.',
    { timeout: 15_000 },
  )
  await expect(page.getByTestId('gemini-signin-waiting')).toHaveCount(0)
  await expect(page.getByTestId('gemini-signin-done')).toHaveCount(0)
  await checkLayouts(page, 'exited login', 'gemini-signin-modal')
  writeFileSync(stateFile, JSON.stringify({ version: '99.9.9' }))
  await page.getByTestId('gemini-signin-restart').click()
  await expect(page.getByTestId('gemini-signin-code')).toHaveValue('')
  await expect(error).toHaveCount(0)
  await page.getByTestId('gemini-signin-code').fill('gemini-test-code')
  await page.getByTestId('gemini-signin-submit').click()
  await expect(page.getByTestId('gemini-signin-done')).toBeVisible({ timeout: 30_000 })
  await page.getByTestId('gemini-signin-close').click()
  await expect(label).toContainText('✓ Ready')
  const ready = await request.get(`${base}/api/provider-setup/gemini`, { headers })
  const readyStatus = await ready.json()
  expect(readyStatus.signed_in).toBe(true)
  expect(readyStatus.login_error).toBeUndefined()
  const folders = await request.get(`${base}/api/folders`, { headers })
  const folder = ((await folders.json()) as { id: string }[])[0]
  const created = await request.post(`${base}/api/sessions`, {
    headers,
    data: { name: 'Gemini after sign-in recovery', folder_id: folder.id, model: 'gemini:flash' },
  })
  expect(created.ok(), await created.text()).toBe(true)
  const session = (await created.json()) as { id: string }
  await page.goto(`${base}/sessions/${session.id}`)
  await page.locator('.input-textarea').fill('Hello after signing in again')
  await page.getByRole('button', { name: 'Send message', exact: true }).click()
  await expect(page.getByText('Hello from fake Gemini CLI.', { exact: true })).toBeVisible({
    timeout: 30_000,
  })
})

test('Gemini reports invalid workspace settings and recovers after repair', async ({
  page,
  request,
}) => {
  const token = await login(request, base, ADMIN, PASSWORD)
  const headers = { Authorization: `Bearer ${token}` }
  const folders = await request.get(`${base}/api/folders`, { headers })
  const folder = ((await folders.json()) as { id: string; path: string }[])[0]
  expect(folder.path.startsWith(root + path.sep)).toBe(true)
  const settingsPath = path.join(folder.path, '.gemini', 'settings.json')
  const original = readFileSync(settingsPath, 'utf8')
  writeFileSync(settingsPath, '{invalid')
  try {
    const created = await request.post(`${base}/api/sessions`, {
      headers,
      data: { name: 'Gemini settings recovery', folder_id: folder.id, model: 'gemini:flash' },
    })
    expect(created.ok(), await created.text()).toBe(true)
    const session = (await created.json()) as { id: string }
    await page.addInitScript((value) => localStorage.setItem('peckboard_token', value), token)
    await page.goto(`${base}/sessions/${session.id}`)
    await page.locator('.input-textarea').fill('Hello Gemini')
    await page.getByRole('button', { name: 'Send message', exact: true }).click()
    await expect(page.getByText(/\.gemini\/settings\.json is invalid JSON/)).toBeVisible()
    expect(readFileSync(settingsPath, 'utf8')).toBe('{invalid')
    await expect(page.getByText('Hello from fake Gemini CLI.', { exact: true })).toHaveCount(0)

    writeFileSync(settingsPath, original)
    await page.getByRole('button', { name: 'Send message', exact: true }).waitFor()
    await page.locator('.input-textarea').fill('Try again after fixing settings')
    await page.getByRole('button', { name: 'Send message', exact: true }).click()
    await expect(page.getByText('Hello from fake Gemini CLI.', { exact: true })).toBeVisible({
      timeout: 30_000,
    })
  } finally {
    writeFileSync(settingsPath, original)
  }
})

test('Gemini setup enforces admin access and ignores browser-supplied install commands', async ({
  request,
}) => {
  const token = await login(request, base, ADMIN, PASSWORD)
  const headers = { Authorization: `Bearer ${token}` }
  const password = 'gemini-member-password-1234'
  const created = await request.post(`${base}/api/users`, {
    headers,
    data: { username: 'gemini-member', password, role: 'user' },
  })
  expect(created.ok(), await created.text()).toBe(true)
  const user = {
    Authorization: `Bearer ${await login(request, base, 'gemini-member', password)}`,
  }
  const routes = [
    ['GET', '/api/provider-setup/gemini'],
    ['POST', '/api/provider-setup/gemini/install'],
    ['POST', '/api/provider-setup/gemini/login/start'],
    ['POST', '/api/provider-setup/gemini/login/complete'],
  ]
  for (const [method, route] of routes) {
    const unauthenticated = await request.fetch(`${base}${route}`, { method })
    expect(unauthenticated.status(), route).toBe(401)
    const forbidden = await request.fetch(`${base}${route}`, {
      method,
      headers: user,
      data: method === 'POST' ? { code: 'must-not-reach-cli' } : undefined,
    })
    expect(forbidden.status(), route).toBe(403)
  }

  const marker = path.join(root, 'browser-command-executed')
  const installed = await request.post(`${base}/api/provider-setup/gemini/install`, {
    headers,
    data: {
      command: process.execPath,
      args: ['-e', `require('node:fs').writeFileSync(${JSON.stringify(marker)}, 'unsafe')`],
    },
  })
  expect(installed.status(), await installed.text()).toBe(202)
  await expect
    .poll(
      async () => {
        const status = await request.get(`${base}/api/provider-setup/gemini`, { headers })
        return (await status.json()).install_job?.succeeded
      },
      { timeout: 30_000 },
    )
    .toBe(true)
  expect(existsSync(marker)).toBe(false)
  expect(JSON.parse(readFileSync(path.join(home, 'install-argv.json'), 'utf8'))).toEqual([
    'install',
    '-g',
    '--prefix',
    path.join(home, '.local'),
    '@google/gemini-cli',
  ])
  const status = await request.get(`${base}/api/provider-setup/gemini`, { headers })
  expect(await status.json()).toMatchObject({
    installed: true,
    active: true,
    signed_in: true,
    cli_status: 'ready',
  })
  const catalog = await request.get(`${base}/api/plugins`, { headers })
  expect((await catalog.json()).plugins).toEqual(
    expect.arrayContaining([expect.objectContaining({ id: 'gemini', built_in: true })]),
  )
})

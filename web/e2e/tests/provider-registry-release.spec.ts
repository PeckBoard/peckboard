import { expect, test } from '../harness'

const repository = 'https://registry.example.test/providers.json'

const provider = {
  kind: 'provider',
  id: 'mock',
  name: 'Mock',
  description: 'Mock agent provider.',
  author: 'PeckBoard',
  repository,
  repository_label: 'Official providers',
  hooks: [],
  version: '1.2.0',
  installed: true,
  compatible: true,
}

const isModelsRequest = (req: { url(): string; method(): string }) =>
  req.method() === 'GET' && new URL(req.url()).pathname === '/api/models'

test.beforeEach(async ({ page, request }) => {
  const login = await request.post('/api/auth/login', {
    data: { username: 'e2e-user', password: 'e2e-password-1234' },
  })
  expect(login.ok()).toBe(true)
  await page.addInitScript(
    (token) => localStorage.setItem('peckboard_token', token),
    (await login.json()).token,
  )
})

for (const previous of ['bundled', '1.1.0']) {
  test(`upgrade a provider and roll back to ${previous}`, async ({ page }, testInfo) => {
    const bundled = previous === 'bundled'
    const originalVersion = bundled ? '0.1.189' : previous
    const availableVersion = bundled ? '0.1.0' : provider.version
    const originalLabel = bundled
      ? `bundled with Peckboard v${originalVersion}`
      : `installed v${originalVersion}`
    const installLabel = bundled
      ? `Install v${availableVersion}`
      : `Upgrade to v${availableVersion}`
    let installed = originalVersion
    let rollbackAttempts = 0
    let releaseRefresh!: () => void
    const refreshGate = new Promise<void>((resolve) => {
      releaseRefresh = resolve
    })
    await page.route('**/api/plugins/registry', async (route) => {
      if (installed === availableVersion) await refreshGate
      await route.fulfill({
        json: {
          repositories: [],
          plugins: [
            {
              ...provider,
              version: availableVersion,
              installed_bundled: bundled && installed === originalVersion,
              installed_version: installed,
              previous_version: installed === availableVersion ? previous : null,
              upgrade_available: installed !== availableVersion,
            },
          ],
        },
      })
    })
    await page.route('**/api/plugins/registry/install', async (route) => {
      expect(route.request().method()).toBe('POST')
      expect(route.request().postDataJSON()).toEqual({ id: 'mock', repository })
      installed = availableVersion
      await route.fulfill({ json: {} })
    })
    await page.route('**/api/plugins/mock/rollback', async (route) => {
      expect(route.request().method()).toBe('POST')
      expect(route.request().postData()).toBeNull()
      rollbackAttempts++
      if (rollbackAttempts === 1) {
        await route.fulfill({ status: 409, json: { error: 'Provider is busy' } })
        return
      }
      installed = originalVersion
      await route.fulfill({ status: 204 })
    })

    await page.goto('/plugins')
    await page.getByTestId('browse-plugins').click()
    const row = page.getByTestId('registry-plugin-mock')
    await expect(row.getByText('Provider', { exact: true })).toBeVisible()
    await expect(row.getByRole('button', { name: installLabel, exact: true })).toBeEnabled()
    await expect(row.getByTestId('registry-update-badge-mock')).toHaveText(
      bundled ? 'Provider package available' : 'Update available',
    )
    await page.getByTestId('registry-open-mock').click()
    const detail = page.getByTestId('registry-detail-modal')
    await expect(detail).toContainText(originalLabel)
    await expect(detail.getByRole('button', { name: /Roll back/ })).toHaveCount(0)
    const upgrade = detail.getByRole('button', { name: installLabel })
    const refresh = page.waitForRequest((req) => req.url().endsWith('/api/plugins/registry'))
    // A provider install changes the model catalog, so the pickers reload it
    // without a page reload.
    const modelsAfterInstall = page.waitForRequest(isModelsRequest)
    await upgrade.click()
    await refresh
    await modelsAfterInstall
    try {
      await expect(detail.getByTestId('registry-modal-install-mock')).toBeDisabled()
    } finally {
      releaseRefresh()
    }

    const label =
      previous === 'bundled' ? 'Roll back to bundled version' : `Roll back to v${previous}`
    const rollback = detail.getByRole('button', { name: label })
    await expect(rollback).toBeEnabled()
    await page.screenshot({ path: testInfo.outputPath('provider-upgraded.png') })
    await rollback.click()
    await page.getByTestId('confirm-dialog-cancel').click()
    expect(rollbackAttempts).toBe(0)

    await rollback.click()
    const confirm = page.getByTestId('confirm-dialog-confirm')
    await confirm.click()
    await expect(page.getByRole('alert')).toHaveText('Provider is busy')
    // A successful rollback reloads the model catalog too.
    const modelsAfterRollback = page.waitForRequest(isModelsRequest)
    await confirm.click()
    await modelsAfterRollback
    await expect(upgrade).toBeEnabled()
    await expect(detail).toContainText(originalLabel)
    await expect(rollback).toHaveCount(0)
    await page.screenshot({ path: testInfo.outputPath('provider-rolled-back.png') })
  })
}

test('a non-admin can inspect a provider but cannot change its version', async ({ page }) => {
  await page.route('**/api/auth/me', (route) =>
    route.fulfill({
      json: { id: 'member', username: 'member', role: 'user' },
    }),
  )
  await page.route('**/api/plugins/registry', (route) =>
    route.fulfill({
      json: {
        plugins: [
          {
            ...provider,
            installed_version: '1.1.0',
            previous_version: 'bundled',
            upgrade_available: true,
          },
        ],
      },
    }),
  )
  await page.goto('/plugins')
  await page.getByTestId('browse-plugins').click()
  await page.getByTestId('registry-open-mock').click()
  const detail = page.getByTestId('registry-detail-modal')
  await expect(detail.getByRole('button', { name: 'Upgrade to v1.2.0' })).toBeDisabled()
  await expect(detail.getByRole('button', { name: 'Roll back to bundled version' })).toBeDisabled()
})

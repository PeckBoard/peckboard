import { test, expect, type APIRequestContext } from '../harness'

/**
 * The host's postMessage bridge answers only the frame's OWN plugin page
 * (`web/src/utils/pluginFrameGuard.ts`): a message must come from the
 * iframe's `contentWindow`, carry the opaque `'null'` origin of the
 * sandboxed page, and the frame must not have navigated away since the
 * plugin page loaded. A navigated frame keeps the same `contentWindow`, so
 * the source check alone would let whatever page it now shows use the
 * `plugin-ui-fetch` bridge with the user's authority.
 *
 * The catalog and the plugin pages are mocked (same approach as
 * plugin-page-handoff.spec.ts); what's under test is the host plumbing.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

const PAGE_PATH = '/plugin-api/v1/guard'
const ELSEWHERE_PATH = '/plugin-api/v1/elsewhere'
const DATA_PATH = '/api/plugin-ui/guard/data'

async function authenticate(request: APIRequestContext): Promise<string> {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return token
}

/** A page with a button that asks the bridge for data and shows the reply. */
function bridgePage(extra = ''): string {
  return `<!doctype html><html><body>
    <button data-testid="fetch" onclick="window.parent.postMessage(
      { type: 'plugin-ui-fetch', requestId: 1, path: '${DATA_PATH}' }, '*')">fetch</button>
    ${extra}
    <p data-testid="result"></p>
    <script>
      addEventListener('message', (e) => {
        if (e.data && e.data.type === 'plugin-ui-fetch-result') {
          document.querySelector('[data-testid=result]').textContent =
            e.data.status + ':' + e.data.requestId
        }
      })
    </script>
  </body></html>`
}

test('the plugin bridge ignores foreign origins and a frame that navigated away', async ({
  request,
  page,
}) => {
  const token = await authenticate(request)

  await page.route('**/api/plugins', async (route) => {
    await route.fulfill({
      contentType: 'application/json',
      body: JSON.stringify({
        plugins: [],
        wasm_plugins: [],
        ui_panels: [],
        sidebar_items: [{ plugin: 'guard', id: 'guard', label: 'Guard', path: PAGE_PATH }],
      }),
    })
  })
  await page.route(`**${PAGE_PATH}*`, async (route) => {
    await route.fulfill({
      contentType: 'text/html',
      body: bridgePage(
        `<button data-testid="leave" onclick="location.href = '${ELSEWHERE_PATH}'">leave</button>`,
      ),
    })
  })
  await page.route(`**${ELSEWHERE_PATH}*`, async (route) => {
    await route.fulfill({ contentType: 'text/html', body: bridgePage('<h1>elsewhere</h1>') })
  })
  let dataRequests = 0
  await page.route(`**${DATA_PATH}*`, async (route) => {
    dataRequests++
    await route.fulfill({ contentType: 'application/json', body: '{"ok":true}' })
  })

  await page.addInitScript((injectedToken) => {
    localStorage.setItem('peckboard_token', injectedToken)
  }, token)
  await page.goto('/plugin-page/guard/guard')

  const frame = page.frameLocator('[data-testid="plugin-fullpage-frame"][data-plugin="guard"]')
  await expect(frame.getByTestId('fetch')).toBeVisible({ timeout: 10_000 })

  // The plugin's own page is answered.
  await frame.getByTestId('fetch').click()
  await expect(frame.getByTestId('result')).toHaveText('200:1')
  expect(dataRequests).toBe(1)

  // Messages carrying the frame's window as source: one with a real origin
  // (not a sandboxed plugin page) is dropped, the opaque-origin one is
  // answered. They are handled in order, so once the second one's reply is
  // in, the first one would have reached the data route already.
  const sendFromFrame = (origin: string, requestId: number) =>
    page.evaluate(
      ({ origin, requestId, path }) => {
        const iframe = document.querySelector<HTMLIFrameElement>(
          '[data-testid="plugin-fullpage-frame"]',
        )
        window.dispatchEvent(
          new MessageEvent('message', {
            data: { type: 'plugin-ui-fetch', requestId, path },
            origin,
            source: iframe?.contentWindow ?? null,
          }),
        )
      },
      { origin, requestId, path: DATA_PATH },
    )
  await sendFromFrame('https://evil.example', 2)
  await sendFromFrame('null', 3)
  await expect(frame.getByTestId('result')).toHaveText('200:3')
  expect(dataRequests).toBe(2)

  // The page navigates the frame away. The new document lives in the same
  // `contentWindow`, but the bridge no longer answers it: neither its own
  // message nor one with the opaque origin.
  await frame.getByTestId('leave').click()
  await expect(frame.getByRole('heading', { name: 'elsewhere' })).toBeVisible()
  const elsewhere = page.frames().find((f) => f.url().includes(ELSEWHERE_PATH))
  expect(elsewhere, 'navigated frame').toBeTruthy()
  await elsewhere!.waitForLoadState('load')
  await frame.getByTestId('fetch').click()
  await sendFromFrame('null', 4)
  // Nothing to wait for when a message is ignored: give a reply time to
  // arrive, then check none did.
  await page.waitForTimeout(500)
  await expect(frame.getByTestId('result')).toHaveText('')
  expect(dataRequests).toBe(2)
})

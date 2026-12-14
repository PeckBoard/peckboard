import { test, expect, type APIRequestContext } from '../harness'
import { componentMissing } from '../plugin-components'

/**
 * Skip the current test, with the build command, when component `id` was
 * never built; otherwise insist that the staged copy loaded and was granted
 * (global-setup grants it) — a built component that is not running is a
 * failure, not a skip.
 */
export async function requireComponent(
  request: APIRequestContext,
  auth: Record<string, string>,
  id: string,
): Promise<void> {
  const missing = componentMissing(id)
  test.skip(missing !== null, missing ?? '')
  const res = await request.get('/api/plugins', { headers: auth })
  expect(res.ok(), `GET /api/plugins failed: ${await res.text()}`).toBeTruthy()
  const catalog = (await res.json()) as {
    wasm_plugins?: Array<{ name: string; status: string; error?: string | null }>
  }
  const entry = (catalog.wasm_plugins ?? []).find((p) => p.name === id)
  expect(
    entry?.status,
    `${id} component is built but not running: ${JSON.stringify(entry ?? null)}`,
  ).toBe('approved')
}

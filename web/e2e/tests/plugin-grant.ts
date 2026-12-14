import type { APIRequestContext, APIResponse } from '@playwright/test'

/**
 * `POST /api/plugins/{id}/grants` for the component installed right now.
 * The server binds a decision to the component the operator reviewed: the
 * body must carry its `sha256` (and `version`), read here from
 * `GET /api/plugins`; another component is refused with 409.
 *
 * `base` is the server origin, or `''` for the config's `baseURL`. `body`
 * defaults to `{ decision: 'grant' }` (everything the manifest requests).
 */
export async function postGrant(
  request: APIRequestContext,
  base: string,
  plugin: string,
  headers: Record<string, string>,
  body: Record<string, unknown> = { decision: 'grant' },
): Promise<APIResponse> {
  const list = await request.get(`${base}/api/plugins`, { headers })
  const data = (await list.json().catch(() => ({}))) as {
    wasm_plugins?: { name: string; sha256?: string; version?: string }[]
  }
  const installed = (data.wasm_plugins ?? []).find((p) => p.name === plugin)
  return request.post(`${base}/api/plugins/${plugin}/grants`, {
    headers,
    data: { ...body, sha256: installed?.sha256 ?? '', version: installed?.version },
  })
}

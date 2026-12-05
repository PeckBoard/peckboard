import { test, expect, type APIRequestContext } from '../harness'
import { mkdtempSync, readFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/**
 * Mid-turn delivery for per-turn providers (Codex, Antigravity, Mock …).
 *
 * Such a provider can't take input once a turn starts, so a message sent
 * while it works used to wait for the whole turn — minutes when the agent
 * keeps polling its subagents. Its Peckboard tool calls are the one channel
 * that reaches it mid-turn: the next tool result carries the queued
 * message, the chip clears, and the turn end delivers nothing twice.
 *
 * Driven on `mock:block` (parks mid-tool until interrupted); the tool call
 * is made with the session's own MCP token, exactly as its CLI would.
 */

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

async function authenticate(request: APIRequestContext) {
  const res = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(res.ok(), `login failed: ${await res.text()}`).toBeTruthy()
  const { token } = (await res.json()) as { token: string }
  return { token, authHeader: { Authorization: `Bearer ${token}` } }
}

async function seedSession(request: APIRequestContext, authHeader: Record<string, string>) {
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-midturn-'))
  const folderRes = await request.post('/api/folders', {
    headers: authHeader,
    data: { name: `midturn-${path.basename(folderPath)}`, path: folderPath },
  })
  expect(folderRes.ok(), `create folder failed: ${await folderRes.text()}`).toBeTruthy()
  const folder = (await folderRes.json()) as { id: string }
  const sessionRes = await request.post('/api/sessions', {
    headers: authHeader,
    data: { name: 'midturn delivery', folder_id: folder.id },
  })
  expect(sessionRes.ok(), `create session failed: ${await sessionRes.text()}`).toBeTruthy()
  return ((await sessionRes.json()) as { id: string }).id
}

async function send(
  request: APIRequestContext,
  authHeader: Record<string, string>,
  sessionId: string,
  text: string,
  model: string,
) {
  const res = await request.post(`/api/sessions/${sessionId}/message`, {
    headers: authHeader,
    data: { text, model },
  })
  expect(res.ok(), `send failed: ${await res.text()}`).toBeTruthy()
  return ((await res.json()) as { status: string }).status
}

async function queuedTexts(
  request: APIRequestContext,
  authHeader: Record<string, string>,
  sessionId: string,
) {
  const res = await request.get(`/api/sessions/${sessionId}/queue`, { headers: authHeader })
  expect(res.ok()).toBeTruthy()
  return ((await res.json()) as { messages: { text: string }[] }).messages.map((m) => m.text)
}

async function events(
  request: APIRequestContext,
  authHeader: Record<string, string>,
  sessionId: string,
) {
  const res = await request.get(`/api/sessions/${sessionId}/events`, { headers: authHeader })
  expect(res.ok()).toBeTruthy()
  return (await res.json()) as { kind: string; data: { text?: string } }[]
}

/** The session's MCP token, from the config its agent was spawned with. */
async function mcpTokenOf(sessionId: string): Promise<string> {
  const cfgPath = path.join(process.env.PECKBOARD_E2E_DATA_DIR!, 'worker-mcp', `${sessionId}.json`)
  let raw = ''
  await expect
    .poll(() => {
      try {
        raw = readFileSync(cfgPath, 'utf8')
        return true
      } catch {
        return false
      }
    })
    .toBe(true)
  const cfg = JSON.parse(raw) as {
    mcpServers: { peckboard: { headers: { Authorization: string } } }
  }
  return cfg.mcpServers.peckboard.headers.Authorization.replace(/^Bearer /, '')
}

/** Every text block of one tool result, as the session's CLI would see it. */
async function toolResultTexts(request: APIRequestContext, mcpToken: string) {
  const res = await request.post('/mcp', {
    headers: { Authorization: `Bearer ${mcpToken}` },
    data: {
      jsonrpc: '2.0',
      id: 1,
      method: 'tools/call',
      params: { name: 'list_models', arguments: {} },
    },
  })
  expect(res.ok()).toBeTruthy()
  const body = (await res.json()) as { result?: { content: { text?: string }[] } }
  expect(body.result, JSON.stringify(body)).toBeTruthy()
  return body.result!.content.map((c) => c.text ?? '')
}

test('a message queued during a per-turn run reaches it in the next tool result, once', async ({
  request,
  page,
}) => {
  const { token, authHeader } = await authenticate(request)
  const sessionId = await seedSession(request, authHeader)

  await page.addInitScript((injected) => localStorage.setItem('peckboard_token', injected), token)
  await page.goto(`/sessions/${sessionId}`)
  await expect(page.locator('.chat-empty').or(page.locator('.chat-vrow').first())).toBeVisible({
    timeout: 10_000,
  })

  expect(await send(request, authHeader, sessionId, 'park here', 'mock:block')).toBe('started')
  await expect(page.getByText('working…')).toBeVisible({ timeout: 10_000 })
  const mcpToken = await mcpTokenOf(sessionId)

  // Busy: the message queues and shows as a chip, as before.
  expect(await send(request, authHeader, sessionId, 'midturn-hello', 'mock:block')).toBe('queued')
  await expect(page.getByTestId('chat-queued-chip')).toHaveCount(1, { timeout: 10_000 })

  // The run's next Peckboard tool call carries it, after the tool's own output.
  const texts = await toolResultTexts(request, mcpToken)
  expect(texts.length).toBe(2)
  expect(texts[1]).toContain('arrived while you were working')
  expect(texts[1]).toContain('midturn-hello')

  // Delivered: the queue and the chip are empty, the transcript shows it once.
  expect(await queuedTexts(request, authHeader, sessionId)).toEqual([])
  await expect(page.getByTestId('chat-queued-chip')).toHaveCount(0, { timeout: 10_000 })
  const userTexts = (await events(request, authHeader, sessionId))
    .filter((e) => e.kind === 'user')
    .map((e) => e.data.text)
  expect(userTexts.filter((t) => t === 'midturn-hello')).toHaveLength(1)

  // Exactly once: a further tool call carries nothing extra …
  expect(await toolResultTexts(request, mcpToken)).toHaveLength(1)

  // … and the turn end starts no second turn for it.
  const interrupt = await request.post(`/api/sessions/${sessionId}/interrupt`, {
    headers: authHeader,
  })
  expect(interrupt.status()).toBe(204)
  await expect(
    page.locator('.chat-agent-start-label').filter({ hasText: 'Agent interrupted' }),
  ).toBeVisible({ timeout: 10_000 })
  await page.waitForTimeout(1_500)
  const starts = (await events(request, authHeader, sessionId)).filter(
    (e) => e.kind === 'agent-start',
  )
  expect(starts).toHaveLength(1)
})

test('a queued message for a different model still waits for the turn end', async ({ request }) => {
  const { authHeader } = await authenticate(request)
  const sessionId = await seedSession(request, authHeader)

  expect(await send(request, authHeader, sessionId, 'park here', 'mock:block')).toBe('started')
  const mcpToken = await mcpTokenOf(sessionId)
  expect(await send(request, authHeader, sessionId, 'drain-later', 'mock:echo')).toBe('queued')

  // Only a fresh turn can switch models, so the tool result leaves it queued.
  expect(await toolResultTexts(request, mcpToken)).toHaveLength(1)
  expect(await queuedTexts(request, authHeader, sessionId)).toEqual(['drain-later'])

  await request.post(`/api/sessions/${sessionId}/interrupt`, { headers: authHeader })
  await expect
    .poll(
      async () =>
        (await events(request, authHeader, sessionId))
          .filter((e) => e.kind === 'agent-text')
          .map((e) => String(e.data.text ?? ''))
          .filter((t) => t === 'drain-later'),
      { timeout: 15_000 },
    )
    .toEqual(['drain-later'])
})

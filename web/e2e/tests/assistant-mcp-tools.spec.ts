import { test, expect, type APIRequestContext, type Page } from '../harness'
import { mkdtempSync, readFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

const E2E_USER = 'e2e-user'
const E2E_PASS = 'e2e-password-1234'

type Auth = { Authorization: string }
type Assistant = {
  id: string
  name: string
  is_default: boolean
  session_id: string | null
}

async function authenticate(request: APIRequestContext): Promise<{ token: string; auth: Auth }> {
  const login = await request.post('/api/auth/login', {
    data: { username: E2E_USER, password: E2E_PASS },
  })
  expect(login.ok(), 'login failed: ' + (await login.text())).toBeTruthy()
  const { token } = (await login.json()) as { token: string }
  const auth = { Authorization: 'Bearer ' + token }
  const folderPath = mkdtempSync(path.join(tmpdir(), 'peckboard-e2e-assistant-mcp-'))
  const folder = await request.post('/api/folders', {
    headers: auth,
    data: { name: 'assistant-mcp-' + path.basename(folderPath), path: folderPath },
  })
  expect(folder.ok(), 'create folder failed: ' + (await folder.text())).toBeTruthy()
  return { token, auth }
}

async function assistants(request: APIRequestContext, auth: Auth): Promise<Assistant[]> {
  const response = await request.get('/api/assistants', { headers: auth })
  expect(response.ok(), 'list assistants failed: ' + (await response.text())).toBeTruthy()
  return ((await response.json()) as { assistants: Assistant[] }).assistants
}

/** Voice session MCP token from the config written for its mock provider. */
async function mcpTokenOf(sessionId: string): Promise<string> {
  const configPath = path.join(
    process.env.PECKBOARD_E2E_DATA_DIR!,
    'worker-mcp',
    sessionId + '.json',
  )
  let raw = ''
  await expect
    .poll(() => {
      try {
        raw = readFileSync(configPath, 'utf8')
        return true
      } catch {
        return false
      }
    })
    .toBe(true)
  const config = JSON.parse(raw) as {
    mcpServers: { peckboard: { headers: { Authorization: string } } }
  }
  return config.mcpServers.peckboard.headers.Authorization.replace(/^Bearer /, '')
}

async function primePage(page: Page, token: string) {
  await page.addInitScript((value) => {
    localStorage.setItem('peckboard_token', value)
  }, token)
}

test('a voice MCP call creates HomeKit and adds it to the assistant switcher', async ({
  request,
  page,
}) => {
  const { token, auth } = await authenticate(request)
  for (const assistant of await assistants(request, auth)) {
    if (!assistant.is_default) {
      await request.delete('/api/assistants/' + assistant.id, { headers: auth })
    }
  }
  const voiceResponse = await request.post('/api/voice/session', {
    headers: auth,
    data: { model: 'mock:block' },
  })
  expect(voiceResponse.ok(), 'voice session failed: ' + (await voiceResponse.text())).toBeTruthy()
  const voice = (await voiceResponse.json()) as { session_id: string }
  const start = await request.post('/api/sessions/' + voice.session_id + '/message', {
    headers: auth,
    data: { text: 'wait' },
  })
  expect(start.ok(), 'voice turn failed: ' + (await start.text())).toBeTruthy()
  const mcpToken = await mcpTokenOf(voice.session_id)

  await primePage(page, token)
  await page.goto('/assistant')
  await expect(page.getByTestId('assistant-page')).toBeVisible({ timeout: 10_000 })

  const call = await request.post('/mcp', {
    headers: { Authorization: 'Bearer ' + mcpToken },
    data: {
      jsonrpc: '2.0',
      id: 1,
      method: 'tools/call',
      params: {
        name: 'assistant_create',
        arguments: { name: 'HomeKit', job: 'Handle HomeKit actions.' },
      },
    },
  })
  expect(call.ok(), 'MCP request failed: ' + (await call.text())).toBeTruthy()
  const result = (await call.json()) as {
    result?: { content: { text?: string }[]; isError?: boolean }
    error?: { message: string }
  }
  expect(result.error, JSON.stringify(result)).toBeUndefined()
  expect(result.result?.isError, JSON.stringify(result)).toBeFalsy()

  await expect
    .poll(async () => {
      const row = (await assistants(request, auth)).find(
        (assistant) => assistant.name === 'HomeKit',
      )
      return row?.session_id ?? null
    })
    .not.toBeNull()

  await page.getByTestId('assistant-switcher').click()
  await expect(page.getByTestId('assistant-switch-HomeKit')).toBeVisible()
})

// Executable fake vendor CLI. Used only by gemini-provider.spec.ts.
const fs = require('node:fs')
const path = require('node:path')
const readline = require('node:readline')
const args = process.argv.slice(2)
const home = process.env.HOME
const state = JSON.parse(fs.readFileSync(process.env.PECKBOARD_TEST_GEMINI_STATE, 'utf8'))
const authDir = path.join(home, '.gemini')
const emit = (event) => console.log(JSON.stringify(event))

if (args.includes('--version')) {
  if (state.unavailable) process.exit(1)
  console.log(state.version || '99.9.9')
} else if (args.includes('--help')) {
  console.log(
    state.outdated
      ? 'gemini --prompt'
      : 'gemini --prompt --output-format stream-json --resume --model --yolo',
  )
} else if (args.includes('--acp')) {
  if (state.authUnavailable) process.exit(1)
  const input = readline.createInterface({ input: process.stdin })
  input.on('line', (line) => {
    const request = JSON.parse(line)
    if (request.method === 'initialize') {
      emit({
        jsonrpc: '2.0',
        id: request.id,
        result: { protocolVersion: 1, agentCapabilities: {} },
      })
    } else if (request.method === 'session/new') {
      const signedIn = fs.existsSync(path.join(authDir, 'oauth_creds.json'))
      emit({
        jsonrpc: '2.0',
        id: request.id,
        ...(signedIn
          ? {
              result: {
                sessionId: 'gemini-acp-session',
                models: {
                  currentModelId: 'auto',
                  availableModels: [
                    { modelId: 'auto', name: 'Auto' },
                    { modelId: 'flash', name: 'Gemini Flash' },
                    { modelId: 'gemini-e2e-live', name: 'Account-only Gemini' },
                  ],
                },
              },
            }
          : { error: { code: -32000, message: 'Authentication required' } }),
      })
    }
  })
} else if (args.includes('--output-format')) {
  if (!fs.existsSync(path.join(authDir, 'oauth_creds.json'))) {
    console.error('Please sign in with Google')
    process.exit(1)
  }
  const resumed = args.includes('--resume')
  emit({ type: 'init', session_id: 'gemini-e2e-session', model: 'flash' })
  emit({
    type: 'message',
    role: 'assistant',
    content: resumed ? 'Gemini remembers this session.' : 'Hello from fake Gemini CLI.',
    delta: true,
  })
  emit({
    type: 'result',
    status: 'success',
    stats: { total_tokens: 24, input_tokens: 16, output_tokens: 8, cached: 0, duration_ms: 10 },
  })
} else {
  console.log('Please visit this URL to authorize the application:')
  console.log('https://accounts.google.com/o/oauth2/v2/auth?client_id=gemini-e2e&state=fake')
  console.log('Enter the authorization code:')
  const input = readline.createInterface({ input: process.stdin })
  if (state.loginExits) setTimeout(() => process.exit(1), 1000)
  input.once('line', (code) => {
    if (code.trim() !== 'gemini-test-code') {
      // Match the real CLI's rejection marker and retry loop; keep PTY alive.
      console.error(`Failed to authenticate with authorization code: ${code}`)
      console.error('Failed to authenticate with user code. Retrying...')
      return
    }
    fs.mkdirSync(authDir, { recursive: true })
    fs.writeFileSync(
      path.join(authDir, 'oauth_creds.json'),
      JSON.stringify({
        access_token: 'fake-access',
        refresh_token: 'fake-refresh',
        expiry_date: Date.now() + 3600000,
      }),
    )
    fs.writeFileSync(
      path.join(authDir, 'settings.json'),
      JSON.stringify({ security: { auth: { selectedType: 'oauth-personal' } } }),
    )
    console.log('Authentication successful.')
    input.close()
    process.exit(0)
  })
}

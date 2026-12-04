import { spawn, execFileSync } from 'node:child_process'
import { createHash, generateKeyPairSync, sign } from 'node:crypto'
import { once } from 'node:events'
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import type { AddressInfo } from 'node:net'
import { homedir, tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from '../harness'
import { freePort, SERVER_BIN } from './ssh-harness'
import { collectTurnEvents } from './ws-compat'

const pluginsDir = fileURLToPath(new URL('../../../peck-plugins/', import.meta.url))
const minimum = '0.1.188'
const rustEnv = {
  ...process.env,
  PATH: [process.env.PATH, path.join(homedir(), '.cargo', 'bin')].join(path.delimiter),
}

function mockReleases(dir: string) {
  const mock = path.join(pluginsDir, 'mock')
  const manifest = path.join(mock, 'Cargo.toml')
  const metadata = execFileSync(
    'cargo',
    ['metadata', '--no-deps', '--format-version', '1', '--manifest-path', manifest],
    { encoding: 'utf8', env: rustEnv },
  )
  const v1: string = JSON.parse(metadata).packages.find(
    (p: { name: string }) => p.name === 'peckboard-mock-plugin',
  ).version
  const nextMajor = Number(v1.split('.')[0]) + 1
  const v2 = `${nextMajor}.0.0`
  const v3 = `${nextMajor + 1}.0.0`
  const target = path.join(dir, 'target')
  const exe = process.platform === 'win32' ? '.exe' : ''
  const build = (args: string[]) =>
    execFileSync('cargo', ['build', '--quiet', '--target-dir', target, ...args], {
      cwd: dir,
      env: rustEnv,
    })
  build([
    '--locked',
    '--manifest-path',
    manifest,
    '--features',
    'provider-executable',
    '--bin',
    'peckboard-provider-mock',
  ])
  const first = readFileSync(path.join(target, 'debug', 'peckboard-provider-mock' + exe))

  // A second native Mock uses the production runner and hooks. Its distinct
  // reply makes a stale dispatch visible even when the version metadata changed.
  copyFileSync(path.join(mock, 'Cargo.lock'), path.join(dir, 'Cargo.lock'))
  writeFileSync(
    path.join(dir, 'Cargo.toml'),
    `[package]
name = "mock-upgrade"
version = "${v2}"
edition = "2024"
[[bin]]
name = "mock-upgrade"
path = "main.rs"
[dependencies]
peckboard-mock-plugin = { path = ${JSON.stringify(mock)} }
peck-provider-runner = { path = ${JSON.stringify(path.join(pluginsDir, 'provider-runner'))} }
`,
  )
  writeFileSync(
    path.join(dir, 'main.rs'),
    `use peckboard_mock_plugin as mock;
use peck_provider_runner::{run, Hooks};
fn main() -> std::io::Result<()> {
    run("mock", env!("CARGO_PKG_VERSION"), Hooks {
        registration: mock::registration, manifest_json: mock::manifest_json,
        refresh_models: mock::refresh_models, base_prompt: None, interrupt_frame: None,
        send: |payload| {
            let mut turn = payload.clone();
            let text = turn["message"]["text"].as_str().ok_or("missing message text")?;
            turn["message"]["text"] = format!("upgraded: {text}").into();
            mock::send_turn(&turn)
        },
    })
}
`,
  )
  build(['--offline', '--manifest-path', path.join(dir, 'Cargo.toml')])
  const second = readFileSync(path.join(target, 'debug', 'mock-upgrade' + exe))
  return { v1, v2, v3, first, second }
}

async function localRegistry() {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519')
  const key = Buffer.from(publicKey.export({ format: 'jwk' }).x!, 'base64url').toString('hex')
  const target = execFileSync('rustc', ['-vV'], { encoding: 'utf8', env: rustEnv }).match(
    /^host: (.+)$/m,
  )![1]
  const files = new Map<string, Buffer>()
  const server = createServer((req, res) => {
    const body = files.get(req.url ?? '')
    res.writeHead(body ? 200 : 404).end(body)
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`
  return {
    url: base + '/registry.json',
    key,
    async stop() {
      if (!server.listening) return
      const closed = once(server, 'close')
      server.close()
      server.closeAllConnections()
      await closed
    },
    alterSignedManifest(version: string) {
      const url = '/' + version + '/manifest.json'
      // Valid JSON with unchanged fields, but its exact signed bytes differ.
      files.set(url, Buffer.concat([files.get(url)!, Buffer.from('\n')]))
    },
    publish(version: string, artifact: Buffer, servedArtifact = artifact) {
      const prefix = '/' + version
      const manifest = Buffer.from(
        JSON.stringify({
          provider_id: 'mock',
          version,
          protocol: 1,
          min_peckboard: minimum,
          artifacts: {
            [target]: {
              url: base + prefix + '/runner',
              sha256: createHash('sha256').update(artifact).digest('hex'),
            },
          },
        }),
      )
      files.set(prefix + '/runner', servedArtifact)
      files.set(prefix + '/manifest.json', manifest)
      files.set(
        prefix + '/manifest.sig',
        Buffer.from(sign(null, manifest, privateKey).toString('hex')),
      )
      files.set(
        '/registry.json',
        Buffer.from(
          JSON.stringify({
            provider_releases: [
              {
                id: 'mock',
                version,
                min_peckboard: minimum,
                manifest_url: base + prefix + '/manifest.json',
                signature_url: base + prefix + '/manifest.sig',
              },
            ],
          }),
        ),
      )
    },
  }
}

test('a signed provider upgrades and rolls back on the same core and session', async ({
  request,
  page,
}, testInfo) => {
  test.setTimeout(180_000)
  const scratch = mkdtempSync(path.join(tmpdir(), 'peckboard-release-e2e-'))
  const registry = await localRegistry()
  try {
    const { v1, v2, v3, first, second } = mockReleases(scratch)
    registry.publish(v1, first)
    const [port, httpsPort] = await Promise.all([freePort(), freePort()])
    const base = `http://127.0.0.1:${port}`
    const user = 'release-admin'
    const password = 'release-e2e-password'
    async function startCore() {
      const child = spawn(
        SERVER_BIN,
        [
          '--data-dir',
          path.join(scratch, 'data'),
          '--host',
          '127.0.0.1',
          '--port',
          String(port),
          '--https-port',
          String(httpsPort),
        ],
        {
          env: {
            ...process.env,
            PECKBOARD_NO_RESUME: '1',
            PECKBOARD_TTS_DOWNLOAD: '0',
            PECKBOARD_BOOTSTRAP_USERNAME: user,
            PECKBOARD_BOOTSTRAP_PASSWORD: password,
            PECKBOARD_PREINSTALL_PLUGINS: '',
            PECKBOARD_PLUGIN_REGISTRY_URL: registry.url,
            PECKBOARD_PROVIDER_SIGNING_PUBLIC_KEY: registry.key,
          },
          stdio: 'ignore',
        },
      )
      const closed = new Promise<void>((resolve) => child.once('close', () => resolve()))
      let spawnError: Error | undefined
      child.on('error', (err) => {
        spawnError = err
      })
      async function stop() {
        child.kill('SIGKILL')
        await closed
      }
      try {
        let token = ''
        await expect
          .poll(
            async () => {
              if (spawnError) throw spawnError
              if (child.exitCode !== null) throw new Error(`Core exited with ${child.exitCode}`)
              const login = await request
                .post(base + '/api/auth/login', {
                  data: { username: user, password },
                  failOnStatusCode: false,
                })
                .catch(() => null)
              if (login?.ok()) token = (await login.json()).token
              return Boolean(token)
            },
            { timeout: 30_000 },
          )
          .toBe(true)
        return { token, headers: { Authorization: 'Bearer ' + token }, stop }
      } catch (error) {
        await stop()
        throw error
      }
    }
    let core = await startCore()
    try {
      const post = (route: string, data?: object) =>
        request.post(base + route, { headers: core.headers, data })
      // Fresh installs seed the public plugin index. Keep all registry traffic local.
      const repos = await request.get(base + '/api/plugins/repositories', { headers: core.headers })
      await expect(repos).toBeOK()
      for (const repo of (await repos.json()).repositories) {
        if (repo.removable)
          await expect(
            await request.delete(base + '/api/plugins/repositories', {
              headers: core.headers,
              data: { url: repo.url },
            }),
          ).toBeOK()
      }
      async function checkRegistry(
        available: string | null,
        installed: string | null,
        previous: string | null,
      ) {
        const res = await request.get(base + '/api/plugins/registry', { headers: core.headers })
        await expect(res).toBeOK()
        const { repositories, plugins } = await res.json()
        expect(repositories).toContainEqual(
          expect.objectContaining({ url: registry.url, ok: available !== null }),
        )
        expect(plugins.find((p: { id: string }) => p.id === 'mock')).toMatchObject({
          kind: 'provider',
          ...(available === null ? {} : { repository: registry.url, version: available }),
          compatible: true,
          installed_version: installed,
          previous_version: previous,
        })
      }
      const install = () =>
        post('/api/plugins/registry/install', { id: 'mock', repository: registry.url })
      await checkRegistry(v1, null, null)
      await expect(await install()).toBeOK()
      await checkRegistry(v1, v1, null)
      const folderPath = path.join(scratch, 'project')
      mkdirSync(folderPath)
      const folder = await post('/api/folders', { name: 'release e2e', path: folderPath })
      await expect(folder).toBeOK()
      const session = await post('/api/sessions', {
        name: 'release turns',
        folder_id: (await folder.json()).id,
        model: 'mock:echo',
      })
      await expect(session).toBeOK()
      const { id } = await session.json()
      async function turn(text: string, reply: string) {
        const events = await collectTurnEvents(base, core.token, id, 15_000, async () => {
          await expect(
            await post(`/api/sessions/${id}/message`, { text, model: 'mock:echo' }),
          ).toBeOK()
        })
        expect(events.filter((e) => e.kind === 'agent-text').map((e) => e.data.text)).toEqual([
          reply,
        ])
        expect(events.at(-1)?.data.status).toBe('complete')
      }
      await turn('first turn', 'first turn')

      registry.publish(v2, second)
      registry.alterSignedManifest(v2)
      const unsigned = await install()
      expect(unsigned.ok()).toBe(false)
      expect((await unsigned.json()).error).toMatch(/signature/i)
      registry.publish(v2, second)
      await checkRegistry(v2, v1, null)
      await expect(await install()).toBeOK()
      await checkRegistry(v2, v2, v1)
      await turn('second turn', 'upgraded: second turn')

      registry.publish(v3, second, Buffer.from('damaged download'))
      const rejected = await install()
      expect(rejected.ok()).toBe(false)
      expect((await rejected.json()).error).toMatch(/sha-?256/i)
      await checkRegistry(v3, v2, v1)
      await turn('after rejection', 'upgraded: after rejection')

      await expect(await post('/api/settings/setup/complete')).toBeOK()
      await page.addInitScript(
        (value) => localStorage.setItem('peckboard_token', value),
        core.token,
      )
      await page.goto(base + '/plugins')
      await page.getByTestId('browse-plugins').click()
      await page.getByTestId('registry-open-mock').click()
      const detail = page.getByTestId('registry-detail-modal')
      await expect(detail).toContainText(`installed v${v2}`)
      await detail.getByRole('button', { name: `Roll back to v${v1}` }).click()
      const rollback = page.waitForResponse(
        (r) => r.url() === base + '/api/plugins/mock/rollback' && r.request().method() === 'POST',
      )
      await page.getByTestId('confirm-dialog-confirm').click()
      const response = await rollback
      expect(response.ok(), await response.text()).toBe(true)
      await expect(detail).toContainText(`installed v${v1}`)
      await page.screenshot({ path: testInfo.outputPath('provider-rollback.png') })
      await checkRegistry(v3, v1, null)
      await turn('after rollback', 'after rollback')
      await page.goto('about:blank')
      await core.stop()
      await registry.stop()
      core = await startCore()
      await checkRegistry(null, v1, null)
      await turn('after offline restart', 'after offline restart')

      // Mock's block scenario emits this text and waits indefinitely for a stop.
      const sessionEvents = async () => {
        const res = await request.get(base + `/api/sessions/${id}/events?after_seq=0`, {
          headers: core.headers,
        })
        await expect(res).toBeOK()
        return res.json()
      }
      await expect(
        await post(`/api/sessions/${id}/message`, {
          text: 'wait for cancellation',
          model: 'mock:block',
        }),
      ).toBeOK()
      await expect.poll(sessionEvents, { timeout: 15_000 }).toContainEqual(
        expect.objectContaining({
          kind: 'agent-text',
          data: expect.objectContaining({ text: 'working…' }),
        }),
      )
      await expect(await post(`/api/sessions/${id}/cancel`)).toBeOK()
      // The runner's terminal event is distinct from the route's operator-stop receipt.
      await expect.poll(sessionEvents, { timeout: 15_000 }).toContainEqual(
        expect.objectContaining({
          kind: 'agent-end',
          data: expect.objectContaining({ reason: 'interrupted', errorKind: 'interrupted' }),
        }),
      )
      await turn('after cancellation', 'after cancellation')
    } finally {
      await core.stop()
    }
  } finally {
    await registry.stop()
    rmSync(scratch, { recursive: true, force: true })
  }
})

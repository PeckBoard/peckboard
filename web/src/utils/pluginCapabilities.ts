import { authedFetch } from '../store/auth'

/**
 * The capability model of component plugins, as `GET /api/plugins` reports
 * it (`request`, `grant`, `previous_grant`, `declarations`, `enforcement` on
 * each `wasm_plugins[]` entry), plus the plain-words text the consent dialog
 * shows for each capability. Shapes mirror the server's `Grant`
 * (`peckboard-plugin-sdk/manifest/src/grant.rs`) and `WasmPluginInfo`
 * (`src/plugin/manager.rs`).
 */

/** Access mode of a path grant. */
export type PathMode = 'read' | 'write' | 'read-write'

export interface PathGrant {
  prefix: string
  mode: PathMode
}

export interface NetworkGrant {
  /** Host patterns (`api.example.com`, `*.example.com`, `host:port`, `*`). */
  hosts: string[]
  /** Settings whose value (a URL) names an allowed origin. */
  origin_settings: string[]
  loopback: boolean
  lan: boolean
}

/** A capability grant (or a manifest's full request in the same shape). */
export interface Grant {
  capabilities: string[]
  network: NetworkGrant
  exec_programs: string[]
  paths: PathGrant[]
  ssh_hosts: string[]
  secrets: string[]
  /** Operator-lowered pool size; `null` = what the manifest declares. */
  concurrency?: number | null
  /** Programs may run without an OS sandbox ("full access"). */
  allow_unsandboxed: boolean
}

/** What a manifest declares beyond capabilities. */
export interface Declarations {
  mcp_tools: string[]
  /** `"<METHOD> <path>"`, reachable without signing in. */
  public_routes: string[]
  authed_routes: string[]
  ui_items: number
  ui_connect: string[]
  ui_popups: boolean
  /** `[name, every_secs]`. */
  schedules: [string, number][]
  concurrency: number
  memory_mib: number
  deadline_secs: number
}

/** What this system enforces for a plugin's programs. */
export interface ExecEnforcement {
  /** An OS sandbox exists; `false` = programs refused unless unsandboxed. */
  sandbox: boolean
  platform: string
  abi: number
  not_enforced: { part: string; description: string }[]
  limits: { limit: string; description: string }[]
}

/** One row of a plugin's audit log. */
export interface AuditEntry {
  id: number
  plugin_id: string
  call_id: string
  hook: string
  import: string
  capability: string
  outcome: 'allowed' | 'denied' | string
  detail: string
  at_ms: number
}

export interface AuditPage {
  plugin_id: string
  entries: AuditEntry[]
  /** Cursor of the next (older) page; `null` at the end. */
  next_before: number | null
}

/** Operator-facing text for one capability. */
export interface CapabilityText {
  title: string
  description: string
}

/**
 * Every capability in the order the consent dialog lists it, with plain
 * words for what it lets the plugin do. Ids match the manifest vocabulary
 * (`peckboard-plugin-sdk/manifest/src/capability.rs`).
 */
export const CAPABILITY_TEXT: Record<string, CapabilityText> = {
  http: {
    title: 'Connect to the internet',
    description: 'Sends web requests through Peckboard, only to the places below.',
  },
  exec: {
    title: 'Run programs',
    description: 'Runs these programs on this computer.',
  },
  'exec.any': {
    title: 'Run any program',
    description: 'Runs any program on this computer.',
  },
  'exec-network': {
    title: 'Let its programs use the network',
    description: 'Programs it runs may open any network connection.',
  },
  'exec-home-read': {
    title: 'Let its programs read your home folder',
    description: 'Programs it runs may read every file in your home folder.',
  },
  'exec-user-env': {
    title: 'Give its programs your environment variables',
    description: 'Programs get the custom variables set in Peckboard (they can hold keys).',
  },
  'files-read': {
    title: 'Read project files',
    description: 'Reads files in the folder of the session that uses it.',
  },
  'files-write': {
    title: 'Change project files',
    description: 'Writes files in the folder of the session that uses it.',
  },
  paths: {
    title: 'Use files outside projects',
    description: 'Reads or writes these paths on this computer.',
  },
  ssh: {
    title: 'Connect over SSH',
    description: 'Opens SSH connections to these hosts.',
  },
  'ssh-keys': {
    title: 'Use your SSH keys',
    description: 'Signs in to SSH hosts with keys from the Peckboard vault.',
  },
  'sessions-read': {
    title: 'Read sessions',
    description: 'Reads sessions, their messages and events.',
  },
  'sessions-write': {
    title: 'Create and change sessions',
    description: 'Creates sessions, changes their instructions and sends them work.',
  },
  'sessions-control': {
    title: 'Control sessions',
    description: 'Interrupts, stops, clears, re-models and messages sessions.',
  },
  'sessions-orchestrate': {
    title: 'Run worker sessions',
    description: 'Starts and steers worker sessions with nobody watching.',
  },
  questions: {
    title: 'Ask and answer questions',
    description: 'Asks you questions and answers the questions sessions ask.',
  },
  cards: {
    title: 'Read and change cards',
    description: 'Lists, creates and updates project cards.',
  },
  projects: {
    title: 'See projects and folders',
    description: 'Lists your projects and folders.',
  },
  models: {
    title: 'See the model list',
    description: 'Reads which AI models are available (no credentials).',
  },
  'browser-runs': {
    title: 'Read browser runs',
    description: 'Reads the recorded browser test runs.',
  },
  'user-authority': {
    title: 'Act as the signed-in user',
    description: 'On its pages, acts with the rights of whoever is signed in.',
  },
  store: {
    title: 'Keep its own data',
    description: 'Saves and reads its own records in Peckboard.',
  },
  settings: {
    title: 'Read its settings',
    description: 'Reads its own settings and changes only those marked as its own.',
  },
  secrets: {
    title: 'Read secret settings',
    description: 'Reads these secret settings (API keys, passwords).',
  },
}

/** Display order: the capability table's order, unknown ids last. */
const ORDER = Object.keys(CAPABILITY_TEXT)

export function sortCapabilities(ids: string[]): string[] {
  const rank = (id: string) => {
    const i = ORDER.indexOf(id)
    return i < 0 ? ORDER.length : i
  }
  return [...ids].sort((a, b) => rank(a) - rank(b) || a.localeCompare(b))
}

/** Text for a capability id; an unknown id is shown as itself, never hidden. */
export function capabilityText(id: string): CapabilityText {
  return (
    CAPABILITY_TEXT[id] ?? { title: id, description: 'A capability this Peckboard does not know.' }
  )
}

/**
 * Capabilities that only refine another one (mirror of `Capability::requires`):
 * each is usable only while one of its parents is granted.
 */
export const CAPABILITY_PARENTS: Record<string, string[]> = {
  'exec-user-env': ['exec', 'exec.any'],
  'exec-home-read': ['exec', 'exec.any'],
  'exec-network': ['exec', 'exec.any'],
  'ssh-keys': ['ssh'],
  secrets: ['settings'],
}

/** A host pattern in plain words. */
export function hostText(pattern: string): string {
  if (pattern === '*') return 'any host'
  if (pattern.startsWith('*.')) return `any host under ${pattern.slice(2)}`
  return pattern
}

export const PATH_MODE_TEXT: Record<PathMode, string> = {
  read: 'Read only',
  write: 'Write only',
  'read-write': 'Read and write',
}

/** Modes a grant may narrow a requested path mode to. */
export function narrowerModes(requested: PathMode): PathMode[] {
  return requested === 'read-write' ? ['read-write', 'read', 'write'] : [requested]
}

/** "every 30 s", "every 5 min", "every 2 h". */
export function everyText(secs: number): string {
  if (secs % 3600 === 0) return `every ${secs / 3600} h`
  if (secs % 60 === 0) return `every ${secs / 60} min`
  return `every ${secs} s`
}

/** An empty grant. */
export function emptyGrant(): Grant {
  return {
    capabilities: [],
    network: { hosts: [], origin_settings: [], loopback: false, lan: false },
    exec_programs: [],
    paths: [],
    ssh_hosts: [],
    secrets: [],
    concurrency: null,
    allow_unsandboxed: false,
  }
}

/** Fill in fields a server grant may omit. */
export function normalizeGrant(g: Partial<Grant> | null | undefined): Grant {
  const e = emptyGrant()
  if (!g) return e
  return {
    capabilities: g.capabilities ?? [],
    network: { ...e.network, ...(g.network ?? {}) },
    exec_programs: g.exec_programs ?? [],
    paths: g.paths ?? [],
    ssh_hosts: g.ssh_hosts ?? [],
    secrets: g.secrets ?? [],
    concurrency: g.concurrency ?? null,
    allow_unsandboxed: g.allow_unsandboxed ?? false,
  }
}

/**
 * What `request` asks for beyond `previous` (the update difference): new
 * capabilities and new parameters. A path counts as new unless the previous
 * grant had the same prefix with a mode at least as wide.
 */
export function grantDifference(request: Grant, previous: Grant): Grant {
  const not = <T>(list: T[], had: T[]) => list.filter((x) => !had.includes(x))
  const covers = (old: PathMode, want: PathMode) => old === want || old === 'read-write'
  return {
    ...emptyGrant(),
    capabilities: not(request.capabilities, previous.capabilities),
    network: {
      hosts: not(request.network.hosts, previous.network.hosts),
      origin_settings: not(request.network.origin_settings, previous.network.origin_settings),
      loopback: request.network.loopback && !previous.network.loopback,
      lan: request.network.lan && !previous.network.lan,
    },
    exec_programs: not(request.exec_programs, previous.exec_programs),
    paths: request.paths.filter(
      (p) => !previous.paths.some((o) => o.prefix === p.prefix && covers(o.mode, p.mode)),
    ),
    ssh_hosts: not(request.ssh_hosts, previous.ssh_hosts),
    secrets: not(request.secrets, previous.secrets),
  }
}

/** Whether a grant (or a difference) contains nothing. */
export function isGrantEmpty(g: Grant): boolean {
  return (
    g.capabilities.length === 0 &&
    g.network.hosts.length === 0 &&
    g.network.origin_settings.length === 0 &&
    !g.network.loopback &&
    !g.network.lan &&
    g.exec_programs.length === 0 &&
    g.paths.length === 0 &&
    g.ssh_hosts.length === 0 &&
    g.secrets.length === 0
  )
}

/** Order-independent identity of a grant, for "did the operator narrow it". */
export function grantKey(g: Grant): string {
  const s = (l: string[]) => [...l].sort()
  return JSON.stringify([
    s(g.capabilities),
    s(g.network.hosts),
    s(g.network.origin_settings),
    g.network.loopback,
    g.network.lan,
    s(g.exec_programs),
    s(g.paths.map((p) => `${p.prefix}\u0000${p.mode}`)),
    s(g.ssh_hosts),
    s(g.secrets),
  ])
}

/**
 * Drop everything that hangs off a capability the grant does not hold: the
 * parameters of `http` / `exec` / `paths` / `ssh` / `secrets`, refining
 * capabilities whose parents are all gone, and the unsandboxed flag when no
 * program capability is left. What the consent dialog sends.
 */
export function tidyGrant(g: Grant): Grant {
  const caps = g.capabilities.filter((c) => {
    const parents = CAPABILITY_PARENTS[c]
    return !parents || parents.some((p) => g.capabilities.includes(p))
  })
  const has = (c: string) => caps.includes(c)
  const exec = has('exec') || has('exec.any')
  return {
    capabilities: caps,
    network: has('http') ? g.network : emptyGrant().network,
    exec_programs: has('exec') ? g.exec_programs : [],
    paths: has('paths') ? g.paths : [],
    ssh_hosts: has('ssh') ? g.ssh_hosts : [],
    secrets: has('secrets') ? g.secrets : [],
    concurrency: g.concurrency ?? null,
    allow_unsandboxed: exec && g.allow_unsandboxed,
  }
}

/** Parse an error body (`{error}`) or fall back to the status. */
async function failure(res: Response): Promise<Error> {
  const body = (await res.json().catch(() => null)) as { error?: unknown } | null
  return new Error(typeof body?.error === 'string' ? body.error : `HTTP ${res.status}`)
}

/**
 * Record the operator's decision: `grant` with the (possibly narrowed)
 * grant, or `deny`. The plugin starts or stops at once.
 */
export async function recordGrant(
  pluginId: string,
  decision: 'grant' | 'deny',
  grant?: Grant,
): Promise<void> {
  const res = await authedFetch(`/api/plugins/${encodeURIComponent(pluginId)}/grants`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(decision === 'grant' && grant ? { decision, grant } : { decision }),
  })
  if (!res.ok) throw await failure(res)
}

/** One page of a plugin's audit log, newest first. */
export async function fetchAudit(
  pluginId: string,
  opts: { before?: number | null; outcome?: 'allowed' | 'denied' | null; limit?: number } = {},
): Promise<AuditPage> {
  const q = new URLSearchParams()
  if (opts.before != null) q.set('before', String(opts.before))
  if (opts.outcome) q.set('outcome', opts.outcome)
  q.set('limit', String(opts.limit ?? 50))
  const res = await authedFetch(`/api/plugins/${encodeURIComponent(pluginId)}/audit?${q}`)
  if (!res.ok) throw await failure(res)
  return (await res.json()) as AuditPage
}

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
  /** Settings whose value is a list of allowed origins the operator typed. */
  origin_list_settings: string[]
  loopback: boolean
  lan: boolean
}

/** A capability grant (or a manifest's full request in the same shape). */
export interface Grant {
  capabilities: string[]
  network: NetworkGrant
  exec_programs: string[]
  /**
   * Programs that may connect under `exec-network` (the manifest's
   * `exec.network_programs`). Empty: every program may (the broad case).
   * Absent in old payloads.
   */
  exec_network_programs: string[]
  paths: PathGrant[]
  ssh_hosts: string[]
  secrets: string[]
  /** Operator-set calls at once; `null` = the default. Set in Settings → Plugins. */
  concurrency?: number | null
  /** Operator-set time limit per call, seconds; `null` = the default. */
  deadline_secs?: number | null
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
  /** Hook subscriptions (the entry's `hooks` too). Absent in old payloads. */
  hooks?: string[]
  /** Environment variable names passed to its programs. Absent in old payloads. */
  exec_env?: string[]
  /**
   * Capabilities requested only so hooks receive their event details; the
   * plugin cannot call any function of them. Absent in old payloads.
   */
  hooks_only?: string[]
  /**
   * Requested path prefixes that contain (or lie inside) Peckboard's data
   * directory: the grant is clipped, nothing inside the data directory is
   * ever reachable. Absent in old payloads.
   */
  paths_clipped?: string[]
  /**
   * Declared routes another plugin, installed earlier, owns (an
   * overlapping route): never served for this plugin. Absent in old
   * payloads.
   */
  routes_blocked?: BlockedRoute[]
  /**
   * Per subscribed hook, the capabilities that must be granted for the hook
   * to be delivered at all. Absent in old payloads.
   */
  hook_capabilities?: Record<string, string[]>
  /**
   * Per subscribed hook whose answer may change or take the event, the
   * further capability that needs (`session.message.before` →
   * `sessions-write`); without it the answer is ignored.
   */
  hook_steer?: Record<string, string>
}

/** A declared route of a plugin that another plugin owns. */
export interface BlockedRoute {
  surface: 'public' | 'authed'
  /** `"<METHOD> <path>"` as this plugin declares it. */
  route: string
  /** The plugin that owns an overlapping route. */
  owner: string
  owner_route: string
}

/**
 * How a subscribed hook reaches the plugin under `grant`: `off` when a
 * capability its payload needs is not granted (never delivered), `read`
 * when it is delivered but its answer cannot change the event, `full`
 * otherwise. `needs` names the missing capability.
 */
export function hookDelivery(
  hook: string,
  decl: Declarations | null | undefined,
  grant: Grant,
): { mode: 'off' | 'read' | 'full'; needs?: string } {
  const missing = (decl?.hook_capabilities?.[hook] ?? []).find(
    (c) => !grant.capabilities.includes(c),
  )
  if (missing) return { mode: 'off', needs: missing }
  const steer = decl?.hook_steer?.[hook]
  if (steer && !grant.capabilities.includes(steer)) return { mode: 'read', needs: steer }
  return { mode: 'full' }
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
  /** Identical denials this row stands for (repeats within a minute are folded into one row). */
  count: number
  /** When the last of them happened; null while `count` is 1. */
  last_at_ms: number | null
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
    description:
      'Programs it runs may open any network connection, and so may any program they start (for example a git alias, ssh -o ProxyCommand or make).',
  },
  'exec-home-read': {
    title: 'Let its programs read your home folder',
    description: 'Programs it runs may read every file in your home folder.',
  },
  'exec-real-home': {
    title: 'Show its programs your real home folder',
    description:
      'Programs see your real home folder path (HOME), but can still read only the folders listed here.',
  },
  'exec-folders': {
    title: 'Run its programs in your Peckboard folders',
    description: 'Runs its programs in any Peckboard folder you pick, reading that folder.',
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
  'exec-real-home': ['exec', 'exec.any'],
  'exec-folders': ['exec', 'exec.any'],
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
    network: {
      hosts: [],
      origin_settings: [],
      origin_list_settings: [],
      loopback: false,
      lan: false,
    },
    exec_programs: [],
    exec_network_programs: [],
    paths: [],
    ssh_hosts: [],
    secrets: [],
    concurrency: null,
    deadline_secs: null,
    allow_unsandboxed: false,
  }
}

/** Fill in fields a server grant may omit. */
export function normalizeGrant(g: Partial<Grant> | null | undefined): Grant {
  const e = emptyGrant()
  if (!g) return e
  return {
    capabilities: g.capabilities ?? [],
    network: {
      ...e.network,
      ...(g.network ?? {}),
      origin_settings: g.network?.origin_settings ?? [],
      origin_list_settings: g.network?.origin_list_settings ?? [],
    },
    exec_programs: g.exec_programs ?? [],
    exec_network_programs: g.exec_network_programs ?? [],
    paths: g.paths ?? [],
    ssh_hosts: g.ssh_hosts ?? [],
    secrets: g.secrets ?? [],
    concurrency: g.concurrency ?? null,
    deadline_secs: g.deadline_secs ?? null,
    allow_unsandboxed: g.allow_unsandboxed ?? false,
  }
}

// ── Host patterns and paths (mirrors of the manifest crate's rules) ────────

interface HostParts {
  kind: 'any' | 'suffix' | 'exact'
  host: string
  port: string | null
}

/** Split a host pattern (`*`, `*.example.com`, `host:port`, `[v6]:port`). */
function parseHost(pattern: string): HostParts {
  const s = pattern.trim().toLowerCase()
  if (s === '*') return { kind: 'any', host: '', port: null }
  let host = s
  let port: string | null = null
  if (s.startsWith('[')) {
    const end = s.indexOf(']')
    host = end < 0 ? s.slice(1) : s.slice(1, end)
    const rest = end < 0 ? '' : s.slice(end + 1)
    if (rest.startsWith(':')) port = rest.slice(1)
  } else {
    const i = s.lastIndexOf(':')
    if (i >= 0 && s.indexOf(':') === i) {
      host = s.slice(0, i)
      port = s.slice(i + 1)
    }
  }
  host = host.replace(/\.$/, '')
  if (host.startsWith('*.')) return { kind: 'suffix', host: host.slice(2), port }
  return { kind: 'exact', host, port }
}

/** Whether every host `narrow` matches is also matched by `wide` (`HostPattern::is_within`). */
export function hostWithin(narrow: string, wide: string): boolean {
  const n = parseHost(narrow)
  const w = parseHost(wide)
  if (w.port !== null && n.port !== w.port) return false
  if (w.kind === 'any') return true
  if (n.kind === 'any') return false
  if (w.kind === 'exact') return n.kind === 'exact' && n.host === w.host
  if (n.kind === 'exact') return n.host.length > w.host.length + 1 && n.host.endsWith(`.${w.host}`)
  return n.host === w.host || n.host.endsWith(`.${w.host}`)
}

/**
 * Second-level labels that, under a two-letter country code, form a public
 * suffix (`co.uk`, `com.au`, `ac.jp`, …). A stand-in for the public suffix
 * list; equal to `PUBLIC_SECOND_LEVEL` in `src/plugin/update_rule.rs`.
 */
const PUBLIC_SECOND_LEVEL = [
  'ac',
  'co',
  'com',
  'edu',
  'go',
  'gob',
  'gov',
  'gv',
  'ltd',
  'mil',
  'ne',
  'net',
  'nic',
  'or',
  'org',
  'plc',
  'sch',
]

/**
 * Whether a host pattern covers everything or a whole top-level domain /
 * public suffix: `*`, `*.com`, `*.co.uk` (any port). Broad: such a pattern
 * starts unticked and never carries over to a new version
 * (`is_broad_host` in `src/plugin/update_rule.rs`).
 */
export function isBroadHost(pattern: string): boolean {
  const p = parseHost(pattern)
  if (p.kind === 'any') return true
  if (p.kind !== 'suffix') return false
  const labels = p.host.split('.')
  if (labels.length === 1) return true
  return labels.length === 2 && labels[1].length === 2 && PUBLIC_SECOND_LEVEL.includes(labels[0])
}

function prefixWithin(narrow: string, wide: string): boolean {
  const n = narrow.replace(/[/\\]+$/, '')
  const w = wide.replace(/[/\\]+$/, '')
  return n === w || n.startsWith(`${w}/`) || n.startsWith(`${w}\\`) || w === ''
}

/** Whether path mode `mode` allows nothing beyond `wider`. */
export function modeWithin(mode: PathMode, wider: PathMode): boolean {
  const read = (m: PathMode) => m !== 'write'
  const write = (m: PathMode) => m !== 'read'
  return (!read(mode) || read(wider)) && (!write(mode) || write(wider))
}

const pathWithin = (p: PathGrant, list: PathGrant[]) =>
  list.some((o) => prefixWithin(p.prefix, o.prefix) && modeWithin(p.mode, o.mode))

/**
 * What `request` holds beyond `previous`, item by item: new capabilities
 * and parameters. A host counts as new unless a pattern of `previous`
 * covers it; a path unless a path of `previous` covers its prefix with a
 * mode at least as wide. For an update, `previous` is the previous
 * REQUEST (an item the operator left unticked before is not new); for
 * "asked for but not granted", the grant.
 */
export function grantDifference(request: Grant, previous: Grant): Grant {
  const not = <T>(list: T[], had: T[]) => list.filter((x) => !had.includes(x))
  const hosts = (list: string[], had: string[]) =>
    list.filter((h) => !had.some((o) => hostWithin(h, o)))
  return {
    ...emptyGrant(),
    capabilities: not(request.capabilities, previous.capabilities),
    network: {
      hosts: hosts(request.network.hosts, previous.network.hosts),
      origin_settings: not(request.network.origin_settings, previous.network.origin_settings),
      origin_list_settings: not(
        request.network.origin_list_settings,
        previous.network.origin_list_settings,
      ),
      loopback: request.network.loopback && !previous.network.loopback,
      lan: request.network.lan && !previous.network.lan,
    },
    exec_programs: not(request.exec_programs, previous.exec_programs),
    exec_network_programs: not(request.exec_network_programs, previous.exec_network_programs),
    paths: request.paths.filter((p) => !pathWithin(p, previous.paths)),
    ssh_hosts: hosts(request.ssh_hosts, previous.ssh_hosts),
    secrets: not(request.secrets, previous.secrets),
  }
}

/** One line of the update difference that is not a grant parameter. */
export interface UpdateItem {
  key: string
  label: string
  /** Shown as code after the label. */
  code?: string
}

/**
 * What an update adds beyond the grant shape, comparing its declarations
 * with the previous version's (the rest of the server's rule in
 * `src/plugin/update_rule.rs`): environment names, a capability that stops
 * being hook-only, every program getting the network because
 * `exec.network_programs` was dropped, routes, hooks, schedules (or a
 * shorter interval), page origins, popups and higher limits.
 */
export function declarationsDifference(
  request: Grant,
  previousRequest: Grant,
  decl: Declarations | null | undefined,
  prev: Declarations | null | undefined,
): UpdateItem[] {
  if (!decl || !prev) return []
  const newer = (list: string[] | undefined, had: string[] | undefined) =>
    (list ?? []).filter((x) => !(had ?? []).includes(x))
  const routeCovered = (r: string, had: string[]) => {
    const [method, ...rest] = r.split(' ')
    const path = rest.join(' ')
    return had.some((o) => {
      const [om, ...orest] = o.split(' ')
      return orest.join(' ') === path && (om === method || om === '*')
    })
  }
  const items: UpdateItem[] = [
    ...newer(decl.exec_env, prev.exec_env).map((e) => ({
      key: `env:${e}`,
      label: 'Environment variable for its programs:',
      code: e,
    })),
    ...(prev.hooks_only ?? [])
      .filter((c) => request.capabilities.includes(c) && !(decl.hooks_only ?? []).includes(c))
      .map((c) => ({
        key: `hooks-only:${c}`,
        label: `${capabilityText(c).title}: now usable, not only for event details`,
      })),
  ]
  const net = 'exec-network'
  if (
    request.capabilities.includes(net) &&
    previousRequest.capabilities.includes(net) &&
    request.exec_network_programs.length === 0 &&
    previousRequest.exec_network_programs.length > 0
  )
    items.push({
      key: 'every-program-network',
      label: 'Every program it runs may now use the network (before: only some)',
    })
  items.push(
    ...decl.public_routes
      .filter((r) => !routeCovered(r, prev.public_routes))
      .map((r) => ({ key: `public:${r}`, label: 'Public web address:', code: r })),
    ...decl.authed_routes
      .filter((r) => !routeCovered(r, prev.authed_routes))
      .map((r) => ({ key: `authed:${r}`, label: 'Signed-in web address:', code: r })),
    ...newer(decl.hooks, prev.hooks).map((h) => ({
      key: `hook:${h}`,
      label: 'Reacts to:',
      code: h,
    })),
  )
  for (const [name, every] of decl.schedules) {
    const old = prev.schedules.find(([n]) => n === name)
    if (!old)
      items.push({
        key: `schedule:${name}`,
        label: `Runs on its own ${everyText(every)}:`,
        code: name,
      })
    else if (every < old[1])
      items.push({
        key: `schedule:${name}`,
        label: `Runs more often, ${everyText(every)} (was ${everyText(old[1])}):`,
        code: name,
      })
  }
  items.push(
    ...newer(decl.ui_connect, prev.ui_connect).map((o) => ({
      key: `connect:${o}`,
      label: 'Its pages may fetch from:',
      code: o,
    })),
  )
  if (decl.ui_popups && !prev.ui_popups)
    items.push({ key: 'popups', label: 'Its pages may open new windows' })
  if (decl.concurrency > prev.concurrency)
    items.push({
      key: 'concurrency',
      label: `Calls at once: ${decl.concurrency} (was ${prev.concurrency})`,
    })
  if (decl.deadline_secs > prev.deadline_secs)
    items.push({
      key: 'deadline',
      label: `Time per call: ${decl.deadline_secs} s (was ${prev.deadline_secs} s)`,
    })
  if (decl.memory_mib > prev.memory_mib)
    items.push({
      key: 'memory',
      label: `Memory per instance: ${decl.memory_mib} MiB (was ${prev.memory_mib} MiB)`,
    })
  return items
}

/** Whether a grant (or a difference) contains nothing. */
export function isGrantEmpty(g: Grant): boolean {
  return (
    g.capabilities.length === 0 &&
    g.network.hosts.length === 0 &&
    g.network.origin_settings.length === 0 &&
    g.network.origin_list_settings.length === 0 &&
    !g.network.loopback &&
    !g.network.lan &&
    g.exec_programs.length === 0 &&
    g.exec_network_programs.length === 0 &&
    g.paths.length === 0 &&
    g.ssh_hosts.length === 0 &&
    g.secrets.length === 0
  )
}

/**
 * Order-independent identity of a grant, for "did the operator narrow it":
 * every field, the operator's `concurrency` / `deadline_secs` and
 * `allow_unsandboxed` included.
 */
export function grantKey(g: Grant): string {
  const s = (l: string[]) => [...l].sort()
  return JSON.stringify([
    s(g.capabilities),
    s(g.network.hosts),
    s(g.network.origin_settings),
    s(g.network.origin_list_settings),
    g.network.loopback,
    g.network.lan,
    s(g.exec_programs),
    s(g.exec_network_programs),
    s(g.paths.map((p) => `${p.prefix}\u0000${p.mode}`)),
    s(g.ssh_hosts),
    s(g.secrets),
    g.concurrency ?? null,
    g.deadline_secs ?? null,
    g.allow_unsandboxed,
  ])
}

/**
 * Drop everything that hangs off a capability the grant does not hold: the
 * parameters of `http` / `exec` / `paths` / `ssh` / `secrets`, refining
 * capabilities whose parents are all gone, and the unsandboxed flag when no
 * program capability is left or the system has a sandbox (`sandbox`: the
 * dialog then shows no such tick box, so it never sends one). What the
 * consent dialog sends.
 */
export function tidyGrant(g: Grant, opts: { sandbox?: boolean } = {}): Grant {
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
    exec_network_programs: has('exec-network') ? g.exec_network_programs : [],
    paths: has('paths') ? g.paths : [],
    ssh_hosts: has('ssh') ? g.ssh_hosts : [],
    secrets: has('secrets') ? g.secrets : [],
    concurrency: g.concurrency ?? null,
    deadline_secs: g.deadline_secs ?? null,
    allow_unsandboxed: exec && g.allow_unsandboxed && !opts.sandbox,
  }
}

/** Suffix for a capability requested only so hooks receive event details. */
export const HOOKS_ONLY_NOTE = '(only to receive event details; it cannot use them)'
/**
 * One-line warnings for the requests that amount to broad access. The
 * consent dialog leaves each unticked by default and shows its warning;
 * the keys name its `consent-broad-<key>` test ids.
 */
export const BROAD_WARNING = {
  host: 'Broad: lets it reach any internet or local address.',
  'host-suffix': 'Broad: covers every site under a whole top-level domain.',
  lan: 'Broad: lets it reach every device on your local network (router, printers, other computers).',
  'exec.any': 'Broad: lets it run any program on this computer.',
  'exec-home-read':
    'Broad: its programs can read every file in your home folder, keys and passwords included.',
  'exec-network': 'Broad: its programs can connect to any internet or local address.',
  path: 'Broad: covers your whole home folder, or more.',
  ssh: 'Broad: lets it sign in over SSH to any host.',
  'ssh-suffix': 'Broad: lets it sign in over SSH to any host under a whole top-level domain.',
  unsandboxed: 'Broad: nothing limits what its programs can do on this computer.',
} as const

/** The warning key of a broad host pattern (`undefined`: not broad). */
export function broadHostKey(pattern: string, ssh = false): keyof typeof BROAD_WARNING | undefined {
  if (!isBroadHost(pattern)) return undefined
  if (pattern.trim() === '*') return ssh ? 'ssh' : 'host'
  return ssh ? 'ssh-suffix' : 'host-suffix'
}

/** Capabilities that are broad on their own. */
const BROAD_CAPABILITIES = ['exec.any', 'exec-home-read', 'exec-network'] as const

/**
 * Whether a capability is broad. `exec-network` is broad only when the
 * request names no programs (`exec_network_programs`): then every program
 * may connect.
 */
export function isBroadCapability(
  id: string,
  request?: Pick<Grant, 'exec_network_programs'> | null,
): id is (typeof BROAD_CAPABILITIES)[number] {
  if (id === 'exec-network' && (request?.exec_network_programs?.length ?? 0) > 0) return false
  return (BROAD_CAPABILITIES as readonly string[]).includes(id)
}

/**
 * Absolute prefixes that hold every home directory (Linux, macOS, root's
 * home), so a path grant at or above them reaches the home folder. The UI
 * cannot know the server's home directory; these and `/` stand for it.
 */
const HOME_ANCESTORS = ['/', '/home', '/Users', '/root']

/**
 * Whether a path prefix is at or above the home directory: `~`, `~/`, `/`,
 * or an absolute prefix that holds home directories (`/home`, `/Users`,
 * `/root`). Such a grant covers the whole home folder.
 */
export function isBroadPath(prefix: string): boolean {
  const p = prefix.trim()
  if (p === '~' || /^~\/+$/.test(p)) return true
  if (!p.startsWith('/')) return false
  const bare = p.replace(/\/+$/, '') || '/'
  return HOME_ANCESTORS.includes(bare)
}

/** What the previous version asked for and was granted (an update's starting point). */
export interface PreviousDecision {
  request: Grant
  grant: Grant
}

/**
 * The selection a consent opens with.
 *
 * A first consent: everything requested except the broad items (network or
 * SSH host `*` or a whole top-level domain such as `*.com`, `lan`,
 * `exec.any`, `exec-home-read`, `exec-network` without named programs, a
 * path at or above the home directory, unsandboxed).
 *
 * An update (`previous`): item by item, what the previous version already
 * asked for keeps the operator's decision (ticked if granted, unticked if
 * not), and only items new in this request take the first-consent default.
 * Broad items that never carry over (`lan` aside) start unticked even when
 * granted before: the operator ticks each one again, as the server never
 * carries a broad grant over to new bytes.
 */
export function consentDefaults(request: Grant, previous?: PreviousDecision | null): Grant {
  const first: Grant = {
    ...request,
    capabilities: request.capabilities.filter((c) => !isBroadCapability(c, request)),
    network: {
      ...request.network,
      hosts: request.network.hosts.filter((h) => !isBroadHost(h)),
      lan: false,
    },
    paths: request.paths.filter((p) => !isBroadPath(p.prefix)),
    ssh_hosts: request.ssh_hosts.filter((h) => !isBroadHost(h)),
    concurrency: null,
    deadline_secs: null,
    allow_unsandboxed: false,
  }
  if (!previous) return first
  const { request: pr, grant: pg } = previous
  /** Asked before: as decided then; new: the first-consent default. */
  const keep = <T>(
    items: T[],
    askedBefore: (x: T) => boolean,
    grantedBefore: (x: T) => boolean,
    byDefault: (x: T) => boolean,
    neverCarried: (x: T) => boolean = () => false,
  ) => items.filter((x) => !neverCarried(x) && (askedBefore(x) ? grantedBefore(x) : byDefault(x)))
  const inList = (list: string[]) => (x: string) => list.includes(x)
  const hostIn = (list: string[]) => (h: string) => list.some((o) => hostWithin(h, o))
  const n = request.network
  const paths: PathGrant[] = []
  for (const p of request.paths) {
    if (isBroadPath(p.prefix)) continue
    if (!pathWithin(p, pr.paths)) {
      if (first.paths.some((x) => x.prefix === p.prefix)) paths.push({ ...p })
      continue
    }
    const had = pg.paths.find((o) => prefixWithin(p.prefix, o.prefix))
    if (had)
      paths.push({ prefix: p.prefix, mode: modeWithin(had.mode, p.mode) ? had.mode : p.mode })
  }
  return {
    ...request,
    capabilities: keep(
      request.capabilities,
      inList(pr.capabilities),
      inList(pg.capabilities),
      inList(first.capabilities),
      (c) => isBroadCapability(c, request),
    ),
    network: {
      hosts: keep(
        n.hosts,
        hostIn(pr.network.hosts),
        hostIn(pg.network.hosts),
        inList(first.network.hosts),
        isBroadHost,
      ),
      origin_settings: keep(
        n.origin_settings,
        inList(pr.network.origin_settings),
        inList(pg.network.origin_settings),
        () => true,
      ),
      origin_list_settings: keep(
        n.origin_list_settings,
        inList(pr.network.origin_list_settings),
        inList(pg.network.origin_list_settings),
        () => true,
      ),
      loopback: n.loopback && (pr.network.loopback ? pg.network.loopback : true),
      lan: n.lan && (pr.network.lan ? pg.network.lan : false),
    },
    exec_programs: keep(
      request.exec_programs,
      inList(pr.exec_programs),
      inList(pg.exec_programs),
      () => true,
    ),
    exec_network_programs: keep(
      request.exec_network_programs,
      inList(pr.exec_network_programs),
      inList(pg.exec_network_programs),
      () => true,
    ),
    paths,
    ssh_hosts: keep(
      request.ssh_hosts,
      hostIn(pr.ssh_hosts),
      hostIn(pg.ssh_hosts),
      inList(first.ssh_hosts),
      isBroadHost,
    ),
    secrets: keep(request.secrets, inList(pr.secrets), inList(pg.secrets), () => true),
    // The operator's two limits are kept as set, across updates (as the
    // server does); they are changed in Settings → Plugins.
    concurrency: pg.concurrency ?? null,
    deadline_secs: pg.deadline_secs ?? null,
    allow_unsandboxed: false,
  }
}

/**
 * The broad items `grant` holds that never carry over to a new version, in
 * plain words (empty: none). `request` decides whether `exec-network` is
 * broad (no named programs).
 */
export function broadItemsText(grant: Grant, request: Grant): string[] {
  const host = (h: string) => (h.trim() === '*' ? 'any address' : hostText(h))
  return [
    ...grant.capabilities
      .filter((c) => isBroadCapability(c, request))
      .map((c) => capabilityText(c).title),
    ...grant.network.hosts.filter(isBroadHost).map((h) => `Internet: ${host(h)}`),
    ...grant.paths.filter((p) => isBroadPath(p.prefix)).map((p) => `Path: ${p.prefix}`),
    ...grant.ssh_hosts
      .filter(isBroadHost)
      .map((h) => `SSH: ${h.trim() === '*' ? 'any host' : hostText(h)}`),
    ...(grant.allow_unsandboxed ? ['Unsandboxed: full access'] : []),
  ]
}

/** Longest plugin description the consent dialog shows. */
export const PLUGIN_DESCRIPTION_MAX = 300
/** Longest plugin name the consent dialog shows. */
export const PLUGIN_NAME_MAX = 64

/**
 * Text a plugin wrote about itself, made safe to show next to Peckboard's
 * own: control and bidirectional-override characters removed (they could
 * reorder or hide what follows), whitespace collapsed, at most `max`
 * characters (an ellipsis marks a cut).
 */
export function pluginText(s: string | null | undefined, max: number): string {
  const hidden = (cp: number) =>
    cp <= 0x1f ||
    (cp >= 0x7f && cp <= 0x9f) ||
    cp === 0x61c ||
    (cp >= 0x200b && cp <= 0x200f) ||
    (cp >= 0x2028 && cp <= 0x202e) ||
    (cp >= 0x2060 && cp <= 0x2069) ||
    cp === 0xfeff
  const clean = Array.from(s ?? '')
    .map((ch) => (hidden(ch.codePointAt(0) ?? 0) ? ' ' : ch))
    .join('')
    .replace(/\s+/g, ' ')
    .trim()
  const chars = Array.from(clean)
  return chars.length > max
    ? `${chars
        .slice(0, max - 1)
        .join('')
        .trimEnd()}…`
    : clean
}

/**
 * "Programs that may connect: curl, git (and any program they start)"
 * (empty list: none named). The network passes to child programs: a git
 * alias, `ssh -o ProxyCommand` or `make` can start one that connects.
 */
export function networkProgramsText(programs: string[]): string {
  return `Programs that may connect: ${programs.join(', ')} (and any program they start)`
}

/** Each item of a grant (or difference) as one plain-words line. */
export function grantItemsText(g: Grant): string[] {
  const host = (h: string) => (h === '*' ? 'any address' : h)
  return [
    ...sortCapabilities(g.capabilities).map((c) => capabilityText(c).title),
    ...g.network.hosts.map((h) => `Internet: ${host(h)}`),
    ...g.network.origin_settings.map((s) => `Internet: the address in its setting ${s}`),
    ...g.network.origin_list_settings.map(
      (s) => `Internet: the addresses listed in its setting ${s}`,
    ),
    ...(g.network.loopback ? ['Internet: this computer (localhost)'] : []),
    ...(g.network.lan ? ['Internet: your local network'] : []),
    ...g.exec_programs.map((p) => `Program: ${p}`),
    ...g.exec_network_programs.map((p) => `Program that may connect: ${p}`),
    ...g.paths.map((p) => `Path: ${p.prefix} (${PATH_MODE_TEXT[p.mode].toLowerCase()})`),
    ...g.ssh_hosts.map((h) => `SSH: ${h === '*' ? 'any host' : h}`),
    ...g.secrets.map((s) => `Secret setting: ${s}`),
  ]
}

/**
 * What an approved plugin asked for but was not granted, or `null` when it
 * runs with everything it asked for (or is not approved).
 */
export function reducedAccess(p: {
  status: string
  request?: Partial<Grant> | null
  grant?: Partial<Grant> | null
}): Grant | null {
  if (p.status !== 'approved' || !p.request || !p.grant) return null
  const diff = grantDifference(normalizeGrant(p.request), normalizeGrant(p.grant))
  return isGrantEmpty(diff) ? null : diff
}

/** Parse an error body (`{error}`) or fall back to the status. */
async function failure(res: Response): Promise<Error> {
  const body = (await res.json().catch(() => null)) as { error?: unknown } | null
  return new Error(typeof body?.error === 'string' ? body.error : `HTTP ${res.status}`)
}

/** The component a decision is for, as the consent screen showed it. */
export interface Reviewed {
  sha256: string
  version: string
}

/**
 * The installed component changed while the consent screen was open (an
 * upgrade or reinstall landed): the server refused the decision (409). The
 * caller reloads the plugin and shows its new request.
 */
export class ComponentChangedError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'ComponentChangedError'
  }
}

/**
 * Record the operator's decision: `grant` with the (possibly narrowed)
 * grant, or `deny`, for the component the operator `reviewed` (its SHA-256
 * and version bind the decision to those bytes). The plugin starts or stops
 * at once. Throws [`ComponentChangedError`] when the component changed, and
 * the server's error for any other refusal (the caller keeps its screen open).
 */
export async function recordGrant(
  pluginId: string,
  decision: 'grant' | 'deny',
  reviewed: Reviewed,
  grant?: Grant,
): Promise<void> {
  const res = await authedFetch(`/api/plugins/${encodeURIComponent(pluginId)}/grants`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      decision,
      sha256: reviewed.sha256,
      version: reviewed.version,
      ...(decision === 'grant' && grant ? { grant } : {}),
    }),
  })
  if (res.status === 409) {
    const err = await failure(res)
    throw new ComponentChangedError(err.message)
  }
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

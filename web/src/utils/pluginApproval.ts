import { authedFetch } from '../store/auth'
import type { McpOauthConfig } from './mcpServers'
import type { Declarations, ExecEnforcement, Grant } from './pluginCapabilities'

/** How settled a plugin is, from its manifest or registry entry. */
export type PluginStability = 'stable' | 'experimental'

/** Hover/accessible text for the "Experimental" badge. */
export const EXPERIMENTAL_PLUGIN_TITLE = 'This plugin is experimental and may change or break'

/** Host-side usage counters and instance-pool state for one plugin. */
export interface WasmPluginStats {
  calls: number
  errors: number
  /** Most calls this plugin may run at once (its instance pool size). */
  pool_size: number
  /** Instances alive now, idle or in a call. */
  instances_live: number
  /** Instances in a call now. */
  instances_busy: number
  /** Instances started since the plugin started (a timed-out or trapped
   *  instance is replaced by a new one). */
  instances_created: number
  /** Total wall-clock time spent in calls, milliseconds. */
  busy_ms: number
  /** Most recent call's duration, milliseconds. */
  last_call_ms?: number | null
  /** RFC3339 completion time of the most recent call. */
  last_call_at?: string | null
  /** Component size on disk. */
  component_bytes: number
}

/**
 * A plugin's two operator-adjustable limits, from `/api/plugins`. The
 * `set_*` values are the operator's own (`null`: not set, the default
 * applies).
 */
export interface PluginLimits {
  /** In force now. */
  calls_at_once: number
  call_deadline_secs: number
  /** What applies when the operator sets nothing. */
  default_calls_at_once: number
  default_call_deadline_secs: number
  /** What the plugin's manifest asks for. */
  plugin_calls_at_once: number
  plugin_call_deadline_secs: number
  set_calls_at_once: number | null
  set_call_deadline_secs: number | null
  max_calls_at_once: number
  max_call_deadline_secs: number
}

/** Where a plugin stands, from `/api/plugins`. */
export type WasmPluginStatus = 'pending' | 'approved' | 'update_pending' | 'denied' | 'legacy'

/** An installed component plugin, from `/api/plugins` (`wasm_plugins[]`). */
export interface WasmPlugin {
  name: string
  description: string
  version: string
  /**
   * SHA-256 of the installed component. A decision posts it back: the
   * server refuses (409) a decision for bytes other than the ones shown.
   */
  sha256: string
  repository: string
  hooks: string[]
  /** Capability ids the manifest requests. */
  permissions: string[]
  /** Capability ids granted (empty unless approved). */
  granted?: string[]
  status: WasmPluginStatus
  /** Everything the manifest requests, with parameters. */
  request?: Grant | null
  /** The grant in force (`approved` only). */
  grant?: Grant | null
  /** `update_pending`: the grant of the previous version. */
  previous_grant?: Grant | null
  /**
   * `update_pending`: everything the previous version requested (the
   * request the previous grant was decided on). "New" is `request` minus
   * this; absent for a grant made before Peckboard recorded it.
   */
  previous_request?: Grant | null
  /** `update_pending`: the previous version's declarations. */
  previous_declarations?: Declarations | null
  declarations?: Declarations | null
  /** Present when it asks to run programs: what this system enforces. */
  enforcement?: ExecEnforcement | null
  /** Ships inside Peckboard with a built-in grant. */
  embedded?: boolean
  /** Manifest-declared settings schema (may be empty) — same shape as a
   *  built-in plugin's, rendered by the shared settings form. */
  settings_schema?: { fields: { key: string }[] }
  error?: string | null
  /** Manifest-declared maturity; absent means stable. */
  stability?: PluginStability
  stats?: WasmPluginStats | null
  /** Operator-adjustable limits; absent for legacy entries. */
  limits?: PluginLimits | null
}

/**
 * Uninstall an installed plugin by id (or remove a legacy file): shuts it
 * down, deletes its component, and clears its grant + settings server-side.
 */
export function uninstallPlugin(pluginId: string): Promise<Response> {
  return authedFetch(`/api/plugins/${encodeURIComponent(pluginId)}`, {
    method: 'DELETE',
  })
}

/**
 * Set a plugin's two limits (`null`: back to the default). The plugin
 * restarts with them. Returns the updated plugin; throws the server's error.
 */
export async function setPluginLimits(
  pluginId: string,
  limits: { calls_at_once: number | null; call_deadline_secs: number | null },
): Promise<WasmPlugin> {
  const res = await authedFetch(`/api/plugins/${encodeURIComponent(pluginId)}/limits`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(limits),
  })
  const body = (await res.json().catch(() => null)) as {
    plugin?: WasmPlugin
    error?: unknown
  } | null
  if (!res.ok || !body?.plugin)
    throw new Error(typeof body?.error === 'string' ? body.error : `HTTP ${res.status}`)
  return body.plugin
}
export interface RegistryPlugin {
  id: string
  name: string
  description: string
  author: string
  /** Package type supplied by the registry. Older WASM entries omit it. */
  kind?: 'wasm' | 'crate' | 'provider'
  homepage?: string | null
  version: string
  hooks: string[]
  /**
   * Capabilities the publisher declares for this entry (registry v2
   * `capabilities`), shown BEFORE the download. Advisory — the authoritative
   * request is the manifest read from the verified component.
   */
  permissions?: string[]
  /** Freeform discovery tags from the registry entry. */
  tags?: string[]
  /** Curated category (e.g. dev-tools, infrastructure). */
  category?: string | null
  /** Resolved URL of the repository this entry came from. */
  repository: string
  /** Operator-facing label of that repository (slug or URL). */
  repository_label: string
  /** Whether a plugin with this id is already loaded in this instance. */
  installed: boolean
  /** Approval state of the loaded copy — an install is inert until approved. */
  installed_status?: WasmPlugin['status'] | null
  /** Permissions the loaded manifest actually requests, once installed. */
  installed_permissions?: string[] | null
  /** Version of the loaded plugin, when installed (for the upgrade delta). */
  installed_version?: string | null
  /** Whether the active implementation shipped with Peckboard. */
  installed_bundled?: boolean
  /** Active provider's rollback target, either a release version or "bundled". */
  previous_version?: string | null
  /** Minimum Peckboard version this entry declares, if any. */
  min_peckboard?: string | null
  /** Whether the running Peckboard satisfies `min_peckboard`. */
  compatible?: boolean
  /** Installed AND the registry version is strictly newer than what's loaded. */
  upgrade_available?: boolean
  /** Publisher-declared maturity; absent means stable. */
  stability?: PluginStability
}

/** An MCP server template from the registry (one-click add — nothing is downloaded). */
export interface RegistryMcpServer {
  id: string
  name: string
  description: string
  author: string
  homepage?: string | null
  transport: 'stdio' | 'http' | 'sse'
  command: string
  args: string[]
  env: { key: string; value: string }[]
  url: string
  headers: { key: string; value: string }[]
  /** OAuth sign-in template; present (even empty) ⇒ the server signs in with OAuth. */
  oauth?: McpOauthConfig | null
  /** Preset URL choices (regions/variants) shown as a dropdown on add. */
  url_options?: { label: string; url: string }[]
  setup_note?: string | null
  /** Human install steps for the host binary (stdio transport). */
  install?: string[]
  tags?: string[]
  category?: string | null
  repository: string
  repository_label: string
  min_peckboard?: string | null
  compatible?: boolean
}
/** One configured registry repository plus its reachability this fetch. */
export interface RegistryRepo {
  url: string
  label: string
  /** Whether this repository can be removed (the env override can't). */
  removable: boolean
  /** Whether its registry-v2.json fetched successfully. */
  ok: boolean
  /** It serves only an old-format index (or its old URL is gone). */
  old_format?: boolean
  error?: string
}

/** The aggregate registry response powering both tabs. */
export interface RegistryData {
  repositories: RegistryRepo[]
  plugins: RegistryPlugin[]
  mcp_servers: RegistryMcpServer[]
  /** The running Peckboard version, for "needs Peckboard ≥ X" messaging. */
  peckboard_version?: string
}

/** Fetch the aggregated registry across all repositories. */
export async function fetchRegistry(): Promise<RegistryData> {
  const res = await authedFetch('/api/plugins/registry')
  if (!res.ok) {
    const body = (await res.json().catch(() => null)) as { error?: string } | null
    throw new Error(body?.error ?? `HTTP ${res.status}`)
  }
  const data = (await res.json()) as Partial<RegistryData>
  return {
    repositories: data.repositories ?? [],
    plugins: data.plugins ?? [],
    mcp_servers: data.mcp_servers ?? [],
    peckboard_version: data.peckboard_version,
  }
}

/** Add a registry repository (an `owner/repo` slug or an https URL). */
export function addRepository(repository: string): Promise<Response> {
  return authedFetch('/api/plugins/repositories', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ repository }),
  })
}

/** Remove a registry repository by its resolved URL. */
export function removeRepository(url: string): Promise<Response> {
  return authedFetch('/api/plugins/repositories', {
    method: 'DELETE',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ url }),
  })
}

/**
 * Install or upgrade a plugin from the registry. Without `repository` the
 * server searches every configured repository (a legacy plugin's update).
 */
export function installRegistryPlugin(id: string, repository?: string): Promise<Response> {
  return authedFetch('/api/plugins/registry/install', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(repository ? { id, repository } : { id }),
  })
}

export function rollbackProvider(id: string): Promise<Response> {
  return authedFetch(`/api/plugins/${encodeURIComponent(id)}/rollback`, { method: 'POST' })
}

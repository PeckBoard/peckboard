import { useCallback, useEffect, useId, useState, type ChangeEvent } from 'react'
import { authedFetch, useAuthStore } from '../store/auth'
import { usePluginConsentStore } from '../store/pluginConsent'
import Modal from './Modal'
import PluginPanelModal from './PluginPanelModal'
import PluginAuditModal from './PluginAuditModal'
import ConfirmDialog from './ConfirmDialog'
import CapabilityList, { HookIds } from './CapabilityList'
import ExperimentalBadge from './ExperimentalBadge'
import PluginSettingsForm from './PluginSettingsForm'
import FieldError from './FieldError'
import {
  installRegistryPlugin,
  setPluginLimits,
  uninstallPlugin,
  type PluginLimits,
  type WasmPlugin,
  type WasmPluginStats,
} from '../utils/pluginApproval'
import { grantItemsText, recordGrant, reducedAccess } from '../utils/pluginCapabilities'

interface Permission {
  id: string
  label: string
  description: string
}

interface PluginStatus {
  kind: 'active' | 'init_failed'
  message?: string | null
}

interface SettingField {
  key: string
}

interface PluginEntry {
  id: string
  display_name: string
  description: string
  version: string
  author: string
  built_in: boolean
  permissions: Permission[]
  status: PluginStatus
  enabled: boolean
  settings_schema: { fields: SettingField[] }
}

/**
 * A UI panel a loaded WASM plugin contributes, surfaced in the
 * `/api/plugins` catalog. Opening one embeds the plugin-served page
 * (`path`, always a `/plugin-api/*` route) in a sandboxed iframe.
 */
interface UiPanel {
  plugin: string
  id: string
  title: string
  path: string
  /** The plugin's manifest asks for `ui.popups`. */
  popups?: boolean
}

/**
 * The first sentence of a plugin description, for the compact list rows.
 * Falls back to the whole text when it has no sentence punctuation; the
 * row additionally clamps to one line in CSS.
 */
function firstSentence(text: string): string {
  const m = text.match(/^[^.!?]*[.!?]/)
  return (m ? m[0] : text).trim()
}

/**
 * Lists every plugin (installed WASM + built-in) as a compact row: name,
 * status badge, one-sentence summary, and — for installed plugins — a
 * Remove button. Clicking a row opens a details modal with the full
 * controls. A plugin that declares settings gets its settings form right
 * in that modal — the one place plugin configuration is edited.
 * Settings → Plugin Settings.
 */
export default function PluginsSection({ onBrowseRegistry }: { onBrowseRegistry?: () => void }) {
  const [plugins, setPlugins] = useState<PluginEntry[] | null>(null)
  const [panels, setPanels] = useState<UiPanel[]>([])
  const [wasmPlugins, setWasmPlugins] = useState<WasmPlugin[]>([])
  const [error, setError] = useState<string | null>(null)

  const load = useCallback((signal?: { cancelled: boolean }) => {
    authedFetch('/api/plugins')
      .then((res) => (res.ok ? res.json() : Promise.reject(new Error(`HTTP ${res.status}`))))
      .then(
        (data: { plugins: PluginEntry[]; ui_panels?: UiPanel[]; wasm_plugins?: WasmPlugin[] }) => {
          if (signal?.cancelled) return
          setPlugins(data.plugins)
          setPanels(data.ui_panels ?? [])
          setWasmPlugins(data.wasm_plugins ?? [])
        },
      )
      .catch((e: Error) => {
        if (!signal?.cancelled) setError(e.message)
      })
  }, [])

  useEffect(() => {
    const signal = { cancelled: false }
    load(signal)
    // A decision anywhere re-broadcasts; refresh so status badges stay live.
    const onApproval = () => load()
    window.addEventListener('peckboard:plugin-approval', onApproval)
    return () => {
      signal.cancelled = true
      window.removeEventListener('peckboard:plugin-approval', onApproval)
    }
  }, [load])

  return (
    <section className="plugins-section" data-testid="plugins-section">
      {onBrowseRegistry && (
        <div className="plugins-toolbar">
          <button
            type="button"
            className="plugin-panel-open"
            data-testid="browse-plugins"
            onClick={onBrowseRegistry}
          >
            Browse plugins…
          </button>
        </div>
      )}
      {error && <p className="settings-loading">Failed to load plugins: {error}</p>}
      {!error && plugins === null && <p className="settings-loading">Loading plugins…</p>}
      {wasmPlugins.length > 0 && (
        <WasmPluginList
          plugins={wasmPlugins}
          panels={panels}
          onDecided={() => load()}
          onUpdated={(u) => setWasmPlugins((list) => list.map((p) => (p.name === u.name ? u : p)))}
        />
      )}
      {plugins && plugins.length === 0 && wasmPlugins.length === 0 && (
        <p className="settings-loading">No plugins installed.</p>
      )}
      {plugins && plugins.length > 0 && (
        <div className="plugins-list">
          <div className="plugin-panels-title">Bundled</div>
          <ul className="wasm-plugins-list">
            {plugins.map((p) => (
              <PluginCard key={p.id} plugin={p} onRemoved={() => load()} />
            ))}
          </ul>
        </div>
      )}
    </section>
  )
}
const STATUS_LABEL: Record<WasmPlugin['status'], string> = {
  approved: 'Approved',
  pending: 'Awaiting approval',
  update_pending: 'Update awaits approval',
  denied: 'Denied',
  legacy: 'Needs update',
}

function badgeFor(status: WasmPlugin['status']) {
  return (
    <span className={`plugin-badge plugin-badge--${status}`}>{STATUS_LABEL[status] ?? status}</span>
  )
}

/**
 * "Running with reduced permissions": an approved plugin whose grant is
 * narrower than its request. The title lists what was not granted.
 */
function ReducedBadge({ plugin, testId }: { plugin: WasmPlugin; testId: string }) {
  const missing = reducedAccess(plugin)
  if (!missing) return null
  return (
    <span
      className="plugin-badge plugin-badge--reduced"
      data-testid={testId}
      title={`Not granted: ${grantItemsText(missing).join('; ')}`}
    >
      Running with reduced permissions
    </span>
  )
}

/** Details-modal list of what an approved plugin asked for but was not granted. */
function NotGranted({ plugin }: { plugin: WasmPlugin }) {
  const missing = reducedAccess(plugin)
  if (!missing) return null
  return (
    <div className="plugin-permissions" data-testid={`plugin-not-granted-${plugin.name}`}>
      <div className="plugin-section-title">Asked for but Not Granted</div>
      <ul className="plugin-not-granted-list">
        {grantItemsText(missing).map((t) => (
          <li key={t}>{t}</li>
        ))}
      </ul>
    </div>
  )
}

/** A provider (a bundled crate that registers an AI provider). */
function isProvider(p: PluginEntry): boolean {
  return p.permissions.some((perm) => perm.id === 'register_provider')
}

/**
 * Compact rows for every installed component plugin: name, status badge,
 * one-line summary, usage chips, Remove. A legacy row (built for the old
 * runtime) carries one-click Update instead: install the new version from
 * the registry and open consent. Details (capabilities, hooks, pages,
 * settings, activity) and Review access / Deny / Audit log live in the
 * row's details modal; the decision itself is the consent dialog
 * (`PluginConsentHost`, opened through `usePluginConsentStore`).
 */
function WasmPluginList({
  plugins,
  panels,
  onDecided,
  onUpdated,
}: {
  plugins: WasmPlugin[]
  panels: UiPanel[]
  onDecided: () => void
  /** The server answered with a changed plugin (its limits were saved). */
  onUpdated: (plugin: WasmPlugin) => void
}) {
  const isAdmin = useAuthStore((s) => s.user?.role === 'admin')
  const openConsent = usePluginConsentStore((s) => s.open)
  const [busy, setBusy] = useState<string | null>(null)
  const [confirmRemove, setConfirmRemove] = useState<string | null>(null)
  const [detailsId, setDetailsId] = useState<string | null>(null)
  const [auditFor, setAuditFor] = useState<string | null>(null)
  // A refused deny/remove/update parks its reason here and leaves the
  // details modal open, so the operator can't mistake a 4xx/5xx for a
  // decision that took effect.
  const [error, setError] = useState<string | null>(null)
  // Live copy: the catalog refetches after every decision.
  const detailsFor = plugins.find((p) => p.name === detailsId) ?? null

  const run = async (
    pluginId: string,
    call: () => Promise<unknown>,
    verb: string,
    keepOpen = false,
  ) => {
    setBusy(pluginId)
    setError(null)
    try {
      await call()
      onDecided()
      if (!keepOpen) setDetailsId(null)
    } catch (e) {
      const detail = e instanceof Error ? e.message : 'network error'
      setError(`Could not ${verb} “${pluginId}”: ${detail}`)
    } finally {
      setBusy(null)
    }
  }
  const expectOk = async (res: Response): Promise<Response> => {
    if (!res.ok) {
      const body = (await res.json().catch(() => null)) as { error?: unknown } | null
      throw new Error(typeof body?.error === 'string' ? body.error : `HTTP ${res.status}`)
    }
    return res
  }

  /** Dismiss the details modal, dropping any error it was showing. */
  const closeDetails = () => {
    setDetailsId(null)
    setError(null)
  }
  const review = (pluginId: string) => {
    setDetailsId(null)
    setError(null)
    openConsent(pluginId)
  }
  const deny = (p: WasmPlugin) => {
    void run(
      p.name,
      () => recordGrant(p.name, 'deny', { sha256: p.sha256, version: p.version }),
      'deny',
      true,
    )
  }
  const remove = (pluginId: string) => {
    setConfirmRemove(null)
    void run(pluginId, async () => expectOk(await uninstallPlugin(pluginId)), 'remove')
  }
  /** Legacy plugin: install the new version, then ask for consent. */
  const update = (pluginId: string) => {
    void run(
      pluginId,
      async () => {
        const res = await expectOk(await installRegistryPlugin(pluginId))
        const body = (await res.json().catch(() => null)) as {
          plugin?: { name?: string }
        } | null
        openConsent(body?.plugin?.name ?? pluginId)
      },
      'update',
    )
  }

  return (
    <div className="wasm-plugins" data-testid="wasm-plugins">
      <div className="plugin-panels-title">Installed Plugins</div>
      {error && !detailsFor && (
        <p className="plugin-card-error" role="alert" data-testid="wasm-plugin-error">
          {error}
        </p>
      )}
      <ul className="wasm-plugins-list">
        {plugins.map((p) => (
          <li
            key={p.name}
            className={`wasm-plugin-row plugin-row${p.status === 'legacy' ? ' plugin-row--legacy' : ''}`}
            data-testid={`wasm-plugin-${p.name}`}
            data-status={p.status}
          >
            <button
              type="button"
              className="plugin-row-body"
              data-testid={`wasm-plugin-open-${p.name}`}
              onClick={() => setDetailsId(p.name)}
            >
              <span className="wasm-plugin-name">{p.name}</span>
              <ExperimentalBadge
                stability={p.stability}
                testId={`wasm-plugin-experimental-${p.name}`}
              />
              {badgeFor(p.status)}
              <ReducedBadge plugin={p} testId={`plugin-reduced-${p.name}`} />
              <span className="plugin-row-summary">{firstSentence(p.description)}</span>
              {p.stats && p.status !== 'legacy' && <PluginUsageChips stats={p.stats} />}
            </button>
            {isAdmin && p.status === 'legacy' && (
              <button
                type="button"
                className="plugin-approval-approve plugin-row-action"
                data-testid={`wasm-plugin-update-${p.name}`}
                disabled={busy === p.name}
                onClick={() => update(p.name)}
              >
                {busy === p.name ? 'Updating…' : 'Update'}
              </button>
            )}
            {isAdmin && !p.embedded && (
              <button
                type="button"
                className="plugin-approval-remove plugin-row-action"
                data-testid={`wasm-plugin-remove-${p.name}`}
                disabled={busy === p.name}
                onClick={() => setConfirmRemove(p.name)}
              >
                Remove
              </button>
            )}
          </li>
        ))}
      </ul>
      {detailsFor && (
        <Modal
          onClose={() => closeDetails()}
          className="plugin-details-modal"
          maxWidth={560}
          data-testid={`plugin-details-${detailsFor.name}`}
        >
          <header className="plugin-details-head">
            <h2>{detailsFor.name}</h2>
            <ExperimentalBadge stability={detailsFor.stability} />
            {badgeFor(detailsFor.status)}
            <ReducedBadge
              plugin={detailsFor}
              testId={`plugin-details-reduced-${detailsFor.name}`}
            />
          </header>
          <div className="plugin-card-meta">
            {detailsFor.version && <span>v{detailsFor.version}</span>}
            {detailsFor.embedded && (
              <>
                <span>·</span>
                <span className="plugin-card-meta-builtin">Ships with Peckboard</span>
              </>
            )}
            {detailsFor.repository && (
              <>
                <span>·</span>
                <SourceRepo repository={detailsFor.repository} />
              </>
            )}
          </div>
          <p className="plugin-card-description">{detailsFor.description}</p>
          {detailsFor.status === 'legacy' && (
            <p className="registry-setup-note" data-testid="plugin-legacy-note">
              Built for the old plugin system, so it no longer runs. Update installs the new version
              from the registry; you then choose what it may do. Its settings and data are kept.
            </p>
          )}
          {detailsFor.error && <p className="plugin-card-error">{detailsFor.error}</p>}
          <CapabilityList
            capabilities={
              detailsFor.status === 'approved' ? (detailsFor.granted ?? []) : detailsFor.permissions
            }
            title={detailsFor.status === 'approved' ? 'Allowed' : 'Asks for'}
            testId="plugin-details-capabilities"
            hooksOnly={detailsFor.declarations?.hooks_only}
            networkPrograms={
              (detailsFor.status === 'approved' ? detailsFor.grant : detailsFor.request)
                ?.exec_network_programs
            }
          />
          <NotGranted plugin={detailsFor} />
          <HookIds hooks={detailsFor.hooks} title="Hooks" />
          {detailsFor.status !== 'legacy' && <PluginUsageBlock stats={detailsFor.stats} />}
          {detailsFor.status === 'approved' && detailsFor.limits && !detailsFor.embedded && (
            <PluginLimitsBlock
              key={detailsFor.name}
              pluginId={detailsFor.name}
              limits={detailsFor.limits}
              isAdmin={isAdmin}
              onSaved={onUpdated}
            />
          )}
          <PluginPanelList panels={panels.filter((panel) => panel.plugin === detailsFor.name)} />
          {detailsFor.status === 'approved' &&
            (detailsFor.settings_schema?.fields?.length ?? 0) > 0 && (
              <div
                className="plugin-details-settings"
                data-testid={`plugin-settings-entry-${detailsFor.name}`}
              >
                <div className="plugin-section-title">Settings</div>
                <PluginSettingsForm pluginId={detailsFor.name} />
              </div>
            )}
          {error && (
            <p className="plugin-card-error" role="alert" data-testid="plugin-details-error">
              {error}
            </p>
          )}
          <div className="form-actions plugin-details-actions">
            {isAdmin && detailsFor.status === 'legacy' && (
              <button
                type="button"
                className="plugin-approval-approve"
                data-testid={`wasm-plugin-update-details-${detailsFor.name}`}
                disabled={busy === detailsFor.name}
                onClick={() => update(detailsFor.name)}
              >
                {busy === detailsFor.name ? 'Updating…' : 'Update'}
              </button>
            )}
            {isAdmin && !detailsFor.embedded && detailsFor.status !== 'legacy' && (
              <button
                type="button"
                className="plugin-approval-approve"
                data-testid={`wasm-plugin-approve-${detailsFor.name}`}
                disabled={busy === detailsFor.name}
                onClick={() => review(detailsFor.name)}
              >
                {detailsFor.status === 'approved' ? 'Change access…' : 'Review access…'}
              </button>
            )}
            {isAdmin &&
              !detailsFor.embedded &&
              (detailsFor.status === 'approved' ||
                detailsFor.status === 'pending' ||
                detailsFor.status === 'update_pending') && (
                <button
                  type="button"
                  className="plugin-approval-deny"
                  data-testid={`wasm-plugin-deny-${detailsFor.name}`}
                  disabled={busy === detailsFor.name}
                  onClick={() => deny(detailsFor)}
                >
                  {detailsFor.status === 'approved' ? 'Revoke' : 'Deny'}
                </button>
              )}
            {isAdmin && detailsFor.status !== 'legacy' && (
              <button
                type="button"
                className="btn-secondary"
                data-testid={`wasm-plugin-audit-${detailsFor.name}`}
                onClick={() => setAuditFor(detailsFor.name)}
              >
                Audit log
              </button>
            )}
            <button type="button" className="btn-secondary" onClick={() => closeDetails()}>
              Close
            </button>
          </div>
        </Modal>
      )}
      {auditFor && <PluginAuditModal pluginId={auditFor} onClose={() => setAuditFor(null)} />}
      {confirmRemove && (
        <ConfirmDialog
          title="Remove plugin"
          message={`Remove the “${confirmRemove}” plugin? This shuts it down, deletes it from disk, and clears its grant and settings. You can reinstall it later from the registry.`}
          confirmLabel="Remove"
          danger
          onConfirm={() => remove(confirmRemove)}
          onCancel={() => setConfirmRemove(null)}
        />
      )}
    </div>
  )
}

/**
 * A plugin's source repository (a required manifest field), rendered as a
 * link to the repo when it's an http(s) URL, or plain text otherwise. The
 * label drops the scheme so it reads as `host/owner/repo`.
 */
function SourceRepo({ repository }: { repository: string }) {
  const label = repository.replace(/^https?:\/\//, '').replace(/\/+$/, '')
  if (!/^https?:\/\//.test(repository)) {
    return <span className="wasm-plugin-repo">{label}</span>
  }
  return (
    <a className="wasm-plugin-repo" href={repository} target="_blank" rel="noreferrer noopener">
      {label}
    </a>
  )
}

/** Human-readable byte size: 2.3 MB, 412 kB. */
function fmtBytes(n: number): string {
  if (n <= 0) return '—'
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} kB`
  return `${(n / (1024 * 1024)).toFixed(1)} MB`
}

/** Human-readable duration from milliseconds: 840 ms, 2.1 s, 3.5 min. */
function fmtDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`
  return `${(ms / 60_000).toFixed(1)} min`
}

/**
 * Compact per-plugin activity on the row: call count, calls running now
 * against the pool size (only while any run), and an error chip only when
 * something failed. Counters reset when the server restarts or the plugin
 * is reinstalled.
 */
function PluginUsageChips({ stats }: { stats: WasmPluginStats }) {
  return (
    <span className="wasm-plugin-usage" data-testid="wasm-plugin-usage">
      <span className="wasm-plugin-usage-chip">
        {stats.calls.toLocaleString()} {stats.calls === 1 ? 'call' : 'calls'}
      </span>
      {stats.instances_busy > 0 && (
        <span className="wasm-plugin-usage-chip wasm-plugin-usage-chip--busy">
          {stats.instances_busy}/{stats.pool_size} running
        </span>
      )}
      {stats.errors > 0 && (
        <span className="wasm-plugin-usage-chip wasm-plugin-usage-chip--errors">
          {stats.errors.toLocaleString()} {stats.errors === 1 ? 'error' : 'errors'}
        </span>
      )}
    </span>
  )
}

/**
 * Instance and call statistics for the details modal: how many calls may
 * run at once (the pool), how many instances are alive and busy now, how
 * many were started (a timed-out or failed instance is replaced), and the
 * call counters.
 */
function PluginUsageBlock({ stats }: { stats?: WasmPluginStats | null }) {
  if (!stats) return null
  const rows: [string, string][] = [
    ['Calls at once', `${stats.instances_busy} of ${stats.pool_size}`],
    ['Instances alive', stats.instances_live.toLocaleString()],
    ['Instances started', stats.instances_created.toLocaleString()],
    ['Calls', stats.calls.toLocaleString()],
    ['Errors', stats.errors.toLocaleString()],
    ['Time in calls', fmtDuration(stats.busy_ms)],
    [
      'Last call',
      stats.last_call_ms == null
        ? 'never'
        : `${fmtDuration(stats.last_call_ms)}${
            stats.last_call_at ? ` · ${new Date(stats.last_call_at).toLocaleString()}` : ''
          }`,
    ],
    ['Size', fmtBytes(stats.component_bytes)],
  ]
  return (
    <div className="plugin-usage" data-testid="plugin-usage">
      <div className="plugin-section-title" title="Counted since the server started">
        Instances and Calls
      </div>
      <dl className="plugin-usage-grid">
        {rows.map(([label, value]) => (
          <div key={label} className="plugin-usage-item">
            <dt>{label}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
    </div>
  )
}
/** A typed limit: a whole number from 1 to `max`, else `null`. */
function parseLimit(text: string, max: number): number | null {
  if (!/^\d+$/.test(text.trim())) return null
  const n = Number(text.trim())
  return n >= 1 && n <= max ? n : null
}

/**
 * The operator's two limits for an approved plugin: calls at once and the
 * time limit per call. Shows the values in force; Save stores a value equal
 * to the default as "not set" (`null`), Reset to default clears both. The
 * plugin restarts with the new limits server-side.
 */
function PluginLimitsBlock({
  pluginId,
  limits,
  isAdmin,
  onSaved,
}: {
  pluginId: string
  limits: PluginLimits
  isAdmin: boolean
  onSaved: (plugin: WasmPlugin) => void
}) {
  const idBase = useId()
  const [calls, setCalls] = useState(String(limits.calls_at_once))
  const [deadline, setDeadline] = useState(String(limits.call_deadline_secs))
  const [saving, setSaving] = useState(false)
  const [saved, setSaved] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const callsN = parseLimit(calls, limits.max_calls_at_once)
  const deadlineN = parseLimit(deadline, limits.max_call_deadline_secs)
  const invalid = callsN === null || deadlineN === null
  const changed =
    calls.trim() !== String(limits.calls_at_once) ||
    deadline.trim() !== String(limits.call_deadline_secs)
  const hasSet = limits.set_calls_at_once !== null || limits.set_call_deadline_secs !== null

  const send = async (body: {
    calls_at_once: number | null
    call_deadline_secs: number | null
  }) => {
    setSaving(true)
    setSaved(false)
    setError(null)
    try {
      const p = await setPluginLimits(pluginId, body)
      if (p.limits) {
        setCalls(String(p.limits.calls_at_once))
        setDeadline(String(p.limits.call_deadline_secs))
      }
      onSaved(p)
      setSaved(true)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'network error')
    } finally {
      setSaving(false)
    }
  }
  const save = () => {
    if (callsN === null || deadlineN === null) return
    void send({
      calls_at_once: callsN === limits.default_calls_at_once ? null : callsN,
      call_deadline_secs: deadlineN === limits.default_call_deadline_secs ? null : deadlineN,
    })
  }
  const edit = (set: (v: string) => void) => (e: ChangeEvent<HTMLInputElement>) => {
    set(e.target.value)
    setSaved(false)
    setError(null)
  }
  const setByYou = (field: 'calls' | 'deadline') => (
    <span className="plugin-limits-set" data-testid={`plugin-limits-${field}-set`}>
      {' '}
      · set by you
    </span>
  )
  const rangeError = (max: number) => `Enter a whole number from 1 to ${max}`

  return (
    <div className="plugin-details-settings plugin-limits" data-testid="plugin-limits">
      <div className="plugin-section-title">Limits</div>
      <fieldset className="plugin-settings-fields" disabled={!isAdmin || saving}>
        <div className="plugin-setting-field">
          <label className="plugin-setting-label" htmlFor={`${idBase}-calls`}>
            Calls at once
            {limits.set_calls_at_once !== null && setByYou('calls')}
          </label>
          <input
            id={`${idBase}-calls`}
            className="plugin-setting-input"
            type="number"
            inputMode="numeric"
            min={1}
            max={limits.max_calls_at_once}
            step={1}
            value={calls}
            aria-invalid={callsN === null}
            aria-describedby={`${idBase}-calls-help`}
            data-testid="plugin-limits-calls"
            onChange={edit(setCalls)}
          />
          <span className="plugin-setting-desc" id={`${idBase}-calls-help`}>
            The plugin asks for {limits.plugin_calls_at_once}. Default:{' '}
            {limits.default_calls_at_once}.
          </span>
          {callsN === null && (
            <FieldError
              message={rangeError(limits.max_calls_at_once)}
              testId="plugin-limits-error"
            />
          )}
          {callsN !== null &&
            callsN > Math.max(limits.plugin_calls_at_once, limits.default_calls_at_once) && (
              <p className="form-field-warning" data-testid="plugin-limits-warning">
                This plugin was built for {limits.plugin_calls_at_once}{' '}
                {limits.plugin_calls_at_once === 1 ? 'call' : 'calls'} at a time. More can make it
                act twice on the same data.
              </p>
            )}
        </div>
        <div className="plugin-setting-field">
          <label className="plugin-setting-label" htmlFor={`${idBase}-deadline`}>
            Time limit per call (seconds)
            {limits.set_call_deadline_secs !== null && setByYou('deadline')}
          </label>
          <input
            id={`${idBase}-deadline`}
            className="plugin-setting-input"
            type="number"
            inputMode="numeric"
            min={1}
            max={limits.max_call_deadline_secs}
            step={1}
            value={deadline}
            aria-invalid={deadlineN === null}
            aria-describedby={`${idBase}-deadline-help`}
            data-testid="plugin-limits-deadline"
            onChange={edit(setDeadline)}
          />
          <span className="plugin-setting-desc" id={`${idBase}-deadline-help`}>
            The plugin asks for {limits.plugin_call_deadline_secs} s. Default:{' '}
            {limits.default_call_deadline_secs} s.
          </span>
          {deadlineN === null && (
            <FieldError
              message={rangeError(limits.max_call_deadline_secs)}
              testId="plugin-limits-error"
            />
          )}
        </div>
      </fieldset>
      {!isAdmin && <p className="form-hint">Only an admin can change plugin limits.</p>}
      {error && <FieldError message={error} testId="plugin-limits-error" />}
      {isAdmin && (
        <div className="plugin-settings-actions plugin-limits-actions" aria-live="polite">
          <button
            type="button"
            className="plugin-settings-save"
            data-testid="plugin-limits-save"
            disabled={!changed || saving || invalid}
            onClick={save}
          >
            {saving ? 'Saving…' : 'Save'}
          </button>
          <button
            type="button"
            className="btn-secondary"
            data-testid="plugin-limits-reset"
            disabled={!hasSet || saving}
            onClick={() => void send({ calls_at_once: null, call_deadline_secs: null })}
          >
            Reset to default
          </button>
          {invalid && <span className="form-actions-reason">Fix the number above to save.</span>}
          {saved && !error && !saving && (
            <span className="plugin-settings-success">Saved. The plugin restarted.</span>
          )}
        </div>
      )}
    </div>
  )
}

/**
 * The UI pages a single plugin contributes, rendered inside that plugin's
 * details modal: one titled "Open" button per page, each embedding the
 * plugin-served page in a sandboxed iframe. Generic — the host knows
 * nothing about a page's contents. Renders nothing when the plugin
 * contributes no pages.
 */
function PluginPanelList({ panels }: { panels: UiPanel[] }) {
  const [open, setOpen] = useState<UiPanel | null>(null)
  if (panels.length === 0) return null
  return (
    <div className="plugin-panels" data-testid="plugin-panels">
      <ul className="plugin-panels-list">
        {panels.map((panel) => (
          <li key={`${panel.plugin}:${panel.id}`} className="plugin-panel-row">
            <span className="plugin-panel-row-title">{panel.title}</span>
            <button
              type="button"
              className="plugin-panel-open"
              data-testid={`plugin-panel-open-${panel.plugin}-${panel.id}`}
              onClick={() => setOpen(panel)}
            >
              Open
            </button>
          </li>
        ))}
      </ul>
      {open && (
        <PluginPanelModal
          title={open.title}
          plugin={open.plugin}
          path={open.path}
          onClose={() => setOpen(null)}
          popups={open.popups}
        />
      )}
    </div>
  )
}

/**
 * A bundled crate plugin as a compact row; the details modal carries the
 * full description, the bundled tag, the permission grants, and Remove —
 * which deactivates the compiled-in plugin (reinstall it any time from the
 * registry, no download).
 */
function PluginCard({ plugin, onRemoved }: { plugin: PluginEntry; onRemoved?: () => void }) {
  const [confirmRemove, setConfirmRemove] = useState(false)
  const [removing, setRemoving] = useState(false)
  const [detailsOpen, setDetailsOpen] = useState(false)
  const provider = isProvider(plugin)
  const statusBadge =
    plugin.status.kind === 'active' ? (
      <span className="plugin-badge plugin-badge--active">Active</span>
    ) : (
      <span className="plugin-badge plugin-badge--failed" title={plugin.status.message ?? ''}>
        Init failed
      </span>
    )
  const nativeBadge = provider && (
    <span
      className="plugin-badge plugin-badge--native"
      data-testid={`plugin-native-${plugin.id}`}
      title="Providers run inside Peckboard with its full access; the plugin sandbox does not apply"
    >
      Trusted native code, not sandboxed
    </span>
  )
  return (
    <li
      className="plugin-card plugin-row"
      data-testid={`plugin-card-${plugin.id}`}
      data-plugin-id={plugin.id}
    >
      <button
        type="button"
        className="plugin-row-body"
        data-testid={`plugin-open-${plugin.id}`}
        onClick={() => setDetailsOpen(true)}
      >
        <span className="wasm-plugin-name">{plugin.display_name}</span>
        {statusBadge}
        {nativeBadge}
        <span className="plugin-row-summary">{firstSentence(plugin.description)}</span>
      </button>
      {detailsOpen && (
        <Modal
          onClose={() => setDetailsOpen(false)}
          className="plugin-details-modal"
          maxWidth={560}
          data-testid={`plugin-details-${plugin.id}`}
        >
          <header className="plugin-details-head">
            <h2>{plugin.display_name}</h2>
            {statusBadge}
          </header>
          <div className="plugin-card-meta">
            <span>v{plugin.version}</span>
            <span>·</span>
            <span>{plugin.author}</span>
            {plugin.built_in && (
              <>
                <span>·</span>
                <span className="plugin-card-meta-builtin">Bundled crate</span>
              </>
            )}
          </div>
          <p className="plugin-card-description">{plugin.description}</p>
          {provider && (
            <div className="registry-setup-note native-note" data-testid="plugin-native-note">
              <span className="plugin-badge plugin-badge--native">
                Trusted native code, not sandboxed
              </span>
              <p>
                An AI provider runs inside Peckboard as trusted native code with its full access.
                The plugin sandbox and capability grants do not apply to it.
              </p>
            </div>
          )}
          {plugin.status.kind === 'init_failed' && plugin.status.message && (
            <p className="plugin-card-error">{plugin.status.message}</p>
          )}
          <div className="plugin-permissions">
            <div className="plugin-section-title">Permissions</div>
            {plugin.permissions.length === 0 ? (
              <p className="plugin-permissions-empty">No permissions requested.</p>
            ) : (
              <ul className="plugin-permissions-list">
                {plugin.permissions.map((perm) => (
                  <li key={perm.id} className="plugin-permission" data-permission={perm.id}>
                    <span className="plugin-permission-label">{perm.label}</span>
                    <span className="plugin-permission-desc">{perm.description}</span>
                  </li>
                ))}
              </ul>
            )}
          </div>
          {(plugin.settings_schema?.fields?.length ?? 0) > 0 && (
            <div
              className="plugin-details-settings"
              data-testid={`plugin-settings-entry-${plugin.id}`}
            >
              <div className="plugin-section-title">Settings</div>
              <PluginSettingsForm pluginId={plugin.id} />
            </div>
          )}
          <div className="form-actions">
            <button
              type="button"
              className="plugin-approval-deny"
              data-testid={`plugin-remove-${plugin.id}`}
              disabled={removing}
              onClick={() => setConfirmRemove(true)}
            >
              {removing ? 'Removing…' : 'Remove'}
            </button>
            <button type="button" className="btn-secondary" onClick={() => setDetailsOpen(false)}>
              Close
            </button>
          </div>
          {confirmRemove && (
            <ConfirmDialog
              title="Remove plugin"
              message={`Remove “${plugin.display_name}”? It is compiled into Peckboard, so this just deactivates it — reinstall it any time from the registry.`}
              confirmLabel="Remove"
              danger
              onConfirm={() => {
                setConfirmRemove(false)
                setRemoving(true)
                void uninstallPlugin(plugin.id).finally(() => {
                  setRemoving(false)
                  setDetailsOpen(false)
                  onRemoved?.()
                })
              }}
              onCancel={() => setConfirmRemove(false)}
            />
          )}
        </Modal>
      )}
    </li>
  )
}

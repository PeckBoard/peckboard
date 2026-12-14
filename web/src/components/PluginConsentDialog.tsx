import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react'
import { authedFetch, useAuthStore } from '../store/auth'
import { usePluginConsentStore } from '../store/pluginConsent'
import Modal from './Modal'
import type { WasmPlugin } from '../utils/pluginApproval'
import {
  BROAD_WARNING,
  CAPABILITY_PARENTS,
  ComponentChangedError,
  HOOKS_ONLY_NOTE,
  PATH_MODE_TEXT,
  PLUGIN_DESCRIPTION_MAX,
  PLUGIN_NAME_MAX,
  broadHostKey,
  broadItemsText,
  capabilityText,
  consentDefaults,
  declarationsDifference,
  everyText,
  grantDifference,
  grantKey,
  hookDelivery,
  hostText,
  isBroadCapability,
  isBroadPath,
  isGrantEmpty,
  networkProgramsText,
  narrowerModes,
  normalizeGrant,
  pluginText,
  recordGrant,
  sortCapabilities,
  tidyGrant,
  type BlockedRoute,
  type Grant,
  type PathMode,
  type UpdateItem,
} from '../utils/pluginCapabilities'

/** Statuses the dialog can decide: everything but `legacy`. */
const DECIDABLE = new Set(['pending', 'update_pending', 'approved', 'denied'])

/**
 * App-wide host of the plugin consent dialog (mounted once in `App.tsx`,
 * admins only). Shows the plugin another screen asked for
 * (`usePluginConsentStore.open`), else the first plugin awaiting a decision
 * (`pending` or `update_pending`) that the operator has not put off. A
 * decision anywhere broadcasts `plugin-approval`; the host refetches then.
 */
export default function PluginConsentHost() {
  const isAdmin = useAuthStore((s) => s.user?.role === 'admin')
  const requested = usePluginConsentStore((s) => s.requested)
  const dismissed = usePluginConsentStore((s) => s.dismissed)
  const close = usePluginConsentStore((s) => s.close)
  const [plugins, setPlugins] = useState<WasmPlugin[]>([])
  // Set when a decision was refused because the component changed while
  // the dialog was open; shown above the reloaded request.
  const [changed, setChanged] = useState<{ plugin: string; message: string } | null>(null)

  const refresh = useCallback(
    (): Promise<WasmPlugin[] | null> =>
      authedFetch('/api/plugins')
        .then((res) => (res.ok ? res.json() : Promise.reject(new Error(`HTTP ${res.status}`))))
        .then((data: { wasm_plugins?: WasmPlugin[] }) => {
          const list = data.wasm_plugins ?? []
          setPlugins(list)
          return list
        })
        .catch(() => {
          /* Leave the dialog closed if the catalog can't be read. */
          return null
        }),
    [],
  )

  useEffect(() => {
    if (!isAdmin) return
    void refresh()
    const onEvent = () => void refresh()
    window.addEventListener('peckboard:plugin-approval', onEvent)
    return () => window.removeEventListener('peckboard:plugin-approval', onEvent)
  }, [isAdmin, refresh])

  // An explicit request may name a plugin installed a moment ago. When the
  // fresh catalog has no decidable plugin of that name (an install that
  // failed, a legacy entry, a wrong name), the request is dropped: it must
  // not hold off the automatic prompt for every other plugin.
  useEffect(() => {
    if (!isAdmin || !requested) return
    let live = true
    void refresh().then((list) => {
      if (!live || !list) return
      if (!list.some((p) => p.name === requested && DECIDABLE.has(p.status) && !p.embedded))
        close(requested)
    })
    return () => {
      live = false
    }
  }, [isAdmin, requested, refresh, close])

  if (!isAdmin) return null
  const waiting = plugins.filter(
    (p) =>
      !p.embedded &&
      (p.status === 'pending' || p.status === 'update_pending') &&
      !dismissed.includes(p.name),
  )
  const explicit = requested
    ? plugins.find((p) => p.name === requested && DECIDABLE.has(p.status) && !p.embedded)
    : undefined
  const plugin = explicit ?? (requested ? undefined : waiting[0])
  if (!plugin) return null
  const others = waiting.filter((p) => p.name !== plugin.name).length
  return (
    <PluginConsentDialog
      // A new component (sha256) remounts the dialog with its own request.
      key={`${plugin.name}:${plugin.status}:${plugin.version}:${plugin.sha256}`}
      plugin={plugin}
      prompted={!explicit}
      more={explicit ? 0 : others}
      notice={changed?.plugin === plugin.name ? changed.message : null}
      // Any dismissal puts it off for this page load, or the automatic
      // prompt would reopen a pending plugin the operator just closed.
      onClose={() => {
        setChanged(null)
        close(plugin.name, true)
      }}
      onChanged={(message) => {
        setChanged({ plugin: plugin.name, message })
        void refresh()
      }}
      onDecided={(decision) => {
        // Settle it locally at once so the automatic prompt does not show
        // the same plugin again while the catalog refetches.
        const status = decision === 'deny' ? 'denied' : 'approved'
        setPlugins((prev) => prev.map((p) => (p.name === plugin.name ? { ...p, status } : p)))
        setChanged(null)
        close(plugin.name)
        void refresh()
      }}
    />
  )
}

/**
 * The selection a dialog opens with: the grant in force when reopened for an
 * approved plugin (without "allow unsandboxed" where the system has a
 * sandbox: the dialog shows no such tick box there, so it must not re-send
 * a hidden one); for an update, the previous decision item by item (only
 * what is new in the request takes the default, broad items need a fresh
 * tick); otherwise the request without its broad items.
 */
function initialGrant(p: WasmPlugin): Grant {
  const request = normalizeGrant(p.request)
  if (p.status === 'approved' && p.grant) {
    const g = normalizeGrant(p.grant)
    return p.enforcement?.sandbox ? { ...g, allow_unsandboxed: false } : g
  }
  if (p.status === 'update_pending' && p.previous_grant) {
    return consentDefaults(request, {
      // A grant made before Peckboard recorded requests: compare with it.
      request: normalizeGrant(p.previous_request ?? p.previous_grant),
      grant: normalizeGrant(p.previous_grant),
      maxConcurrency: p.declarations?.concurrency,
    })
  }
  return consentDefaults(request)
}

type BroadKey = keyof typeof BROAD_WARNING

/** The one-line warning under a broad request. */
function BroadWarning({ kind }: { kind: BroadKey }) {
  return (
    <span className="consent-broad" data-testid={`consent-broad-${kind}`}>
      {BROAD_WARNING[kind]}
    </span>
  )
}

const toggle = <T,>(list: T[], item: T, on: boolean): T[] =>
  on ? (list.includes(item) ? list : [...list, item]) : list.filter((x) => x !== item)

/**
 * The consent dialog for one plugin: every requested capability in plain
 * words with its parameters, each a checkbox the operator may untick to
 * narrow the grant; for an update, what is new since the previous grant;
 * what this system does not enforce for its programs and the "allow
 * unsandboxed" tick box where there is no sandbox; and what the plugin adds
 * (tools, routes, pages, schedules, limits). Allow posts the narrowed grant.
 */
export function PluginConsentDialog({
  plugin,
  prompted,
  more = 0,
  notice = null,
  onClose,
  onDecided,
  onChanged,
}: {
  plugin: WasmPlugin
  /** Opened by the automatic prompt (offers "Later") rather than a request. */
  prompted: boolean
  more?: number
  /** Why the dialog was reloaded (the component changed while open). */
  notice?: string | null
  onClose: (later: boolean) => void
  onDecided: (decision: 'grant' | 'deny') => void
  /**
   * The server refused the decision because the installed component is no
   * longer the one shown; the host reloads the plugin and its request.
   */
  onChanged?: (message: string) => void
}) {
  const request = useMemo(() => normalizeGrant(plugin.request), [plugin.request])
  const isUpdate = plugin.status === 'update_pending'
  // What is new in this version: the request minus the previous REQUEST
  // (an item the operator left unticked before is not new). A grant made
  // before Peckboard recorded requests falls back to the previous grant.
  const previousRequest = useMemo(
    () => normalizeGrant(plugin.previous_request ?? plugin.previous_grant),
    [plugin.previous_request, plugin.previous_grant],
  )
  const diff = useMemo(
    () => (isUpdate ? grantDifference(request, previousRequest) : null),
    [isUpdate, request, previousRequest],
  )
  const declDiff = useMemo(
    () =>
      isUpdate
        ? declarationsDifference(
            request,
            previousRequest,
            plugin.declarations,
            plugin.previous_declarations,
          )
        : [],
    [isUpdate, request, previousRequest, plugin.declarations, plugin.previous_declarations],
  )
  const sandbox = !!plugin.enforcement?.sandbox
  const [draft, setDraft] = useState<Grant>(() => initialGrant(plugin))
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const decl = plugin.declarations
  const enforcement = plugin.enforcement
  const hooksOnly = decl?.hooks_only ?? []
  const clipped = decl?.paths_clipped ?? []

  const has = (cap: string) => draft.capabilities.includes(cap)
  const parentMissing = (cap: string) => {
    const parents = CAPABILITY_PARENTS[cap]
    return !!parents && !parents.some((p) => has(p))
  }
  const setCap = (cap: string, on: boolean) =>
    setDraft((d) => ({ ...d, capabilities: toggle(d.capabilities, cap, on) }))
  const isNew = (cap: string) => !!diff?.capabilities.includes(cap)

  // Allowing less than asked: any item unticked, a path narrowed, or fewer
  // calls at once (unsandboxed is extra, never "less").
  const narrowed = useMemo(
    () =>
      grantKey({ ...tidyGrant(draft, { sandbox }), allow_unsandboxed: false }) !==
      grantKey(tidyGrant(request)),
    [draft, request, sandbox],
  )

  const decide = async (decision: 'grant' | 'deny') => {
    setBusy(true)
    setError(null)
    try {
      await recordGrant(
        plugin.name,
        decision,
        { sha256: plugin.sha256, version: plugin.version },
        decision === 'grant' ? tidyGrant(draft, { sandbox }) : undefined,
      )
      onDecided(decision)
    } catch (e) {
      if (e instanceof ComponentChangedError && onChanged) {
        onChanged(
          'This plugin changed while this screen was open. Nothing was saved: below is what the new version asks for.',
        )
      } else {
        setError(e instanceof Error ? e.message : 'network error')
      }
    } finally {
      setBusy(false)
    }
  }

  /** The parameter rows under one capability. */
  const params = (cap: string): ReactNode => {
    const off = !has(cap) || parentMissing(cap)
    const row = (
      key: string,
      checked: boolean,
      onChange: (on: boolean) => void,
      label: ReactNode,
      fresh = false,
      broad?: BroadKey,
    ) => (
      <li key={key} className="consent-param" data-param={key}>
        <label>
          <input
            type="checkbox"
            checked={checked && !off}
            disabled={off || busy}
            onChange={(e) => onChange(e.target.checked)}
          />
          <span className="consent-param-label">{label}</span>
          {fresh && <span className="consent-new">New</span>}
        </label>
        {broad && <BroadWarning kind={broad} />}
      </li>
    )
    switch (cap) {
      case 'http': {
        const n = request.network
        const rows = [
          ...n.hosts.map((h) =>
            row(
              `host:${h}`,
              draft.network.hosts.includes(h),
              (on) =>
                setDraft((d) => ({
                  ...d,
                  network: { ...d.network, hosts: toggle(d.network.hosts, h, on) },
                })),
              <>
                <code>{h}</code>
                {h.includes('*') && <span className="consent-param-hint">{hostText(h)}</span>}
              </>,
              !!diff?.network.hosts.includes(h),
              broadHostKey(h),
            ),
          ),
          ...n.origin_settings.map((s) =>
            row(
              `origin:${s}`,
              draft.network.origin_settings.includes(s),
              (on) =>
                setDraft((d) => ({
                  ...d,
                  network: {
                    ...d.network,
                    origin_settings: toggle(d.network.origin_settings, s, on),
                  },
                })),
              <>
                the address in its setting <code>{s}</code>
              </>,
              !!diff?.network.origin_settings.includes(s),
            ),
          ),
          ...n.origin_list_settings.map((s) =>
            row(
              `origin-list:${s}`,
              draft.network.origin_list_settings.includes(s),
              (on) =>
                setDraft((d) => ({
                  ...d,
                  network: {
                    ...d.network,
                    origin_list_settings: toggle(d.network.origin_list_settings, s, on),
                  },
                })),
              <>
                the addresses listed in its setting <code>{s}</code>
              </>,
              !!diff?.network.origin_list_settings.includes(s),
            ),
          ),
        ]
        if (n.loopback)
          rows.push(
            row(
              'loopback',
              draft.network.loopback,
              (on) => setDraft((d) => ({ ...d, network: { ...d.network, loopback: on } })),
              'this computer (localhost)',
              !!diff?.network.loopback,
            ),
          )
        if (n.lan)
          rows.push(
            row(
              'lan',
              draft.network.lan,
              (on) => setDraft((d) => ({ ...d, network: { ...d.network, lan: on } })),
              'your local network',
              !!diff?.network.lan,
              'lan',
            ),
          )
        return rows.length ? <ul className="consent-params">{rows}</ul> : null
      }
      case 'exec':
        return request.exec_programs.length ? (
          <ul className="consent-params">
            {request.exec_programs.map((p) =>
              row(
                `program:${p}`,
                draft.exec_programs.includes(p),
                (on) => setDraft((d) => ({ ...d, exec_programs: toggle(d.exec_programs, p, on) })),
                <code>{p}</code>,
                !!diff?.exec_programs.includes(p),
              ),
            )}
          </ul>
        ) : null
      case 'exec-network':
        // Named programs: only these may connect (not broad); none named:
        // every program may (the broad warning is on the capability).
        return request.exec_network_programs.length ? (
          <>
            <p className="consent-scope" data-testid="consent-network-programs">
              {networkProgramsText(request.exec_network_programs)}. The others run without network.
            </p>
            <ul className="consent-params">
              {request.exec_network_programs.map((p) =>
                row(
                  `net-program:${p}`,
                  draft.exec_network_programs.includes(p),
                  (on) =>
                    setDraft((d) => ({
                      ...d,
                      exec_network_programs: toggle(d.exec_network_programs, p, on),
                    })),
                  <code>{p}</code>,
                  !!diff?.exec_network_programs.includes(p),
                ),
              )}
            </ul>
          </>
        ) : null
      case 'paths':
        return request.paths.length ? (
          <ul className="consent-params">
            {request.paths.map((p) => {
              const current = draft.paths.find((x) => x.prefix === p.prefix)
              const modes = narrowerModes(p.mode)
              return (
                <li
                  key={`path:${p.prefix}`}
                  className="consent-param consent-param--path"
                  data-param={`path:${p.prefix}`}
                >
                  <label>
                    <input
                      type="checkbox"
                      checked={!!current && !off}
                      disabled={off || busy}
                      onChange={(e) =>
                        setDraft((d) => ({
                          ...d,
                          paths: e.target.checked
                            ? [...d.paths.filter((x) => x.prefix !== p.prefix), { ...p }]
                            : d.paths.filter((x) => x.prefix !== p.prefix),
                        }))
                      }
                    />
                    <code className="consent-param-label">{p.prefix}</code>
                    {diff?.paths.some((x) => x.prefix === p.prefix) && (
                      <span className="consent-new">New</span>
                    )}
                  </label>
                  {modes.length > 1 ? (
                    <select
                      className="consent-mode"
                      aria-label={`Access to ${p.prefix}`}
                      data-testid={`consent-path-mode-${p.prefix}`}
                      value={current?.mode ?? p.mode}
                      disabled={off || busy || !current}
                      onChange={(e) => {
                        const mode = e.target.value as PathMode
                        setDraft((d) => ({
                          ...d,
                          paths: d.paths.map((x) => (x.prefix === p.prefix ? { ...x, mode } : x)),
                        }))
                      }}
                    >
                      {modes.map((m) => (
                        <option key={m} value={m}>
                          {PATH_MODE_TEXT[m]}
                        </option>
                      ))}
                    </select>
                  ) : (
                    <span className="consent-mode-text">{PATH_MODE_TEXT[p.mode]}</span>
                  )}
                  {isBroadPath(p.prefix) && <BroadWarning kind="path" />}
                  {clipped.includes(p.prefix) && (
                    <span
                      className="consent-clipped"
                      data-testid={`consent-path-clipped-${p.prefix}`}
                    >
                      Contains Peckboard&apos;s data directory: that part is never reachable,
                      whatever is granted here.
                    </span>
                  )}
                </li>
              )
            })}
          </ul>
        ) : null
      case 'ssh':
        return request.ssh_hosts.length ? (
          <ul className="consent-params">
            {request.ssh_hosts.map((h) =>
              row(
                `ssh:${h}`,
                draft.ssh_hosts.includes(h),
                (on) => setDraft((d) => ({ ...d, ssh_hosts: toggle(d.ssh_hosts, h, on) })),
                h === '*' ? (
                  <strong>any host</strong>
                ) : (
                  <>
                    <code>{h}</code>
                    {h.includes('*') && <span className="consent-param-hint">{hostText(h)}</span>}
                  </>
                ),
                !!diff?.ssh_hosts.includes(h),
                broadHostKey(h, true),
              ),
            )}
          </ul>
        ) : null
      case 'secrets':
        return request.secrets.length ? (
          <ul className="consent-params">
            {request.secrets.map((s) =>
              row(
                `secret:${s}`,
                draft.secrets.includes(s),
                (on) => setDraft((d) => ({ ...d, secrets: toggle(d.secrets, s, on) })),
                <code>{s}</code>,
                !!diff?.secrets.includes(s),
              ),
            )}
          </ul>
        ) : null
      case 'sessions-read':
        return (
          <p className="consent-scope" data-testid="consent-all-folders">
            In <strong>all folders</strong>, not only the folder of the session that uses it.
          </p>
        )
      default:
        return null
    }
  }

  const caps = sortCapabilities(request.capabilities)
  // Broad items the previous version held: never carried over, ticked anew.
  const rebroad = isUpdate ? broadItemsText(normalizeGrant(plugin.previous_grant), request) : []
  const [before, after] = isUpdate
    ? diff && isGrantEmpty(diff) && declDiff.length === 0
      ? ['Update to “', '” needs your review']
      : ['Update to “', '” asks for more access']
    : plugin.status === 'approved'
      ? ['Change what “', '” may do']
      : ['Allow “', '” to run?']
  const blocked = decl?.routes_blocked ?? []
  const blockedOf = (surface: BlockedRoute['surface']) =>
    blocked.filter((b) => b.surface === surface)
  // Text the plugin wrote about itself: cleaned, clamped, and shown apart
  // from Peckboard's own words, below what it may do.
  const name = pluginText(plugin.name, PLUGIN_NAME_MAX)
  const description = pluginText(plugin.description, PLUGIN_DESCRIPTION_MAX)

  return (
    <Modal
      // Escape or a backdrop click while a decision is in flight does
      // nothing: closing would hide a refusal the server may still send.
      onClose={() => {
        if (!busy) onClose(prompted)
      }}
      maxWidth={600}
      className="plugin-consent-modal"
      data-testid="plugin-consent"
    >
      <div className="plugin-consent" data-status={plugin.status}>
        <h3 className="plugin-approval-title">
          {before}
          <span data-testid="plugin-consent-name">{name}</span>
          {after}
        </h3>
        {plugin.version && (
          <p className="plugin-approval-intro">
            <span className="consent-version">v{plugin.version}</span>
          </p>
        )}
        {notice && (
          <p className="consent-changed" role="status" data-testid="plugin-consent-changed">
            {notice}
          </p>
        )}
        {isUpdate && diff && <DifferenceView diff={diff} extra={declDiff} rebroad={rebroad} />}
        {!isUpdate && plugin.status !== 'approved' && (
          <p className="plugin-approval-intro">
            It is installed but runs nothing until you allow it. Untick anything you do not want it
            to have; it can then do only what stays ticked. Broad access starts unticked.
          </p>
        )}

        <section className="consent-section" data-testid="consent-capabilities">
          <h4 className="consent-heading">What It May Do</h4>
          {caps.length === 0 ? (
            <p className="consent-empty">It asks for no access to your data, files or network.</p>
          ) : (
            <ul className="consent-caps">
              {caps.map((cap) => {
                const text = capabilityText(cap)
                const blocked = parentMissing(cap)
                return (
                  <li
                    key={cap}
                    className={`consent-cap${isNew(cap) ? ' consent-cap--new' : ''}`}
                    data-capability={cap}
                  >
                    <label className="consent-cap-head">
                      <input
                        type="checkbox"
                        checked={has(cap) && !blocked}
                        disabled={blocked || busy}
                        data-testid={`consent-cap-${cap}`}
                        onChange={(e) => setCap(cap, e.target.checked)}
                      />
                      <span className="consent-cap-text">
                        <span className="consent-cap-title">
                          {text.title}
                          {isNew(cap) && <span className="consent-new">New</span>}
                        </span>
                        <span className="consent-cap-desc">
                          {text.description}
                          {hooksOnly.includes(cap) && (
                            <span
                              className="consent-hooks-only"
                              data-testid={`consent-hooks-only-${cap}`}
                            >
                              {' '}
                              {HOOKS_ONLY_NOTE}
                            </span>
                          )}
                        </span>
                        {isBroadCapability(cap, request) && <BroadWarning kind={cap} />}
                      </span>
                    </label>
                    {params(cap)}
                  </li>
                )
              })}
            </ul>
          )}
        </section>

        {description && (
          <section className="consent-plugin-text" data-testid="consent-plugin-description">
            <div className="consent-plugin-text-label">
              In its own words (written by the plugin, not by Peckboard)
            </div>
            <p dir="auto">{description}</p>
          </section>
        )}

        {enforcement && (
          <section className="consent-section" data-testid="consent-enforcement">
            <h4 className="consent-heading">Its Programs on This System</h4>
            <p className="consent-note">
              {enforcement.sandbox
                ? `Programs it runs are sandboxed (${enforcement.platform}${
                    enforcement.abi > 0 ? `, Landlock ABI ${enforcement.abi}` : ''
                  }).`
                : `This system (${enforcement.platform}) has no sandbox for plugin programs. Peckboard refuses to run them unless you allow full access below.`}
            </p>
            {enforcement.not_enforced.length > 0 && (
              <div className="consent-gaps" data-testid="consent-not-enforced">
                <div className="consent-subheading">Not enforced on this system</div>
                <ul>
                  {enforcement.not_enforced.map((g) => (
                    <li key={g.part} data-part={g.part}>
                      {g.description}
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {enforcement.limits.length > 0 && (
              <div className="consent-limits" data-testid="consent-limits">
                <div className="consent-subheading">Always true</div>
                <ul>
                  {enforcement.limits.map((l) => (
                    <li key={l.limit} data-limit={l.limit}>
                      {l.description}
                    </li>
                  ))}
                </ul>
              </div>
            )}
            {!enforcement.sandbox && (
              <label className="consent-unsandboxed">
                <input
                  type="checkbox"
                  checked={draft.allow_unsandboxed}
                  disabled={busy || !(has('exec') || has('exec.any'))}
                  data-testid="consent-allow-unsandboxed"
                  onChange={(e) => setDraft((d) => ({ ...d, allow_unsandboxed: e.target.checked }))}
                />
                <span>
                  <strong>Allow unsandboxed: full access.</strong> Its programs run with everything
                  your account can do.
                  <BroadWarning kind="unsandboxed" />
                </span>
              </label>
            )}
          </section>
        )}

        {decl && (
          <section className="consent-section" data-testid="consent-declarations">
            <h4 className="consent-heading">What It Adds</h4>
            <dl className="consent-decl">
              {decl.mcp_tools.length > 0 && (
                <DeclRow label="Agent tools">
                  <CodeList items={decl.mcp_tools} />
                </DeclRow>
              )}
              {decl.public_routes.length > 0 && (
                <DeclRow
                  label="Public web addresses"
                  hint="Anyone who can reach this server, without signing in"
                >
                  <CodeList items={decl.public_routes} testId="consent-public-routes" />
                  <BlockedRoutes routes={blockedOf('public')} />
                </DeclRow>
              )}
              {decl.authed_routes.length > 0 && (
                <DeclRow label="Signed-in web addresses">
                  <CodeList items={decl.authed_routes} />
                  <BlockedRoutes routes={blockedOf('authed')} />
                </DeclRow>
              )}
              {decl.ui_items > 0 && (
                <DeclRow label="Pages">
                  {decl.ui_items} {decl.ui_items === 1 ? 'page or panel' : 'pages or panels'}
                  {decl.ui_popups && ' · may open new windows'}
                  <p className="consent-scope" data-testid="consent-page-limits">
                    Its pages load scripts, styles and images only from Peckboard and fetch data
                    only from Peckboard
                    {decl.ui_connect.length > 0 ? ' and the addresses below' : ''}. This is not a
                    wall: a page can still send what it shows to another site by opening that site
                    {decl.ui_popups ? ' (in the frame or a new window)' : ' in its frame'}.
                  </p>
                </DeclRow>
              )}
              {decl.ui_connect.length > 0 && (
                <DeclRow label="Its pages may also fetch from">
                  <CodeList items={decl.ui_connect} testId="consent-ui-connect" />
                </DeclRow>
              )}
              {decl.schedules.length > 0 && (
                <DeclRow label="Runs on its own">
                  <ul className="consent-code-list" data-testid="consent-schedules">
                    {decl.schedules.map(([name, every]) => (
                      <li key={name}>
                        <code>{name}</code> {everyText(every)}
                      </li>
                    ))}
                  </ul>
                </DeclRow>
              )}
              {plugin.hooks.length > 0 && (
                <DeclRow label="Reacts to">
                  <ul className="consent-code-list" data-testid="consent-hooks">
                    {plugin.hooks.map((hook) => {
                      const d = hookDelivery(hook, decl, draft)
                      return (
                        <li key={hook} data-hook={hook} data-delivery={d.mode}>
                          <code>{hook}</code>
                          {d.mode === 'off' && d.needs && (
                            <span className="consent-hook-note">
                              {' '}
                              Will not be delivered: needs “{capabilityText(d.needs).title}”, which
                              is unticked.
                            </span>
                          )}
                          {d.mode === 'read' && d.needs && (
                            <span className="consent-hook-note">
                              {' '}
                              Delivered to read only: it cannot change or take your messages without
                              “{capabilityText(d.needs).title}”.
                            </span>
                          )}
                        </li>
                      )
                    })}
                  </ul>
                </DeclRow>
              )}
              <DeclRow label="Calls at once">
                {decl.concurrency > 1 ? (
                  <select
                    className="consent-mode"
                    aria-label="Calls at once"
                    data-testid="consent-concurrency"
                    value={draft.concurrency ?? decl.concurrency}
                    disabled={busy}
                    onChange={(e) => {
                      const n = Number(e.target.value)
                      setDraft((d) => ({ ...d, concurrency: n === decl.concurrency ? null : n }))
                    }}
                  >
                    {Array.from({ length: decl.concurrency }, (_, i) => decl.concurrency - i).map(
                      (n) => (
                        <option key={n} value={n}>
                          {n === decl.concurrency ? `${n} (as asked)` : n}
                        </option>
                      ),
                    )}
                  </select>
                ) : (
                  '1'
                )}
              </DeclRow>
              <DeclRow label="Limits">
                {decl.memory_mib} MiB memory per instance · {decl.deadline_secs} s per call
              </DeclRow>
            </dl>
          </section>
        )}

        {narrowed && (
          <p className="consent-narrowed" data-testid="consent-narrowed">
            You are allowing less than it asks for. Features that need the rest will fail, and each
            refusal is recorded in its audit log.
          </p>
        )}
        {error && (
          <p className="plugin-approval-error" role="alert" data-testid="plugin-consent-error">
            {error}
          </p>
        )}
        <div className="plugin-approval-actions">
          <button
            type="button"
            className="btn-secondary"
            data-testid="plugin-consent-later"
            disabled={busy}
            onClick={() => onClose(prompted)}
          >
            {prompted ? 'Later' : 'Cancel'}
          </button>
          {plugin.status !== 'denied' && (
            <button
              type="button"
              className="plugin-approval-deny"
              data-testid="plugin-consent-deny"
              disabled={busy}
              onClick={() => void decide('deny')}
            >
              {plugin.status === 'approved' ? 'Revoke' : 'Deny'}
            </button>
          )}
          <button
            type="button"
            className="plugin-approval-approve"
            data-testid="plugin-consent-allow"
            disabled={busy}
            onClick={() => void decide('grant')}
          >
            {isUpdate ? 'Accept update' : plugin.status === 'approved' ? 'Save' : 'Allow'}
          </button>
        </div>
        {more > 0 && <p className="plugin-approval-more">{more} more awaiting review</p>}
      </div>
    </Modal>
  )
}

/**
 * "What is new in this version": the update difference in plain words,
 * compared with what the previous version ASKED for (not with what it was
 * granted): grant items (`diff`) and everything else it adds (`extra`:
 * declarations, environment names, limits).
 */
function DifferenceView({
  diff,
  extra,
  rebroad,
}: {
  diff: Grant
  extra: UpdateItem[]
  rebroad: string[]
}) {
  const items: { key: string; text: ReactNode }[] = [
    ...sortCapabilities(diff.capabilities).map((c) => ({
      key: `cap:${c}`,
      text: capabilityText(c).title,
    })),
    ...diff.network.hosts.map((h) => ({
      key: `host:${h}`,
      text: (
        <>
          Internet: <code>{h}</code>
        </>
      ),
    })),
    ...diff.network.origin_settings.map((s) => ({
      key: `origin:${s}`,
      text: (
        <>
          Internet: the address in its setting <code>{s}</code>
        </>
      ),
    })),
    ...diff.network.origin_list_settings.map((s) => ({
      key: `origin-list:${s}`,
      text: (
        <>
          Internet: the addresses listed in its setting <code>{s}</code>
        </>
      ),
    })),
    ...(diff.network.loopback
      ? [{ key: 'loopback', text: 'Internet: this computer (localhost)' }]
      : []),
    ...(diff.network.lan ? [{ key: 'lan', text: 'Internet: your local network' }] : []),
    ...diff.exec_programs.map((p) => ({
      key: `program:${p}`,
      text: (
        <>
          Program: <code>{p}</code>
        </>
      ),
    })),
    ...diff.exec_network_programs.map((p) => ({
      key: `net-program:${p}`,
      text: (
        <>
          Program that may connect: <code>{p}</code>
        </>
      ),
    })),
    ...diff.paths.map((p) => ({
      key: `path:${p.prefix}`,
      text: (
        <>
          Path: <code>{p.prefix}</code> ({PATH_MODE_TEXT[p.mode].toLowerCase()})
        </>
      ),
    })),
    ...diff.ssh_hosts.map((h) => ({
      key: `ssh:${h}`,
      text:
        h === '*' ? (
          'SSH: any host'
        ) : (
          <>
            SSH: <code>{h}</code>
          </>
        ),
    })),
    ...diff.secrets.map((s) => ({
      key: `secret:${s}`,
      text: (
        <>
          Secret setting: <code>{s}</code>
        </>
      ),
    })),
    ...extra.map((x) => ({
      key: x.key,
      text: (
        <>
          {x.label}
          {x.code !== undefined && (
            <>
              {' '}
              <code>{x.code}</code>
            </>
          )}
        </>
      ),
    })),
  ]
  return (
    <section className="consent-difference" data-testid="consent-difference">
      <h4 className="consent-heading">New in This Version</h4>
      {items.length === 0 ? (
        <p className="consent-note">
          Nothing beyond what the previous version asked for. Your earlier choices are kept below.
        </p>
      ) : (
        <>
          <p className="consent-note">
            It stays switched off until you accept this. What the previous version already asked for
            keeps your earlier choice below: what you allowed stays ticked, what you left out stays
            unticked.
          </p>
          <ul>
            {items.map((i) => (
              <li key={i.key} data-diff={i.key}>
                {i.text}
              </li>
            ))}
          </ul>
        </>
      )}
      {rebroad.length > 0 && (
        <div className="consent-rebroad" data-testid="consent-rebroad">
          <p className="consent-note">
            Broad access you allowed the previous version is not carried over to a new version. It
            starts unticked below; tick it again only if this version should keep it:
          </p>
          <ul>
            {rebroad.map((t) => (
              <li key={t}>{t}</li>
            ))}
          </ul>
        </div>
      )}
    </section>
  )
}

/** Declared routes another plugin owns: listed as not served. */
function BlockedRoutes({ routes }: { routes: BlockedRoute[] }) {
  if (routes.length === 0) return null
  return (
    <ul className="consent-blocked-routes" data-testid="consent-routes-blocked">
      {routes.map((b) => (
        <li key={`${b.surface}:${b.route}`} data-route={b.route}>
          <code>{b.route}</code> will not be served: plugin “{b.owner}”, installed earlier, already
          serves <code>{b.owner_route}</code>.
        </li>
      ))}
    </ul>
  )
}
function DeclRow({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <div className="consent-decl-row">
      <dt title={hint}>
        {label}
        {hint && <span className="consent-decl-hint">{hint}</span>}
      </dt>
      <dd>{children}</dd>
    </div>
  )
}

function CodeList({ items, testId }: { items: string[]; testId?: string }) {
  return (
    <ul className="consent-code-list" data-testid={testId}>
      {items.map((i) => (
        <li key={i}>
          <code>{i}</code>
        </li>
      ))}
    </ul>
  )
}

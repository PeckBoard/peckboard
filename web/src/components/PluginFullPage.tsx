import { useEffect, useRef, useState } from 'react'
import { authedFetch } from '../store/auth'
import { withPluginTheme } from '../util/appearance'
import usePluginDataForward from '../hooks/usePluginDataForward'
import { resolvePluginUiPath } from '../utils/pluginUiPath'
import { pluginFrameSandbox } from '../utils/pluginFrameSandbox'
import { createPluginFrameGuard } from '../utils/pluginFrameGuard'
import type { PluginStability, WasmPlugin } from '../utils/pluginApproval'
import ExperimentalBadge from './ExperimentalBadge'

interface Props {
  /** Human label for the page (shown in the header). */
  title: string
  /** Plugin that declared this item — scopes the plugin-data event forward
   *  to this page's own plugin (and stable test ids). */
  plugin: string
  /** Server-absolute `/plugin-api/*` path the host embeds in the iframe. */
  path: string
  /** Scope this page runs in — sent to the backend so the plugin's
   *  folder-scoped host functions act in the project's/session's folder, or
   *  in the folder itself for a Folders-page item. Most specific wins on the
   *  server: session, then project, then folder. */
  scope: { projectId?: string; sessionId?: string; folderId?: string }
  /** Query string (no leading `?`) to hand the page, overriding the app
   *  URL's own. Set when another plugin page deep-linked here, so the
   *  target reloads with the new query even though the route didn't change. */
  search?: string
  /** Return to the chat/board view. */
  onBack: () => void
  /** The plugin's manifest asks for `ui.popups` (keeps `allow-popups`). */
  popups?: boolean
}

/** Methods a plugin page's data bridge may use. */
const ALLOWED_METHODS = new Set(['GET', 'POST', 'PUT', 'PATCH', 'DELETE'])

/**
 * Renders a plugin-contributed full-page view (from a manifest `project_items`
 * / `session_items` / `folder_items` entry) inside the project, session, or
 * Folders page. Same sandboxed
 * differences: it fills the view (not a modal), and it injects the active
 * project/session id as a request header so core can resolve the plugin's
 * folder scope (see `PluginManager::serve_http_authed`). The JWT still never
 * project/session/folder id as a request header so core can resolve the plugin's
 * `/api/plugin-ui/*` requests, which the parent performs on its behalf.
 */
export default function PluginFullPage({
  title,
  plugin,
  path,
  scope,
  search,
  onBack,
  popups,
}: Props) {
  const frameRef = useRef<HTMLIFrameElement | null>(null)
  // Forward the app URL's query string into the iframe so deep links (e.g.
  // the chat's replay links: /plugin-page/…?run=<id>) reach the plugin page,
  // which reads its own location.search. Plugins ignore params they don't
  // know, so forwarding everything is safe. A `search` prop wins: it carries
  // the query from a plugin-to-plugin deep link, which App put on the URL
  // too but which must also survive a same-route navigation.
  const query = search ?? window.location.search.replace(/^\?/, '')
  const src = withPluginTheme(query ? `${path}${path.includes('?') ? '&' : '?'}${query}` : path)
  // Keep the latest scope in a ref so the long-lived message listener always
  // injects the current id without being torn down on every scope change.
  const scopeRef = useRef(scope)
  useEffect(() => {
    scopeRef.current = scope
  }, [scope])

  // Push "your data changed" notifications into the sandboxed page so it
  // refreshes on change instead of polling.
  usePluginDataForward(frameRef, plugin)
  // Answers only this frame's own plugin page: right source, opaque origin,
  // and not navigated away (see `createPluginFrameGuard`).
  const [guard] = useState(createPluginFrameGuard)
  useEffect(() => {
    async function onMessage(e: MessageEvent) {
      const frame = frameRef.current
      if (!guard.accepts(frame, e)) return
      const msg = e.data
      if (!msg) return
      // A plugin page asking the host to open a session tab (the app-manager
      // install flow's "open the install session" link). Pure UI navigation
      // under the signed-in user's authority — the same event the MCP
      // install flow dispatches (web/src/utils/installSession.ts).
      if (
        msg.type === 'plugin-ui-open-session' &&
        typeof msg.sessionId === 'string' &&
        msg.sessionId.length > 0 &&
        msg.sessionId.length <= 256
      ) {
        window.dispatchEvent(
          new CustomEvent('peckboard:open-session', { detail: { session_id: msg.sessionId } }),
        )
        return
      }
      // A plugin page asking to open an interactive terminal on one of its
      // OWN hosts (SSH Fleet's per-host "Terminal" button). The plugin id is
      // this frame's (the `plugin` prop), never the message's, so a page can
      // only point at hosts its plugin serves; the app creates the terminal
      // and opens it as a tab.
      if (
        msg.type === 'plugin-ui-open-terminal' &&
        typeof msg.hostId === 'string' &&
        /^[A-Za-z0-9_.:-]{1,128}$/.test(msg.hostId)
      ) {
        window.dispatchEvent(
          new CustomEvent('peckboard:open-terminal', {
            detail: { plugin_id: plugin, host_id: msg.hostId },
          }),
        )
        return
      }
      // A plugin page handing the user off to ANOTHER plugin's page, with an
      // optional query (graphify's "Install from App Manager" button). It has
      // to be an in-app navigation: these iframes are sandboxed without
      // `allow-same-origin`, a `target=_blank` tab INHERITS that sandbox, and
      // the resulting opaque origin makes the app's own asset requests carry
      // `Origin: null` — which `origin_check` (src/security.rs) answers with a
      // 403, so the popup renders blank.
      //
      // Scoped to plugin pages on purpose: this navigates the user's app, so
      // the narrowest useful power is a page another plugin already contributes
      // (App resolves it against the sidebar-item catalog and shows its own
      // "no longer available" state when there's no such item).
      if (msg.type === 'plugin-ui-open-page') {
        const slug = /^[a-z0-9_-]{1,64}$/
        const query = typeof msg.query === 'string' ? msg.query : ''
        if (
          typeof msg.plugin !== 'string' ||
          typeof msg.item !== 'string' ||
          !slug.test(msg.plugin) ||
          !slug.test(msg.item) ||
          query.length > 512 ||
          // Query-string charset only: no whitespace, no control characters,
          // nothing that could break out of the URL it is spliced into.
          !/^[A-Za-z0-9._~%!$&'()*+,;=:@/?-]*$/.test(query)
        ) {
          return
        }
        window.dispatchEvent(
          new CustomEvent('peckboard:open-plugin-page', {
            detail: { plugin: msg.plugin, item: msg.item, query },
          }),
        )
        return
      }
      // The page asking for a one-time /ws/plugin-ui ticket. The parent mints
      // it for its OWN plugin (the `plugin` prop — a page cannot request a
      // foreign scope) over the authed fetch; the JWT never enters the iframe.
      if (msg.type === 'plugin-ui-ws-ticket') {
        try {
          const res = await authedFetch('/api/plugin-ws/ticket', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ plugin_id: plugin }),
          })
          const body = res.ok ? ((await res.json()) as { ticket?: string }) : {}
          frame.contentWindow?.postMessage(
            { type: 'plugin-ui-ws-ticket-result', ticket: body.ticket ?? null },
            '*',
          )
        } catch {
          frame.contentWindow?.postMessage(
            { type: 'plugin-ui-ws-ticket-result', ticket: null },
            '*',
          )
        }
        return
      }
      if (msg.type !== 'plugin-ui-fetch' || typeof msg.requestId !== 'number') return
      const reply = (status: number, body: string) =>
        frame.contentWindow?.postMessage(
          { type: 'plugin-ui-fetch-result', requestId: msg.requestId, status, body },
          '*',
        )

      const method = typeof msg.method === 'string' ? msg.method.toUpperCase() : 'GET'
      const reqPath = resolvePluginUiPath(plugin, msg.path)
      if (!reqPath) {
        reply(403, JSON.stringify({ error: 'path not allowed' }))
        return
      }
      if (!ALLOWED_METHODS.has(method)) {
        reply(405, JSON.stringify({ error: 'method not allowed' }))
        return
      }

      // Inject the scope as a header so the backend can resolve the plugin's
      // folder. These are scope selectors only — the authed surface already
      // runs under the user's full authority.
      const headers: Record<string, string> = {}
      if (msg.body) headers['content-type'] = 'application/json'
      const { projectId, sessionId, folderId } = scopeRef.current
      if (sessionId) headers['x-peckboard-session-id'] = sessionId
      if (projectId) headers['x-peckboard-project-id'] = projectId
      if (folderId) headers['x-peckboard-folder-id'] = folderId

      try {
        const res = await authedFetch(reqPath, {
          method,
          headers,
          body: typeof msg.body === 'string' ? msg.body : undefined,
        })
        reply(res.status, await res.text())
      } catch (err) {
        reply(502, JSON.stringify({ error: String(err) }))
      }
    }
    window.addEventListener('message', onMessage)
    return () => window.removeEventListener('message', onMessage)
  }, [plugin, guard])

  // The plugin's manifest-declared stability, for the header badge. Looked up
  // here (one catalog read per page) so every caller gets it for free.
  const [stability, setStability] = useState<PluginStability | undefined>()
  useEffect(() => {
    let cancelled = false
    authedFetch('/api/plugins')
      .then((res) => (res.ok ? res.json() : null))
      .then((data: { wasm_plugins?: Pick<WasmPlugin, 'name' | 'stability'>[] } | null) => {
        if (cancelled) return
        setStability(data?.wasm_plugins?.find((p) => p.name === plugin)?.stability)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [plugin])
  return (
    <div className="plugin-fullpage" data-testid="plugin-fullpage" data-plugin={plugin}>
      <div className="plugin-fullpage-header">
        <button type="button" className="btn-secondary" onClick={onBack}>
          ← Back
        </button>
        <h2 className="plugin-fullpage-title">{title}</h2>
        <ExperimentalBadge stability={stability} testId="plugin-fullpage-experimental" />
      </div>
      <iframe
        // Remount per src instead of re-pointing the SAME iframe: changing a
        // live iframe's `src` pushes an entry onto the JOINT session history,
        // so the first browser Back after a plugin-to-plugin handoff would
        // only rewind the frame while the app's URL sat still. A fresh
        // element's first load adds no entry, so Back lands on the page the
        // user actually came from.
        key={src}
        ref={frameRef}
        className="plugin-fullpage-frame"
        data-testid="plugin-fullpage-frame"
        data-plugin={plugin}
        title={title}
        src={src}
        sandbox={pluginFrameSandbox(popups)}
        onLoad={(e) => guard.onLoad(e.currentTarget)}
      />
    </div>
  )
}

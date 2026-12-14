import { useEffect, useRef, useState } from 'react'
import Modal from './Modal'
import { authedFetch } from '../store/auth'
import { withPluginTheme } from '../util/appearance'
import usePluginDataForward from '../hooks/usePluginDataForward'
import { resolvePluginUiPath } from '../utils/pluginUiPath'
import { pluginFrameSandbox } from '../utils/pluginFrameSandbox'
import { createPluginFrameGuard } from '../utils/pluginFrameGuard'

interface Props {
  /** Human label for the panel (the iframe/page title). */
  title: string
  /** Plugin that declared this panel — scopes the plugin-data event forward
   *  to this panel's own plugin (and stable test ids). */
  plugin: string
  /** Server-absolute `/plugin-api/*` path the host embeds in the iframe. */
  path: string
  onClose: () => void
  /** The plugin's manifest asks for `ui.popups` (keeps `allow-popups`). */
  popups?: boolean
}

/** Methods a panel iframe may use through the data bridge. */
const ALLOWED_METHODS = new Set(['GET', 'POST', 'PUT', 'PATCH', 'DELETE'])

/**
 * Renders a plugin-contributed UI panel in a sandboxed `<iframe>` pointed
 * at the plugin's own `/plugin-api/*` page. Core does not render the page —
 * the plugin owns it end to end; this is just the generic host frame.
 *
 * Security model:
 * - The iframe is sandboxed WITHOUT `allow-same-origin`, so the
 *   plugin-authored page runs with an opaque origin and cannot reach the host
 *   app's `localStorage` (where the session JWT lives) or script the parent.
 * - To let the page show the user's own data it does NOT get the token.
 *   Instead it asks, over `postMessage`, for a `/api/plugin-ui/*` request; the
 *   parent performs the authenticated fetch on its behalf and posts the
 *   response back. The JWT never leaves the parent, and the bridge refuses any
 *   path outside the `/api/plugin-ui/*` surface (which core already serves via
 *   the plugin under the user's authority) and any non-standard method.
 *
 * Message protocol (both directions target the opaque-origin iframe with `*`;
 * the parent authenticates the *source* instead: the iframe's `contentWindow`,
 * the opaque `'null'` origin, and a frame that has not navigated away from
 * the plugin page, see `createPluginFrameGuard`):
 *   page → parent: `{ type: 'plugin-ui-fetch', requestId, method, path, body? }`
 *   parent → page: `{ type: 'plugin-ui-fetch-result', requestId, status, body }`
 */
export default function PluginPanelModal({ title, plugin, path, onClose, popups }: Props) {
  const frameRef = useRef<HTMLIFrameElement | null>(null)

  // Push "your data changed" notifications into the sandboxed page so it
  // refreshes on change instead of polling.
  usePluginDataForward(frameRef, plugin)
  const [guard] = useState(createPluginFrameGuard)

  useEffect(() => {
    async function onMessage(e: MessageEvent) {
      // Only honor messages from THIS panel's own plugin page: the iframe's
      // window, the opaque origin of the sandboxed page, and no navigation
      // since it loaded (`createPluginFrameGuard`).
      const frame = frameRef.current
      if (!guard.accepts(frame, e)) return
      const msg = e.data
      if (!msg) return
      // The page asking for a one-time /ws/plugin-ui ticket. Minted for this
      // panel's OWN plugin — a page cannot request a foreign scope; the JWT
      // never enters the iframe.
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
      // Hard scope: only this plugin's own plugin-UI surface, no traversal
      // (literal or percent-encoded), allowed methods.
      const reqPath = resolvePluginUiPath(plugin, msg.path)
      if (!reqPath) {
        reply(403, JSON.stringify({ error: 'path not allowed' }))
        return
      }
      if (!ALLOWED_METHODS.has(method)) {
        reply(405, JSON.stringify({ error: 'method not allowed' }))
        return
      }
      try {
        const res = await authedFetch(reqPath, {
          method,
          headers: msg.body ? { 'content-type': 'application/json' } : undefined,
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

  return (
    <Modal
      onClose={onClose}
      className="plugin-panel-modal"
      maxWidth="min(960px, 96vw)"
      data-testid="plugin-panel-modal"
    >
      <h2 className="plugin-panel-title">{title}</h2>
      <iframe
        ref={frameRef}
        className="plugin-panel-frame"
        data-testid="plugin-panel-frame"
        data-plugin={plugin}
        title={title}
        src={withPluginTheme(path)}
        sandbox={pluginFrameSandbox(popups)}
        onLoad={(e) => guard.onLoad(e.currentTarget)}
      />
      <div className="form-actions">
        <button type="button" className="btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>
    </Modal>
  )
}

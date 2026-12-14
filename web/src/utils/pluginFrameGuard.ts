/**
 * Decides whether a `message` event comes from a plugin iframe's OWN page,
 * so the host's postMessage bridge (`plugin-ui-fetch`, the WebSocket ticket,
 * the open-page/-terminal/-session requests) answers only that page.
 *
 * Every message must pass all three checks:
 *
 * 1. Source: `e.source` is the frame's `contentWindow`.
 * 2. Origin: `e.origin` is `'null'`. Plugin iframes are sandboxed without
 *    `allow-same-origin` (`pluginFrameSandbox`) and plugin pages carry a
 *    `sandbox` CSP, so the plugin's own page always has an opaque origin.
 *    A sender with a real origin is not a sandboxed plugin page.
 * 3. Not navigated away: a frame navigated to another page keeps the same
 *    `contentWindow`, so (1) alone would let that page use the bridge, and
 *    the iframe sandbox gives it an opaque origin too, so (2) does not catch
 *    it either. Plugin pages are single-page apps (they route with
 *    `location.hash`, which fires no `load`), so the frame's FIRST `load` is
 *    the plugin page and any LATER `load` of the same element with the same
 *    `src` attribute is a navigation (or a reload) the host did not ask for.
 *    From then on every message is ignored, until React points the frame at
 *    a new `src` (or mounts a new iframe), which starts a fresh plugin page.
 *    Messages before the first `load` are accepted: a page's scripts run,
 *    and may ask for data, before its `load` event.
 *
 * Limit: the parent sees a navigation only when the new document's `load`
 * fires, so a script on the new page that posts before its own `load` is
 * still answered. The app's CSP `frame-src` is what stops a plugin frame
 * from loading another site in the first place.
 */
export interface PluginFrameGuard {
  /** Call from the iframe's `onLoad`. */
  onLoad: (frame: HTMLIFrameElement) => void
  /** True when `e` may be answered by the bridge for `frame`. */
  accepts: (frame: HTMLIFrameElement | null, e: MessageEvent) => frame is HTMLIFrameElement
}

export function createPluginFrameGuard(): PluginFrameGuard {
  // The element and `src` attribute the plugin page was last loaded for, and
  // whether that frame has loaded another document since.
  let loadedFrame: HTMLIFrameElement | null = null
  let loadedSrc: string | null = null
  let navigated = false

  const fresh = (frame: HTMLIFrameElement) =>
    frame !== loadedFrame || frame.getAttribute('src') !== loadedSrc

  return {
    onLoad(frame) {
      if (fresh(frame)) {
        loadedFrame = frame
        loadedSrc = frame.getAttribute('src')
        navigated = false
      } else {
        navigated = true
      }
    },
    accepts(frame, e): frame is HTMLIFrameElement {
      if (!frame || e.source !== frame.contentWindow) return false
      if (e.origin !== 'null') return false
      return fresh(frame) || !navigated
    },
  }
}

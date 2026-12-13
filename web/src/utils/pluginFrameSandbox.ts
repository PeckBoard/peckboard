/**
 * The `sandbox` attribute of a plugin page iframe. Never `allow-same-origin`
 * (the page runs with an opaque origin and cannot reach the app's storage).
 * `allow-popups` only when the plugin's manifest asks for `ui.popups`; the
 * catalog reports that as `popups` on each UI item.
 */
export function pluginFrameSandbox(popups?: boolean): string {
  return popups
    ? 'allow-scripts allow-forms allow-popups allow-downloads'
    : 'allow-scripts allow-forms allow-downloads'
}

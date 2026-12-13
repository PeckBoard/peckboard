import { create } from 'zustand'

/**
 * Which plugin the app-wide consent dialog (`PluginConsentHost`) shows. Any
 * screen asks for a plugin with `open(id)` (Settings → Plugins "Review
 * access", a legacy plugin's one-click update); without a request the host
 * prompts for the first plugin awaiting a decision. One dialog app-wide, so
 * a request and the automatic prompt never stack.
 */
interface PluginConsentState {
  /** Plugin id asked for explicitly, or `null`. */
  requested: string | null
  /** Plugins the operator put off ("Later") for this page load. */
  dismissed: string[]
  open: (id: string) => void
  /** Close; `later` also keeps the automatic prompt from reopening it. */
  close: (id: string, later?: boolean) => void
}

export const usePluginConsentStore = create<PluginConsentState>((set) => ({
  requested: null,
  dismissed: [],
  open: (id) => set((s) => ({ requested: id, dismissed: s.dismissed.filter((d) => d !== id) })),
  close: (id, later) =>
    set((s) => ({
      requested: s.requested === id ? null : s.requested,
      dismissed: later && !s.dismissed.includes(id) ? [...s.dismissed, id] : s.dismissed,
    })),
}))

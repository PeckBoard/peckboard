import { useEffect, useRef } from 'react'
import { compareVersions, inUseVersion, type Skill, type SkillSource } from '../../store/skills'

/** Dispatched on `window` by the settings page when the server's
 *  `skills-changed` WS event arrives: installed skills, presets or memory
 *  items changed somewhere (another tab, an agent, a website request). */
export const SKILLS_CHANGED_EVENT = 'peckboard:skills-changed'

/** Run `onChange` whenever `SKILLS_CHANGED_EVENT` fires. */
export function useSkillsChanged(onChange: () => void) {
  const ref = useRef(onChange)
  useEffect(() => {
    ref.current = onChange
  })
  useEffect(() => {
    const handler = () => ref.current()
    window.addEventListener(SKILLS_CHANGED_EVENT, handler)
    return () => window.removeEventListener(SKILLS_CHANGED_EVENT, handler)
  }, [])
}
/** In-app navigation to a Settings page (`/settings/<page>?<search>`), the
 *  way other settings deep links do it. */
export function openSettingsPage(page: string, search = '') {
  const url = `/settings/${page}${search ? `?${search}` : ''}`
  if (window.location.pathname + window.location.search !== url) {
    window.history.pushState(null, '', url)
  }
  window.dispatchEvent(new PopStateEvent('popstate'))
}

/** Two letters for the tile in front of a card or row ("Board Design
 *  Review" → "BD", "release-steps" → "RS", "docker" → "DO"). */
export function initials(title: string): string {
  const words = title
    .split(/[\s\-_.]+/)
    .map((w) => w.replace(/[^\p{L}\p{N}]/gu, ''))
    .filter(Boolean)
  if (words.length === 0) return '?'
  const two = words.length === 1 ? words[0].slice(0, 2) : words[0][0] + words[1][0]
  return two.toUpperCase()
}

/** Where something comes from, in plain words. */
export function sourceLabel(sourceId: string | null, sources: SkillSource[]): string {
  if (!sourceId) return 'This server'
  const src = sources.find((s) => s.id === sourceId)
  if (!src) return 'Source'
  return src.kind === 'public' ? 'Public hub' : `Team · ${src.name}`
}

/** The newest of a list of versions, or null for an empty list. */
export function newestOf(versions: readonly string[]): string | null {
  let best: string | null = null
  for (const v of versions) if (best === null || compareVersions(v, best) > 0) best = v
  return best
}

/** The newer version a subscription can move to, or null when it is
 *  current (or not a subscription). `available` is every version its
 *  source publishes. */
export function updateFor(skill: Skill, available: readonly string[] | undefined): string | null {
  if (!skill.subscribed || !skill.source_id) return null
  const newest = newestOf([...(available ?? []), skill.version])
  if (!newest) return null
  return compareVersions(inUseVersion(skill), newest) < 0 ? newest : null
}

/** Move a subscription to `newest`. Re-subscribing moves its head to the
 *  source's latest; a pinned one is re-pinned to `newest`, one that follows
 *  Latest keeps following it. */
export function updateSubscription(
  subscribe: (sourceId: string, name: string, version: string | null) => Promise<void>,
  skill: Skill,
  newest: string,
): Promise<void> {
  if (!skill.source_id) return Promise.resolve()
  return subscribe(skill.source_id, skill.name, skill.pinned_version ? newest : null)
}

/** Key a skill by where it lives, the same for a catalog row and an
 *  installed one. */
export const skillKey = (s: { source_id: string | null; name: string }) =>
  `${s.source_id ?? 'local'}:${s.name}`

/** "just now", "5 min ago", "2 h ago", "Yesterday", then a date. */
export function ago(ms: number): string {
  if (!ms) return ''
  const s = Math.max(0, (Date.now() - ms) / 1000)
  if (s < 45) return 'just now'
  if (s < 3600) return `${Math.round(s / 60)} min ago`
  if (s < 86400) return `${Math.round(s / 3600)} h ago`
  if (s < 2 * 86400) return 'Yesterday'
  return new Date(ms).toLocaleDateString([], { month: 'short', day: 'numeric' })
}

/** Duration left until `iso`, e.g. "6 h 12 min"; null once it has passed. */
export function timeLeft(iso: string | null | undefined): string | null {
  if (!iso) return null
  const ms = Date.parse(iso) - Date.now()
  if (isNaN(ms) || ms <= 0) return null
  const min = Math.round(ms / 60000)
  if (min < 60) return `${min} min`
  const h = Math.floor(min / 60)
  const m = min % 60
  return m ? `${h} h ${m} min` : `${h} h`
}

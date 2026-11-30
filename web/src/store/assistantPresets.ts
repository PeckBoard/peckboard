import { authedFetch } from './auth'
import { qs, readJson, send, type PublishResult } from './skills'

/**
 * Assistant presets — the ready-made jobs in the "Add assistant" gallery.
 * They live in the skills system (`/api/assistant-presets`), so errors come
 * back in the skills shapes: `readJson` throws `Error(error)` or, for the
 * content check on share, `GuardError`.
 */

export type PresetOrigin = 'builtin' | 'private' | 'team' | 'public'

export interface AssistantPreset {
  /** Built-in id ("coder"), installed row id, or `<source_id>:<slug>` for a
   *  catalog entry that is not installed. */
  id: string
  title: string
  summary: string
  /** Suggested assistant name, may be "". */
  name: string
  /** `null` only for a catalog entry that is not installed. */
  job: string | null
  icon: string
  color: string
  origin: PresetOrigin
  slug: string | null
  source_id: string | null
  source_name: string | null
  /** Publisher handle, public catalog entries only. */
  author: string | null
  version: string | null
  /** In this install's gallery. */
  installed: boolean
  /** True only for private presets. */
  editable: boolean
}

/** What the preset editor sends. */
export interface PresetInput {
  title: string
  summary: string
  name: string
  color: string
  job: string
}

export interface PresetCatalog {
  items: AssistantPreset[]
  /** Sources whose catalog could not be read this time (shown, not fatal). */
  errors: { source_id: string; source_name: string; error: string }[]
}

const BASE = '/api/assistant-presets'

/** The value an assistant records as the preset it was made from. */
export const presetTemplateKey = (p: Pick<AssistantPreset, 'id' | 'slug'>) => p.slug ?? p.id

/** Private presets and added team / public ones (no built-ins). */
export async function listPresets(): Promise<AssistantPreset[]> {
  const body = await readJson<{ presets?: AssistantPreset[] }>(await authedFetch(BASE))
  return body?.presets ?? []
}

export async function createPreset(input: PresetInput): Promise<AssistantPreset> {
  return readJson<AssistantPreset>(await send(BASE, 'POST', input))
}

export async function updatePreset(id: string, input: PresetInput): Promise<AssistantPreset> {
  return readJson<AssistantPreset>(await send(`${BASE}/${encodeURIComponent(id)}`, 'PUT', input))
}

/** Deletes a private preset; takes a team / public one out of the gallery. */
export async function deletePreset(id: string): Promise<void> {
  await readJson(await send(`${BASE}/${encodeURIComponent(id)}`, 'DELETE'))
}

/** The team and public catalogs. */
export async function browsePresets(q: string, sourceId?: string): Promise<PresetCatalog> {
  const body = await readJson<Partial<PresetCatalog>>(
    await authedFetch(`${BASE}/browse${qs({ q, source_id: sourceId })}`),
  )
  return { items: body?.items ?? [], errors: body?.errors ?? [] }
}

/** One catalog preset with its job, without adding it. */
export async function previewPreset(sourceId: string, slug: string): Promise<AssistantPreset> {
  return readJson<AssistantPreset>(
    await authedFetch(`${BASE}/preview${qs({ source_id: sourceId, name: slug })}`),
  )
}

/** Add a catalog preset to this install's gallery. */
export async function addPreset(sourceId: string, slug: string): Promise<AssistantPreset> {
  return readJson<AssistantPreset>(
    await send(`${BASE}/add`, 'POST', { source_id: sourceId, name: slug }),
  )
}

/** Share a private preset with a team repository or Peckboard Public. A
 *  content-check refusal throws `GuardError`. */
export async function sharePreset(id: string, targetSourceId: string): Promise<PublishResult> {
  return readJson<PublishResult>(
    await send(`${BASE}/${encodeURIComponent(id)}/share`, 'POST', {
      target_source_id: targetSourceId,
    }),
  )
}

/** The small tag a gallery card or browser row wears: where it came from. */
export function originLabel(p: Pick<AssistantPreset, 'origin' | 'source_name'>): string | null {
  switch (p.origin) {
    case 'private':
      return 'Private'
    case 'team':
      return p.source_name || 'Team'
    case 'public':
      return 'Public'
    default:
      return null
  }
}

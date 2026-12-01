import { authedFetch } from './auth'
import type { MemoryCategory } from './memoryItems'
import { qs, readJson, send } from './skills'

/**
 * Versions of one assistant: what it was installed from, what changed here,
 * the three-way update, backups, unpublishing and what deleting it would
 * remove. Shapes follow `src/service/skills/versions.rs`. Admin only.
 */

export type VersionScope = 'public' | 'team' | 'private'

export interface VersionsView {
  origin: {
    name: string
    source_id: string | null
    source_name: string | null
    scope: VersionScope
  } | null
  /** The installed version. */
  version: string | null
  edited: { job: boolean; skills: boolean; notes: number } | null
  update_available: string | null
  checked_at: string | null
  /** What its source offers, newest first. */
  versions: { version: string; changes: string[]; current: boolean; newer: boolean }[]
  backups: { id: string; version: string | null; reason: string; created_at: string }[]
  /** Versions this server published of it. `source_id` is `''` for a
   *  private preset. */
  publications: {
    preset_name: string
    version: string
    source_id: string
    source_name: string | null
    scope: VersionScope
    published_at: string
    unpublished_at: string | null
  }[]
  /** Why the source could not be read, when it could not. */
  error: string | null
}

export type SkillChoice = 'update' | 'keep' | 'add' | 'skip' | 'detach'

export interface SkillChange {
  name: string
  kind: 'update' | 'add' | 'drop' | 'unavailable'
  from: string | null
  to: string | null
  note: string | null
  default: SkillChoice | ''
}

export interface UpdatePlan {
  title: string
  source_name: string | null
  from_version: string
  to_version: string
  job: {
    base: string | null
    mine: string
    theirs: string
    mine_edited: boolean
    theirs_changed: boolean
    default: 'mine' | 'theirs'
  }
  skills: SkillChange[]
  notes: { category: MemoryCategory; text: string; origin: string }[]
}

export interface UpdateInput {
  version: string
  job: 'mine' | 'theirs'
  skills: Record<string, SkillChoice>
  /** The new notes to add, by text. */
  notes: string[]
}

export interface DeletePlan {
  skills_remove: { id: string; name: string }[]
  skills_stay: { name: string; why: string }[]
  notes: number
  /** Versions this server published that can be unpublished. */
  published: number
}

export interface DeleteOptions {
  remove_skills: boolean
  keep_memory: boolean
  unpublish: boolean
}

const url = (id: string) => `/api/assistants/${encodeURIComponent(id)}`

export async function getVersions(id: string): Promise<VersionsView> {
  const body = await readJson<VersionsView>(await authedFetch(`${url(id)}/versions`))
  return {
    ...body,
    versions: body.versions ?? [],
    backups: body.backups ?? [],
    publications: body.publications ?? [],
  }
}

export async function getUpdatePlan(id: string, version?: string): Promise<UpdatePlan> {
  const body = await readJson<UpdatePlan>(
    await authedFetch(`${url(id)}/update-plan${qs({ version })}`),
  )
  return { ...body, skills: body.skills ?? [], notes: body.notes ?? [] }
}

export async function applyUpdate(id: string, input: UpdateInput): Promise<string[]> {
  const body = await readJson<{ warnings?: string[] }>(
    await send(`${url(id)}/update`, 'POST', input),
  )
  return body.warnings ?? []
}

export async function restoreBackup(id: string, backupId: string): Promise<string[]> {
  const body = await readJson<{ warnings?: string[] }>(
    await send(`${url(id)}/backups/${encodeURIComponent(backupId)}/restore`, 'POST'),
  )
  return body.warnings ?? []
}

export async function unpublishVersion(
  id: string,
  version: string,
  sourceId: string,
): Promise<void> {
  await readJson(await send(`${url(id)}/unpublish`, 'POST', { version, source_id: sourceId }))
}

export async function getDeletePlan(id: string): Promise<DeletePlan> {
  const body = await readJson<DeletePlan>(await authedFetch(`${url(id)}/delete-plan`))
  return {
    ...body,
    skills_remove: body.skills_remove ?? [],
    skills_stay: body.skills_stay ?? [],
  }
}

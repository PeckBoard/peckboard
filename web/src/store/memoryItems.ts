import { authedFetch } from './auth'
import { qs, readJson, send, type SessionSkills } from './skills'

/**
 * An assistant's skills and memory. Its skills are those of its
 * conversation (`/api/assistants/{id}/skills`); memory items are notes an
 * assistant starts with, kept in the skills system (`/api/memory-items`), so
 * errors come back in the skills shapes (`readJson` throws `Error(error)`).
 */

export type MemoryCategory = 'fact' | 'preference' | 'convention' | 'decision' | 'pending'

export const MEMORY_CATEGORY_LABEL: Record<MemoryCategory, string> = {
  fact: 'Fact',
  preference: 'Preference',
  convention: 'Convention',
  decision: 'Decision',
  pending: 'Pending',
}

export interface MemoryNote {
  category: MemoryCategory
  text: string
}

export interface MemoryItem {
  /** Installed row id, or `<source_id>:<name>` for a catalog entry. */
  id: string
  name: string
  title: string
  description: string
  origin: 'private' | 'team' | 'public'
  source_id: string | null
  source_name: string | null
  version: string | null
  /** `null` for a catalog entry that is not installed. */
  notes: MemoryNote[] | null
  installed: boolean
  editable: boolean
}

/** How much an assistant remembers. */
export interface MemorySummary {
  /** Its Recent Memory ring. */
  recent: number
  /** Its conversation's own notes. */
  notes: number
  /** Of `notes`, those installed from a memory item. */
  installed: number
}

export interface AssistantSkills extends SessionSkills {
  memory: MemorySummary
}

/** One note an export would carry, with what the note screen found. */
export interface ExportNote {
  from: 'recent' | 'note'
  category: MemoryCategory
  text: string
  /** Finding kinds: `phone`, `password`, `street_address`, `email`, … */
  flags: string[]
  /** The findings with the matched value redacted. */
  excerpts: string[]
  /** Ticked to start with (never when something was found). */
  include: boolean
}

/** Plain words for a finding kind. */
export function flagLabel(kind: string): string {
  switch (kind) {
    case 'phone':
      return 'Phone number'
    case 'password':
      return 'Looks like a password'
    case 'street_address':
      return 'Street address'
    case 'email':
      return 'Email address'
    case 'private_ip':
      return 'Private network address'
    case 'internal_host':
      return 'Internal host name'
    case 'home_path':
      return 'Home folder path'
    case 'configured_secret':
      return 'One of your saved secrets'
    case 'private_key':
      return 'Private key'
    default:
      return 'Looks like a key or token'
  }
}

const emptyMemory: MemorySummary = { recent: 0, notes: 0, installed: 0 }

function normSkills(body: Partial<AssistantSkills> | undefined): AssistantSkills {
  return {
    skills: body?.skills ?? [],
    groups: body?.groups ?? [],
    resolved: body?.resolved ?? [],
    memory: { ...emptyMemory, ...(body?.memory ?? {}) },
  }
}

const skillsUrl = (assistantId: string) =>
  `/api/assistants/${encodeURIComponent(assistantId)}/skills`

export async function getAssistantSkills(assistantId: string): Promise<AssistantSkills> {
  return normSkills(await readJson(await authedFetch(skillsUrl(assistantId))))
}

/** Replace the skills the assistant always uses (ids). */
export async function putAssistantSkills(
  assistantId: string,
  skills: string[],
): Promise<AssistantSkills> {
  return normSkills(await readJson(await send(skillsUrl(assistantId), 'PUT', { skills })))
}

const BASE = '/api/memory-items'

export async function listMemoryItems(): Promise<MemoryItem[]> {
  const body = await readJson<{ items?: MemoryItem[] }>(await authedFetch(BASE))
  return body?.items ?? []
}

/** Save notes as a new private memory item (what Export does). */
export async function createMemoryItem(input: {
  name?: string
  description: string
  notes: MemoryNote[]
}): Promise<MemoryItem> {
  return readJson<MemoryItem>(await send(BASE, 'POST', input))
}

export async function exportPreview(
  assistantId: string,
): Promise<{ assistant: { id: string; name: string }; notes: ExportNote[] }> {
  const body = await readJson<{
    assistant: { id: string; name: string }
    notes?: ExportNote[]
  }>(await authedFetch(`${BASE}/export-preview${qs({ assistant: assistantId })}`))
  return { assistant: body.assistant, notes: body.notes ?? [] }
}

/** Add an item's notes to an assistant's own notes. */
export async function installMemoryItem(
  itemId: string,
  assistantId: string,
): Promise<{ added: number; skipped: number; origin: string }> {
  return readJson(
    await send(`${BASE}/${encodeURIComponent(itemId)}/install`, 'POST', {
      assistant_id: assistantId,
    }),
  )
}

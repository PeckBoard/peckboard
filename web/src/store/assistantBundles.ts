import { authedFetch } from './auth'
import { qs, readJson, send, type GuardFinding } from './skills'
import type { ExportNote, MemoryNote } from './memoryItems'

/**
 * Assistant bundles: an assistant published with the skills and memory it
 * brings (`/api/assistants/{id}/publish*`), and installed with them in one
 * confirmation (`/api/assistant-presets/bundle`, `/install`). Shapes follow
 * `src/service/skills/bundles.rs`.
 */

/** Who an assistant or one of its parts is shared with. `out` = not part of
 *  what is published. */
export type Share = 'public' | 'team' | 'private' | 'out'

export interface PlanTeam {
  id: string
  name: string
  /** The skill source linked to the team, if any. */
  source_id: string | null
  source_name: string | null
}

export interface PlanSkill {
  id: string
  name: string
  description: string
  version: string
  /** The text that goes out when it is published now. */
  body: string
  origin: 'local' | 'team' | 'public'
  /** A team skill: the team its source is linked to. */
  team_id: string | null
  source_name: string | null
  /** Why it can't be shared as it is (it can still be left out). */
  problem: string | null
}

export interface PublishPlan {
  assistant: { id: string; name: string; job: string; color: string | null }
  teams: PlanTeam[]
  public_source: { id: string; name: string } | null
  skills: PlanSkill[]
  memory: ExportNote[]
  /** The choices of the last publish; `null` if it was never published. */
  previous: PreviousPublish | null
}

export interface PreviousPublish {
  version: string
  scope: Exclude<Share, 'out'>
  team_id: string | null
  summary: string
  skills: { id: string; scope: Share; team_id?: string | null }[]
  memory: { scope: Share; team_id?: string | null }
  /** Suggested "what changed" lines. */
  changes: string[]
}

export interface PublishInput {
  scope: Exclude<Share, 'out'>
  team_id?: string
  summary: string
  skills: { id: string; scope: Share; team_id?: string }[]
  memory?: { scope: Share; team_id?: string; notes: MemoryNote[] }
  /** What changed in this version, one line each. */
  changes?: string[]
}

export interface PublishProblem {
  part: string
  message: string
  findings?: GuardFinding[]
}

/** `hub`, `team:<id>` or `local`. */
export type PartWhere = string

export interface PublishCheck {
  ok: boolean
  problems: PublishProblem[]
  preset: { name: string; title: string; where: PartWhere }
  parts: {
    kind: 'skill' | 'memory'
    name: string
    version?: string
    notes?: number
    where: PartWhere
  }[]
  left_out: string[]
}

export interface PublishedPart {
  kind: 'skill' | 'memory' | 'assistant'
  name: string
  version: string
  to: string
}

export interface PublishResult {
  preset: {
    id: string
    name: string
    version: string
    title: string
    where: PartWhere
    url: string | null
  }
  published: PublishedPart[]
  left_out: string[]
}

/** A publish that stopped: why, what had already gone out, and (for a
 *  refused check) the problems. */
export class PublishFailure extends Error {
  published: PublishedPart[]
  problems: PublishProblem[]
  constructor(message: string, published: PublishedPart[], problems: PublishProblem[]) {
    super(message)
    this.name = 'PublishFailure'
    this.published = published
    this.problems = problems
  }
}

const assistantUrl = (id: string) => `/api/assistants/${encodeURIComponent(id)}`

export async function getPublishPlan(assistantId: string): Promise<PublishPlan> {
  const body = await readJson<Partial<PublishPlan>>(
    await authedFetch(`${assistantUrl(assistantId)}/publish-plan`),
  )
  return {
    assistant: body.assistant ?? { id: assistantId, name: '', job: '', color: null },
    teams: body.teams ?? [],
    public_source: body.public_source ?? null,
    skills: body.skills ?? [],
    memory: body.memory ?? [],
    previous: body.previous ?? null,
  }
}

export async function checkPublish(
  assistantId: string,
  input: PublishInput,
): Promise<PublishCheck> {
  const body = await readJson<Partial<PublishCheck>>(
    await send(`${assistantUrl(assistantId)}/publish/check`, 'POST', input),
  )
  return {
    ok: !!body.ok,
    problems: body.problems ?? [],
    preset: body.preset ?? { name: '', title: '', where: 'local' },
    parts: body.parts ?? [],
    left_out: body.left_out ?? [],
  }
}

export async function publishAssistant(
  assistantId: string,
  input: PublishInput,
): Promise<PublishResult> {
  const res = await send(`${assistantUrl(assistantId)}/publish`, 'POST', input)
  if (res.ok) {
    const body = (await res.json()) as Partial<PublishResult>
    return {
      preset: body.preset!,
      published: body.published ?? [],
      left_out: body.left_out ?? [],
    }
  }
  const body = (await res.json().catch(() => null)) as {
    error?: string
    published?: PublishedPart[]
    problems?: PublishProblem[]
  } | null
  throw new PublishFailure(
    body?.error || `Request failed (${res.status})`,
    body?.published ?? [],
    body?.problems ?? [],
  )
}

// ── Install ─────────────────────────────────────────────────────────────

export type PartStatus = 'new' | 'installed' | 'differs' | 'not_included' | 'missing'

export interface BundlePart {
  kind: 'skill' | 'memory'
  name: string
  version: string
  /** `hub`, `team:<id>` or `local`. */
  source: PartWhere
  source_name: string | null
  status: PartStatus
  installed_version: string | null
  /** The source of the copy already here, when it is another one. */
  installed_via: string | null
  note: string | null
  /** A skill's instructions, as they would be installed. */
  text: string | null
  /** A memory part's notes. */
  notes: MemoryNote[] | null
}

export interface BundlePlan {
  source_id: string | null
  source_name: string | null
  name: string
  version: string
  title: string
  description: string
  /** A free name to start with (the user may change it). */
  assistant_name: string
  color: string
  job: string
  parts: BundlePart[]
}

export type PartChoice = 'keep' | 'take'

export interface BundleInstallResult {
  assistant_id: string
  assistant_name: string
  version: string
  installed: string[]
  kept: string[]
  memory_added: number
  skipped: { name: string; note: string | null }[]
  warnings: string[]
}

/** Why "Install all" was refused: `code` is the server's reason (`choose`,
 *  `name_taken`, `reserved_name`, `limit_reached`, …), `null` if none. */
export class BundleInstallError extends Error {
  code: string | null
  constructor(message: string, code: string | null) {
    super(message)
    this.name = 'BundleInstallError'
    this.code = code
  }
}

/** What installing a preset would do here. `sourceId` omitted = a private
 *  preset on this server. */
export async function getBundlePlan(p: {
  sourceId?: string | null
  name: string
  version?: string | null
}): Promise<BundlePlan> {
  const body = await readJson<BundlePlan>(
    await authedFetch(
      `/api/assistant-presets/bundle${qs({
        source_id: p.sourceId ?? undefined,
        name: p.name,
        version: p.version ?? undefined,
      })}`,
    ),
  )
  return { ...body, parts: body.parts ?? [] }
}

export async function installBundle(input: {
  source_id: string | null
  name: string
  version: string
  assistant_name: string
  choices: Record<string, PartChoice>
}): Promise<BundleInstallResult> {
  const res = await send('/api/assistant-presets/install', 'POST', input)
  if (res.ok) return (await res.json()) as BundleInstallResult
  const body = (await res.json().catch(() => null)) as { error?: string; code?: string } | null
  throw new BundleInstallError(body?.error || `Request failed (${res.status})`, body?.code ?? null)
}

/** The preset a gallery card or browser row stands for, when it may bring
 *  skills or memory (built-ins never do). */
export function bundleRef(p: {
  origin?: string | null
  slug?: string | null
  source_id?: string | null
  version?: string | null
}): { sourceId: string | null; name: string; version: string | null } | null {
  if (!p.slug || !p.origin || p.origin === 'builtin') return null
  return { sourceId: p.source_id ?? null, name: p.slug, version: p.version ?? null }
}

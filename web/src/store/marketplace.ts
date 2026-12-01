import { create } from 'zustand'
import { authedFetch } from './auth'
import { readJson, send } from './skills'
import { approveRequest, rejectRequest } from './teams'
import { approveCode } from './hubWeb'

/**
 * Settings → Marketplace: everything the PeckBoard websites and teams ask
 * of this server (`GET /api/hub-web/requests`, kept live by the
 * `marketplace-requests` WS event), the website activity log, "Let signed-in
 * websites make small changes directly", the live-connection state and the
 * notices shown for website actions. Admin only (the routes refuse others).
 */

/** One part of an assistant bundle install request (card G1). */
export interface BundlePart {
  kind: 'assistant' | 'skill' | 'memory'
  name: string
  title?: string | null
  version?: string | null
  /** `new` / `install`: will be added; `installed` / `via_team`: already
   *  here; `differs`: another version is here (keep it or take this one);
   *  `excluded`: not included (e.g. team members only). */
  state?: string | null
  note?: string | null
}

export interface SignInItem {
  type: 'sign_in'
  site: string
  browser: string
  expires_at: string
}

export interface InstallItem {
  type: 'install'
  id: string
  kind: 'skill' | 'assistant' | 'memory'
  name: string
  version: string
  site: string
  browser: string
  created_at: string
  title?: string | null
  author?: string | null
  parts?: BundlePart[] | null
}

export interface JoinItem {
  type: 'join'
  team_id: string
  team_name: string
  request_id: string
  source: 'invite' | 'public' | string
  label: string
  code: string | null
  genuine: boolean | null
  can_approve: boolean | null
  created_at: string | null
}

export interface ActionItem {
  type: 'action'
  id: string
  kind: string
  summary: string | null
  site: string
  browser: string
  /** Unix seconds. */
  created_at: number
  /** An assistant preset update: the assistants here it would change. */
  assistants?: { id: string; name: string }[]
  /** The full text the action would write (new instructions, listing
   * text): shown in full, so nothing is confirmed unread. */
  details?: { label: string; text: string }
}

export type RequestItem = SignInItem | InstallItem | JoinItem | ActionItem
export type RequestType = RequestItem['type']

/** One line of "What the websites did" (`website_actions`). */
export interface ActivityRow {
  id: string
  kind: string
  site: string
  browser: string
  status: 'waiting_confirm' | 'running' | 'done' | 'declined' | 'refused' | 'failed'
  code: string | null
  message: string | null
  /** Unix seconds. */
  created_at: number
  decided_at: number | null
  decided_by: string | null
  /** A direct rename, on the live event only: the old name. */
  undo?: { assistant_id: string; name: string } | null
}

export interface WebsiteSettings {
  direct: boolean
  allowed: string[]
  direct_kinds: string[]
}

export interface LiveStatus {
  registered: boolean
  connected: boolean
}

/** A request decided here, for the History tab (this browser only; website
 *  actions also come from the server's log). */
export interface Decision {
  key: string
  type: RequestType
  text: string
  outcome: 'accepted' | 'declined'
  label: string
  at: number
}

export interface Notice {
  id: number
  title: string
  detail?: string
  actionLabel?: string
  onAction?: () => void | Promise<void>
  tone?: 'info' | 'warn'
}

/** Stable key of a request row. */
export function requestKey(r: RequestItem): string {
  switch (r.type) {
    case 'sign_in':
      return `sign_in:${r.site}:${r.browser}:${r.expires_at}`
    case 'install':
      return `install:${r.id}`
    case 'join':
      return `join:${r.team_id}:${r.request_id}`
    case 'action':
      return `action:${r.id}`
  }
}

/** When it was asked, in ms (0 when unknown). */
export function requestTime(r: RequestItem): number {
  if (r.type === 'action') return r.created_at * 1000
  const at = r.type === 'sign_in' ? null : r.created_at
  const t = at ? Date.parse(at) : NaN
  return isNaN(t) ? 0 : t
}

/** Kinds whose Accept removes or gives something away: danger style. */
const DANGER_KINDS = new Set([
  'remove_skill',
  'delete_assistant',
  'remove_member',
  'leave_team',
  'unpublish',
  'transfer',
])

export function isDanger(r: RequestItem): boolean {
  return r.type === 'action' && DANGER_KINDS.has(r.kind)
}

/** Plain words for an action kind. */
export const ACTION_WORDS: Record<string, string> = {
  install: 'Install',
  update: 'Update',
  set_enabled: 'Switch on or off',
  rename_assistant: 'Rename an assistant',
  edit_assistant_job: 'Edit an assistant’s job',
  delete_assistant: 'Delete an assistant',
  approve_join: 'Approve a join request',
  decline_join: 'Decline a join request',
  invite: 'Invite to a team',
  edit_listing: 'Edit a team’s public listing',
  remove_skill: 'Remove',
  remove_member: 'Remove a team member',
  leave_team: 'Leave a team',
  publish: 'Publish',
  unpublish: 'Unpublish',
  transfer: 'Hand over a team',
}

const DISMISSED_KEY = 'peckboard:marketplace-dismissed'
const HISTORY_KEY = 'peckboard:marketplace-history'
const MAX_HISTORY = 50

function loadList<T>(key: string): T[] {
  try {
    const v = JSON.parse(localStorage.getItem(key) ?? '[]') as unknown
    return Array.isArray(v) ? (v as T[]) : []
  } catch {
    return []
  }
}

function saveList(key: string, list: unknown[]) {
  try {
    localStorage.setItem(key, JSON.stringify(list))
  } catch {
    // Storage full or blocked: history just isn't kept.
  }
}
export interface DecideOutcome {
  failed: boolean
  message: string | null
}

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

interface MarketplaceState {
  items: RequestItem[]
  loaded: boolean
  error: string | null
  /** Keys of rows playing their leave animation. */
  leaving: string[]
  /** Keys that arrived after the first load (play the arrive animation). */
  fresh: string[]
  /** Sign-ins declined here (there is no decline on the server). */
  dismissed: string[]
  decisions: Decision[]
  activity: ActivityRow[]
  activityLoaded: boolean
  activityError: string | null
  settings: WebsiteSettings | null
  settingsError: string | null
  live: LiveStatus | null
  notices: Notice[]
  load: (refresh?: boolean) => Promise<void>
  /** A `marketplace-requests` event. */
  apply: (data: unknown) => void
  /** Accept or decline a row. Throws with a readable message when nothing
   *  happened (the row stays); `failed` when a confirmed website action ran
   *  but could not be done (the row goes, the message says why). */
  decide: (
    r: RequestItem,
    accept: boolean,
    opts?: {
      code?: string
      fingerprint?: string | null
      choices?: Record<string, 'keep' | 'take'>
      /** A memory item: the assistant whose notes it joins. */
      assistantId?: string
      /** A held action: the choices made in its dialog. */
      answers?: unknown
    },
  ) => Promise<DecideOutcome>
  loadActivity: () => Promise<void>
  /** A `website-action` event. */
  onAction: (row: ActivityRow) => void
  loadSettings: () => Promise<void>
  saveSettings: (direct: boolean) => Promise<void>
  loadLive: () => Promise<void>
  notify: (n: Omit<Notice, 'id'>) => void
  dismissNotice: (id: number) => void
}

let noticeSeq = 0
const LEAVE_MS = 280

function normItems(data: unknown): RequestItem[] {
  const items = (data as { items?: unknown } | null)?.items
  return Array.isArray(items) ? (items as RequestItem[]) : []
}

/** What a row asks, in one line (History, notices). */
export function requestText(r: RequestItem): string {
  switch (r.type) {
    case 'sign_in':
      return `Sign in to ${r.site || 'a website'} as this PeckBoard (${r.browser || 'a browser'})`
    case 'install': {
      const what =
        r.kind === 'assistant' ? 'assistant preset' : r.kind === 'memory' ? 'memory item' : 'skill'
      return `Install the ${what} ${r.title || r.name}${r.version ? ` ${r.version}` : ''}`
    }
    case 'join':
      return `${r.label || 'A server'} wants to join ${r.team_name}`
    case 'action':
      return (r.summary || ACTION_WORDS[r.kind] || 'A website action').replace(/\.$/, '')
  }
}

function acceptLabel(r: RequestItem): string {
  if (r.type === 'install') return 'Installed'
  if (r.type === 'action') return isDanger(r) ? 'Removed' : 'Done'
  return 'Approved'
}

export const useMarketplaceStore = create<MarketplaceState>((set, get) => ({
  items: [],
  loaded: false,
  error: null,
  leaving: [],
  fresh: [],
  dismissed: loadList<string>(DISMISSED_KEY),
  decisions: loadList<Decision>(HISTORY_KEY),
  activity: [],
  activityLoaded: false,
  activityError: null,
  settings: null,
  settingsError: null,
  live: null,
  notices: [],

  load: async (refresh = false) => {
    try {
      const body = await readJson<unknown>(
        await authedFetch(`/api/hub-web/requests${refresh ? '?refresh=true' : ''}`),
      )
      get().apply(body)
      set({ error: null })
    } catch (e) {
      set({ error: msg(e), loaded: true })
    }
  },
  apply: (data) => {
    const next = normItems(data)
    const { loaded, items, leaving, dismissed } = get()
    const before = new Set(items.map(requestKey))
    const added = loaded ? next.filter((r) => !before.has(requestKey(r))) : []
    const keys = new Set(next.map(requestKey))
    // A row playing its leave animation stays until the animation ends.
    const stillLeaving = items.filter(
      (r) => leaving.includes(requestKey(r)) && !keys.has(requestKey(r)),
    )
    set({
      items: [...next, ...stillLeaving],
      loaded: true,
      fresh: added.map(requestKey),
      // Forget declined sign-ins that are gone.
      dismissed: dismissed.filter((k) => keys.has(k)),
    })
    for (const r of added) {
      if (r.type === 'sign_in' && dismissed.includes(requestKey(r))) continue
      get().notify({
        title: `New request: ${requestText(r)}`,
        detail: `${r.type === 'join' ? r.team_name : r.site || 'PeckBoard websites'} · open Requests`,
        actionLabel: 'Open',
        onAction: () => openSettings('requests'),
      })
    }
  },

  decide: async (r, accept, opts) => {
    const key = requestKey(r)
    let outcome: DecideOutcome = { failed: false, message: null }
    if (r.type === 'install') {
      const res = await readJson<
        { warning?: string; memory?: { assistant_name?: string; added?: number } } | undefined
      >(
        await send(
          `/api/hub-web/install-requests/${encodeURIComponent(r.id)}/${accept ? 'install' : 'decline'}`,
          'POST',
          // A bundle's keep-or-take answers for the skills that differ; a
          // memory item's assistant.
          accept && (opts?.choices || opts?.assistantId)
            ? {
                ...(opts.choices ? { choices: opts.choices } : {}),
                ...(opts.assistantId ? { assistant_id: opts.assistantId } : {}),
              }
            : undefined,
        ),
      )
      if (res?.warning) {
        outcome = { failed: false, message: res.warning }
      } else if (res?.memory) {
        const n = res.memory.added ?? 0
        outcome = {
          failed: false,
          message: `${n} note${n === 1 ? '' : 's'} added to ${res.memory.assistant_name ?? 'the assistant'}.`,
        }
      }
    } else if (r.type === 'join') {
      if (accept) await approveRequest(r.team_id, r.request_id)
      else await rejectRequest(r.team_id, r.request_id)
    } else if (r.type === 'action') {
      const res = await readJson<{ status?: string; message?: string } | undefined>(
        await send(
          `/api/hub-web/actions/${encodeURIComponent(r.id)}/${accept ? 'confirm' : 'decline'}`,
          'POST',
          accept ? opts?.answers : undefined,
        ),
      )
      // A confirmed action that could not be done is no longer waiting
      // either: the row goes, the notice says why.
      if (accept && res?.status && res.status !== 'done') {
        outcome = { failed: true, message: res.message ?? 'It could not be done.' }
      } else if (res?.message) {
        outcome = { failed: false, message: res.message }
      }
    } else if (r.type === 'sign_in') {
      if (accept) {
        // Approve binds the browser key the admin was shown and compared.
        await approveCode(opts?.code ?? '', opts?.fingerprint ?? null)
      } else {
        const dismissed = [...get().dismissed, key]
        saveList(DISMISSED_KEY, dismissed)
        set({ dismissed })
      }
    }
    // Animate out, then drop the row (the server's next list agrees).
    set({ leaving: [...get().leaving, key] })
    window.setTimeout(() => {
      set({
        items: get().items.filter((x) => requestKey(x) !== key),
        leaving: get().leaving.filter((k) => k !== key),
      })
    }, LEAVE_MS)
    const decision: Decision = {
      key,
      type: r.type,
      text: requestText(r),
      outcome: accept ? 'accepted' : 'declined',
      label: accept ? (outcome.failed ? 'Not done' : acceptLabel(r)) : 'Declined',
      at: Date.now(),
    }
    const decisions = [decision, ...get().decisions.filter((d) => d.key !== key)].slice(
      0,
      MAX_HISTORY,
    )
    saveList(HISTORY_KEY, decisions)
    set({ decisions })
    if (r.type === 'action') void get().loadActivity()
    return outcome
  },

  loadActivity: async () => {
    try {
      const body = await readJson<{ items?: ActivityRow[] }>(
        await authedFetch('/api/hub-web/activity'),
      )
      set({ activity: body?.items ?? [], activityLoaded: true, activityError: null })
    } catch (e) {
      set({ activityError: msg(e), activityLoaded: true })
    }
  },

  onAction: (row) => {
    const rest = get().activity.filter((a) => a.id !== row.id)
    set({ activity: [row, ...rest] })
    // An admin's own confirm/decline is not news; a held one shows up as a
    // new request. Everything a website did on its own gets a notice.
    if (row.decided_by || row.status === 'waiting_confirm' || row.status === 'running') return
    const where = `${row.site}${row.browser ? ` · ${row.browser}` : ''}`
    if (row.status === 'done') {
      const undo = row.undo
      get().notify({
        title: `The website: ${row.message || ACTION_WORDS[row.kind] || 'made a change'}`,
        detail: where,
        actionLabel: undo ? 'Undo' : undefined,
        onAction: undo
          ? async () => {
              await readJson(
                await send(`/api/assistants/${encodeURIComponent(undo.assistant_id)}`, 'PUT', {
                  name: undo.name,
                }),
              )
              get().notify({ title: `Undone: the name is ${undo.name} again.` })
            }
          : undefined,
      })
    } else {
      get().notify({
        title: `A website action was ${row.status === 'refused' ? 'refused' : 'not done'}: ${
          row.message || ACTION_WORDS[row.kind] || row.kind
        }`,
        detail: where,
        tone: 'warn',
      })
    }
  },

  loadSettings: async () => {
    try {
      set({
        settings: await readJson<WebsiteSettings>(await authedFetch('/api/hub-web/settings')),
        settingsError: null,
      })
    } catch (e) {
      set({ settingsError: msg(e) })
    }
  },

  saveSettings: async (direct) => {
    const prev = get().settings
    if (prev) set({ settings: { ...prev, direct }, settingsError: null })
    try {
      set({
        settings: await readJson<WebsiteSettings>(
          await send('/api/hub-web/settings', 'PUT', { direct }),
        ),
      })
    } catch (e) {
      set({ settings: prev, settingsError: msg(e) })
    }
  },

  loadLive: async () => {
    try {
      set({ live: await readJson<LiveStatus>(await authedFetch('/api/hub-web/live')) })
    } catch {
      set({ live: null })
    }
  },

  notify: (n) => {
    const id = ++noticeSeq
    set({ notices: [...get().notices, { ...n, id }].slice(-4) })
    window.setTimeout(() => get().dismissNotice(id), n.actionLabel ? 10_000 : 5_000)
  },

  dismissNotice: (id) => set({ notices: get().notices.filter((n) => n.id !== id) }),
}))

/** Rows still waiting (declined sign-ins hidden). */
export function waitingItems(s: Pick<MarketplaceState, 'items' | 'dismissed'>): RequestItem[] {
  return s.items.filter((r) => !s.dismissed.includes(requestKey(r)))
}

/** Open a settings sub-page from anywhere (App re-parses the URL). */
export function openSettings(page: string) {
  const path = `/settings/${page}`
  if (window.location.pathname === path) return
  history.pushState(null, '', path)
  window.dispatchEvent(new PopStateEvent('popstate'))
}

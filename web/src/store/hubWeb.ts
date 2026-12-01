import { create } from 'zustand'
import { readJson, send } from './skills'
import type { BundlePlan } from './assistantBundles'

/**
 * "Sign in with your PeckBoard" on the hosted sites (skills / assistant /
 * team .peckboard.com). The website shows a code; an admin checks and
 * approves it here, and this server tells the hub with a signed request
 * (`/api/hub-web/*`, admin only).
 */

/** Who is asking to sign in with a code. */
export interface WebLogin {
  code: string
  site: string
  browser: string
  started_at: string
  expires_at: string
  /** Of the browser's signing key, computed by this server; `null` for a
   *  browser without script (it can't act on the websites). */
  browser_key_fingerprint?: string | null
}

export interface WebSession {
  id: string
  site: string
  browser: string
  created_at: string
  last_seen_at: string | null
  expires_at: string
  /** From this server's own approval record of that site and browser:
   *  `null` when it has none (no key, or approved elsewhere). */
  browser_key_fingerprint?: string | null
  /** End of the trusted window (direct changes); `null` once closed. */
  trusted_until?: string | null
  /** The window never lasts past this. */
  trust_ends_by?: string | null
}

const CODE_CHARS = 8

/** Upper-case letters and digits only, at most 8 (dash and spaces dropped). */
export function codeChars(input: string): string {
  return input
    .toUpperCase()
    .replace(/[^A-Z0-9]/g, '')
    .slice(0, CODE_CHARS)
}

/** What the field shows: `XXXX-XXXX` as the user types or pastes. */
export function formatCode(input: string): string {
  const raw = codeChars(input)
  return raw.length > 4 ? `${raw.slice(0, 4)}-${raw.slice(4)}` : raw
}

export function isCompleteCode(input: string): boolean {
  return codeChars(input).length === CODE_CHARS
}

export async function checkCode(code: string): Promise<WebLogin> {
  return readJson(await send(`/api/hub-web/login/${encodeURIComponent(formatCode(code))}`, 'GET'))
}

export async function approveCode(
  code: string,
  fingerprint: string | null,
): Promise<{ expires_at: string; key_id?: string | null; handle?: string | null }> {
  return readJson(
    await send(`/api/hub-web/login/${encodeURIComponent(formatCode(code))}/approve`, 'POST', {
      browser_key_fingerprint: fingerprint,
    }),
  )
}

/** This PeckBoard on the websites, from the server's record of its last
 *  registration. */
export interface HubIdentity {
  registered: boolean
  key_id?: string | null
  handle?: string | null
  registered_at?: string | null
}
/** A website visitor pressed "Install to my PeckBoard". Only the kind and
 *  name come from the website; what gets installed is read from this
 *  server's own public source. */
export interface InstallRequest {
  id: string
  kind: 'skill' | 'assistant'
  name: string
  version: string
  site: string
  browser: string
  created_at: string
}

/** What a request would install, to read before installing. `text` is a
 *  skill's instructions or a preset's job. */
export interface InstallRequestDoc {
  request: InstallRequest
  version: string
  title: string
  description: string
  text: string
  assistant_name: string
  tags: string[]
  source_name: string
  installed: boolean
  /** What an assistant brings along, resolved for this server; `null` when
   *  it brings nothing (or it is not an assistant). */
  bundle?: BundlePlan | null
}

export interface InstallOutcome {
  kind: 'skill' | 'assistant'
  name: string
  item_id: string
  title: string
  version: string
  /** False when the website couldn't be told; it is installed either way. */
  reported: boolean
}

export async function readInstallRequest(id: string): Promise<InstallRequestDoc> {
  return readJson(await send(`/api/hub-web/install-requests/${encodeURIComponent(id)}`, 'GET'))
}

interface HubWebState {
  sessions: WebSession[]
  loading: boolean
  loaded: boolean
  error: string | null
  identity: HubIdentity | null
  identityError: string | null
  registering: boolean
  registerError: string | null
  requests: InstallRequest[]
  requestsLoading: boolean
  requestsLoaded: boolean
  requestsError: string | null
  load: () => Promise<void>
  end: (id: string) => Promise<void>
  endAll: () => Promise<void>
  loadIdentity: () => Promise<void>
  register: () => Promise<void>
  /** Ask the websites for waiting requests (`cached`: the server's list
   *  from its last check, without asking the websites). */
  loadRequests: (cached?: boolean) => Promise<void>
  installRequest: (id: string) => Promise<InstallOutcome>
  declineRequest: (id: string) => Promise<void>
}

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

/** Order of `loadRequests` calls, and the check of the websites in flight
 *  (0: none). A cached read that answers while a check runs, or after a
 *  newer call, is dropped, so the list never steps back to an older one. */
let requestsSeq = 0
let fullCheck = 0

export const useHubWebStore = create<HubWebState>((set, get) => ({
  sessions: [],
  loading: false,
  loaded: false,
  error: null,
  identity: null,
  identityError: null,
  registering: false,
  registerError: null,
  requests: [],
  requestsLoading: false,
  requestsLoaded: false,
  requestsError: null,
  load: async () => {
    set({ loading: true, error: null })
    try {
      const body = await readJson<{ sessions?: WebSession[] }>(
        await send('/api/hub-web/sessions', 'GET'),
      )
      set({ sessions: body?.sessions ?? [], loading: false, loaded: true })
    } catch (e) {
      set({ loading: false, error: msg(e) })
    }
  },
  end: async (id) => {
    await readJson<void>(await send(`/api/hub-web/sessions/${encodeURIComponent(id)}`, 'DELETE'))
    set({ sessions: get().sessions.filter((s) => s.id !== id) })
  },
  endAll: async () => {
    await readJson<void>(await send('/api/hub-web/sessions', 'DELETE'))
    set({ sessions: [] })
  },
  loadIdentity: async () => {
    set({ identityError: null })
    try {
      set({ identity: await readJson<HubIdentity>(await send('/api/hub-web/identity', 'GET')) })
    } catch (e) {
      set({ identityError: msg(e) })
    }
  },
  register: async () => {
    set({ registering: true, registerError: null })
    try {
      const r = await readJson<{ key_id: string; handle: string; registered_at: string }>(
        await send('/api/hub-web/register', 'POST'),
      )
      set({
        registering: false,
        identity: {
          registered: true,
          key_id: r.key_id,
          handle: r.handle,
          registered_at: r.registered_at,
        },
      })
    } catch (e) {
      set({ registering: false, registerError: msg(e) })
    }
  },
  loadRequests: async (cached = false) => {
    const seq = ++requestsSeq
    if (!cached) {
      fullCheck = seq
      set({ requestsLoading: true, requestsError: null })
    }
    try {
      const body = await readJson<{ requests?: InstallRequest[] }>(
        await send(`/api/hub-web/install-requests${cached ? '?cached=true' : ''}`, 'GET'),
      )
      const requests = body?.requests ?? []
      if (!cached) {
        // Only the newest check counts; its answer is fresher than any
        // cached read that went out while it ran.
        if (fullCheck !== seq) return
        fullCheck = 0
        set({ requests, requestsLoading: false, requestsLoaded: true })
      } else if (seq === requestsSeq && fullCheck === 0) {
        set({ requests })
      }
    } catch (e) {
      if (!cached && fullCheck === seq) {
        fullCheck = 0
        set({ requestsLoading: false, requestsError: msg(e), requestsLoaded: true })
      }
    }
  },
  installRequest: async (id) => {
    const out = await readJson<InstallOutcome>(
      await send(`/api/hub-web/install-requests/${encodeURIComponent(id)}/install`, 'POST'),
    )
    if (out.reported) set({ requests: get().requests.filter((r) => r.id !== id) })
    return out
  },
  declineRequest: async (id) => {
    await readJson<void>(
      await send(`/api/hub-web/install-requests/${encodeURIComponent(id)}/decline`, 'POST'),
    )
    set({ requests: get().requests.filter((r) => r.id !== id) })
  },
}))

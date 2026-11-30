import { create } from 'zustand'
import { readJson, send } from './skills'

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
}

export interface WebSession {
  id: string
  site: string
  browser: string
  created_at: string
  last_seen_at: string | null
  expires_at: string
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
): Promise<{ expires_at: string; key_id?: string | null; handle?: string | null }> {
  return readJson(
    await send(`/api/hub-web/login/${encodeURIComponent(formatCode(code))}/approve`, 'POST'),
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

interface HubWebState {
  sessions: WebSession[]
  loading: boolean
  loaded: boolean
  error: string | null
  identity: HubIdentity | null
  identityError: string | null
  registering: boolean
  registerError: string | null
  load: () => Promise<void>
  end: (id: string) => Promise<void>
  endAll: () => Promise<void>
  loadIdentity: () => Promise<void>
  register: () => Promise<void>
}

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

export const useHubWebStore = create<HubWebState>((set, get) => ({
  sessions: [],
  loading: false,
  loaded: false,
  error: null,
  identity: null,
  identityError: null,
  registering: false,
  registerError: null,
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
}))

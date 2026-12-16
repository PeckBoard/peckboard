import { create } from 'zustand'
import { authedFetch } from './auth'

export type SpeakerFormat = 'http_wav' | 'tcp_pcm'
export const SPEAKER_SAMPLE_RATES = [16000, 22050, 24000, 44100, 48000] as const

export interface SpeakerDraft {
  name: string
  address: string
  kind: SpeakerFormat
  sample_rate: number
  volume: number
  allow_public_address: boolean
  /** Listen for wake phrases (TCP PCM speakers only; off by default). */
  mic_enabled: boolean
  /** Speaker hub address (ws://…); empty = `ws://<speaker host>:8080/`. */
  hub_url: string | null
  /** Write-only: a new hub token; "" clears it, absent keeps it. */
  hub_token?: string
  /** Equalizer gains in dB, -12..12 (0 = flat). */
  eq_bass_db: number
  eq_mid_db: number
  eq_treble_db: number
}

/** Equalizer gains for a preview playback. */
export interface EqGains {
  bass_db: number
  mid_db: number
  treble_db: number
}

/** The speaker microphone's health while its mic is on (from the server). */
export interface MicHealth {
  hub: 'connecting' | 'connected' | 'failed'
  /** The latest problem in plain words, e.g. no speech-to-text model. */
  problem: string | null
  problem_at: string | null
  last_heard_at: string | null
}

export interface Speaker extends Omit<SpeakerDraft, 'hub_token'> {
  id: string
  reachable: boolean | null
  last_error?: string | null
  /** Mic health; null when the mic is off or the server is older. */
  mic?: MicHealth | null
  /** A hub token is stored (the token itself is never returned). */
  has_hub_token: boolean
}

export interface SpeakerTestResult {
  ok: boolean
  error?: string
}
type MicField =
  | 'mic_enabled'
  | 'hub_url'
  | 'has_hub_token'
  | 'eq_bass_db'
  | 'eq_mid_db'
  | 'eq_treble_db'

async function speakerRequest<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await authedFetch('/api/audio-outputs' + path, init)
  const body = await res.json().catch(() => ({}))
  if (!res.ok) throw new Error(body.error ?? body.message ?? "Couldn't reach the speakers.")
  return body as T
}

interface SpeakersState {
  speakers: Speaker[]
  loaded: boolean
  error: string | null
  load: () => Promise<void>
  save: (id: string | null, draft: SpeakerDraft) => Promise<void>
  remove: (id: string) => Promise<void>
  test: (id: string) => Promise<SpeakerTestResult>
  /** Live volume (0..1): saved, and applied at once by speakers that set
   *  their own volume. Resolves whether the speaker applied it (`device`). */
  setVolume: (id: string, volume: number) => Promise<{ volume: number; device: boolean }>
  /** Play a short music sample, optionally with unsaved equalizer gains. */
  testSample: (id: string, eq?: EqGains) => Promise<SpeakerTestResult>
}

export const useSpeakersStore = create<SpeakersState>((set, get) => ({
  speakers: [],
  loaded: false,
  error: null,
  load: async () => {
    try {
      const data = await speakerRequest<{
        audio_outputs: (Omit<Speaker, MicField> & Partial<Pick<Speaker, MicField>>)[]
      }>('')
      const speakers = await Promise.all(
        data.audio_outputs.map(async (row) => {
          // An older server sends no microphone fields: the mic is off.
          const speaker: Speaker = {
            ...row,
            mic_enabled: row.mic_enabled ?? false,
            hub_url: row.hub_url ?? null,
            has_hub_token: row.has_hub_token ?? false,
            eq_bass_db: row.eq_bass_db ?? 0,
            eq_mid_db: row.eq_mid_db ?? 0,
            eq_treble_db: row.eq_treble_db ?? 0,
          }
          try {
            const status = await speakerRequest<{
              online: boolean
              volume?: number
              error?: string
              mic?: MicHealth | null
            }>('/' + encodeURIComponent(speaker.id) + '/status')
            return {
              ...speaker,
              reachable: status.online,
              last_error: status.error ?? null,
              mic: status.mic ?? null,
            }
          } catch {
            return { ...speaker, reachable: null, last_error: null }
          }
        }),
      )
      set({ speakers, loaded: true, error: null })
    } catch (e) {
      set({ error: e instanceof Error ? e.message : "Couldn't load speakers." })
    }
  },
  save: async (id, draft) => {
    await speakerRequest(id ? '/' + encodeURIComponent(id) : '', {
      method: id ? 'PATCH' : 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(draft),
    })
    await get().load()
  },
  remove: async (id) => {
    await speakerRequest('/' + encodeURIComponent(id), { method: 'DELETE' })
    await get().load()
    window.dispatchEvent(new Event('peckboard:assistants-changed'))
  },
  setVolume: async (id, volume) => {
    set({ speakers: get().speakers.map((s) => (s.id === id ? { ...s, volume } : s)) })
    return speakerRequest<{ volume: number; device: boolean }>(
      '/' + encodeURIComponent(id) + '/volume',
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ volume }),
      },
    )
  },
  testSample: async (id, eq) =>
    speakerRequest<SpeakerTestResult>('/' + encodeURIComponent(id) + '/test', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ sample: 'music', ...(eq ? { eq } : {}) }),
    }),
  test: async (id) => {
    const result = await speakerRequest<SpeakerTestResult>('/' + encodeURIComponent(id) + '/test', {
      method: 'POST',
    })
    await get().load()
    return result
  },
}))

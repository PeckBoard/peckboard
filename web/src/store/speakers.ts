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
}

export interface Speaker extends SpeakerDraft {
  id: string
  reachable: boolean | null
  last_error?: string | null
}

export interface SpeakerTestResult {
  ok: boolean
  error?: string
}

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
}

export const useSpeakersStore = create<SpeakersState>((set, get) => ({
  speakers: [],
  loaded: false,
  error: null,
  load: async () => {
    try {
      const data = await speakerRequest<{ audio_outputs: Speaker[] }>('')
      const speakers = await Promise.all(
        data.audio_outputs.map(async (speaker) => {
          try {
            const status = await speakerRequest<{
              online: boolean
              volume?: number
              error?: string
            }>('/' + encodeURIComponent(speaker.id) + '/status')
            return { ...speaker, reachable: status.online, last_error: status.error ?? null }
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
  test: async (id) => {
    const result = await speakerRequest<SpeakerTestResult>('/' + encodeURIComponent(id) + '/test', {
      method: 'POST',
    })
    await get().load()
    return result
  },
}))

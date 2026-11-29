import { create } from 'zustand'
import { authedFetch } from './auth'
import { useVoiceStore } from './voice'
import { useWsStore } from './ws'
import { getActiveAssistantId, withAssistant } from '../voice/activeAssistant'
import type { AssistantTopic, AssistantTopicsState } from '../voice/assistantContract'

/** `GET /api/voice/topics`, the `POST .../focus` reply, and the
 *  `voice-topics` WS event all carry this — the server's whole ring. */
interface TopicsPayload {
  currentId: string | null
  topics: AssistantTopic[]
}

/** The voice session this store holds a WS subscription on (refcounted in
 *  the WS store, so the voice panel closing never drops it). */
let subscribedTo: string | null = null
let listening = false
/** Bumped by every `load`: only the newest one's answer is applied. */
let loadRequest = 0

async function errorOf(res: Response, fallback: string): Promise<string> {
  const body = (await res.json().catch(() => null)) as { error?: string } | null
  return body?.error ?? `${fallback} (${res.status}).`
}

/**
 * The full-page Assistant's topic ring. The assistant model curates it
 * server-side (`assistant_topics` tool); this store only mirrors the
 * server's state — `currentId` changes through the same path whether the
 * user clicked a topic or the conversation switched by voice.
 */
export const useAssistantTopics = create<AssistantTopicsState>((set) => {
  const apply = (p: TopicsPayload) => set({ topics: p.topics, currentId: p.currentId, error: null })

  const onTopicsEvent = (ev: Event) => {
    const detail = (ev as CustomEvent<TopicsPayload & { sessionId?: string }>).detail
    if (!detail || !Array.isArray(detail.topics)) return
    // Room mode listens to every assistant's stream: only the one being
    // talked to may replace the ring on screen.
    if (detail.sessionId && detail.sessionId !== useVoiceStore.getState().sessionId) return
    apply(detail)
  }

  return {
    topics: [],
    currentId: null,
    loading: false,
    error: null,

    load: async () => {
      if (!listening) {
        listening = true
        window.addEventListener('peckboard:voice-topics', onTopicsEvent)
      }
      set({ loading: true })
      // A switch to another assistant while this load is on its way makes
      // its answer the previous assistant's: dropped, the newer load wins.
      const req = ++loadRequest
      const stale = (asked: string | null) =>
        req !== loadRequest || asked !== getActiveAssistantId()
      try {
        // Get-or-create the voice session so its stream (which carries the
        // `voice-topics` events) can be subscribed before the snapshot.
        const info = await useVoiceStore.getState().ensureSession()
        if (req !== loadRequest) return
        if (info && subscribedTo !== info.session_id) {
          const ws = useWsStore.getState()
          if (subscribedTo) ws.unsubscribe(subscribedTo)
          ws.subscribe(info.session_id)
          subscribedTo = info.session_id
        }
        const asked = getActiveAssistantId()
        const res = await authedFetch(withAssistant('/api/voice/topics'))
        if (stale(asked)) return
        if (!res.ok) {
          set({ error: await errorOf(res, "Couldn't load the Assistant's topics") })
          return
        }
        const payload = (await res.json()) as TopicsPayload
        if (stale(asked)) return
        apply(payload)
      } catch {
        if (req === loadRequest) {
          set({ error: "Couldn't reach the server to load the Assistant's topics." })
        }
      } finally {
        if (req === loadRequest) set({ loading: false })
      }
    },

    focus: async (id) => {
      const asked = getActiveAssistantId()
      try {
        const res = await authedFetch(withAssistant('/api/voice/topics/focus'), {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ id }),
        })
        if (asked !== getActiveAssistantId()) return
        if (!res.ok) {
          set({ error: await errorOf(res, "Couldn't switch topics") })
          return
        }
        const payload = (await res.json()) as TopicsPayload
        if (asked === getActiveAssistantId()) apply(payload)
      } catch {
        set({ error: "Couldn't reach the server to switch topics." })
      }
    },
  }
})

import { create } from 'zustand'
import { useAssistantMedia } from './assistantMedia'
import type { Event } from '../types/api'
import { useUiStore } from './ui'
import { useSessionsStore } from './sessions'
import { appendEventOrdered, nextLastSeq } from './eventOrder'
import { getToken, useAuthStore } from './auth'
import { useBackgroundStore } from './background'
import { useRestartStore } from './restart'
import { useMarketplaceStore, type ActivityRow } from './marketplace'

const SEQ_KEY = 'peckboard_last_seq'

/** Topics of the folder file browser's live-update leases. They carry no
 *  stored chat events, so they are never `resume`d, and their frames are
 *  re-dispatched as window events for `useLiveListing`. */
const FILES_LEASE_PREFIX = 'files-lease:'

export function isFilesLeaseTopic(id: unknown): id is string {
  return typeof id === 'string' && id.startsWith(FILES_LEASE_PREFIX)
}

type EventListener = (event: Event) => void

function loadLastSeqs(): Record<string, number> {
  try {
    const raw = sessionStorage.getItem(SEQ_KEY)
    if (raw) return JSON.parse(raw)
  } catch {
    /* ignore */
  }
  return {}
}

function saveLastSeqs(seqs: Record<string, number>) {
  try {
    sessionStorage.setItem(SEQ_KEY, JSON.stringify(seqs))
  } catch {
    /* ignore */
  }
}

interface WsState {
  eventsBySession: Record<string, Event[]>
  lastSeqBySession: Record<string, number>
  subscribedSessions: Set<string>
  /** Sessions whose `subscribe`/`resume` the server refused, mapped to the
   *  reason it gave. The server used to drop a refused frame silently, which
   *  left the chat pane waiting forever on a stream that never opened — the
   *  UI reads this to show an error state instead. */
  deniedSessions: Record<string, string>
  connect: () => void
  disconnect: () => void
  subscribe: (sessionId: string) => void
  unsubscribe: (sessionId: string) => void
  /** Send the `subscribe` frame of a topic this tab already holds again,
   *  without taking another reference (the file browser's ready-frame
   *  retry). No-op for a topic nobody holds. */
  resubscribe: (sessionId: string) => void
  resume: (sessionId: string, lastSeq: number) => void
  /** Replay what was broadcast after an HTTP events snapshot (`snapshotSeq`
   *  = its highest seq, 0 if empty). `subscribe` has no replay, so events
   *  sent between the snapshot and the server registering the subscription
   *  would otherwise be lost — e.g. the first chunks of a streaming reply. */
  catchUp: (sessionId: string, snapshotSeq: number) => void
  addEventListener: (listener: EventListener) => void
  removeEventListener: (listener: EventListener) => void
}

let socket: WebSocket | null = null
let reconnectTimer: ReturnType<typeof setTimeout> | null = null
let reconnectAttempts = 0
let intentionalClose = false
const listeners = new Set<EventListener>()
// Refcounts so a session that's subscribed from two places at once (e.g. a
// SubagentTranscript card and the full ChatView of the same child session)
// doesn't get unsubscribed out from under the other when one side closes.
const subRefCounts = new Map<string, number>()

function clearReconnectTimer() {
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer)
    reconnectTimer = null
  }
}

function getBackoffMs(): number {
  const base = Math.min(1000 * Math.pow(2, reconnectAttempts), 30_000)
  const jitter = base * 0.25 * (Math.random() * 2 - 1) // ±25%
  return base + jitter
}

function sendJson(data: unknown) {
  if (socket && socket.readyState === WebSocket.OPEN) {
    socket.send(JSON.stringify(data))
  }
}

/** Tell the server whether this tab is on screen. It picks the targets of
 *  agent navigations (`ui-navigate`) from it: every visible tab of the
 *  user, else only the most recently active one. Sent after auth and on
 *  every visibility change. */
function sendVisibility() {
  if (typeof document === 'undefined') return
  sendJson({ type: 'visibility', visible: document.visibilityState === 'visible' })
}

/** Highest seq of the events the chat already holds for `sessionId` (its
 *  HTTP snapshot plus live events), if any. */
function heldSeq(sessionId: string): number | undefined {
  const held = useSessionsStore.getState().eventsBySession[sessionId] ?? []
  return held.length > 0 ? held.reduce((m, e) => (e.seq > m ? e.seq : m), held[0].seq) : undefined
}

export const useWsStore = create<WsState>((set, get) => ({
  eventsBySession: {},
  lastSeqBySession: loadLastSeqs(),
  deniedSessions: {},
  subscribedSessions: new Set<string>(),

  connect: () => {
    intentionalClose = false
    clearReconnectTimer()

    if (
      socket &&
      (socket.readyState === WebSocket.OPEN || socket.readyState === WebSocket.CONNECTING)
    ) {
      return
    }

    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:'
    const ws = new WebSocket(`${proto}//${location.host}/ws`)
    socket = ws

    ws.addEventListener('open', () => {
      reconnectAttempts = 0
      const token = getToken()
      if (token) {
        sendJson({ type: 'auth', token })
      }
    })

    ws.addEventListener('message', (ev: MessageEvent) => {
      // Frames from a socket we've already replaced are not ours to act on:
      // dispatching them would double every card/project/queue refetch.
      if (socket !== ws) return
      let msg: Record<string, unknown>
      try {
        msg = JSON.parse(String(ev.data))
      } catch {
        return
      }

      if (msg.type === 'auth_ok') {
        useUiStore.getState().setConnected(true)
        sendVisibility()
        // Resume subscriptions for all tracked sessions
        const { subscribedSessions, lastSeqBySession } = get()
        for (const sid of subscribedSessions) {
          sendJson({ type: 'subscribe', session_id: sid })
          if (isFilesLeaseTopic(sid)) continue
          // No live seq yet (first connect): catch up from the snapshot the
          // chat already holds, so nothing broadcast before this subscribe
          // registers is lost.
          const lastSeq = lastSeqBySession[sid] ?? heldSeq(sid)
          if (lastSeq !== undefined) {
            sendJson({ type: 'resume', session_id: sid, last_seq: lastSeq })
          }
        }
        return
      }

      if (msg.type === 'subscribe_denied') {
        // The server refused this session's stream (today: it isn't ours and
        // we're not an admin). Record it so ChatView can say so instead of
        // leaving an optimistic bubble spinning on a stream that will never
        // deliver. Dropping the subscription too stops the reconnect path
        // from re-requesting a stream we know is refused.
        const sessionId = msg.session_id as string
        if (isFilesLeaseTopic(sessionId)) {
          // A refused lease topic (lease expired, or another login's): the
          // file browser asks for a fresh lease. No chat error state.
          const { subscribedSessions } = get()
          if (subscribedSessions.delete(sessionId)) {
            set({ subscribedSessions: new Set(subscribedSessions) })
          }
          window.dispatchEvent(
            new CustomEvent('peckboard:files-lease-denied', { detail: { session_id: sessionId } }),
          )
          return
        }
        if (sessionId) {
          const { subscribedSessions, deniedSessions } = get()
          subscribedSessions.delete(sessionId)
          set({
            subscribedSessions: new Set(subscribedSessions),
            deniedSessions: {
              ...deniedSessions,
              [sessionId]: (msg.reason as string) || 'Live updates are unavailable.',
            },
          })
        }
        return
      }

      if (msg.type === 'resync') {
        // The server's broadcast slot for this client overflowed and dropped
        // events. They are unrecoverable from the socket, so re-run the
        // Resume flow from our own last-seen seq (0 = full replay) for the
        // session the server named, or for every subscribed session when it
        // named none. Dedupe-by-seq below makes the overlap with
        // already-applied events harmless.
        const { subscribedSessions, lastSeqBySession } = get()
        const named = msg.session_id as string | undefined
        const targets = named ? [named] : [...subscribedSessions]
        for (const sid of targets) {
          // Lease topics have no replay log: the file browser reconciles.
          if (isFilesLeaseTopic(sid)) {
            window.dispatchEvent(
              new CustomEvent('peckboard:files-resync', { detail: { session_id: sid } }),
            )
            continue
          }
          sendJson({ type: 'resume', session_id: sid, last_seq: lastSeqBySession[sid] ?? 0 })
        }
        // A resync named for one lease topic dropped nothing else.
        if (isFilesLeaseTopic(named)) return
        // Global frames (card updates, announcements) were dropped too and
        // have no replay log — let listeners refetch.
        window.dispatchEvent(new CustomEvent('peckboard:resync', { detail: msg }))
        return
      }

      if (msg.type === 'folder-files-changed') {
        // A live-update lease's change frame (folder file browser).
        window.dispatchEvent(
          new CustomEvent('peckboard:folder-files-changed', { detail: msg.data ?? msg.event }),
        )
        return
      }
      if (msg.type === 'files-lease-ready') {
        // The server registered this connection's lease subscription.
        window.dispatchEvent(
          new CustomEvent('peckboard:files-lease-ready', { detail: msg.data ?? msg.event }),
        )
        return
      }

      if (msg.type === 'announcement') {
        // Emit as a custom event that App.tsx can listen to
        window.dispatchEvent(new CustomEvent('peckboard:announcement', { detail: msg }))
        return
      }

      if (msg.type === 'queue') {
        window.dispatchEvent(new CustomEvent('peckboard:queue', { detail: msg }))
        return
      }
      if (msg.type === 'focus-held') {
        // Focus mode: the messages other sessions sent this chat while the
        // user was talking to it changed (held or released). `{count}`.
        window.dispatchEvent(new CustomEvent('peckboard:focus-held', { detail: msg }))
        return
      }

      if (msg.type === 'card-update') {
        window.dispatchEvent(new CustomEvent('peckboard:card-update', { detail: msg }))
        return
      }

      if (msg.type === 'project-update') {
        window.dispatchEvent(new CustomEvent('peckboard:project-update', { detail: msg }))
        return
      }

      if (msg.type === 'card-delete') {
        window.dispatchEvent(new CustomEvent('peckboard:card-delete', { detail: msg }))
        return
      }

      if (msg.type === 'worker-question') {
        window.dispatchEvent(new CustomEvent('peckboard:worker-question', { detail: msg }))
        return
      }

      if (msg.type === 'plugin-approval') {
        window.dispatchEvent(new CustomEvent('peckboard:plugin-approval', { detail: msg }))
        return
      }

      if (msg.type === 'ui-navigate') {
        // An agent (`ui_open`, the voice assistant's `show_view`) opened
        // something on the user's screen. Per-user: the server only sends
        // it to this user's foreground tab(s), so just follow it.
        window.dispatchEvent(new CustomEvent('peckboard:ui-navigate', { detail: msg.data }))
        return
      }
      if (msg.type === 'assistant-media') {
        // The voice assistant's show_media / media_control / hide_media.
        useAssistantMedia.getState().applyFrame(msg.data)
        return
      }
      if (msg.type === 'views-changed') {
        // One of this user's saved views was created / updated / deleted
        // (REST or an agent's view tool). Per-user, ids only.
        window.dispatchEvent(new CustomEvent('peckboard:views-changed', { detail: msg.data }))
        return
      }
      if (msg.type === 'assistants-changed') {
        // An assistant was created, changed, made default or deleted (here,
        // in another tab, or by an agent): the voice store reloads its
        // roster, and moves off an assistant that no longer exists.
        window.dispatchEvent(new CustomEvent('peckboard:assistants-changed'))
        return
      }
      if (msg.type === 'voice-action') {
        // A gated voice tool call was parked or resolved: the voice panel
        // refetches its Confirm / Cancel cards.
        window.dispatchEvent(new CustomEvent('peckboard:voice-action', { detail: msg.data }))
        return
      }
      // The two frames below arrive on one assistant's voice session stream.
      // In room mode the browser listens to every assistant's stream, so the
      // detail says whose it is (`sessionId`) and the stores drop frames that
      // are not the active assistant's.
      if (msg.type === 'voice-topics') {
        // The Assistant's topic ring changed (its tool, or a topic picked on
        // the Assistant page): the full `{currentId, topics}` payload.
        window.dispatchEvent(
          new CustomEvent('peckboard:voice-topics', {
            detail: { ...(msg.data as object), sessionId: msg.session_id },
          }),
        )
        return
      }
      if (msg.type === 'voice-queue') {
        // The relays held back for the Assistant changed: `{count, items}`.
        window.dispatchEvent(
          new CustomEvent('peckboard:voice-queue', {
            detail: { ...(msg.data as object), sessionId: msg.session_id },
          }),
        )
        return
      }
      if (msg.type === 'plugin-data') {
        // A plugin's data store changed (identifiers only — no values).
        // PluginFullPage / PluginPanelModal forward it into their sandboxed
        // iframe so plugin pages refresh on change instead of polling.
        window.dispatchEvent(new CustomEvent('peckboard:plugin-data', { detail: msg }))
        return
      }

      if (msg.type === 'device-update') {
        // A remote-control device went online/offline or its in-flight
        // request count changed (identifiers + counters only). AgentsView
        // listens and patches its rows / refetches.
        window.dispatchEvent(new CustomEvent('peckboard:device-update', { detail: msg }))
        return
      }
      if (msg.type === 'skills-merge-requests') {
        // Incoming hub merge-request counts (`{open, new}`) for the Skills
        // → Merge requests badge.
        window.dispatchEvent(
          new CustomEvent('peckboard:skills-merge-requests', { detail: msg.data ?? {} }),
        )
        return
      }
      if (msg.type === 'hub-web-install-requests') {
        // Install requests from the PeckBoard websites changed (`{pending,
        // new}` counts only): re-read the Requests inbox.
        window.dispatchEvent(
          new CustomEvent('peckboard:hub-web-install-requests', { detail: msg.data ?? {} }),
        )
        if (useAuthStore.getState().user?.role === 'admin')
          void useMarketplaceStore.getState().load()
        return
      }
      if (msg.type === 'marketplace-requests') {
        // Everything waiting for an admin (`{items}`): Settings → Marketplace
        // → Requests, its nav badge and the "new request" notices.
        useMarketplaceStore.getState().apply(msg.data ?? {})
        return
      }
      if (msg.type === 'website-action') {
        // A website action was done, held or refused (the audit row). Direct
        // ones get a visible notice (with Undo for a rename).
        useMarketplaceStore.getState().onAction(msg.data as ActivityRow)
        window.dispatchEvent(new CustomEvent('peckboard:website-action', { detail: msg.data }))
        return
      }
      if (msg.type === 'team-changed') {
        window.dispatchEvent(new CustomEvent('peckboard:team-changed', { detail: msg.data ?? {} }))
        return
      }
      if (msg.type === 'skills-changed') {
        window.dispatchEvent(
          new CustomEvent('peckboard:skills-changed', { detail: msg.data ?? {} }),
        )
        return
      }
      if (msg.type === 'team-update') {
        // A team of servers this one is in (or wants to join) changed, or a
        // join request is waiting (`{waiting_requests?}`). The Teams
        // settings page listens and reloads.
        window.dispatchEvent(new CustomEvent('peckboard:team-update', { detail: msg.data ?? {} }))
        return
      }
      if (msg.type === 'restart-pending') {
        // A server restart is parked until idle (or just fired). Counts
        // only; the banner renders it for every connected client.
        useRestartStore.getState().applyEvent(msg.data ?? {})
        return
      }
      if (msg.type === 'repeating-task-changed') {
        window.dispatchEvent(new CustomEvent('peckboard:repeating-task-changed', { detail: msg }))
        return
      }

      if (msg.type === 'repeating-task-run') {
        window.dispatchEvent(new CustomEvent('peckboard:repeating-task-run', { detail: msg }))
        return
      }

      if (msg.type === 'pm-decisions-changed') {
        window.dispatchEvent(new CustomEvent('peckboard:pm-decisions-changed', { detail: msg }))
        return
      }

      // Document Review status / head-version changes. `session_id` carries
      // the REVIEW id (the review screen subscribes to it exactly the way a
      // session subscribes to its own stream), so the payload's `review_id`
      // is what listeners key off.
      if (msg.type === 'doc-review-update') {
        window.dispatchEvent(new CustomEvent('peckboard:doc-review-update', { detail: msg }))
        return
      }

      if (
        msg.type === 'askpass-request' ||
        msg.type === 'askpass-resolved' ||
        msg.type === 'env-unlock-request' ||
        msg.type === 'env-unlock-resolved'
      ) {
        // Password bridges: fan out to the global AskpassDialog /
        // EnvUnlockDialog.
        window.dispatchEvent(new CustomEvent(`peckboard:${msg.type}`, { detail: msg }))
        return
      }
      if (msg.type === 'session-deleted') {
        // Another device deleted this session (or the orchestrator's
        // worker-session cleanup did). Drop every trace of it locally so
        // the tab vanishes from the strip and the body switches off
        // ChatView/SessionTodosView if the deleted session was active.
        // The optimistic local cleanup in `deleteSession` already covers
        // the case where this client did the delete itself — handling
        // the broadcast a second time is idempotent.
        const sessionId = msg.session_id as string
        if (sessionId) {
          const { eventsBySession, lastSeqBySession } = get()
          const remainingSeqs = { ...lastSeqBySession }
          delete remainingSeqs[sessionId]
          saveLastSeqs(remainingSeqs)
          const { [sessionId]: _drop, ...remainingEvents } = eventsBySession
          void _drop
          set({
            eventsBySession: remainingEvents,
            lastSeqBySession: remainingSeqs,
          })
          useSessionsStore.getState().applySessionDeleted(sessionId)
        }
        return
      }

      if (msg.type === 'session-updated') {
        // A server-side change to a session row that clients should reflect
        // without a manual refetch — currently the async model-switch
        // handover flip (outgoing model → incoming model). The full updated
        // session rides in `data`; fan out for ChatView / the sessions store.
        window.dispatchEvent(new CustomEvent('peckboard:session-updated', { detail: msg }))
        return
      }

      if (msg.type === 'session-memory') {
        // The session's durable memory pool changed (agent tool call or a
        // delete from another client). Identifiers only; the Memory modal
        // refetches.
        const sessionId = msg.session_id as string
        if (sessionId) {
          window.dispatchEvent(
            new CustomEvent('peckboard:session-memory', { detail: { sessionId } }),
          )
        }
        return
      }

      if (msg.type === 'folder-memory') {
        // A folder's long-term memory changed. The Memory modal refetches.
        const folderId = (msg.data as { folder_id?: string } | undefined)?.folder_id
        if (folderId) {
          window.dispatchEvent(new CustomEvent('peckboard:folder-memory', { detail: { folderId } }))
        }
        return
      }

      if (msg.type === 'session-cleared') {
        // Server wiped this session's events + todos. Two event caches
        // need to drop the snapshot in lockstep — `useWsStore`'s
        // (powers the project-todos aggregator and resume-seq logic)
        // and `useSessionsStore`'s (powers ChatView, the chat-toolbar
        // Tasks badge, and the tab unread state). Also reset the
        // last-seq so a stale subscriber doesn't keep resuming from a
        // now-deleted seq, then fan out to components that hold their
        // own per-session snapshots (the todo loaders in ChatView /
        // SessionTodosView).
        const sessionId = msg.session_id as string
        if (sessionId) {
          const { eventsBySession, lastSeqBySession } = get()
          const remainingSeqs = { ...lastSeqBySession }
          delete remainingSeqs[sessionId]
          saveLastSeqs(remainingSeqs)
          set({
            eventsBySession: { ...eventsBySession, [sessionId]: [] },
            lastSeqBySession: remainingSeqs,
          })
          useSessionsStore.setState((s) => ({
            eventsBySession: { ...s.eventsBySession, [sessionId]: [] },
          }))
          window.dispatchEvent(
            new CustomEvent('peckboard:session-cleared', { detail: { sessionId } }),
          )
        }
        return
      }

      if (msg.type === 'background_task') {
        // A peckboard-managed background task started / changed / finished
        // (`{action, task}`) — per-session, so only subscribers get it.
        const sessionId = msg.session_id as string
        if (sessionId) useBackgroundStore.getState().applyWsEvent(sessionId, msg.data)
        return
      }

      if (msg.type === 'event') {
        // Server sends { type: "event", session_id: "...", event: { id, seq, ts, kind, data } }
        const sessionId = msg.session_id as string
        const eventData = msg.event as Record<string, unknown>
        const event: Event = {
          id: eventData.id as string,
          session_id: sessionId,
          seq: eventData.seq as number,
          ts: eventData.ts as number,
          kind: eventData.kind as string,
          data: (eventData.data ?? {}) as Record<string, unknown>,
        }
        const { eventsBySession, lastSeqBySession } = get()
        const existing = eventsBySession[sessionId] ?? []
        // Dedupe by seq
        if (existing.some((e) => e.seq === event.seq)) return
        const updatedSeqs = {
          ...lastSeqBySession,
          [sessionId]: nextLastSeq(lastSeqBySession[sessionId], event.seq),
        }
        saveLastSeqs(updatedSeqs)
        set({
          eventsBySession: {
            ...eventsBySession,
            [sessionId]: appendEventOrdered(existing, event),
          },
          lastSeqBySession: updatedSeqs,
        })
        // Update processing/unread state in sessions store
        useSessionsStore.getState().handleEvent(event)

        for (const listener of listeners) {
          listener(event)
        }
      }
    })

    ws.addEventListener('close', () => {
      // A superseded socket must not speak for the live one. `disconnect()`
      // followed by `connect()` (StrictMode's mount/cleanup/mount, or a fast
      // logout/login) leaves the OLD socket's close event to fire after a new
      // socket is already installed — without this guard it nulls the pointer
      // to the new socket, flaps the UI to disconnected, and schedules a
      // reconnect that opens a THIRD socket while the second is still open
      // and unreachable, so every frame dispatches twice.
      if (socket !== ws) return
      socket = null
      useUiStore.getState().setConnected(false)

      if (!intentionalClose) {
        const delay = getBackoffMs()
        reconnectAttempts++
        reconnectTimer = setTimeout(() => {
          get().connect()
        }, delay)
      }
    })

    ws.addEventListener('error', () => {
      // Same staleness guard as `close`: nothing to do for a socket we've
      // already replaced. For the current socket the close event fires after
      // this, which handles reconnection.
      if (socket !== ws) return
    })
  },

  disconnect: () => {
    intentionalClose = true
    clearReconnectTimer()
    if (socket) {
      socket.close()
      socket = null
    }
    useUiStore.getState().setConnected(false)
  },

  subscribe: (sessionId: string) => {
    const count = subRefCounts.get(sessionId) ?? 0
    subRefCounts.set(sessionId, count + 1)
    if (count > 0) return
    const { subscribedSessions, lastSeqBySession, deniedSessions } = get()
    subscribedSessions.add(sessionId)
    // Drop any earlier refusal: an explicit re-subscribe is a fresh attempt
    // (the session may now be ours, or our role may have changed), and the
    // stale error state would otherwise outlive the reason for it.
    const { [sessionId]: _wasDenied, ...remainingDenied } = deniedSessions
    void _wasDenied
    set({ subscribedSessions: new Set(subscribedSessions), deniedSessions: remainingDenied })
    sendJson({ type: 'subscribe', session_id: sessionId })
    // Auto-resume from last known seq
    const lastSeq = lastSeqBySession[sessionId]
    if (lastSeq !== undefined) {
      sendJson({ type: 'resume', session_id: sessionId, last_seq: lastSeq })
    }
  },
  catchUp: (sessionId: string, snapshotSeq: number) => {
    if (!get().subscribedSessions.has(sessionId)) return
    sendJson({ type: 'resume', session_id: sessionId, last_seq: snapshotSeq })
  },

  unsubscribe: (sessionId: string) => {
    const count = subRefCounts.get(sessionId) ?? 0
    if (count > 1) {
      subRefCounts.set(sessionId, count - 1)
      return
    }
    subRefCounts.delete(sessionId)
    const { subscribedSessions } = get()
    subscribedSessions.delete(sessionId)
    set({ subscribedSessions: new Set(subscribedSessions) })
    sendJson({ type: 'unsubscribe', session_id: sessionId })
  },
  resubscribe: (sessionId: string) => {
    if ((subRefCounts.get(sessionId) ?? 0) === 0) return
    const { subscribedSessions } = get()
    if (!subscribedSessions.has(sessionId)) {
      subscribedSessions.add(sessionId)
      set({ subscribedSessions: new Set(subscribedSessions) })
    }
    sendJson({ type: 'subscribe', session_id: sessionId })
  },
  resume: (sessionId: string, lastSeq: number) => {
    sendJson({ type: 'resume', session_id: sessionId, last_seq: lastSeq })
  },

  addEventListener: (listener: EventListener) => {
    listeners.add(listener)
  },

  removeEventListener: (listener: EventListener) => {
    listeners.delete(listener)
  },
}))

// Coming back to the page (phone app resumed, laptop woken, network back):
// a dropped socket waiting out its backoff reconnects now instead of after
// the remaining timer, and the backoff starts over.
function reconnectNowIfWaiting() {
  if (socket || intentionalClose || reconnectTimer === null) return
  if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return
  clearReconnectTimer()
  reconnectAttempts = 0
  useWsStore.getState().connect()
}

// Each global is checked on its own: tests may shim `window` without a
// `document`, and neither exists outside a browser.
if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
  document.addEventListener('visibilitychange', reconnectNowIfWaiting)
  document.addEventListener('visibilitychange', sendVisibility)
}
if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('online', reconnectNowIfWaiting)
  window.addEventListener('pageshow', reconnectNowIfWaiting)
}

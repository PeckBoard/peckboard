import { WebSocket as NodeWebSocket } from 'ws'

/**
 * Browser-style WebSocket constructor that also works on Node < 22, where
 * no global `WebSocket` exists: fall back to the `ws` package, which
 * implements the same event API (addEventListener / send / close) the
 * specs use.
 */
export const WebSocketImpl = (globalThis.WebSocket ?? NodeWebSocket) as typeof NodeWebSocket

/** Minimal message-event shape common to the global and `ws` implementations. */
export type WsMessageEvent = { data: unknown }

/** Ask for no historical events. The server processes this after earlier frames on the socket. */
export function sendResumeFence(socket: InstanceType<typeof WebSocketImpl>, sessionId: string) {
  socket.send(JSON.stringify({ type: 'resume', session_id: sessionId, last_seq: 2_147_483_647 }))
}
export type SessionEvent = { kind: string; data: Record<string, unknown>; seq: number }

/** Drive a turn only after the server has processed this socket's subscription. */
export async function collectTurnEvents(
  baseURL: string,
  token: string,
  sessionId: string,
  timeoutMs: number,
  start: () => Promise<void>,
): Promise<SessionEvent[]> {
  const socket = new WebSocketImpl(baseURL.replace(/^http/, 'ws') + '/ws')
  const events: SessionEvent[] = []
  let timer: ReturnType<typeof setTimeout> | undefined
  let started: Promise<void> | undefined
  try {
    await new Promise<void>((resolve, reject) => {
      function arm(phase: string) {
        clearTimeout(timer)
        timer = setTimeout(() => reject(new Error(`WS timed out waiting for ${phase}`)), timeoutMs)
      }
      arm('open')
      socket.addEventListener('error', (err) => reject(new Error(`WS error: ${String(err)}`)))
      socket.addEventListener('close', () => reject(new Error('WS closed before agent-end')))
      socket.addEventListener('open', () => {
        arm('auth_ok')
        socket.send(JSON.stringify({ type: 'auth', token }))
      })
      socket.addEventListener('message', (msg) => {
        const frame = JSON.parse(String(msg.data))
        if (frame.type === 'auth_ok') {
          arm('subscription')
          socket.send(JSON.stringify({ type: 'subscribe', session_id: sessionId }))
          sendResumeFence(socket, sessionId)
        } else if (frame.session_id === sessionId) {
          if (frame.type === 'subscribe_denied') reject(new Error('Session subscription denied'))
          if (frame.type === 'resume_complete' && !started) {
            arm('agent-end')
            started = start()
            void started.catch(reject)
          } else if (frame.type === 'event' && started) {
            events.push(frame.event)
            if (frame.event.kind === 'agent-end') resolve()
          }
        }
      })
    })
    await started
    return events
  } finally {
    clearTimeout(timer)
    socket.close()
  }
}

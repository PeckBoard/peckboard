import { useEffect, useState } from 'react'
import { authedFetch } from '../../store/auth'
import { useSessionsStore } from '../../store/sessions'
import type { DisplayItem } from './events'

type Permission = Extract<DisplayItem, { type: 'tool-permission' }>
type Choice = 'approve' | 'deny'

const labels = {
  approve: 'Approved',
  deny: 'Denied',
  expired: 'Expired',
  closed: 'Already closed',
}

export default function ToolPermissionCard({
  item,
  sessionId,
}: {
  item: Permission
  sessionId: string
}) {
  const [submitted, setSubmitted] = useState<Choice | 'closed'>()
  const [expired, setExpired] = useState(() => Date.now() >= item.expiresAt)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const decision = item.decision ?? submitted ?? (expired ? 'expired' : undefined)

  useEffect(() => {
    if (decision) return
    const timer = window.setTimeout(
      () => setExpired(true),
      Math.max(0, item.expiresAt - Date.now()),
    )
    return () => window.clearTimeout(timer)
  }, [decision, item.expiresAt])

  async function choose(choice: Choice) {
    if (busy || decision) return
    if (Date.now() >= item.expiresAt) {
      setExpired(true)
      return
    }
    setBusy(true)
    setError('')
    try {
      const response = await authedFetch(
        `/api/sessions/${encodeURIComponent(sessionId)}/tool-permissions/${encodeURIComponent(item.requestId)}`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ decision: choice }),
        },
      )
      if (response.status === 204) {
        setSubmitted(choice)
      } else if ([404, 409, 410].includes(response.status)) {
        setSubmitted('closed')
        void useSessionsStore.getState().fetchEvents(sessionId)
      } else if (response.status === 403) {
        setError('Your account cannot decide this request. Ask the session owner to respond.')
      } else {
        setError('Could not send your decision. Try again.')
      }
    } catch {
      setError('Could not reach Peckboard. Check your connection and try again.')
    } finally {
      setBusy(false)
    }
  }

  return (
    <section
      className={`question-card tool-permission-card ${decision ? 'question-resolved' : 'question-active'}`}
      aria-label="Tool permission"
      data-testid="tool-permission-card"
    >
      <div className="question-card-title-bar" role="status">
        {decision ? labels[decision] : 'Tool approval needed'}
      </div>
      <div className="question-item">
        <div className="question-card-text">{item.title}</div>
        {item.details && <pre className="tool-pre">{item.details}</pre>}
        {!decision && error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
      </div>
      {!decision && (
        <div className="question-actions">
          <button
            className="btn-primary"
            type="button"
            disabled={busy}
            onClick={() => void choose('approve')}
          >
            Approve once
          </button>
          <button
            className="btn-secondary"
            type="button"
            disabled={busy}
            onClick={() => void choose('deny')}
          >
            Deny
          </button>
        </div>
      )}
    </section>
  )
}

import { useEffect, useState } from 'react'
import { authedFetch } from '../store/auth'
import { useProviderSetupStore } from '../store/providerSetup'
import Modal from './Modal'
import FieldError from './FieldError'

interface Props {
  providerId: 'cursor' | 'gemini' | 'antigravity'
  displayName: string
  onClose: () => void
}

/** Host CLI sign-in: start the fixed server flow, then refresh its auth status. */
export default function HostSignInModal({ providerId, displayName, onClose }: Props) {
  const refreshOne = useProviderSetupStore((s) => s.refreshOne)
  const [url, setUrl] = useState('')
  const [attemptId, setAttemptId] = useState<string>()
  const [error, setError] = useState('')
  const [starting, setStarting] = useState(false)
  const [signedIn, setSignedIn] = useState(false)
  const [code, setCode] = useState('')
  const [submitting, setSubmitting] = useState(false)
  const [submitted, setSubmitted] = useState(false)
  const needsCode = providerId !== 'cursor'

  const begin = async () => {
    setUrl('')
    setAttemptId(undefined)
    setCode('')
    setSubmitted(false)
    setError('')
    setStarting(true)
    try {
      const res = await authedFetch(`/api/provider-setup/${providerId}/login/start`, {
        method: 'POST',
      })
      const body = (await res.json().catch(() => null)) as {
        url?: string
        attempt_id?: string
        error?: string
      } | null
      if (!res.ok || !body?.url)
        throw new Error(body?.error || `Failed to start ${displayName} login`)
      setAttemptId(body.attempt_id)
      setUrl(body.url)
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to start ${displayName} login`)
    } finally {
      setStarting(false)
    }
  }

  const submitCode = async () => {
    setError('')
    setSubmitting(true)
    try {
      const res = await authedFetch(`/api/provider-setup/${providerId}/login/complete`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ code: code.trim(), attempt_id: attemptId }),
      })
      if (!res.ok) {
        const body = (await res.json().catch(() => null)) as { error?: string } | null
        throw new Error(body?.error || 'Could not complete sign-in.')
      }
      setCode('')
      setSubmitted(true)
      const next = await refreshOne(providerId)
      if (next?.signed_in) setSignedIn(true)
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not complete sign-in.')
    } finally {
      setSubmitting(false)
    }
  }

  useEffect(() => {
    if (!url || signedIn || error) return
    let cancelled = false
    let timer: ReturnType<typeof setTimeout>
    const poll = async () => {
      const next = await refreshOne(providerId)
      if (cancelled) return
      if (next?.signed_in) setSignedIn(true)
      else if (next?.login_error) {
        setSubmitted(false)
        setError(next.login_error)
      } else timer = setTimeout(() => void poll(), 3000)
    }
    timer = setTimeout(() => void poll(), 3000)
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [url, signedIn, error, refreshOne, providerId])

  return (
    <Modal onClose={onClose} data-testid={`${providerId}-signin-modal`}>
      <h2>Sign in to {displayName}</h2>

      {signedIn ? (
        <div className="form-field" data-testid={`${providerId}-signin-done`}>
          <p className="form-success">✓ Signed in. {displayName} is ready to use.</p>
        </div>
      ) : error && !url ? (
        <div className="form-field">
          <FieldError message={error} testId={`${providerId}-signin-error`} />
          <button type="button" className="btn-secondary" onClick={() => void begin()}>
            Try again
          </button>
        </div>
      ) : url ? (
        <div className="form-field">
          <a
            className="form-link"
            href={url}
            target="_blank"
            rel="noreferrer noopener"
            data-testid={`${providerId}-signin-url`}
          >
            Open {displayName} sign-in ↗
          </a>
          <span className="form-hint">
            {needsCode
              ? 'Open the link, sign in with Google, then paste the authorization code here.'
              : 'Open the link and approve in your browser. This dialog updates automatically once you are signed in.'}
          </span>
          {needsCode && !submitted && (
            <form
              onSubmit={(event) => {
                event.preventDefault()
                if (code.trim() && !submitting) void submitCode()
              }}
            >
              <label htmlFor="host-signin-code">Authorization code</label>
              <input
                id="host-signin-code"
                type="text"
                className="form-input"
                value={code}
                onChange={(event) => setCode(event.target.value)}
                autoComplete="off"
                spellCheck={false}
                disabled={submitting}
                data-testid={`${providerId}-signin-code`}
              />
              <FieldError message={error || undefined} testId={`${providerId}-signin-error`} />
              <div className="form-actions">
                <button
                  type="submit"
                  className="btn-primary"
                  disabled={!code.trim() || submitting}
                  data-testid={`${providerId}-signin-submit`}
                >
                  {submitting ? 'Signing in…' : 'Sign in'}
                </button>
                {!code.trim() && (
                  <span className="form-actions-reason">
                    Paste the code from Google to continue.
                  </span>
                )}
              </div>
            </form>
          )}
          {!error && (
            <p
              className="settings-loading"
              role="status"
              data-testid={`${providerId}-signin-waiting`}
            >
              {submitted
                ? 'Code sent. Waiting for sign-in confirmation…'
                : 'Waiting for authorization…'}
            </p>
          )}
          {needsCode && (
            <button
              type="button"
              className="btn-link"
              onClick={() => void begin()}
              disabled={submitting}
              data-testid={`${providerId}-signin-restart`}
            >
              Start again
            </button>
          )}
        </div>
      ) : (
        <div className="form-field">
          <button
            type="button"
            className="btn-secondary"
            onClick={() => void begin()}
            disabled={starting}
            autoFocus
            data-testid={`${providerId}-signin-start`}
          >
            {starting ? 'Starting…' : `Sign in with ${displayName}`}
          </button>
        </div>
      )}

      <div className="form-actions">
        <button
          type="button"
          className="btn-primary"
          onClick={onClose}
          data-testid={`${providerId}-signin-close`}
        >
          {signedIn ? 'Done' : 'Close'}
        </button>
      </div>
    </Modal>
  )
}

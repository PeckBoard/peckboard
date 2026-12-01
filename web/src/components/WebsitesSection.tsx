import { useEffect, useRef, useState } from 'react'
import ConfirmDialog from './ConfirmDialog'
import EmptyState from './EmptyState'
import FieldError from './FieldError'
import List from './List'
import {
  approveCode,
  checkCode,
  codeChars,
  formatCode,
  isCompleteCode,
  useHubWebStore,
  type WebLogin,
  type WebSession,
} from '../store/hubWeb'
import WebsiteInstallRequests from './WebsiteInstallRequests'
import { CopyButton } from './ToolUseBlock'

function formatWhen(at: string | null | undefined): string {
  if (!at) return '—'
  const d = new Date(at)
  return isNaN(d.getTime()) ? at : d.toLocaleString()
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e)
}

/** "This PeckBoard": who the websites know this server as, or a way to
 *  introduce it. Registering happens only here or on approving a sign-in. */
function ThisPeckBoard() {
  const identity = useHubWebStore((s) => s.identity)
  const identityError = useHubWebStore((s) => s.identityError)
  const registering = useHubWebStore((s) => s.registering)
  const registerError = useHubWebStore((s) => s.registerError)
  const loadIdentity = useHubWebStore((s) => s.loadIdentity)
  const register = useHubWebStore((s) => s.register)

  useEffect(() => {
    void loadIdentity()
  }, [loadIdentity])

  return (
    <div className="settings-info-grid websites-identity" data-testid="websites-identity">
      <h4>This PeckBoard</h4>
      {identityError ? (
        <div className="form-error" data-testid="websites-identity-error">
          <span>{identityError}</span>{' '}
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => void loadIdentity()}
            data-testid="websites-identity-retry"
          >
            Retry
          </button>
        </div>
      ) : !identity ? (
        <p className="form-hint">Loading…</p>
      ) : identity.registered ? (
        <>
          <div className="settings-row">
            <span className="settings-label">Name on the websites</span>
            <span data-testid="websites-identity-handle">{identity.handle || '—'}</span>
          </div>
          <div className="settings-row">
            <span className="settings-label">ID</span>
            <span>
              <code data-testid="websites-identity-id">{identity.key_id}</code>{' '}
              <CopyButton
                text={identity.key_id ?? ''}
                className="btn-secondary btn-sm"
                label="Copy ID"
              />
            </span>
          </div>
          <div className="settings-row">
            <span className="settings-label">Known since</span>
            <span data-testid="websites-identity-since">{formatWhen(identity.registered_at)}</span>
          </div>
        </>
      ) : (
        <>
          <p className="form-hint" data-testid="websites-identity-none">
            This PeckBoard has not introduced itself to the PeckBoard websites yet. It does when you
            approve a sign-in, or you can do it now.
          </p>
          <FieldError message={registerError ?? undefined} testId="websites-register-error" />
          <div className="form-actions">
            {registering && <span className="form-actions-reason">Registering…</span>}
            <button
              type="button"
              className="btn-primary btn-sm"
              onClick={() => void register()}
              disabled={registering}
              data-testid="websites-register"
            >
              {registering ? 'Registering…' : 'Register now'}
            </button>
          </div>
        </>
      )}
    </div>
  )
}

/**
 * Settings → Websites: "Sign in with your PeckBoard" on the hosted sites.
 * The website shows a code; the admin checks it here (who is asking),
 * approves it, and can list and end website sessions. `?code=XXXX-XXXX`
 * prefills the field and checks it — it never approves on its own.
 */
export default function WebsitesSection() {
  const [linkCode] = useState<string | null>(() => {
    const fromLink = new URLSearchParams(window.location.search).get('code')
    return fromLink ? formatCode(fromLink) : null
  })
  const [code, setCode] = useState(linkCode ?? '')
  const [codeError, setCodeError] = useState<string | null>(() =>
    linkCode !== null && !isCompleteCode(linkCode)
      ? 'A sign-in code is 8 letters or digits, like ABCD-1234.'
      : null,
  )
  // A complete `?code=` is checked on mount (see below), so start checking.
  const [checking, setChecking] = useState(() => linkCode !== null && isCompleteCode(linkCode))
  const [who, setWho] = useState<WebLogin | null>(null)
  const [approving, setApproving] = useState(false)
  const [approved, setApproved] = useState<{ expires_at: string } | null>(null)
  // The website picks an approved sign-in up on its next refresh (every few
  // seconds); the session only exists from then on. So after approving, the
  // list is read again a little later instead of staying empty until the
  // user presses Refresh.
  const followUps = useRef<number[]>([])
  useEffect(() => {
    const timers = followUps.current
    return () => timers.forEach((t) => window.clearTimeout(t))
  }, [])

  const sessions = useHubWebStore((s) => s.sessions)
  const loading = useHubWebStore((s) => s.loading)
  const loaded = useHubWebStore((s) => s.loaded)
  const listError = useHubWebStore((s) => s.error)
  const load = useHubWebStore((s) => s.load)
  const endSession = useHubWebStore((s) => s.end)
  const [confirmEnd, setConfirmEnd] = useState<WebSession | null>(null)
  const [ending, setEnding] = useState(false)
  const [endError, setEndError] = useState<string | null>(null)
  const endAllSessions = useHubWebStore((s) => s.endAll)
  const loadIdentity = useHubWebStore((s) => s.loadIdentity)
  const [confirmEndAll, setConfirmEndAll] = useState(false)

  const doEndAll = async () => {
    setEnding(true)
    setEndError(null)
    try {
      await endAllSessions()
      setConfirmEndAll(false)
    } catch (e) {
      setEndError(message(e))
    } finally {
      setEnding(false)
    }
  }

  const check = (value: string) => {
    if (!isCompleteCode(value)) return
    setChecking(true)
    setCodeError(null)
    setWho(null)
    setApproved(null)
    checkCode(value)
      .then(setWho, (e: unknown) => setCodeError(message(e)))
      .finally(() => setChecking(false))
  }

  useEffect(() => {
    void load()
  }, [load])

  // `?code=` from the website: prefilled above, checked once here, never
  // approved. The parameter is dropped so a reload doesn't re-check it.
  const linkChecked = useRef(false)
  useEffect(() => {
    if (linkCode === null || linkChecked.current) return
    linkChecked.current = true
    const params = new URLSearchParams(window.location.search)
    params.delete('code')
    const rest = params.toString()
    history.replaceState(null, '', window.location.pathname + (rest ? `?${rest}` : ''))
    if (!isCompleteCode(linkCode)) return
    checkCode(linkCode)
      .then(setWho, (e: unknown) => setCodeError(message(e)))
      .finally(() => setChecking(false))
  }, [linkCode])

  const onCodeChange = (value: string) => {
    setCode(formatCode(value))
    setCodeError(null)
    setWho(null)
    setApproved(null)
  }

  const approve = async () => {
    if (!who) return
    setApproving(true)
    setCodeError(null)
    try {
      const out = await approveCode(code, who.browser_key_fingerprint ?? null)
      setApproved(out)
      setWho(null)
      setCode('')
      void load()
      followUps.current.push(
        window.setTimeout(() => void load(), 4000),
        window.setTimeout(() => void load(), 10000),
      )
      void loadIdentity()
    } catch (e) {
      setCodeError(message(e))
      setWho(null)
    } finally {
      setApproving(false)
    }
  }

  const cancel = () => {
    setWho(null)
    setCode('')
    setCodeError(null)
  }

  const chars = codeChars(code).length
  const checkReason = checking
    ? 'Checking the code…'
    : chars === 0
      ? 'Type the code the website shows.'
      : chars < 8
        ? 'A code has 8 letters or digits.'
        : null

  const doEnd = async () => {
    if (!confirmEnd) return
    setEnding(true)
    setEndError(null)
    try {
      await endSession(confirmEnd.id)
      setConfirmEnd(null)
    } catch (e) {
      setEndError(message(e))
    } finally {
      setEnding(false)
    }
  }

  return (
    <>
      <section className="settings-section" data-testid="websites-section">
        <h3>Websites</h3>
        <p className="form-hint">
          Sign in to skills.peckboard.com, assistant.peckboard.com and team.peckboard.com as this
          PeckBoard. The website shows a code; type it here.
        </p>
        <ThisPeckBoard />

        {approved && (
          <p className="form-hint" role="status" data-testid="websites-approved">
            Signed in. Go back to the website. This website session ends{' '}
            {formatWhen(approved.expires_at)}.
          </p>
        )}

        <form
          onSubmit={(e) => {
            e.preventDefault()
            if (!checkReason && !who) check(code)
          }}
        >
          <div className="form-field">
            <label className="form-label" htmlFor="websites-code">
              Code from the website
            </label>
            <input
              id="websites-code"
              className="form-input"
              value={code}
              onChange={(e) => onCodeChange(e.target.value)}
              placeholder="XXXX-XXXX"
              autoComplete="off"
              autoCapitalize="characters"
              spellCheck={false}
              inputMode="text"
              maxLength={12}
              disabled={approving || checking}
              data-testid="websites-code-input"
            />
            <FieldError message={codeError ?? undefined} testId="websites-code-error" />
          </div>
          {!who && (
            <div className="form-actions">
              {checkReason && (
                <span className="form-actions-reason" data-testid="websites-check-reason">
                  {checkReason}
                </span>
              )}
              <button
                type="submit"
                className="btn-primary"
                disabled={!!checkReason}
                data-testid="websites-check"
              >
                {checking ? 'Checking…' : 'Check code'}
              </button>
            </div>
          )}
        </form>

        {who && (
          <div className="settings-info-grid websites-who" data-testid="websites-who">
            <div className="settings-row">
              <span className="settings-label">Website</span>
              <span data-testid="websites-who-site">{who.site}</span>
            </div>
            <div className="settings-row">
              <span className="settings-label">Browser</span>
              <span data-testid="websites-who-browser">{who.browser}</span>
            </div>
            <div className="settings-row">
              <span className="settings-label">Started</span>
              <span data-testid="websites-who-started">{formatWhen(who.started_at)}</span>
            </div>
            {who.browser_key_fingerprint && (
              <>
                <div className="settings-row">
                  <span className="settings-label">Browser key</span>
                  <code data-testid="websites-who-key">{who.browser_key_fingerprint}</code>
                </div>
                <p className="form-hint">
                  Check that the sign-in page shows the same key before you approve.
                </p>
              </>
            )}
            <p className="form-error" role="note" data-testid="websites-approve-warning">
              Only approve a code that you see in your own browser. Approving lets that browser act
              as this PeckBoard on the websites.
            </p>
            <div className="form-actions">
              {approving && <span className="form-actions-reason">Approving the sign-in…</span>}
              <button
                type="button"
                className="btn-secondary"
                onClick={cancel}
                disabled={approving}
                data-testid="websites-cancel"
              >
                Cancel
              </button>
              <button
                type="button"
                className="btn-primary"
                onClick={() => void approve()}
                disabled={approving}
                data-testid="websites-approve"
              >
                {approving ? 'Approving…' : 'Approve sign-in'}
              </button>
            </div>
          </div>
        )}
      </section>

      <WebsiteInstallRequests />
      <section className="settings-section" data-testid="websites-sessions-section">
        <div className="settings-section-head">
          <h3>Website Sessions</h3>
          {sessions.length > 1 && (
            <button
              type="button"
              className="btn-secondary btn-sm"
              onClick={() => {
                setEndError(null)
                setConfirmEndAll(true)
              }}
              data-testid="websites-end-all"
            >
              End all sessions
            </button>
          )}
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => void load()}
            disabled={loading}
            data-testid="websites-sessions-refresh"
          >
            {loading ? 'Refreshing…' : 'Refresh'}
          </button>
        </div>
        {listError && (
          <div className="form-error" data-testid="websites-sessions-error">
            <span>{listError}</span>{' '}
            <button
              type="button"
              className="btn-secondary"
              onClick={() => void load()}
              data-testid="websites-sessions-retry"
            >
              Retry
            </button>
          </div>
        )}
        <div className="list-view-stacked">
          <List<WebSession>
            items={sessions}
            getKey={(s) => s.id}
            bodyClassName="list-view-rows"
            onActivate={() => {}}
            getMenuItems={(s) => [
              {
                label: 'End session',
                danger: true,
                onSelect: () => {
                  setEndError(null)
                  setConfirmEnd(s)
                },
              },
            ]}
            renderItem={(s) => (
              <>
                <span className="list-view-name" data-testid={`websites-session-${s.id}`}>
                  {s.site}
                </span>
                <span className="list-view-meta">
                  <span className="list-view-tag">{s.browser}</span>
                  <span>Started {formatWhen(s.created_at)}</span>
                  <span>Last used {formatWhen(s.last_seen_at)}</span>
                  <span>Ends {formatWhen(s.expires_at)}</span>
                </span>
              </>
            )}
            emptyState={
              listError ? (
                <div className="list-view-empty">The website sessions could not be loaded.</div>
              ) : !loaded ? (
                <div className="list-view-empty" data-testid="websites-sessions-loading">
                  Loading…
                </div>
              ) : (
                <EmptyState
                  title="No website sessions"
                  body="When you approve a code from a PeckBoard website, that browser shows up here until its session ends."
                  testId="websites-sessions-empty"
                />
              )
            }
          />
        </div>
      </section>

      {confirmEnd && (
        <ConfirmDialog
          title="End website session"
          message={`Sign ${confirmEnd.browser} out of ${confirmEnd.site}? It will need a new code to act as this PeckBoard again.`}
          confirmLabel="End session"
          danger
          busy={ending}
          busyLabel="Ending…"
          error={endError}
          confirmTestId="websites-end-confirm"
          onConfirm={() => void doEnd()}
          onCancel={() => setConfirmEnd(null)}
        />
      )}
      {confirmEndAll && (
        <ConfirmDialog
          title="End all website sessions"
          message={`Sign every browser out of every PeckBoard website (${sessions.length} sessions)? Each will need a new code to act as this PeckBoard again.`}
          confirmLabel="End all sessions"
          danger
          busy={ending}
          busyLabel="Ending…"
          error={endError}
          confirmTestId="websites-end-all-confirm"
          onConfirm={() => void doEndAll()}
          onCancel={() => setConfirmEndAll(false)}
        />
      )}
    </>
  )
}

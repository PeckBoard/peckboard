import { useEffect, useRef, useState } from 'react'
import ConfirmDialog from '../ConfirmDialog'
import EmptyState from '../EmptyState'
import FieldError from '../FieldError'
import List from '../List'
import { CopyButton } from '../ToolUseBlock'
import {
  approveCode,
  checkCode,
  codeChars,
  formatCode,
  isCompleteCode,
  useHubWebStore,
  type WebLogin,
  type WebSession,
} from '../../store/hubWeb'
import { ACTION_WORDS, useMarketplaceStore, type ActivityRow } from '../../store/marketplace'
import { ago, initials, timeLeft } from './shared'
import '../../styles/marketplace.css'

function formatWhen(at: string | null | undefined): string {
  if (!at) return '—'
  const d = new Date(at)
  return isNaN(d.getTime()) ? at : d.toLocaleString()
}

function clock(at: string | null | undefined): string {
  if (!at) return ''
  const d = new Date(at)
  return isNaN(d.getTime()) ? '' : d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e)
}

/** "This PeckBoard": who the websites know this server as, whether the live
 *  connection is up, or a way to introduce it. */
function ThisPeckBoard() {
  const identity = useHubWebStore((s) => s.identity)
  const identityError = useHubWebStore((s) => s.identityError)
  const registering = useHubWebStore((s) => s.registering)
  const registerError = useHubWebStore((s) => s.registerError)
  const loadIdentity = useHubWebStore((s) => s.loadIdentity)
  const register = useHubWebStore((s) => s.register)
  const live = useMarketplaceStore((s) => s.live)
  const loadLive = useMarketplaceStore((s) => s.loadLive)

  useEffect(() => {
    void loadIdentity()
    void loadLive()
    // The connection comes and goes on its own; look again now and then.
    const t = window.setInterval(() => void loadLive(), 15_000)
    return () => window.clearInterval(t)
  }, [loadIdentity, loadLive])

  return (
    <div className="mk-panel" data-testid="websites-identity">
      <h3>
        This PeckBoard
        {identity?.registered && <span className="mk-tag mk-tag--ok">Registered</span>}
      </h3>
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
        <div className="mk-kv">
          <span>Name on the websites</span>
          <div data-testid="websites-identity-handle">{identity.handle || '—'}</div>
          <span>Server ID</span>
          <div>
            <code className="mk-code" data-testid="websites-identity-id">
              {identity.key_id}
            </code>{' '}
            <CopyButton
              text={identity.key_id ?? ''}
              className="btn-secondary btn-sm"
              label="Copy ID"
            />
          </div>
          <span>Registered</span>
          <div data-testid="websites-identity-since">{formatWhen(identity.registered_at)}</div>
          <span>Live connection</span>
          <div data-testid="websites-live">
            {live?.connected ? (
              <>
                <span className="mk-tag mk-tag--ok">Connected</span> requests arrive instantly
              </>
            ) : (
              <>
                <span className="mk-tag mk-tag--warn">Not connected</span> requests are checked
                every minute until it is back
              </>
            )}
          </div>
        </div>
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

/** "Let signed-in websites make small changes directly". */
function TrustToggle() {
  const settings = useMarketplaceStore((s) => s.settings)
  const error = useMarketplaceStore((s) => s.settingsError)
  const load = useMarketplaceStore((s) => s.loadSettings)
  const save = useMarketplaceStore((s) => s.saveSettings)
  useEffect(() => {
    void load()
  }, [load])
  const on = settings?.direct ?? false
  return (
    <div className="mk-panel mk-toggle" data-testid="websites-trust">
      <button
        type="button"
        role="switch"
        aria-checked={on}
        aria-label="Let signed-in websites make small changes directly"
        className={`mk-switch${on ? ' on' : ''}`}
        disabled={!settings}
        onClick={() => void save(!on)}
        data-testid="websites-trust-switch"
      />
      <div>
        <h3>Let signed-in websites make small changes directly</h3>
        <p>
          Rename an assistant, invite to a team, approve or decline join requests, and edit a team’s
          public listing. Installs, updates, switching skills on or off, editing an assistant’s job,
          and anything that removes or publishes always come to Requests first. You get a
          notification each time.
        </p>
        <FieldError message={error ?? undefined} testId="websites-trust-error" />
      </div>
    </div>
  )
}

/** Sign in with a code the website shows (also `?code=XXXX-XXXX`, which only
 *  fills in and checks the code, never approves it). */
function SignInWithCode() {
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
  const [checking, setChecking] = useState(() => linkCode !== null && isCompleteCode(linkCode))
  const [who, setWho] = useState<WebLogin | null>(null)
  const [approving, setApproving] = useState(false)
  const [approved, setApproved] = useState<{ expires_at: string } | null>(null)
  const load = useHubWebStore((s) => s.load)
  const loadIdentity = useHubWebStore((s) => s.loadIdentity)
  // The website picks an approved sign-in up on its next refresh; read the
  // browser list again a little later.
  const followUps = useRef<number[]>([])
  useEffect(() => {
    const timers = followUps.current
    return () => timers.forEach((t) => window.clearTimeout(t))
  }, [])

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

  const chars = codeChars(code).length
  const checkReason = checking
    ? 'Checking the code…'
    : chars === 0
      ? 'Type the code the website shows.'
      : chars < 8
        ? 'A code has 8 letters or digits.'
        : null

  return (
    <div className="mk-panel" data-testid="websites-section">
      <h3>Sign in with a code</h3>
      <p>
        The website shows a code when you sign in there as this PeckBoard. It also shows up under
        Requests while this server is connected.
      </p>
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
            onChange={(e) => {
              setCode(formatCode(e.target.value))
              setCodeError(null)
              setWho(null)
              setApproved(null)
            }}
            placeholder="XXXX-XXXX"
            autoComplete="off"
            autoCapitalize="characters"
            spellCheck={false}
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
        <div className="mk-who" data-testid="websites-who">
          <div className="mk-kv">
            <span>Website</span>
            <div data-testid="websites-who-site">{who.site}</div>
            <span>Browser</span>
            <div data-testid="websites-who-browser">{who.browser}</div>
            <span>Started</span>
            <div data-testid="websites-who-started">{formatWhen(who.started_at)}</div>
            {who.browser_key_fingerprint && (
              <>
                <span>Browser key</span>
                <div>
                  <code className="mk-code" data-testid="websites-who-key">
                    {who.browser_key_fingerprint}
                  </code>
                </div>
              </>
            )}
          </div>
          {who.browser_key_fingerprint && (
            <p className="form-hint">
              Check that the sign-in page shows the same key before you approve.
            </p>
          )}
          <p className="form-error" role="note" data-testid="websites-approve-warning">
            Only approve a code that you see in your own browser. Approving lets that browser act as
            this PeckBoard on the websites.
          </p>
          <div className="form-actions">
            {approving && <span className="form-actions-reason">Approving the sign-in…</span>}
            <button
              type="button"
              className="btn-secondary"
              onClick={() => {
                setWho(null)
                setCode('')
                setCodeError(null)
              }}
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
    </div>
  )
}

function trustLine(s: WebSession): string {
  if (!s.browser_key_fingerprint) return 'No browser key · can sign in, can’t make changes'
  const key = `Browser key ${s.browser_key_fingerprint}`
  const left = timeLeft(s.trusted_until)
  if (left) {
    const cap = clock(s.trust_ends_by)
    return `${key} · trusted for ${left} more${cap ? ` (ends at the latest ${cap})` : ''}`
  }
  return `${key} · trust ended · can still ask`
}

/** Signed-in browsers, with End and End all. */
function SignedInBrowsers() {
  const sessions = useHubWebStore((s) => s.sessions)
  const loaded = useHubWebStore((s) => s.loaded)
  const listError = useHubWebStore((s) => s.error)
  const load = useHubWebStore((s) => s.load)
  const endSession = useHubWebStore((s) => s.end)
  const endAllSessions = useHubWebStore((s) => s.endAll)
  const loadSettings = useMarketplaceStore((s) => s.loadSettings)
  const [confirmEnd, setConfirmEnd] = useState<WebSession | null>(null)
  const [confirmEndAll, setConfirmEndAll] = useState(false)
  const [ending, setEnding] = useState(false)
  const [endError, setEndError] = useState<string | null>(null)

  useEffect(() => {
    void load()
    // The trust time left changes every minute; a website action also
    // moves it.
    const t = window.setInterval(() => void load(), 60_000)
    const onAction = () => void load()
    window.addEventListener('peckboard:website-action', onAction)
    return () => {
      window.clearInterval(t)
      window.removeEventListener('peckboard:website-action', onAction)
    }
  }, [load])

  const run = async (p: Promise<void>, close: () => void) => {
    setEnding(true)
    setEndError(null)
    try {
      await p
      close()
      void loadSettings()
    } catch (e) {
      setEndError(message(e))
    } finally {
      setEnding(false)
    }
  }

  return (
    <>
      <div className="mk-sec">
        Signed-in browsers
        <span className="mk-ln" />
        {sessions.length > 0 && (
          <button
            type="button"
            className="btn-secondary btn-sm mk-danger-text"
            onClick={() => {
              setEndError(null)
              setConfirmEndAll(true)
            }}
            data-testid="websites-end-all"
          >
            End all website sessions
          </button>
        )}
      </div>
      {listError && (
        <div className="form-error" data-testid="websites-sessions-error">
          <span>{listError}</span>{' '}
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => void load()}
            data-testid="websites-sessions-retry"
          >
            Retry
          </button>
        </div>
      )}
      <div className="list-view-stacked mk-list" data-testid="websites-sessions-section">
        <List<WebSession>
          items={sessions}
          getKey={(s) => s.id}
          bodyClassName="list-view-rows"
          onActivate={() => {}}
          renderItem={(s) => (
            <>
              <span className="mk-tile">{initials(s.browser || s.site)}</span>
              <span className="mk-row-text">
                <span className="list-view-name" data-testid={`websites-session-${s.id}`}>
                  {s.browser || 'A browser'} · {s.site}
                </span>
                <span className="mk-row-sub" data-testid={`websites-session-trust-${s.id}`}>
                  {trustLine(s)}
                </span>
              </span>
            </>
          )}
          renderActions={(s) => (
            <button
              type="button"
              className="btn-secondary btn-sm mk-danger-text"
              onClick={() => {
                setEndError(null)
                setConfirmEnd(s)
              }}
              data-testid={`websites-end-${s.id}`}
            >
              End
            </button>
          )}
          emptyState={
            listError ? (
              <div className="list-view-empty">The signed-in browsers could not be loaded.</div>
            ) : !loaded ? (
              <div className="list-view-empty" data-testid="websites-sessions-loading">
                Loading…
              </div>
            ) : (
              <EmptyState
                title="No signed-in browsers"
                body="When you approve a sign-in from a PeckBoard website, that browser shows up here until its session ends."
                testId="websites-sessions-empty"
              />
            )
          }
        />
      </div>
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
          onConfirm={() => void run(endSession(confirmEnd.id), () => setConfirmEnd(null))}
          onCancel={() => setConfirmEnd(null)}
        />
      )}
      {confirmEndAll && (
        <ConfirmDialog
          title="End all website sessions"
          message={`Sign every browser out of every PeckBoard website (${sessions.length})? Trust ends at once, and anything still waiting from them is refused. Each needs a new code to act as this PeckBoard again.`}
          confirmLabel="End all sessions"
          danger
          busy={ending}
          busyLabel="Ending…"
          error={endError}
          confirmTestId="websites-end-all-confirm"
          onConfirm={() => void run(endAllSessions(), () => setConfirmEndAll(false))}
          onCancel={() => setConfirmEndAll(false)}
        />
      )}
    </>
  )
}

function activityText(a: ActivityRow): string {
  const what = a.message || ACTION_WORDS[a.kind] || 'A website action'
  if (a.status === 'waiting_confirm')
    return `Asked: ${what.replace(/\.$/, '')} → waiting in Requests`
  return what
}

/** "What the websites did": the audit log of website actions. */
function ActivityLog() {
  const activity = useMarketplaceStore((s) => s.activity)
  const loaded = useMarketplaceStore((s) => s.activityLoaded)
  const error = useMarketplaceStore((s) => s.activityError)
  const loadActivity = useMarketplaceStore((s) => s.loadActivity)
  useEffect(() => {
    void loadActivity()
  }, [loadActivity])
  return (
    <>
      <div className="mk-sec">
        What the websites did
        <span className="mk-ln" />
      </div>
      {error && (
        <p className="form-error" data-testid="websites-activity-error">
          Couldn’t read the log: {error}
        </p>
      )}
      {loaded && activity.length === 0 && !error ? (
        <EmptyState
          title="Nothing yet"
          body="Every change a signed-in website makes or asks for is listed here, with the browser that asked."
          testId="websites-activity-empty"
        />
      ) : (
        <div className="mk-hist" data-testid="websites-activity">
          {activity.slice(0, 50).map((a) => (
            <div key={a.id} className="mk-hist-row" data-testid={`websites-activity-${a.id}`}>
              <span className="mk-hist-when">{ago(a.created_at * 1000)}</span>
              <span className="mk-hist-text">
                {activityText(a)}{' '}
                <span className="mk-muted">
                  ({a.site}
                  {a.browser ? `, ${a.browser}` : ''})
                </span>
              </span>
              <span
                className={
                  a.status === 'done'
                    ? 'mk-ok'
                    : a.status === 'waiting_confirm'
                      ? 'mk-muted'
                      : 'mk-no'
                }
              >
                {a.status === 'done'
                  ? a.decided_by
                    ? 'Confirmed'
                    : 'Done'
                  : a.status === 'waiting_confirm'
                    ? 'Waiting'
                    : a.status === 'running'
                      ? 'Running'
                      : a.status === 'declined'
                        ? 'Declined'
                        : a.status === 'refused'
                          ? 'Refused'
                          : 'Failed'}
              </span>
            </div>
          ))}
        </div>
      )}
    </>
  )
}

/**
 * Settings → Marketplace → Website account: how this server signs in to
 * skills., assistant. and team.peckboard.com, the live connection, the
 * trusted-session switch, the signed-in browsers and the activity log.
 */
export default function WebsiteAccount() {
  return (
    <div className="mk-page" data-testid="marketplace-account">
      <div className="mk-head">
        <div className="mk-head-text">
          <h2>Website account</h2>
          <p>
            How this server signs in to the PeckBoard websites (skills, assistant, team and memory).
          </p>
        </div>
      </div>
      <ThisPeckBoard />
      <TrustToggle />
      <SignInWithCode />
      <SignedInBrowsers />
      <ActivityLog />
    </div>
  )
}

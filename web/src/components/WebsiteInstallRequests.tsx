import { useEffect, useState } from 'react'
import FieldError from './FieldError'
import Modal from './Modal'
import {
  readInstallRequest,
  useHubWebStore,
  type InstallOutcome,
  type InstallRequest,
  type InstallRequestDoc,
} from '../store/hubWeb'

function formatWhen(at: string | null | undefined): string {
  if (!at) return '—'
  const d = new Date(at)
  return isNaN(d.getTime()) ? at : d.toLocaleString()
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e)
}

const KIND_LABEL: Record<InstallRequest['kind'], string> = {
  skill: 'Skill',
  assistant: 'Assistant preset',
}

/** What to tell the user once something is installed: where it now is. */
function installedNote(out: InstallOutcome): string {
  const where =
    out.kind === 'skill'
      ? `Installed the skill “${out.name}”. It is under Settings → Skills; give it to a session to use it.`
      : `Added the assistant preset “${out.title || out.name}”. It is under “Start from” when you add an assistant.`
  return out.reported
    ? where
    : `${where} The website couldn’t be told yet, so it may still show the request as waiting.`
}

type Busy = { id: string; action: 'install' | 'decline' } | null

/** "Read it": what the request would install, read from this PeckBoard's
 *  own public source, with Install and Decline. */
function RequestReader({
  request,
  busy,
  error,
  onInstall,
  onDecline,
  onClose,
}: {
  request: InstallRequest
  busy: Busy
  error: string | null
  onInstall: () => void
  onDecline: () => void
  onClose: () => void
}) {
  const [doc, setDoc] = useState<InstallRequestDoc | null>(null)
  const [readError, setReadError] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    readInstallRequest(request.id)
      .then((d) => !cancelled && setDoc(d))
      .catch((e: unknown) => !cancelled && setReadError(message(e)))
    return () => {
      cancelled = true
    }
  }, [request.id])

  const working = busy?.id === request.id
  const isPreset = request.kind === 'assistant'
  return (
    <Modal
      onClose={working ? undefined : onClose}
      maxWidth={640}
      data-testid="websites-request-reader"
    >
      <h2>{doc?.title || request.name}</h2>
      <div className="skill-detail-meta">
        <span className="list-view-tag">{KIND_LABEL[request.kind]}</span>
        <span className="list-view-tag">v{doc?.version ?? request.version}</span>
        {doc?.source_name && <span className="list-view-tag">from {doc.source_name}</span>}
        {doc?.installed && (
          <span className="list-view-tag" data-testid="websites-request-reader-installed">
            Already installed
          </span>
        )}
      </div>
      <p className="form-hint">
        Asked on {request.site || 'a PeckBoard website'} from {request.browser || 'a browser'},{' '}
        {formatWhen(request.created_at)}.
      </p>
      {readError ? (
        <p className="form-error" role="alert" data-testid="websites-request-reader-error">
          Couldn’t read it: {readError}
        </p>
      ) : !doc ? (
        <p className="form-hint" data-testid="websites-request-reader-loading">
          Loading…
        </p>
      ) : (
        <>
          {doc.description && (
            <p className="form-hint" data-testid="websites-request-reader-description">
              {doc.description}
            </p>
          )}
          {isPreset && doc.assistant_name && (
            <p className="form-hint">
              Suggested name: <strong>{doc.assistant_name}</strong>
            </p>
          )}
          <span className="form-label">{isPreset ? 'Job' : 'Instructions'}</span>
          <pre className="websites-request-text" data-testid="websites-request-reader-text">
            {doc.text}
          </pre>
        </>
      )}
      <FieldError message={error ?? undefined} testId="websites-request-reader-action-error" />
      <div className="form-actions">
        {working && (
          <span className="form-actions-reason">
            {busy.action === 'install' ? 'Installing…' : 'Declining…'}
          </span>
        )}
        <button type="button" className="btn-secondary" onClick={onClose} disabled={working}>
          Close
        </button>
        <button
          type="button"
          className="btn-secondary"
          onClick={onDecline}
          disabled={working}
          data-testid="websites-request-reader-decline"
        >
          Decline
        </button>
        <button
          type="button"
          className="btn-primary"
          onClick={onInstall}
          disabled={working}
          data-testid="websites-request-reader-install"
        >
          {working && busy.action === 'install' ? 'Installing…' : 'Install'}
        </button>
      </div>
    </Modal>
  )
}

/**
 * Settings → Websites → "Requested from the Websites": a visitor signed in
 * on a PeckBoard website pressed Install; nothing is installed until an
 * admin presses Install here. Shown only once this PeckBoard is registered
 * with the websites (an install that never used them asks nothing).
 */
export default function WebsiteInstallRequests() {
  const registered = useHubWebStore((s) => s.identity?.registered ?? false)
  const requests = useHubWebStore((s) => s.requests)
  const loading = useHubWebStore((s) => s.requestsLoading)
  const loaded = useHubWebStore((s) => s.requestsLoaded)
  const listError = useHubWebStore((s) => s.requestsError)
  const loadRequests = useHubWebStore((s) => s.loadRequests)
  const installRequest = useHubWebStore((s) => s.installRequest)
  const declineRequest = useHubWebStore((s) => s.declineRequest)

  const [busy, setBusy] = useState<Busy>(null)
  const [errors, setErrors] = useState<Record<string, string>>({})
  const [notes, setNotes] = useState<{ id: string; text: string }[]>([])
  const [reading, setReading] = useState<InstallRequest | null>(null)

  // Opening the page checks the websites (and again once this PeckBoard
  // becomes registered, e.g. right after approving a sign-in).
  useEffect(() => {
    if (registered) void loadRequests()
  }, [registered, loadRequests])

  if (!registered) return null

  const setError = (id: string, text: string | null) =>
    setErrors((prev) => {
      const next = { ...prev }
      if (text) next[id] = text
      else delete next[id]
      return next
    })

  const install = async (r: InstallRequest) => {
    setBusy({ id: r.id, action: 'install' })
    setError(r.id, null)
    try {
      const out = await installRequest(r.id)
      setNotes((prev) => [{ id: r.id, text: installedNote(out) }, ...prev])
      setReading(null)
    } catch (e) {
      setError(r.id, message(e))
    } finally {
      setBusy(null)
    }
  }

  const decline = async (r: InstallRequest) => {
    setBusy({ id: r.id, action: 'decline' })
    setError(r.id, null)
    try {
      await declineRequest(r.id)
      setNotes((prev) => [
        {
          id: r.id,
          text: `Declined. ${r.site || 'The website'} has been told; nothing was installed.`,
        },
        ...prev,
      ])
      setReading(null)
    } catch (e) {
      setError(r.id, message(e))
    } finally {
      setBusy(null)
    }
  }

  const refresh = (
    <button
      type="button"
      className="btn-secondary btn-sm"
      onClick={() => void loadRequests()}
      disabled={loading}
      data-testid="websites-requests-refresh"
    >
      {loading ? 'Checking…' : 'Check again'}
    </button>
  )

  const noteList = notes.length > 0 && (
    <div className="websites-request-notes">
      {notes.map((n) => (
        <p
          key={n.id}
          className="form-success"
          role="status"
          data-testid={`websites-request-note-${n.id}`}
        >
          {n.text}
        </p>
      ))}
    </div>
  )

  if (requests.length === 0) {
    return (
      <section className="settings-section websites-requests-quiet">
        {noteList}
        {listError ? (
          <div className="form-error" data-testid="websites-requests-error">
            <span>Couldn’t check for install requests: {listError}</span> {refresh}
          </div>
        ) : (
          <div className="websites-requests-empty" data-testid="websites-requests-empty">
            <span className="form-hint">
              {loaded ? 'Nothing is waiting from the websites.' : 'Checking the websites…'}
            </span>
            {loaded && refresh}
          </div>
        )}
      </section>
    )
  }

  return (
    <section className="settings-section" data-testid="websites-requests-section">
      <div className="settings-section-head">
        <h3>Requested from the Websites</h3>
        {refresh}
      </div>
      <p className="form-hint">
        Someone signed in as this PeckBoard on a website asked to install these. Nothing is
        installed until you press Install. Read it first.
      </p>
      {noteList}
      {listError && (
        <p className="form-error" data-testid="websites-requests-error">
          Couldn’t check for new requests: {listError}
        </p>
      )}
      <div className="websites-request-list">
        {requests.map((r) => {
          const working = busy?.id === r.id
          const otherBusy = busy !== null && !working
          return (
            <div
              key={r.id}
              className="settings-info-grid websites-request"
              data-testid={`websites-request-${r.id}`}
            >
              <div className="websites-request-head">
                <span className="list-view-tag">{KIND_LABEL[r.kind]}</span>
                <strong className="websites-request-name">{r.name}</strong>
                <span className="form-hint">v{r.version}</span>
              </div>
              <p className="form-hint">
                Asked on {r.site || 'a PeckBoard website'} from {r.browser || 'a browser'},{' '}
                {formatWhen(r.created_at)}.
              </p>
              <FieldError
                message={reading ? undefined : errors[r.id]}
                testId={`websites-request-error-${r.id}`}
              />
              <div className="form-actions">
                {(working || otherBusy) && (
                  <span className="form-actions-reason">
                    {working
                      ? busy.action === 'install'
                        ? 'Installing…'
                        : 'Declining…'
                      : 'Wait for the other request to finish.'}
                  </span>
                )}
                <button
                  type="button"
                  className="btn-secondary btn-sm"
                  onClick={() => setReading(r)}
                  disabled={working}
                  data-testid={`websites-request-read-${r.id}`}
                >
                  Read it
                </button>
                <button
                  type="button"
                  className="btn-secondary btn-sm"
                  onClick={() => void decline(r)}
                  disabled={busy !== null}
                  data-testid={`websites-request-decline-${r.id}`}
                >
                  {working && busy.action === 'decline' ? 'Declining…' : 'Decline'}
                </button>
                <button
                  type="button"
                  className="btn-primary btn-sm"
                  onClick={() => void install(r)}
                  disabled={busy !== null}
                  data-testid={`websites-request-install-${r.id}`}
                >
                  {working && busy.action === 'install' ? 'Installing…' : 'Install'}
                </button>
              </div>
            </div>
          )
        })}
      </div>
      {reading && (
        <RequestReader
          request={reading}
          busy={busy}
          error={errors[reading.id] ?? null}
          onInstall={() => void install(reading)}
          onDecline={() => void decline(reading)}
          onClose={() => setReading(null)}
        />
      )}
    </section>
  )
}

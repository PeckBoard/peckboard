import { useEffect, useState } from 'react'
import FieldError from '../FieldError'
import Modal from '../Modal'
import { readInstallRequest, type InstallRequestDoc } from '../../store/hubWeb'
import { BundleReading } from '../assistant/BundleInstallConfirm'
import type { InstallItem } from '../../store/marketplace'

function formatWhen(at: string | null | undefined): string {
  if (!at) return '—'
  const d = new Date(at)
  return isNaN(d.getTime()) ? at : d.toLocaleString()
}

const KIND_LABEL: Record<string, string> = {
  skill: 'Skill',
  assistant: 'Assistant preset',
  memory: 'Memory item',
}

/** "Read it first": what an install request would install, read from this
 *  PeckBoard's own public source, with Install and Decline. */
export default function RequestReader({
  request,
  busy,
  error,
  onInstall,
  onDecline,
  onClose,
}: {
  request: InstallItem
  busy: 'install' | 'decline' | null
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
      .catch((e: unknown) => !cancelled && setReadError(e instanceof Error ? e.message : String(e)))
    return () => {
      cancelled = true
    }
  }, [request.id])

  const working = busy !== null
  const isPreset = request.kind === 'assistant'
  return (
    <Modal onClose={working ? undefined : onClose} maxWidth={640} data-testid="request-reader">
      <h2>{doc?.title || request.title || request.name}</h2>
      <div className="skill-detail-meta">
        <span className="list-view-tag">{KIND_LABEL[request.kind] ?? request.kind}</span>
        <span className="list-view-tag">v{doc?.version ?? request.version}</span>
        {doc?.source_name && <span className="list-view-tag">from {doc.source_name}</span>}
        {doc?.installed && (
          <span className="list-view-tag" data-testid="request-reader-installed">
            Already installed
          </span>
        )}
      </div>
      <p className="form-hint">
        Asked on {request.site || 'a PeckBoard website'} from {request.browser || 'a browser'},{' '}
        {formatWhen(request.created_at)}.
      </p>
      {readError ? (
        <p className="form-error" role="alert" data-testid="request-reader-error">
          Couldn’t read it: {readError}
        </p>
      ) : !doc ? (
        <p className="form-hint">Loading…</p>
      ) : (
        <>
          {doc.description && <p className="form-hint">{doc.description}</p>}
          {isPreset && doc.assistant_name && (
            <p className="form-hint">
              Suggested name: <strong>{doc.assistant_name}</strong>
            </p>
          )}
          <span className="form-label">{isPreset ? 'Job' : 'Instructions'}</span>
          <pre className="websites-request-text" data-testid="request-reader-text">
            {doc.text}
          </pre>
          {doc.bundle && doc.bundle.parts.length > 0 && (
            <>
              <p className="form-hint">
                It comes with skills or memory, read from where this server would install them:
              </p>
              <BundleReading plan={doc.bundle} showJob={false} />
            </>
          )}
        </>
      )}
      <FieldError message={error ?? undefined} testId="request-reader-action-error" />
      <div className="form-actions">
        {working && (
          <span className="form-actions-reason">
            {busy === 'install' ? 'Installing…' : 'Declining…'}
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
          data-testid="request-reader-decline"
        >
          Decline
        </button>
        <button
          type="button"
          className="btn-primary"
          onClick={onInstall}
          disabled={working}
          data-testid="request-reader-install"
        >
          {busy === 'install' ? 'Installing…' : 'Install'}
        </button>
      </div>
    </Modal>
  )
}

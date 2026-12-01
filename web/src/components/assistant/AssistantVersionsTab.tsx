import { useCallback, useEffect, useState } from 'react'
import ConfirmDialog from '../ConfirmDialog'
import { ago } from '../marketplace/shared'
import {
  getVersions,
  restoreBackup,
  unpublishVersion,
  type VersionsView,
} from '../../store/assistantVersions'
import AssistantUpdateDialog from './AssistantUpdateDialog'

type Publication = VersionsView['publications'][number]
type Backup = VersionsView['backups'][number]

const SCOPE_WORDS = { public: 'public', team: 'team', private: 'private' } as const

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

const when = (iso: string | null) => (iso ? ago(Date.parse(iso)) : '')

/** What was changed here, in words; `''` when nothing was. */
function editedText(e: VersionsView['edited']): string {
  if (!e) return ''
  const parts: string[] = []
  if (e.job) parts.push('job changed')
  if (e.skills) parts.push('skills changed')
  if (e.notes > 0) parts.push(`${e.notes} ${e.notes === 1 ? 'note' : 'notes'} learned`)
  return parts.join(' · ')
}

/**
 * Where an assistant came from and where it stands: the installed version,
 * what its source offers (update or switch back, both through the same
 * review dialog), the kept copies, and what this server published of it.
 * Nothing here changes anything on its own.
 */
export default function AssistantVersionsTab({
  assistantId,
  assistantName,
  onChanged,
  onPublish,
  reloadKey,
}: {
  assistantId: string
  assistantName: string
  /** The assistant was updated or restored. */
  onChanged: () => void
  onPublish: () => void
  /** Bumped to read the list again (after publishing). */
  reloadKey: number
}) {
  const [view, setView] = useState<VersionsView | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [reviewing, setReviewing] = useState<string | null>(null)
  const [restoring, setRestoring] = useState<Backup | null>(null)
  const [unpublishing, setUnpublishing] = useState<Publication | null>(null)
  const [busy, setBusy] = useState(false)
  const [actionError, setActionError] = useState<string | null>(null)
  const [done, setDone] = useState<string | null>(null)

  const load = useCallback(() => {
    getVersions(assistantId)
      .then((v) => {
        setView(v)
        setError(null)
      })
      .catch((e: unknown) => setError(msg(e)))
  }, [assistantId])
  useEffect(() => {
    load()
  }, [load, reloadKey])

  const finished = (text: string, warnings: string[]) => {
    setDone([text, ...warnings].join(' '))
    load()
    onChanged()
  }

  const run = (work: Promise<void>) => {
    setBusy(true)
    setActionError(null)
    work.catch((e: unknown) => setActionError(msg(e))).finally(() => setBusy(false))
  }

  if (error) {
    return (
      <p className="form-error" role="alert" data-testid="assistant-versions-error">
        {error}
      </p>
    )
  }
  if (!view) return <p className="assistant-tab-empty">Loading…</p>

  const { origin } = view
  const edited = editedText(view.edited)
  const from = origin
    ? `${origin.name} · ${origin.source_name ?? 'this PeckBoard'} · ${SCOPE_WORDS[origin.scope]}`
    : null
  const live = view.publications.filter((p) => !p.unpublished_at)

  return (
    <div className="assistant-tab" data-testid="assistant-versions">
      {done && (
        <p className="form-hint" role="status" data-testid="assistant-versions-done">
          {done}
        </p>
      )}
      {view.update_available && (
        <div className="assistant-update-banner" data-testid="assistant-update-banner">
          <span className="assistant-row-main">
            <span className="assistant-row-title">
              Version {view.update_available} is available
            </span>
            <span className="assistant-row-sub">Nothing changes until you have reviewed it.</span>
          </span>
          <button
            type="button"
            className="btn-primary btn-sm"
            onClick={() => setReviewing(view.update_available)}
            data-testid="assistant-update-review"
          >
            Review update
          </button>
        </div>
      )}
      {origin || view.version ? (
        <dl className="assistant-versions-facts">
          <dt>Installed from</dt>
          <dd data-testid="assistant-versions-origin">{from ?? 'A preset that is gone'}</dd>
          <dt>Your version</dt>
          <dd data-testid="assistant-versions-installed">
            {view.version ?? 'unknown'}
            {edited && (
              <>
                {' '}
                <span className="list-view-tag assistant-scope-tag--local">edited here</span>{' '}
                <span className="assistant-row-sub">{edited}</span>
              </>
            )}
          </dd>
          <dt>Updates</dt>
          <dd>{view.checked_at ? `Checked ${when(view.checked_at)} · ` : ''}never automatic</dd>
        </dl>
      ) : (
        <p className="assistant-tab-empty" data-testid="assistant-versions-own">
          {assistantName} was made here, not installed from a preset.
        </p>
      )}
      {view.error && (
        <p className="form-error" role="alert" data-testid="assistant-versions-source-error">
          {view.error}
        </p>
      )}
      {view.versions.length > 0 && (
        <>
          <div className="assistant-section-heading">Versions you can have</div>
          <ul className="assistant-row-list">
            {view.versions.map((v) => (
              <li
                key={v.version}
                className={`assistant-row assistant-version-row${v.current ? ' assistant-row--muted' : ''}`}
                data-testid={`assistant-version-${v.version}`}
              >
                <span className="assistant-version-num">{v.version}</span>
                <span className="assistant-row-main">
                  {v.changes.length > 0 ? (
                    v.changes.map((c, i) => (
                      <span key={i} className="assistant-row-sub">
                        {c}
                      </span>
                    ))
                  ) : (
                    <span className="assistant-row-sub">No notes about this version.</span>
                  )}
                </span>
                {v.current ? (
                  <span className="list-view-tag">Installed</span>
                ) : (
                  <button
                    type="button"
                    className="btn-secondary btn-sm"
                    onClick={() => setReviewing(v.version)}
                    data-testid={`assistant-version-switch-${v.version}`}
                  >
                    {v.newer ? 'Review' : 'Switch to this'}
                  </button>
                )}
              </li>
            ))}
          </ul>
        </>
      )}
      {view.backups.length > 0 && (
        <>
          <div className="assistant-section-heading">Kept copies</div>
          <ul className="assistant-row-list">
            {view.backups.map((b) => (
              <li key={b.id} className="assistant-row" data-testid="assistant-backup">
                <span className="assistant-row-main">
                  <span className="assistant-row-title">
                    {b.version ? `Version ${b.version}` : 'Earlier copy'}
                  </span>
                  <span className="assistant-row-sub">
                    {b.reason} · {when(b.created_at)}
                  </span>
                </span>
                <button
                  type="button"
                  className="btn-secondary btn-sm"
                  onClick={() => {
                    setActionError(null)
                    setRestoring(b)
                  }}
                  data-testid="assistant-backup-restore"
                >
                  Restore
                </button>
              </li>
            ))}
          </ul>
        </>
      )}
      <div className="assistant-section-heading">Published by this PeckBoard</div>
      {view.publications.length === 0 ? (
        <p className="assistant-tab-empty" data-testid="assistant-publications-empty">
          Nothing yet.
        </p>
      ) : (
        <ul className="assistant-row-list">
          {view.publications.map((p) => (
            <li
              key={`${p.source_id}:${p.preset_name}:${p.version}`}
              className={`assistant-row assistant-version-row${p.unpublished_at ? ' assistant-row--muted' : ''}`}
              data-testid={`assistant-publication-${p.version}`}
            >
              <span className="assistant-version-num">{p.version}</span>
              <span className="assistant-row-main">
                <span className="assistant-row-title">{p.preset_name}</span>
                <span className="assistant-row-sub">
                  {p.scope === 'private' ? 'Only on this server' : (p.source_name ?? p.scope)} ·{' '}
                  {when(p.published_at)}
                </span>
              </span>
              {p.unpublished_at ? (
                <span className="list-view-tag">Unpublished</span>
              ) : (
                p.source_id && (
                  <button
                    type="button"
                    className="btn-secondary btn-sm"
                    onClick={() => {
                      setActionError(null)
                      setUnpublishing(p)
                    }}
                    data-testid={`assistant-unpublish-${p.version}`}
                  >
                    Unpublish
                  </button>
                )
              )}
            </li>
          ))}
        </ul>
      )}
      <div className="assistant-memory-actions">
        <button
          type="button"
          className="btn-secondary btn-sm"
          onClick={onPublish}
          data-testid="assistant-publish-version"
        >
          {live.length > 0 ? 'Publish new version…' : 'Publish…'}
        </button>
      </div>

      {reviewing && (
        <AssistantUpdateDialog
          assistantId={assistantId}
          assistantName={assistantName}
          version={reviewing}
          onClose={() => setReviewing(null)}
          onDone={(version, warnings) => {
            setReviewing(null)
            finished(`${assistantName} is on ${version}.`, warnings)
          }}
        />
      )}
      {restoring && (
        <ConfirmDialog
          title={`Restore ${restoring.version ? `version ${restoring.version}` : 'this copy'}?`}
          message={`${assistantName} gets back the job, skills and version it had then. Notes it learned since stay.`}
          confirmLabel="Restore"
          busy={busy}
          busyLabel="Restoring…"
          error={actionError}
          testId="assistant-restore-confirm"
          onCancel={() => setRestoring(null)}
          onConfirm={() =>
            run(
              restoreBackup(assistantId, restoring.id).then((warnings) => {
                setRestoring(null)
                finished('The copy is restored.', warnings)
              }),
            )
          }
        />
      )}
      {unpublishing && (
        <ConfirmDialog
          title={`Unpublish version ${unpublishing.version}?`}
          message="Installs that have it keep working. Nobody new can install it, and the version number can't be used again."
          confirmLabel="Unpublish"
          danger
          busy={busy}
          busyLabel="Unpublishing…"
          error={actionError}
          testId="assistant-unpublish-confirm"
          onCancel={() => setUnpublishing(null)}
          onConfirm={() =>
            run(
              unpublishVersion(assistantId, unpublishing.version, unpublishing.source_id).then(
                () => {
                  setUnpublishing(null)
                  setDone(`Version ${unpublishing.version} is unpublished.`)
                  load()
                },
              ),
            )
          }
        />
      )}
    </div>
  )
}

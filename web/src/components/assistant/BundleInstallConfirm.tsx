import { useState } from 'react'
import Modal from '../Modal'
import FieldError from '../FieldError'
import { initials } from '../marketplace/shared'
import { MEMORY_CATEGORY_LABEL } from '../../store/memoryItems'
import {
  BundleInstallError,
  installBundle,
  type BundleInstallResult,
  type BundlePart,
  type BundlePlan,
  type PartChoice,
} from '../../store/assistantBundles'

const MAX_NAME = 24

/** The job, each skill's text and the memory notes, as they will be
 *  installed. Also shown by a website request's "Read it first". */
export function BundleReading({ plan, showJob = true }: { plan: BundlePlan; showJob?: boolean }) {
  return (
    <div className="bundle-reading" data-testid="bundle-reading">
      {showJob && (
        <>
          <span className="form-label">Job</span>
          <pre className="assistant-preset-job">{plan.job}</pre>
        </>
      )}
      {plan.parts
        .filter((p) => p.kind === 'skill' && p.text)
        .map((p) => (
          <div key={`s:${p.name}`}>
            <span className="form-label">
              Skill · {p.name} v{p.version}
            </span>
            <pre className="assistant-preset-job">{p.text}</pre>
          </div>
        ))}
      {plan.parts
        .filter((p) => p.kind === 'memory' && p.notes && p.notes.length > 0)
        .map((p) => (
          <div key={`m:${p.name}`}>
            <span className="form-label">Memory · {p.notes!.length} notes</span>
            <ul className="bundle-notes">
              {p.notes!.map((n, i) => (
                <li key={i}>
                  <span className="memory-export-category">
                    {MEMORY_CATEGORY_LABEL[n.category] ?? n.category}
                  </span>
                  <span>{n.text}</span>
                </li>
              ))}
            </ul>
          </div>
        ))}
    </div>
  )
}

/** What a part's row says on its right. */
function partState(p: BundlePart): { text: string; dim: boolean; ok?: boolean } {
  switch (p.status) {
    case 'new':
      return {
        text:
          p.kind === 'memory'
            ? `${p.notes?.length ?? 0} ${p.notes?.length === 1 ? 'note' : 'notes'} · will be added`
            : 'will be installed',
        dim: false,
      }
    case 'installed':
      return p.installed_via
        ? { text: `you already have it through ${p.installed_via}`, dim: true }
        : { text: 'already installed', dim: false, ok: true }
    case 'differs':
      return { text: `you have v${p.installed_version ?? '?'}`, dim: false }
    default:
      return { text: `Not included · ${p.note ?? 'not available here'}`, dim: true }
  }
}

/**
 * One confirmation for a preset that brings skills or memory: the new
 * assistant (its name editable), each skill (new, already here, or a
 * different version to keep or take), the memory, and what this server
 * can't get. "Install all" adds everything at once.
 */
export default function BundleInstallConfirm({
  plan,
  onClose,
  onInstalled,
}: {
  plan: BundlePlan
  onClose: () => void
  onInstalled: (result: BundleInstallResult) => void
}) {
  const [name, setName] = useState(plan.assistant_name)
  const [choices, setChoices] = useState<Record<string, PartChoice>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [nameError, setNameError] = useState<{ name: string; message: string } | null>(null)
  const [done, setDone] = useState<BundleInstallResult | null>(null)

  const differs = plan.parts.filter((p) => p.kind === 'skill' && p.status === 'differs')
  const unchosen = differs.find((p) => !choices[p.name])
  const trimmed = name.trim()
  const nameErr = !trimmed
    ? 'Give the assistant a name'
    : trimmed.length > MAX_NAME
      ? `Use ${MAX_NAME} characters or fewer`
      : nameError?.name === trimmed
        ? nameError.message
        : ''
  const reason = nameErr
    ? 'Fix the name first'
    : unchosen
      ? `Choose which version of ${unchosen.name} to use`
      : ''
  const included = plan.parts.filter((p) => p.status !== 'not_included' && p.status !== 'missing')

  const install = () => {
    if (reason || busy) return
    setBusy(true)
    setError(null)
    installBundle({
      source_id: plan.source_id,
      name: plan.name,
      version: plan.version,
      assistant_name: trimmed,
      choices,
    })
      .then((r) => {
        // Warnings are read before the dialog goes; otherwise it closes.
        if (r.warnings.length > 0) setDone(r)
        else onInstalled(r)
      })
      .catch((e: unknown) => {
        if (
          e instanceof BundleInstallError &&
          (e.code === 'name_taken' || e.code === 'reserved_name' || e.code === 'invalid')
        ) {
          setNameError({ name: trimmed, message: e.message })
        } else setError(e instanceof Error ? e.message : String(e))
      })
      .finally(() => setBusy(false))
  }

  if (done) {
    return (
      <Modal
        onClose={() => onInstalled(done)}
        maxWidth={560}
        className="bundle-modal"
        data-testid="bundle-install"
      >
        <h2>{done.assistant_name} is added</h2>
        <ul className="bundle-problems" data-testid="bundle-install-warnings">
          {done.warnings.map((w, i) => (
            <li key={i} className="bundle-problem">
              {w}
            </li>
          ))}
        </ul>
        <div className="form-actions">
          <button type="button" className="btn-primary" onClick={() => onInstalled(done)}>
            Close
          </button>
        </div>
      </Modal>
    )
  }

  return (
    <Modal
      onClose={busy ? undefined : onClose}
      maxWidth={640}
      className="bundle-modal"
      data-testid="bundle-install"
    >
      <h2>Add the assistant {plan.title}</h2>
      <div className="skill-detail-meta">
        <span className="list-view-tag">v{plan.version}</span>
        {plan.source_name && <span className="list-view-tag">from {plan.source_name}</span>}
      </div>
      <p className="form-hint">
        It comes with skills or memory. One confirmation adds all of it. Skills you already have
        stay as they are; if your version differs, choose which one to use.
      </p>
      <ul className="bundle-install-list" data-testid="bundle-install-parts">
        <li className="bundle-install-row">
          <span
            className="assistant-row-mono"
            style={{ background: plan.color, color: '#fff' }}
            aria-hidden="true"
          >
            {initials(trimmed || plan.title)}
          </span>
          <span className="bundle-install-main">
            <label className="bundle-install-label" htmlFor="bundle-install-name">
              Assistant
            </label>
            <input
              id="bundle-install-name"
              className="form-input bundle-install-name"
              value={name}
              maxLength={MAX_NAME + 8}
              onChange={(e) => setName(e.target.value)}
              data-testid="bundle-install-name"
            />
            <FieldError message={nameErr} testId="bundle-install-name-error" />
          </span>
          <small className="bundle-install-state">new assistant · you can rename it</small>
        </li>
        {plan.parts.map((p) => {
          const s = partState(p)
          return (
            <li
              key={`${p.kind}:${p.name}`}
              className={`bundle-install-row${s.dim ? ' bundle-install-row--dim' : ''}`}
              data-testid={`bundle-install-part-${p.name}`}
              data-status={p.status}
            >
              <span className="assistant-row-mono" aria-hidden="true">
                {p.kind === 'memory' && p.notes ? p.notes.length : initials(p.name)}
              </span>
              <span className="bundle-install-main">
                <span>
                  {p.kind === 'memory' ? 'Memory' : 'Skill'} <b>{p.name}</b> v{p.version}
                </span>
                {p.source_name && p.status !== 'not_included' && (
                  <small className="bundle-install-from">from {p.source_name}</small>
                )}
              </span>
              <small className="bundle-install-state">
                {s.ok ? (
                  <span className="list-view-tag assistant-scope-tag--public">{s.text}</span>
                ) : (
                  s.text
                )}
              </small>
              {p.status === 'differs' && (
                <select
                  className="form-input bundle-install-choice"
                  aria-label={`Which version of ${p.name} to use`}
                  value={choices[p.name] ?? ''}
                  onChange={(e) =>
                    setChoices((c) => ({ ...c, [p.name]: e.target.value as PartChoice }))
                  }
                  data-testid={`bundle-install-choice-${p.name}`}
                >
                  <option value="" disabled>
                    Choose…
                  </option>
                  <option value="keep">Keep mine (v{p.installed_version ?? '?'})</option>
                  <option value="take">Take v{p.version}</option>
                </select>
              )}
            </li>
          )
        })}
      </ul>
      <details className="bundle-read" data-testid="bundle-install-read">
        <summary>Read the job, skills and notes before installing</summary>
        <BundleReading plan={plan} />
      </details>
      {error && (
        <p className="form-error" role="alert" data-testid="bundle-install-error">
          {error}
        </p>
      )}
      <div className="form-actions">
        {reason && (
          <span className="form-actions-reason" data-testid="bundle-install-reason">
            {reason}
          </span>
        )}
        <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
          Cancel
        </button>
        <button
          type="button"
          className="btn-primary"
          onClick={install}
          disabled={busy || !!reason}
          data-testid="bundle-install-submit"
        >
          {busy ? 'Installing…' : included.length > 0 ? 'Install all' : 'Install'}
        </button>
      </div>
    </Modal>
  )
}

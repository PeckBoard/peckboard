import { useEffect, useState } from 'react'
import Modal from '../Modal'
import { initials } from '../marketplace/shared'
import { diffLines } from '../../lib/lineDiff'
import { MEMORY_CATEGORY_LABEL } from '../../store/memoryItems'
import {
  applyUpdate,
  getUpdatePlan,
  type SkillChange,
  type SkillChoice,
  type UpdateInput,
  type UpdatePlan,
} from '../../store/assistantVersions'
// Also opened from Settings → Marketplace → Requests, where the assistant
// page's styles may not be loaded.
import '../../styles/assistant.css'

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

const isOlder = (a: string, b: string) => a.localeCompare(b, undefined, { numeric: true }) < 0

function TextDiff({ label, before, after }: { label: string; before: string; after: string }) {
  const diff = diffLines(before, after)
  if (diff.hunks.length === 0) return null
  return (
    <>
      <span className="form-label">{label}</span>
      <pre className="diff-body assistant-update-diff">
        {diff.hunks.map((h, i) => (
          <div key={i}>
            {i > 0 && <div className="diff-line-hunk">…</div>}
            {h.lines.map((l, j) => (
              <div
                key={j}
                className={
                  l.op === 'add' ? 'diff-line-add' : l.op === 'del' ? 'diff-line-del' : 'diff-line'
                }
              >
                {(l.op === 'add' ? '+ ' : l.op === 'del' ? '- ' : '  ') + l.text}
              </div>
            ))}
          </div>
        ))}
      </pre>
    </>
  )
}

/** What one skill row says, and the answers it offers. */
function skillRow(s: SkillChange): { text: string; options: [SkillChoice, string][] } {
  switch (s.kind) {
    case 'update':
      return {
        text: `${s.from ?? '?'} → ${s.to ?? '?'}`,
        options: [
          ['update', 'Update'],
          ['keep', `Keep ${s.from ?? 'mine'}`],
        ],
      }
    case 'add':
      return {
        text: `New · v${s.to ?? '?'}`,
        options: [
          ['add', 'Add'],
          ['skip', 'Skip'],
        ],
      }
    case 'drop':
      return {
        text: 'No longer part of this version',
        options: [
          ['keep', 'Keep attached'],
          ['detach', 'Detach'],
        ],
      }
    default:
      return { text: 'Not available here', options: [] }
  }
}

/**
 * Review a move to another version before anything changes: the job (keep
 * mine or take theirs), each skill, and the notes that would be added.
 * Memory only gains notes. A copy of the assistant is kept first.
 */
export default function AssistantUpdateDialog({
  assistantId,
  assistantName,
  version,
  submit,
  onClose,
  onDone,
}: {
  assistantId: string
  assistantName: string
  /** Omitted = the newest. */
  version?: string
  /** Apply some other way (a website request is confirmed instead).
   *  Resolves to warnings. */
  submit?: (input: UpdateInput) => Promise<string[]>
  onClose: () => void
  onDone: (version: string, warnings: string[]) => void
}) {
  const [plan, setPlan] = useState<UpdatePlan | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [job, setJob] = useState<'mine' | 'theirs'>('mine')
  const [skills, setSkills] = useState<Record<string, SkillChoice>>({})
  const [skipped, setSkipped] = useState<Record<string, boolean>>({})
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    getUpdatePlan(assistantId, version)
      .then((p) => {
        if (cancelled) return
        setPlan(p)
        setJob(p.job.default)
      })
      .catch((e: unknown) => !cancelled && setLoadError(msg(e)))
    return () => {
      cancelled = true
    }
  }, [assistantId, version])

  const older = plan ? isOlder(plan.to_version, plan.from_version) : false
  const target = plan?.to_version ?? version ?? ''
  const title = `${older ? 'Switch' : 'Update'} ${assistantName}${target ? ` to ${target}` : ''}`

  if (!plan) {
    return (
      <Modal
        onClose={onClose}
        maxWidth={720}
        className="bundle-modal"
        data-testid="assistant-update"
      >
        <h2>{title}</h2>
        {loadError ? (
          <p className="form-error" role="alert" data-testid="assistant-update-load-error">
            {loadError}
          </p>
        ) : (
          <p className="form-hint">Loading…</p>
        )}
        <div className="form-actions">
          <button type="button" className="btn-secondary" onClick={onClose}>
            Close
          </button>
        </div>
      </Modal>
    )
  }

  const { job: change } = plan
  const jobDiffers = change.mine !== change.theirs
  const who = change.mine_edited
    ? change.theirs_changed
      ? 'Both you and the publisher changed it'
      : 'Only you changed it'
    : 'Changed in this version'

  const apply = () => {
    setBusy(true)
    setError(null)
    const input: UpdateInput = {
      version: plan.to_version,
      job,
      skills: Object.fromEntries(
        plan.skills.flatMap((s) => {
          const choice = skills[s.name] ?? s.default
          return skillRow(s).options.length > 0 && choice ? [[s.name, choice]] : []
        }),
      ),
      notes: plan.notes.filter((n) => !skipped[n.text]).map((n) => n.text),
    }
    ;(submit ? submit(input) : applyUpdate(assistantId, input))
      .then((warnings) => onDone(plan.to_version, warnings))
      .catch((e: unknown) => {
        setError(msg(e))
        setBusy(false)
      })
  }

  return (
    <Modal
      onClose={busy ? undefined : onClose}
      maxWidth={720}
      className="bundle-modal"
      data-testid="assistant-update"
    >
      <h2>{title}</h2>
      <p className="form-hint">
        Your edits are kept unless you choose theirs. Memory only gains notes; nothing{' '}
        {assistantName} learned is removed.
      </p>
      <div className="assistant-update-item">
        <div className="assistant-update-head">
          <span className="assistant-row-mono" aria-hidden="true">
            J
          </span>
          <span className="assistant-row-main">
            <span className="assistant-row-title">Job</span>
            <span className="assistant-row-sub">{jobDiffers ? who : 'No change'}</span>
          </span>
          {jobDiffers && (
            <select
              className="form-input assistant-update-choice"
              aria-label="Which job to use"
              value={job}
              onChange={(e) => setJob(e.target.value as 'mine' | 'theirs')}
              data-testid="assistant-update-job"
            >
              <option value="mine">Keep mine</option>
              <option value="theirs">Take theirs</option>
            </select>
          )}
        </div>
        {jobDiffers && (
          <div className="assistant-update-body" data-testid="assistant-update-job-diff">
            {change.base !== null ? (
              <>
                <TextDiff label="Their change" before={change.base} after={change.theirs} />
                <TextDiff
                  label={job === 'mine' ? 'Your edit (kept)' : 'Your edit (replaced)'}
                  before={change.base}
                  after={change.mine}
                />
              </>
            ) : (
              <TextDiff label="Yours → theirs" before={change.mine} after={change.theirs} />
            )}
          </div>
        )}
      </div>
      {plan.skills.map((s) => {
        const row = skillRow(s)
        return (
          <div
            key={s.name}
            className="assistant-update-item"
            data-testid={`assistant-update-skill-${s.name}`}
          >
            <div className="assistant-update-head">
              <span className="assistant-row-mono" aria-hidden="true">
                {initials(s.name)}
              </span>
              <span className="assistant-row-main">
                <span className="assistant-row-title">Skill · {s.name}</span>
                <span className="assistant-row-sub">
                  {row.text}
                  {s.note ? ` · ${s.note}` : ''}
                </span>
              </span>
              {row.options.length > 0 && (
                <select
                  className="form-input assistant-update-choice"
                  aria-label={`What to do with ${s.name}`}
                  value={skills[s.name] ?? s.default}
                  onChange={(e) =>
                    setSkills((m) => ({ ...m, [s.name]: e.target.value as SkillChoice }))
                  }
                  data-testid={`assistant-update-choice-${s.name}`}
                >
                  {row.options.map(([value, label]) => (
                    <option key={value} value={value}>
                      {label}
                    </option>
                  ))}
                </select>
              )}
            </div>
          </div>
        )
      })}
      {plan.notes.length > 0 && (
        <div className="assistant-update-item">
          <div className="assistant-update-head">
            <span className="assistant-row-mono" aria-hidden="true">
              +{plan.notes.length}
            </span>
            <span className="assistant-row-main">
              <span className="assistant-row-title">
                Memory · {plan.notes.length} new {plan.notes.length === 1 ? 'note' : 'notes'}
              </span>
              <span className="assistant-row-sub">All existing notes stay</span>
            </span>
          </div>
          <ul className="memory-export-list assistant-update-notes">
            {plan.notes.map((n) => (
              <li key={n.text} className="memory-export-row">
                <input
                  type="checkbox"
                  checked={!skipped[n.text]}
                  onChange={(e) => setSkipped((m) => ({ ...m, [n.text]: !e.target.checked }))}
                  aria-label={`Add: ${n.text}`}
                  data-testid="assistant-update-note"
                />
                <span className="memory-export-category">
                  {MEMORY_CATEGORY_LABEL[n.category] ?? n.category}
                </span>
                <span className="memory-export-text">{n.text}</span>
              </li>
            ))}
          </ul>
        </div>
      )}
      <p className="form-hint">
        A copy of {assistantName} as it is now is kept, so you can go back to it from Versions.
      </p>
      {error && (
        <p className="form-error" role="alert" data-testid="assistant-update-error">
          {error}
        </p>
      )}
      <div className="form-actions">
        <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
          Cancel
        </button>
        <button
          type="button"
          className="btn-primary"
          onClick={apply}
          disabled={busy}
          data-testid="assistant-update-apply"
        >
          {busy ? 'Working…' : older ? 'Switch' : 'Update'}
        </button>
      </div>
    </Modal>
  )
}

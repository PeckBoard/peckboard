import { useEffect, useState } from 'react'
import ConfirmDialog from '../ConfirmDialog'
import { getDeletePlan, type DeleteOptions, type DeletePlan } from '../../store/assistantVersions'

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

const list = (names: string[]) => names.join(', ')

/**
 * Delete an assistant: its name typed to confirm, and what goes with it —
 * skills only it uses, its memory (else kept as a private memory item) and
 * what this server published of it.
 */
export default function AssistantDeleteDialog({
  assistantId,
  assistantName,
  moves,
  busy,
  error,
  onDelete,
  onCancel,
}: {
  assistantId: string
  assistantName: string
  /** What moves to the default assistant, as a sentence; may be empty. */
  moves: string
  busy: boolean
  error: string | null
  onDelete: (options: DeleteOptions) => void
  onCancel: () => void
}) {
  const [plan, setPlan] = useState<DeletePlan | null>(null)
  const [planError, setPlanError] = useState<string | null>(null)
  const [removeSkills, setRemoveSkills] = useState(true)
  const [deleteMemory, setDeleteMemory] = useState(false)
  const [unpublish, setUnpublish] = useState(false)
  const [typed, setTyped] = useState('')

  useEffect(() => {
    let cancelled = false
    getDeletePlan(assistantId)
      .then((p) => !cancelled && setPlan(p))
      .catch((e: unknown) => !cancelled && setPlanError(msg(e)))
    return () => {
      cancelled = true
    }
  }, [assistantId])

  const removable = plan?.skills_remove ?? []
  const staying = plan?.skills_stay ?? []
  const notes = plan?.notes ?? 0
  const matches = typed.trim() === assistantName

  return (
    <ConfirmDialog
      title={`Delete ${assistantName}?`}
      message={`${assistantName} stops answering, and its conversation and topics are deleted.${moves} This can't be undone.`}
      confirmLabel="Delete"
      danger
      wide
      busy={busy}
      busyLabel="Deleting…"
      error={error ?? planError}
      confirmDisabled={!plan || !matches}
      testId="assistant-delete-confirm"
      onCancel={onCancel}
      onConfirm={() =>
        onDelete({
          remove_skills: removable.length > 0 && removeSkills,
          keep_memory: notes > 0 && !deleteMemory,
          unpublish: (plan?.published ?? 0) > 0 && unpublish,
        })
      }
    >
      <div className="confirm-dialog-choices">
        {removable.length > 0 ? (
          <label className="confirm-dialog-choice">
            <input
              type="checkbox"
              checked={removeSkills}
              disabled={busy}
              onChange={(e) => setRemoveSkills(e.target.checked)}
              data-testid="assistant-delete-skills"
            />
            <span className="confirm-dialog-choice-body">
              <span className="confirm-dialog-choice-label">
                Also remove skills only {assistantName} uses
              </span>
              <span className="confirm-dialog-choice-hint">
                {list(removable.map((s) => s.name))}.
                {staying.length > 0 &&
                  ` Staying: ${list(staying.map((s) => `${s.name} (${s.why})`))}.`}
              </span>
            </span>
          </label>
        ) : (
          staying.length > 0 && (
            <p className="form-hint">
              Its skills stay: {list(staying.map((s) => `${s.name} (${s.why})`))}.
            </p>
          )
        )}
        {notes > 0 && (
          <label className="confirm-dialog-choice">
            <input
              type="checkbox"
              checked={deleteMemory}
              disabled={busy}
              onChange={(e) => setDeleteMemory(e.target.checked)}
              data-testid="assistant-delete-memory"
            />
            <span className="confirm-dialog-choice-body">
              <span className="confirm-dialog-choice-label">
                Delete {assistantName}&rsquo;s memory ({notes} {notes === 1 ? 'note' : 'notes'})
              </span>
              <span className="confirm-dialog-choice-hint">
                Unticked: the notes are kept as a private memory item you can attach to another
                assistant.
              </span>
            </span>
          </label>
        )}
        {plan && plan.published > 0 && (
          <label className="confirm-dialog-choice">
            <input
              type="checkbox"
              checked={unpublish}
              disabled={busy}
              onChange={(e) => setUnpublish(e.target.checked)}
              data-testid="assistant-delete-unpublish"
            />
            <span className="confirm-dialog-choice-body">
              <span className="confirm-dialog-choice-label">Unpublish it</span>
              <span className="confirm-dialog-choice-hint">
                Every version this PeckBoard published ({plan.published}). Installs that have it
                keep working.
              </span>
            </span>
          </label>
        )}
      </div>
      <label className="confirm-dialog-field">
        <span>
          Type <b>{assistantName}</b> to confirm
        </span>
        <input
          className="form-input"
          value={typed}
          disabled={busy}
          onChange={(e) => setTyped(e.target.value)}
          autoComplete="off"
          data-testid="assistant-delete-name"
        />
      </label>
    </ConfirmDialog>
  )
}

import { useState, type FormEvent } from 'react'
import Modal from '../Modal'
import FieldError from '../FieldError'
import {
  MEMORY_CATEGORY_LABEL,
  createMemoryItem,
  flagLabel,
  type ExportNote,
  type MemoryItem,
} from '../../store/memoryItems'

const MAX_TITLE = 200

interface Props {
  assistantName: string
  notes: ExportNote[]
  onClose: () => void
  onSaved: (item: MemoryItem) => void
}

/**
 * Export what an assistant remembers as a private memory item. Every note
 * is listed; the ones the server's check flagged (phone numbers, passwords,
 * addresses, keys…) start unticked and say why.
 */
export default function MemoryExportDialog({ assistantName, notes, onClose, onSaved }: Props) {
  const [title, setTitle] = useState(`${assistantName} memory`)
  const [ticked, setTicked] = useState<boolean[]>(() => notes.map((n) => n.include))
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [saved, setSaved] = useState<MemoryItem | null>(null)

  const flagged = notes.filter((n) => n.flags.length > 0).length
  const kept = ticked.filter(Boolean).length
  const left = notes.length - kept
  const titleErr = !title.trim()
    ? 'Give the memory item a name'
    : title.length > MAX_TITLE
      ? `Use ${MAX_TITLE} characters or fewer`
      : ''
  const reason = titleErr || (kept === 0 ? 'Tick at least one note' : '')

  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (reason || busy) return
    setBusy(true)
    setError(null)
    createMemoryItem({
      description: title.trim(),
      notes: notes.filter((_, i) => ticked[i]).map((n) => ({ category: n.category, text: n.text })),
    })
      .then((item) => {
        setSaved(item)
        onSaved(item)
      })
      .catch((err: unknown) =>
        setError(err instanceof Error ? err.message : "Couldn't save the memory item."),
      )
      .finally(() => setBusy(false))
  }

  if (saved) {
    const n = saved.notes?.length ?? kept
    return (
      <Modal onClose={onClose} maxWidth={520} data-testid="memory-export-dialog">
        <h2>Exported</h2>
        <p data-testid="memory-export-done">
          Saved “{saved.title}” as a private memory item with {n} {n === 1 ? 'note' : 'notes'}. You
          can add it to another assistant from its Memory tab.
        </p>
        <div className="form-actions">
          <button type="button" className="btn-primary" onClick={onClose}>
            Close
          </button>
        </div>
      </Modal>
    )
  }

  return (
    <Modal onClose={busy ? undefined : onClose} maxWidth={640} data-testid="memory-export-dialog">
      <h2>Export what {assistantName} remembers</h2>
      <form onSubmit={submit}>
        <div className="form-field">
          <label className="form-label" htmlFor="memory-export-title">
            Name
          </label>
          <input
            id="memory-export-title"
            className="form-input"
            value={title}
            maxLength={MAX_TITLE}
            onChange={(e) => setTitle(e.target.value)}
            data-testid="memory-export-title"
          />
          <FieldError message={titleErr} testId="memory-export-title-error" />
        </div>
        <p className="form-hint">
          Every note is listed. Untick any you&rsquo;d rather keep out of it.
          {flagged > 0 &&
            ` The check found ${flagged} that ${flagged === 1 ? 'looks' : 'look'} personal or secret and unticked ${flagged === 1 ? 'it' : 'them'}.`}
        </p>
        {notes.length === 0 ? (
          <p className="assistant-tab-empty">
            {assistantName} doesn&rsquo;t remember anything yet.
          </p>
        ) : (
          <MemoryNoteChecklist
            notes={notes}
            ticked={ticked}
            onChange={setTicked}
            tickMeans="keep it in the item"
          />
        )}
        {error && (
          <p className="form-error" role="alert" data-testid="memory-export-error">
            {error}
          </p>
        )}
        <div className="form-actions">
          <span className="form-actions-reason" data-testid="memory-export-reason">
            {reason || (left > 0 ? `${left} ${left === 1 ? 'note' : 'notes'} left out` : '')}
          </span>
          <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
            Cancel
          </button>
          <button
            type="submit"
            className="btn-primary"
            disabled={busy || !!reason}
            data-testid="memory-export-save"
          >
            {busy ? 'Exporting…' : `Export ${kept} ${kept === 1 ? 'note' : 'notes'}`}
          </button>
        </div>
      </form>
    </Modal>
  )
}

/**
 * Every note, one row each: tick, category, text. A note the server's check
 * flagged is tinted, says why and starts unticked; an unticked one is
 * struck. Shared by Export and the publish wizard's Memory step.
 */
export function MemoryNoteChecklist({
  notes,
  ticked,
  onChange,
  tickMeans,
  testIdPrefix = 'memory-export',
}: {
  notes: ExportNote[]
  ticked: boolean[]
  onChange: (next: boolean[]) => void
  /** What ticking a flagged note does, e.g. "share it". */
  tickMeans: string
  testIdPrefix?: string
}) {
  return (
    <ul className="memory-export-list" data-testid={`${testIdPrefix}-list`}>
      {notes.map((n, i) => {
        const on = ticked[i]
        const isFlagged = n.flags.length > 0
        return (
          <li
            key={i}
            className={`memory-export-row${isFlagged ? ' memory-export-row--flagged' : ''}${on ? '' : ' memory-export-row--off'}`}
            data-testid={`${testIdPrefix}-row-${i}`}
            data-flagged={isFlagged ? 'true' : undefined}
          >
            <input
              type="checkbox"
              id={`${testIdPrefix}-note-${i}`}
              checked={on}
              onChange={(e) => onChange(ticked.map((v, j) => (j === i ? e.target.checked : v)))}
              data-testid={`${testIdPrefix}-check-${i}`}
            />
            <span className="memory-export-category">
              {MEMORY_CATEGORY_LABEL[n.category] ?? n.category}
            </span>
            <label className="memory-export-text" htmlFor={`${testIdPrefix}-note-${i}`}>
              {n.text}
              {isFlagged && (
                <span className="memory-export-why" data-testid={`${testIdPrefix}-why-${i}`}>
                  {n.flags.map(flagLabel).join(', ')}: unticked for you. Tick it only if you really
                  mean to {tickMeans}.
                </span>
              )}
            </label>
          </li>
        )
      })}
    </ul>
  )
}

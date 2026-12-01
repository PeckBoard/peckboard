import { useCallback, useEffect, useState } from 'react'
import { MenuButton } from '../Dropdown'
import {
  MEMORY_CATEGORY_LABEL,
  exportPreview,
  installMemoryItem,
  listMemoryItems,
  type ExportNote,
  type MemoryItem,
} from '../../store/memoryItems'
import { originLabel } from '../../store/assistantPresets'
import MemoryExportDialog from './MemoryExportDialog'

interface Props {
  assistantId: string
  assistantName: string
  /** Called after notes were added, so the counts elsewhere refresh. */
  onChanged: () => void
}

/**
 * What an assistant remembers: its Recent Memory and its own notes. From
 * here it is exported as a memory item, or notes from an installed memory
 * item are added to it.
 */
export default function AssistantMemoryTab({ assistantId, assistantName, onChanged }: Props) {
  const [notes, setNotes] = useState<ExportNote[] | null>(null)
  const [items, setItems] = useState<MemoryItem[]>([])
  const [error, setError] = useState<string | null>(null)
  const [status, setStatus] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [exporting, setExporting] = useState(false)

  const load = useCallback(() => {
    exportPreview(assistantId)
      .then((p) => setNotes(p.notes))
      .catch((e: unknown) => {
        setNotes([])
        setError(e instanceof Error ? e.message : "Couldn't read the memory.")
      })
    listMemoryItems()
      .then(setItems)
      .catch(() => setItems([]))
  }, [assistantId])

  useEffect(() => {
    load()
  }, [load])

  const install = (item: MemoryItem) => {
    setBusy(true)
    setError(null)
    setStatus(null)
    installMemoryItem(item.id, assistantId)
      .then((r) => {
        const added = r.added === 1 ? '1 note' : `${r.added} notes`
        const skipped = r.skipped > 0 ? ` (${r.skipped} ${assistantName} already had)` : ''
        setStatus(`Added ${added} from “${item.title}”${skipped}.`)
        load()
        onChanged()
      })
      .catch((e: unknown) => setError(e instanceof Error ? e.message : "Couldn't add the notes."))
      .finally(() => setBusy(false))
  }

  return (
    <div className="assistant-tab" data-testid="assistant-memory-tab">
      <p className="form-hint">
        What {assistantName} remembers: its recent memory and its own notes. Notes added from a
        memory item never expire.
      </p>
      <div className="assistant-memory-actions">
        <button
          type="button"
          className="btn-secondary"
          disabled={!notes || notes.length === 0}
          onClick={() => setExporting(true)}
          data-testid="assistant-memory-export"
        >
          Export as memory item…
        </button>
        <MenuButton
          ariaLabel="Add notes from a memory item"
          triggerClassName="form-input skill-picker-trigger assistant-memory-install"
          testId="assistant-memory-install"
          haspopup="listbox"
          align="left"
          matchTriggerWidth
          searchable
          searchPlaceholder="Search your memory items…"
          searchTestId="assistant-memory-install-search"
          emptyLabel="No memory items installed yet"
          disabled={busy}
          items={items.map((m) => ({
            label: m.title,
            description: `${m.notes?.length ?? 0} notes · ${m.name} v${m.version ?? ''}`,
            hint: originLabel(m) ?? undefined,
            searchText: m.name,
            onSelect: () => install(m),
            testId: `assistant-memory-install-option-${m.name}`,
          }))}
        >
          <span className="skill-picker-label">Add notes from a memory item…</span>
          <span aria-hidden="true">▾</span>
        </MenuButton>
      </div>
      {status && (
        <p className="form-hint" role="status" data-testid="assistant-memory-status">
          {status}
        </p>
      )}
      {error && (
        <p className="form-error" role="alert" data-testid="assistant-memory-error">
          {error}
        </p>
      )}
      {notes === null ? (
        <p className="assistant-tab-empty">Loading…</p>
      ) : notes.length === 0 ? (
        <p className="assistant-tab-empty" data-testid="assistant-memory-empty">
          {assistantName} doesn&rsquo;t remember anything yet.
        </p>
      ) : (
        <ul className="memory-export-list" data-testid="assistant-memory-list">
          {notes.map((n, i) => (
            <li key={i} className="memory-export-row">
              <span className="memory-export-category">
                {n.from === 'recent' ? 'Recent' : MEMORY_CATEGORY_LABEL[n.category]}
              </span>
              <span className="memory-export-text">{n.text}</span>
            </li>
          ))}
        </ul>
      )}
      {exporting && notes && (
        <MemoryExportDialog
          assistantName={assistantName}
          notes={notes}
          onClose={() => setExporting(false)}
          onSaved={(item) => setItems((all) => [...all.filter((m) => m.id !== item.id), item])}
        />
      )}
    </div>
  )
}

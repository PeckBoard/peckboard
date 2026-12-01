import Modal from '../Modal'
import { MEMORY_CATEGORY_LABEL, type MemoryItem } from '../../store/memoryItems'

interface Props {
  item: MemoryItem
  /** Where it comes from, in plain words. */
  source: string
  onClose: () => void
}

/** One memory item: what it is about and its notes (a catalog entry that is
 *  not added yet has no notes to show). */
export default function MemoryItemModal({ item, source, onClose }: Props) {
  return (
    <Modal onClose={onClose} maxWidth={560} data-testid="memory-item-modal">
      <h2>{item.title || item.name}</h2>
      <div className="skill-detail-meta">
        <span className="list-view-tag">{source}</span>
        {item.version && <span className="list-view-tag">v{item.version}</span>}
        {item.installed && <span className="list-view-tag">Installed</span>}
      </div>
      {item.description && <p className="form-hint">{item.description}</p>}
      {item.notes === null ? (
        <p className="form-hint">Add it to read its notes.</p>
      ) : item.notes.length === 0 ? (
        <p className="form-hint">It has no notes.</p>
      ) : (
        <ul className="mk-notes" data-testid="memory-item-notes">
          {item.notes.map((n, i) => (
            <li key={i}>
              <span className="list-view-tag">
                {MEMORY_CATEGORY_LABEL[n.category] ?? n.category}
              </span>{' '}
              {n.text}
            </li>
          ))}
        </ul>
      )}
      <p className="form-hint">
        Give its notes to an assistant from that assistant&rsquo;s Memory tab.
      </p>
      <div className="form-actions">
        <button type="button" className="btn-primary" onClick={onClose}>
          Close
        </button>
      </div>
    </Modal>
  )
}

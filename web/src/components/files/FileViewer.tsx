import Modal from '../Modal'
import type { FileViewerProps } from './types'
import { EntryGlyph } from './FilesIcons'
import { formatModified, formatSize, typeLabel } from '../../lib/filesUtil'

/**
 * Full-window file viewer, opened by double click / Enter. Card 4 stub: a
 * `Modal` with the file's name, type and size. Card 5 replaces it with the
 * viewers by `stat.class`.
 */
export default function FileViewer({ file, onClose }: FileViewerProps) {
  if (!file) return null
  const e = file.entry
  return (
    <Modal onClose={onClose} maxWidth={440} data-testid="files-viewer" ariaLabel={e.name}>
      <div className="fb-viewer-stub">
        <div className="fb-pv fb-pv-icon">
          <EntryGlyph entry={e} />
        </div>
        <h2>{e.name}</h2>
        <p className="fb-pv-type">
          {typeLabel(e)} · {formatSize(e.size)} · Modified{' '}
          {formatModified(e.mtime_ms).toLowerCase()}
        </p>
        <p className="modal-subtitle">A preview of this file is not available yet.</p>
        <div className="form-actions">
          <button type="button" className="btn-secondary" onClick={onClose}>
            Close
          </button>
        </div>
      </div>
    </Modal>
  )
}

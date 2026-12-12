import type { FilePreviewPaneProps } from './types'
import { EntryGlyph, FolderGlyph, Icon } from './FilesIcons'
import {
  baseName,
  blockedReason,
  canOpen,
  formatModified,
  formatSize,
  formatStamp,
  typeLabel,
} from '../../lib/filesUtil'

/**
 * Preview pane (right; bottom sheet on phones). Card 4 stub: name, type,
 * size and modified time of the selection, or of the folder shown when
 * nothing is selected. Card 5 replaces it with real previews and attaches
 * `contentController`.
 */
export default function FilePreviewPane({
  folderName,
  directory,
  selection,
  onOpen,
  onClose,
  notify,
}: FilePreviewPaneProps) {
  const entry = selection?.entry
  const copyPath = () => {
    if (!selection) return
    void navigator.clipboard
      ?.writeText(selection.path)
      .then(() => notify('Path copied'))
      .catch(() => notify('Could not copy the path'))
  }
  const blocked = entry ? blockedReason(entry) : null

  return (
    <aside className="fb-pane" aria-label="Preview and details" data-testid="files-preview">
      <div className="fb-pane-head">
        <h2>{entry ? 'Preview' : 'Details'}</h2>
        <button
          type="button"
          className="fb-iconbtn"
          onClick={onClose}
          aria-label="Hide preview pane"
          title="Hide preview pane"
        >
          <Icon name="x" />
        </button>
      </div>
      <div className="fb-pane-scroll">
        {entry && selection ? (
          <>
            <div className="fb-pv fb-pv-icon">
              <EntryGlyph entry={entry} />
            </div>
            <div className="fb-pv-name" data-testid="files-preview-name">
              {entry.name}
            </div>
            <p className="fb-pv-type">
              {typeLabel(entry)}
              {entry.kind === 'file' && ` · ${formatSize(entry.size)}`}
            </p>
            <div className="fb-pv-acts">
              {canOpen(entry) && (
                <button type="button" className="fb-btn fb-btn-primary" onClick={onOpen}>
                  <Icon name="open" />
                  Open
                </button>
              )}
              <button type="button" className="fb-btn" onClick={copyPath}>
                <Icon name="copy" />
                Copy Path
              </button>
            </div>
            {blocked && (
              <div className="fb-pane-hint">
                <Icon name="info" />
                <span>{blocked}</span>
              </div>
            )}
            <div className="fb-details">
              <h3>Details</h3>
              <dl>
                <dt>Name</dt>
                <dd>{entry.name}</dd>
                <dt>Path</dt>
                <dd className="fb-mono">{selection.path}</dd>
                <dt>Type</dt>
                <dd>{typeLabel(entry)}</dd>
                {entry.kind === 'file' && (
                  <>
                    <dt>Size</dt>
                    <dd>
                      {formatSize(entry.size)}
                      <small>{entry.size.toLocaleString('en-US')} bytes</small>
                    </dd>
                  </>
                )}
                <dt>Modified</dt>
                <dd>
                  {formatModified(entry.mtime_ms)}
                  <small>{formatStamp(entry.mtime_ms)}</small>
                </dd>
              </dl>
            </div>
          </>
        ) : (
          <>
            <div className="fb-pv fb-pv-icon">
              <FolderGlyph />
            </div>
            <div className="fb-pv-name">{directory ? baseName(directory) : folderName}</div>
            <p className="fb-pv-type">File folder</p>
            <div className="fb-details">
              <h3>Details</h3>
              <dl>
                <dt>Path</dt>
                <dd className="fb-mono">{directory || '/'}</dd>
              </dl>
            </div>
            <div className="fb-pane-hint">
              <Icon name="info" />
              <span>
                Select a file to see its details. Double-click or press <b>Enter</b> to open it.
              </span>
            </div>
          </>
        )}
      </div>
    </aside>
  )
}

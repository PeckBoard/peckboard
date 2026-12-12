import { Component, Suspense, lazy, useCallback, useMemo, type ReactNode } from 'react'
import type { FilePreviewPaneProps, FilesSelection } from './types'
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
import { copyText } from '../../lib/clipboard'
import { GrantBatcher, downloadFile } from './viewers/grants'
import { useAttachContent, useFileContent, useRecentlyUpdated } from './viewers/useFileContent'
import { VIcon } from './viewers/ViewerIcons'

const ViewerBody = lazy(() => import('./viewers/ViewerBody'))

/** A light preview that fails to render falls back to the type glyph. */
class PreviewBoundary extends Component<{ fallback: ReactNode; children: ReactNode }> {
  state = { failed: false }
  static getDerivedStateFromError() {
    return { failed: true }
  }
  render() {
    return this.state.failed ? this.props.fallback : this.props.children
  }
}

/**
 * Preview pane (right; bottom sheet on phones). A single click selects and
 * shows a light preview of the file plus its details; selecting another file
 * discards pending requests for the previous one. Attaches the previewed
 * file to `contentController` (deleted notice, reload on a new generation).
 */
export default function FilePreviewPane({
  folderId,
  folderName,
  directory,
  selection,
  onOpen,
  onClose,
  onSelect,
  notify,
  contentController,
}: FilePreviewPaneProps) {
  const entry = selection?.entry
  const previewable: FilesSelection | null =
    selection && entry && entry.kind === 'file' && canOpen(entry) ? selection : null
  const content = useFileContent(folderId, previewable)
  useAttachContent(contentController, 'preview', previewable ? content.impl : null)
  const { state } = content
  const updated = useRecentlyUpdated(state.updatedAt)
  const tree = selection?.tree ?? ''
  const batcher = useMemo(() => new GrantBatcher(folderId, tree), [folderId, tree])
  const noop = useCallback(() => {}, [])

  const copyPath = () => {
    if (!selection) return
    void copyText(selection.path).then((ok) =>
      notify(ok ? 'Path copied' : 'Could not copy the path'),
    )
  }
  const download = () => {
    if (!previewable) return
    downloadFile(batcher, previewable.path).catch(() => notify('Download failed'))
  }
  const blocked = entry ? blockedReason(entry) : null
  const shown = state.stat?.entry ?? entry
  const icon = entry ? (
    <div className="fb-pv fb-pv-icon">
      <EntryGlyph entry={entry} />
    </div>
  ) : null

  let preview: ReactNode = icon
  if (previewable && state.phase === 'deleted') {
    preview = (
      <div className="fbv-pane-deleted" role="status" data-testid="files-preview-deleted">
        <VIcon name="warn" />
        <span>
          <b>This file was deleted.</b>
        </span>
        <button type="button" className="fb-btn fb-btn-sm" onClick={() => onSelect(null)}>
          Close
        </button>
      </div>
    )
  } else if (previewable && state.phase === 'ready' && state.stat) {
    preview = (
      <PreviewBoundary key={`${previewable.tree}\0${previewable.path}`} fallback={icon}>
        <Suspense fallback={icon}>
          <ViewerBody
            folderId={folderId}
            file={previewable}
            stat={state.stat}
            mode="preview"
            batcher={batcher}
            notify={notify}
            toolsEl={null}
            onInfo={noop}
            onDownload={download}
            siblings={[]}
          />
        </Suspense>
      </PreviewBoundary>
    )
  }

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
        {entry && selection && shown ? (
          <>
            <div className="fbv-pane-preview" data-testid="files-preview-body">
              {preview}
            </div>
            <div className="fb-pv-name" data-testid="files-preview-name">
              {entry.name}
              {updated && (
                <span className="fbv-updated" role="status" data-testid="files-preview-updated">
                  Updated just now
                </span>
              )}
            </div>
            <p className="fb-pv-type">
              {typeLabel(entry)}
              {entry.kind === 'file' && ` · ${formatSize(shown.size)}`}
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
              {previewable && (
                <button
                  type="button"
                  className="fb-btn"
                  onClick={download}
                  aria-label="Download"
                  title="Download"
                  data-testid="files-preview-download"
                >
                  <VIcon name="download" />
                </button>
              )}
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
                <dd>
                  {typeLabel(entry)}
                  {state.stat?.mime && <small>{state.stat.mime}</small>}
                </dd>
                {entry.kind === 'file' && (
                  <>
                    <dt>Size</dt>
                    <dd>
                      {formatSize(shown.size)}
                      <small>{shown.size.toLocaleString('en-US')} bytes</small>
                    </dd>
                  </>
                )}
                <dt>Modified</dt>
                <dd>
                  {formatModified(shown.mtime_ms)}
                  <small>{formatStamp(shown.mtime_ms)}</small>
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

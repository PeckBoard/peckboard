import { Suspense, lazy, useCallback, useMemo, useRef, useState } from 'react'
import Modal from '../Modal'
import type { FileViewerProps, FilesSelection } from './types'
import { EntryGlyph, Icon } from './FilesIcons'
import {
  formatModified,
  formatSize,
  listingRowId,
  parentPath,
  searchRowId,
  typeLabel,
} from '../../lib/filesUtil'
import { copyText } from '../../lib/clipboard'
import { GrantBatcher, downloadFile } from './viewers/grants'
import { useAttachContent, useFileContent, useRecentlyUpdated } from './viewers/useFileContent'
import { VIcon } from './viewers/ViewerIcons'
import { Note, ViewerState } from './viewers/ViewerParts'
import '../../styles/file-browser-viewers.css'

const ViewerBody = lazy(() => import('./viewers/ViewerBody'))

/**
 * Full-window file viewer (card 5), opened by double click / Enter through
 * `Modal`: Escape closes and focus returns to the item. The viewer is picked
 * by `stat.class`; prev / next walks the folder's images. The open file is
 * revalidated through `contentController` (deleted notice, reload on a new
 * generation with "Updated just now").
 */
export default function FileViewer(props: FileViewerProps) {
  if (!props.file) return null
  return <OpenViewer {...props} file={props.file} />
}

function focusItem(file: FilesSelection) {
  const ids = [
    listingRowId(file.tree, parentPath(file.path), file.entry.key),
    searchRowId(file.tree, file.path),
  ]
  for (const id of ids) {
    const el = document.querySelector<HTMLElement>(`.fb-page [data-fb-id="${CSS.escape(id)}"]`)
    if (el) {
      el.focus()
      return
    }
  }
}

function OpenViewer({
  folderId,
  folderName,
  file,
  onClose,
  onOpenFile,
  onSelect,
  siblings,
  contentController,
  notify,
}: FileViewerProps & { file: FilesSelection }) {
  const content = useFileContent(folderId, file)
  useAttachContent(contentController, 'viewer', content.impl)
  const { state, retry } = content
  const batcher = useMemo(() => new GrantBatcher(folderId, file.tree), [folderId, file.tree])
  const [toolsEl, setToolsEl] = useState<HTMLDivElement | null>(null)
  const key = `${file.tree}\0${file.path}`
  const [info, setInfo] = useState<{ key: string; text: string | null }>({ key, text: null })
  const onInfo = useCallback((text: string | null) => setInfo({ key, text }), [key])
  const updated = useRecentlyUpdated(state.updatedAt)
  const moved = useRef(false)

  const download = useCallback(() => {
    downloadFile(batcher, file.path).catch((e: unknown) =>
      notify(e instanceof Error ? `Download failed: ${e.message}` : 'Download failed'),
    )
  }, [batcher, file.path, notify])

  const openOther = useCallback(
    (f: FilesSelection) => {
      moved.current = true
      onOpenFile(f)
      onSelect(f.path)
    },
    [onOpenFile, onSelect],
  )

  const close = useCallback(() => {
    onClose()
    if (moved.current) requestAnimationFrame(() => focusItem(file))
  }, [onClose, file])

  const entry = state.stat?.entry ?? file.entry
  const sub = [
    typeLabel(file.entry),
    formatSize(entry.size),
    info.key === key ? info.text : null,
    `Modified ${formatModified(entry.mtime_ms).toLowerCase()}`,
    parentPath(file.path) || folderName,
  ]
    .filter(Boolean)
    .join(' · ')

  const checkForChanges = () =>
    void contentController
      .revalidate()
      .then((ok) => !ok && notify('Could not check this file for changes. Try again.'))

  const copyPath = () =>
    void copyText(file.path).then((ok) => notify(ok ? 'Path copied' : 'Could not copy the path'))

  let body
  if (state.phase === 'deleted') {
    body = (
      <Note
        warn
        testId="files-viewer-deleted"
        actions={
          <button type="button" className="fb-btn fb-btn-sm" onClick={close}>
            Close
          </button>
        }
      >
        <b>This file was deleted.</b> It is no longer in the folder.
      </Note>
    )
  } else if (state.phase === 'error') {
    body = (
      <ViewerState
        kind="error"
        action={
          <button type="button" className="fb-btn fb-btn-sm" onClick={retry}>
            Retry
          </button>
        }
      >
        {state.error ?? 'Could not load this file'}
      </ViewerState>
    )
  } else if (state.phase === 'loading' || !state.stat) {
    body = <ViewerState kind="loading" />
  } else {
    body = (
      <Suspense fallback={<ViewerState kind="loading" />}>
        <ViewerBody
          key={key}
          folderId={folderId}
          file={file}
          stat={state.stat}
          mode="full"
          batcher={batcher}
          notify={notify}
          toolsEl={toolsEl}
          onInfo={onInfo}
          onDownload={download}
          siblings={siblings}
          onOpenFile={openOther}
        />
      </Suspense>
    )
  }

  return (
    <Modal
      onClose={close}
      className="fb-vw"
      backdropClassName="fb-vw-backdrop"
      ariaLabel={file.entry.name}
      data-testid="files-viewer"
    >
      <div className="fbv-head">
        <span className="fbv-ic">
          <EntryGlyph entry={file.entry} />
        </span>
        <div className="fbv-title">
          <h2 data-testid="files-viewer-name">{file.entry.name}</h2>
          <p>{sub}</p>
        </div>
        {updated && (
          <span className="fbv-updated" role="status" data-testid="files-viewer-updated">
            Updated just now
          </span>
        )}
        <div className="fbv-tools" ref={setToolsEl} />
        <div className="fbv-vsep" />
        <button
          type="button"
          className="fb-iconbtn"
          onClick={checkForChanges}
          aria-label="Check for changes"
          title="Check for changes"
          data-testid="files-viewer-refresh"
        >
          <Icon name="refresh" />
        </button>
        <button
          type="button"
          className="fb-iconbtn"
          onClick={download}
          aria-label="Download"
          title="Download"
          data-testid="files-viewer-download"
        >
          <VIcon name="download" />
        </button>
        <button
          type="button"
          className="fb-iconbtn"
          onClick={copyPath}
          aria-label="Copy path"
          title="Copy path"
        >
          <Icon name="copy" />
        </button>
        <button
          type="button"
          className="fb-iconbtn"
          onClick={close}
          aria-label="Close viewer"
          title="Close (Esc)"
          autoFocus
          data-testid="files-viewer-close"
        >
          <Icon name="x" />
        </button>
      </div>
      <div className="fbv-body" data-testid="files-viewer-body" data-phase={state.phase}>
        {body}
      </div>
    </Modal>
  )
}

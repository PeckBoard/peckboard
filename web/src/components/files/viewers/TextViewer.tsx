/**
 * Plain text and huge logs: windowed `/text` reads (1 MiB each, carrying
 * the first window's generation), windows joined before lines are split,
 * a virtualized line list, the size banner and Load More.
 */
import { useEffect, useMemo, useRef } from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import { formatSize } from '../../../lib/filesUtil'
import { PREVIEW_WINDOW, TEXT_WINDOW, splitLines } from './viewerUtil'
import { useTextWindows } from './useTextWindows'
import { Bar, CopyButton, DownloadButton, Note, ViewerState } from './ViewerParts'
import type { ViewerProps } from './viewerTypes'

/** Fixed line box of the code font (12.5px / 20px). */
const LINE_H = 20
const PREVIEW_LINES = 18

export default function TextViewer(props: ViewerProps & { label?: string }) {
  return props.mode === 'preview' ? <TextPreview {...props} /> : <TextFull {...props} />
}

function TextPreview({ folderId, file, stat }: ViewerProps) {
  const tw = useTextWindows(folderId, file.tree, file.path, stat.generation, {
    window: PREVIEW_WINDOW,
  })
  const lines = useMemo(
    () => splitLines(tw.text, tw.next === null).lines.slice(0, PREVIEW_LINES),
    [tw.text, tw.next],
  )
  if (!tw.ready) return <div className="fb-pv fbv-pv-box fbv-pv-loading" />
  return (
    <div className="fb-pv fbv-pv-box fbv-pv-fade" data-testid="files-preview-text">
      <div className="fbv-pv-code">
        {lines.map((l, i) => (
          <div className="fbv-ln" key={i}>
            <span className="fbv-no">{i + 1}</span>
            <span className="fbv-lc">{l || ' '}</span>
          </div>
        ))}
      </div>
    </div>
  )
}

function TextFull({
  folderId,
  file,
  stat,
  notify,
  onInfo,
  onDownload,
  label,
}: ViewerProps & {
  label?: string
}) {
  const tw = useTextWindows(folderId, file.tree, file.path, stat.generation, {
    window: TEXT_WINDOW,
    onRestart: () => notify('The file changed while reading. Showing it again from the start.'),
  })
  const complete = tw.next === null
  const lines = useMemo(() => splitLines(tw.text, complete).lines, [tw.text, complete])
  const scrollRef = useRef<HTMLDivElement | null>(null)
  // TanStack Virtual's API is not compatible with the React Compiler's memoization.
  // eslint-disable-next-line react-hooks/incompatible-library
  const v = useVirtualizer({
    count: lines.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => LINE_H,
    overscan: 40,
  })

  useEffect(() => {
    if (!tw.ready) return
    onInfo(
      complete
        ? `${lines.length.toLocaleString('en-US')} lines`
        : `first ${lines.length.toLocaleString('en-US')} lines`,
    )
  }, [tw.ready, complete, lines.length, onInfo])

  if (tw.error && !tw.ready) return <ViewerState kind="error">{tw.error}</ViewerState>
  if (!tw.ready) return <ViewerState kind="loading" />

  const items = v.getVirtualItems()
  const padTop = items[0]?.start ?? 0
  const padBottom = Math.max(0, v.getTotalSize() - (items[items.length - 1]?.end ?? 0))
  const digits = String(Math.max(lines.length, 1)).length
  const pill = label ?? (file.path.toLowerCase().endsWith('.log') ? 'Log' : 'Plain text')

  return (
    <>
      {!complete && (
        <Note
          warn
          testId="files-text-banner"
          actions={
            <>
              <button
                type="button"
                className="fb-btn fb-btn-sm"
                onClick={tw.loadMore}
                disabled={tw.loading}
                data-testid="files-text-more"
              >
                {tw.loading ? 'Loading…' : 'Load More'}
              </button>
              <DownloadButton onDownload={onDownload} label="Download Full File" />
            </>
          }
        >
          <b>File is {formatSize(tw.size)}.</b> Showing the first lines.
        </Note>
      )}
      {tw.error && <Note warn>{tw.error}</Note>}
      <Bar>
        <span className="fbv-pill">{pill}</span>
        <span data-testid="files-text-count">
          {complete
            ? `${lines.length.toLocaleString('en-US')} lines`
            : `Lines 1–${lines.length.toLocaleString('en-US')}`}
        </span>
        {tw.lossy && <span className="fbv-muted">Some bytes are not valid UTF-8 (shown as �)</span>}
        <span className="fbv-sp" />
        <CopyButton text={tw.text} label={complete ? 'Copy' : 'Copy Shown Lines'} />
      </Bar>
      <div
        className="fbv-code"
        ref={scrollRef}
        tabIndex={0}
        aria-label={complete ? 'File contents' : 'First lines of the file'}
        data-testid="files-text"
        style={{ ['--fbv-digits' as string]: `${digits + 1}ch` }}
      >
        <div className="fbv-lines" style={{ paddingTop: padTop, paddingBottom: padBottom }}>
          {items.map((it) => (
            <div className="fbv-ln" key={it.index} data-line={it.index + 1}>
              <span className="fbv-no">{it.index + 1}</span>
              <span className="fbv-lc">{lines[it.index] || ' '}</span>
            </div>
          ))}
        </div>
      </div>
    </>
  )
}

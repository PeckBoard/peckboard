/**
 * Picks the viewer by `stat.class` (the authoritative class). Loaded as its
 * own lazy chunk by `FileViewer` and `FilePreviewPane`; pdf.js is a further
 * lazy chunk below `PdfViewer`.
 */
import { blockedReason, canOpen, extOf } from '../../../lib/filesUtil'
import ArchiveViewer from './ArchiveViewer'
import CodeViewer from './CodeViewer'
import CsvViewer from './CsvViewer'
import HexViewer from './HexViewer'
import ImageViewer from './ImageViewer'
import MarkdownViewer from './MarkdownViewer'
import MediaViewer from './MediaViewer'
import PdfViewer from './PdfViewer'
import TextViewer from './TextViewer'
import { isSourceOnly } from './viewerUtil'
import { ViewerState } from './ViewerParts'
import type { ViewerProps } from './viewerTypes'

export default function ViewerBody(props: ViewerProps) {
  const { stat, file, mode } = props
  const entry = file.entry
  if (!canOpen(entry) || stat.entry.kind !== 'file') {
    return mode === 'preview' ? null : (
      <ViewerState kind="empty">
        <b>Cannot be opened.</b> {blockedReason(entry) ?? 'Only regular files can be shown.'}
      </ViewerState>
    )
  }
  // SVG and HTML are shown as source and never rendered.
  if (isSourceOnly(entry.name)) {
    if (!stat.text) return <HexViewer {...props} />
    const what = extOf(entry.name) === 'svg' ? 'SVG images' : 'HTML documents'
    return (
      <CodeViewer
        {...props}
        sourceNote={`${what} are shown as source and never rendered here. Download the file to open it elsewhere.`}
      />
    )
  }
  switch (stat.class) {
    case 'image':
      return <ImageViewer {...props} />
    case 'code':
      return stat.text ? <CodeViewer {...props} /> : <HexViewer {...props} />
    case 'markdown':
      return <MarkdownViewer {...props} />
    case 'csv':
      return <CsvViewer {...props} />
    case 'text':
      return <TextViewer {...props} />
    case 'pdf':
      return <PdfViewer {...props} />
    case 'video':
    case 'audio':
      return <MediaViewer {...props} />
    case 'archive':
      return <ArchiveViewer {...props} />
    case 'binary':
      return <HexViewer {...props} />
    default:
      return mode === 'preview' ? null : (
        <ViewerState kind="empty">
          <b>Cannot be opened.</b> This kind of file has no viewer.
        </ViewerState>
      )
  }
}

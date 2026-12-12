/**
 * Source code (and SVG / HTML shown as source): the app's existing
 * highlighter (`SafeMarkdown` + rehype-highlight) up to 1 MiB, with line
 * numbers and Copy. Larger files open in the plain text viewer.
 */
import { useEffect, useMemo } from 'react'
import SafeMarkdown from '../../SafeMarkdown'
import { highlightPlugins } from '../../markdownHighlight'
import { CODE_MAX, PREVIEW_WINDOW, TEXT_WINDOW, languageOf, splitLines } from './viewerUtil'
import { useTextWindows } from './useTextWindows'
import TextViewer from './TextViewer'
import { Bar, CopyButton, DownloadButton, Note, ViewerState } from './ViewerParts'
import type { ViewerProps } from './viewerTypes'

const PREVIEW_LINES = 18

/** Fence `text` as Markdown so rehype-highlight colours it; the fence is
 *  longer than any backtick run inside. */
function fenced(text: string, lang: string): string {
  const fence = '`'.repeat(Math.max(3, ...(text.match(/`+/g) ?? []).map((r) => r.length + 1)))
  return `${fence}${lang}\n${text.replace(/\n$/, '')}\n${fence}`
}

/** Highlighted code with a line-number gutter. */
export function HighlightedCode({
  text,
  lang,
  label = 'File contents',
  testId,
}: {
  text: string
  lang: string
  label?: string
  testId?: string
}) {
  const count = useMemo(() => splitLines(text, true).lines.length, [text])
  const numbers = useMemo(
    () => Array.from({ length: count }, (_, i) => String(i + 1)).join('\n'),
    [count],
  )
  const body = useMemo(
    () => (
      <SafeMarkdown className="fbv-hl fbv-tok" rehypePlugins={highlightPlugins}>
        {fenced(text, lang)}
      </SafeMarkdown>
    ),
    [text, lang],
  )
  return (
    <div
      className="fbv-code fbv-code-hl"
      tabIndex={0}
      aria-label={label}
      data-testid={testId}
      style={{ ['--fbv-digits' as string]: `${String(count).length + 1}ch` }}
    >
      <div className="fbv-hl-inner">
        <pre className="fbv-gutter" aria-hidden="true" data-testid="files-code-gutter">
          {numbers}
        </pre>
        {body}
      </div>
    </div>
  )
}

export default function CodeViewer(props: ViewerProps & { sourceNote?: string }) {
  const lang = languageOf(props.file.entry.name)
  if (props.mode === 'preview') return <CodePreview {...props} />
  if (props.stat.entry.size > CODE_MAX) return <TextViewer {...props} label={lang.label} />
  return <CodeFull {...props} />
}

function CodePreview({ folderId, file, stat }: ViewerProps) {
  const lang = languageOf(file.entry.name)
  const tw = useTextWindows(folderId, file.tree, file.path, stat.generation, {
    window: PREVIEW_WINDOW,
  })
  const head = useMemo(
    () =>
      splitLines(tw.text, tw.next === null)
        .lines.slice(0, PREVIEW_LINES)
        .join('\n'),
    [tw.text, tw.next],
  )
  if (!tw.ready) return <div className="fb-pv fbv-pv-box fbv-pv-loading" />
  return (
    <div className="fb-pv fbv-pv-box fbv-pv-fade" data-testid="files-preview-code">
      <HighlightedCode text={head} lang={lang.id} label="First lines" />
    </div>
  )
}

function CodeFull({
  folderId,
  file,
  stat,
  onInfo,
  onDownload,
  sourceNote,
}: ViewerProps & { sourceNote?: string }) {
  const lang = languageOf(file.entry.name)
  const tw = useTextWindows(folderId, file.tree, file.path, stat.generation, {
    window: TEXT_WINDOW,
  })
  const lines = useMemo(() => splitLines(tw.text, true).lines.length, [tw.text])
  useEffect(() => {
    if (tw.ready) onInfo(`${lines.toLocaleString('en-US')} lines`)
  }, [tw.ready, lines, onInfo])

  if (tw.error && !tw.ready) return <ViewerState kind="error">{tw.error}</ViewerState>
  if (!tw.ready) return <ViewerState kind="loading" />
  return (
    <>
      {sourceNote && (
        <Note
          icon="code"
          testId="files-source-note"
          actions={<DownloadButton onDownload={onDownload} />}
        >
          {sourceNote}
        </Note>
      )}
      <Bar>
        <span className="fbv-pill">{lang.label}</span>
        <span>{lines.toLocaleString('en-US')} lines</span>
        {tw.lossy && <span className="fbv-muted">Some bytes are not valid UTF-8 (shown as �)</span>}
        <span className="fbv-sp" />
        <span className="fbv-muted">UTF-8</span>
        <CopyButton text={tw.text} />
      </Bar>
      <HighlightedCode text={tw.text} lang={lang.id} testId="files-code" />
    </>
  )
}

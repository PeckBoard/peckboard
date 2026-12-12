/**
 * Markdown: Rendered / Source. Rendering goes through `SafeMarkdown` (raw
 * HTML is never rendered). Relative images that resolve inside the same
 * tree load through media grants; remote images are never loaded and show
 * as links instead.
 */
import { useEffect, useMemo, useState, type ReactNode } from 'react'
import type { Components } from 'react-markdown'
import SafeMarkdown from '../../SafeMarkdown'
import { highlightPlugins } from '../../markdownHighlight'
import { Icon } from '../FilesIcons'
import { HighlightedCode } from './CodeViewer'
import {
  PREVIEW_WINDOW,
  TEXT_WINDOW,
  isAbsoluteUrl,
  resolveRelative,
  splitLines,
} from './viewerUtil'
import { useTextWindows } from './useTextWindows'
import { useGrantUrl } from './useGrant'
import type { GrantBatcher } from './grants'
import { Bar, CopyButton, Note, ViewerState } from './ViewerParts'
import type { ViewerProps } from './viewerTypes'

const PREVIEW_LINES = 24

function GrantImage({
  batcher,
  path,
  alt,
  title,
}: {
  batcher: GrantBatcher
  path: string
  alt: string
  title?: string
}) {
  const g = useGrantUrl(batcher, path, null)
  if (g.error) {
    return (
      <span className="fbv-md-missing" title={path}>
        <Icon name="image" />
        {alt || path}
      </span>
    )
  }
  if (!g.url) return <span className="fbv-md-imgwait" aria-label={alt || 'Image'} />
  return (
    <img
      src={g.url}
      alt={alt}
      title={title}
      loading="lazy"
      onError={g.onMediaError}
      data-md-path={path}
    />
  )
}

function useMarkdownComponents(batcher: GrantBatcher, filePath: string): Components {
  return useMemo<Components>(
    () => ({
      img: ({ src, alt, title }) => {
        const s = typeof src === 'string' ? src : ''
        const text = alt ?? ''
        if (isAbsoluteUrl(s)) {
          // Remote images are never fetched: show a link the user may follow.
          return (
            <a
              className="fbv-md-remote"
              href={/^https?:/i.test(s) ? s : undefined}
              target="_blank"
              rel="noreferrer noopener"
              title={s}
              data-remote-image={s}
            >
              <Icon name="image" />
              {text || s}
            </a>
          )
        }
        const path = resolveRelative(filePath, s)
        if (!path) {
          return (
            <span className="fbv-md-missing" title={s}>
              <Icon name="image" />
              {text || s}
            </span>
          )
        }
        return <GrantImage batcher={batcher} path={path} alt={text} title={title ?? undefined} />
      },
      a: ({ href, children }: { href?: string; children?: ReactNode }) => {
        const h = href ?? ''
        if (isAbsoluteUrl(h) || h.startsWith('#')) {
          return (
            <a href={h} target={h.startsWith('#') ? undefined : '_blank'} rel="noreferrer noopener">
              {children}
            </a>
          )
        }
        // Relative links name files of the folder; they are not navigable here.
        return (
          <span className="fbv-md-rel" title={resolveRelative(filePath, h) ?? h}>
            {children}
          </span>
        )
      },
    }),
    [batcher, filePath],
  )
}

export default function MarkdownViewer(props: ViewerProps) {
  return props.mode === 'preview' ? <MarkdownPreview {...props} /> : <MarkdownFull {...props} />
}

function MarkdownPreview({ folderId, file, stat, batcher }: ViewerProps) {
  const tw = useTextWindows(folderId, file.tree, file.path, stat.generation, {
    window: PREVIEW_WINDOW,
  })
  const components = useMarkdownComponents(batcher, file.path)
  const head = useMemo(
    () =>
      splitLines(tw.text, tw.next === null)
        .lines.slice(0, PREVIEW_LINES)
        .join('\n'),
    [tw.text, tw.next],
  )
  if (!tw.ready) return <div className="fb-pv fbv-pv-box fbv-pv-loading" />
  return (
    <div className="fb-pv fbv-pv-box fbv-pv-fade" data-testid="files-preview-markdown">
      <SafeMarkdown className="fbv-pv-md" components={components}>
        {head}
      </SafeMarkdown>
    </div>
  )
}

function MarkdownFull({ folderId, file, stat, batcher, onInfo }: ViewerProps) {
  const [mode, setMode] = useState<'rendered' | 'source'>('rendered')
  const tw = useTextWindows(folderId, file.tree, file.path, stat.generation, {
    window: TEXT_WINDOW,
  })
  const components = useMarkdownComponents(batcher, file.path)
  const lines = useMemo(() => splitLines(tw.text, true).lines.length, [tw.text])
  useEffect(() => {
    if (tw.ready) onInfo(`${lines.toLocaleString('en-US')} lines`)
  }, [tw.ready, lines, onInfo])
  const rendered = useMemo(
    () => (
      <SafeMarkdown
        className="fbv-md fbv-tok"
        components={components}
        rehypePlugins={highlightPlugins}
      >
        {tw.text}
      </SafeMarkdown>
    ),
    [tw.text, components],
  )

  if (tw.error && !tw.ready) return <ViewerState kind="error">{tw.error}</ViewerState>
  if (!tw.ready) return <ViewerState kind="loading" />
  return (
    <>
      {tw.next !== null && (
        <Note warn>
          <b>This document is longer than 1 MB.</b> Showing the first 1 MB.
        </Note>
      )}
      <Bar>
        <div className="fbv-seg" role="group" aria-label="Markdown view">
          <button
            type="button"
            aria-pressed={mode === 'rendered'}
            onClick={() => setMode('rendered')}
          >
            <Icon name="eye" />
            Rendered
          </button>
          <button type="button" aria-pressed={mode === 'source'} onClick={() => setMode('source')}>
            <Icon name="file" />
            Source
          </button>
        </div>
        <span className="fbv-pill">Markdown</span>
        <span>{lines.toLocaleString('en-US')} lines</span>
        <span className="fbv-sp" />
        <CopyButton text={tw.text} />
      </Bar>
      {mode === 'rendered' ? (
        <div
          className="fbv-fill"
          tabIndex={0}
          aria-label="Rendered document"
          data-testid="files-markdown"
        >
          {rendered}
        </div>
      ) : (
        <HighlightedCode
          text={tw.text}
          lang="markdown"
          label="Markdown source"
          testId="files-code"
        />
      )}
    </>
  )
}

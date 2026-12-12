/**
 * PDF with pdf.js on a canvas, no frame: bytes fetched through a media grant
 * (files up to 64 MiB; larger shows details and Download only), one page at
 * a time with "Page x of y", previous / next and fit width.
 */
import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { formatSize } from '../../../lib/filesUtil'
import { Icon } from '../FilesIcons'
import { PDF_MAX } from './viewerUtil'
import { openPdf, type OpenedPdf, type PdfDocument } from './pdfjs'
import { useGrantUrl } from './useGrant'
import { DownloadButton, ViewerState } from './ViewerParts'
import { usePanelKeys } from './usePanelKeys'
import type { ViewerProps } from './viewerTypes'

interface DocState {
  ident: string
  doc: PdfDocument | null
  error: string | null
}

function usePdfDocument(props: ViewerProps, enabled: boolean) {
  const { file, stat, batcher } = props
  const g = useGrantUrl(batcher, enabled ? file.path : null, stat.generation)
  const ident = g.url ?? ''
  const [res, setRes] = useState<DocState>({ ident: '', doc: null, error: null })
  const onMediaError = g.onMediaError

  useEffect(() => {
    if (!g.url) return
    const url = g.url
    let alive = true
    let opened: OpenedPdf | null = null
    const ctl = new AbortController()
    fetch(url, { signal: ctl.signal, credentials: 'same-origin' })
      .then(async (r) => {
        if (r.status === 403 || r.status === 409) {
          onMediaError()
          return
        }
        if (!r.ok) throw new Error(`Could not load this PDF (${r.status})`)
        const pdf = await openPdf(await r.arrayBuffer())
        opened = pdf
        if (!alive) {
          pdf.destroy()
          return
        }
        setRes({ ident: url, doc: pdf.doc, error: null })
      })
      .catch((e: unknown) => {
        if (!alive) return
        setRes({
          ident: url,
          doc: null,
          error: e instanceof Error && e.message ? e.message : 'This PDF could not be shown',
        })
      })
    return () => {
      alive = false
      ctl.abort()
      opened?.destroy()
    }
  }, [g.url, onMediaError])

  const current = res.ident === ident
  return {
    doc: current ? res.doc : null,
    error: g.error ?? (current ? res.error : null),
  }
}

function PdfPage({
  doc,
  page,
  maxWidth,
  onRendered,
  testId,
}: {
  doc: PdfDocument
  page: number
  maxWidth: number
  onRendered?: () => void
  testId?: string
}) {
  const wrapRef = useRef<HTMLDivElement | null>(null)
  const canvasRef = useRef<HTMLCanvasElement | null>(null)
  const [width, setWidth] = useState(0)
  const [error, setError] = useState<string | null>(null)
  const rendered = useRef(onRendered)
  useEffect(() => {
    rendered.current = onRendered
  })

  useLayoutEffect(() => {
    const el = wrapRef.current
    if (!el) return
    const ro = new ResizeObserver(() => setWidth(Math.floor(el.clientWidth)))
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas || width <= 0) return
    let cancelled = false
    let task: { cancel: () => void; promise: Promise<void> } | null = null
    doc
      .getPage(page)
      .then((pg) => {
        if (cancelled) return
        const base = pg.getViewport({ scale: 1 })
        const cssW = Math.max(120, Math.min(width, maxWidth))
        const vp = pg.getViewport({ scale: cssW / base.width })
        const dpr = Math.min(window.devicePixelRatio || 1, 3)
        canvas.width = Math.floor(vp.width * dpr)
        canvas.height = Math.floor(vp.height * dpr)
        canvas.style.width = `${Math.floor(vp.width)}px`
        canvas.style.height = `${Math.floor(vp.height)}px`
        task = pg.render({
          canvas,
          viewport: vp,
          transform: dpr !== 1 ? [dpr, 0, 0, dpr, 0, 0] : undefined,
        })
        return task.promise.then(() => {
          if (!cancelled) {
            setError(null)
            rendered.current?.()
          }
        })
      })
      .catch((e: unknown) => {
        if (cancelled || (e instanceof Error && e.name === 'RenderingCancelledException')) return
        setError('This page could not be drawn')
      })
    return () => {
      cancelled = true
      task?.cancel()
    }
  }, [doc, page, width, maxWidth])

  return (
    <div className="fbv-pdf-pagewrap" ref={wrapRef}>
      {error ? (
        <ViewerState kind="error">{error}</ViewerState>
      ) : (
        <canvas ref={canvasRef} className="fbv-pdf-canvas" data-testid={testId} />
      )}
    </div>
  )
}

export default function PdfViewer(props: ViewerProps) {
  const { stat, mode, toolsEl, onInfo, onDownload } = props
  const tooBig = stat.entry.size > PDF_MAX
  const { doc, error } = usePdfDocument(props, !tooBig)
  const pages = doc?.numPages ?? 0

  useEffect(() => {
    if (pages && mode === 'full') onInfo(pages === 1 ? '1 page' : `${pages} pages`)
  }, [pages, mode, onInfo])

  if (mode === 'preview') {
    if (tooBig) return null
    return (
      <div className="fb-pv fbv-pv-pdf" data-testid="files-preview-pdf">
        {doc ? (
          <PdfPage doc={doc} page={1} maxWidth={400} />
        ) : error ? (
          <span className="fbv-muted">{error}</span>
        ) : (
          <div className="fbv-pv-loading" />
        )}
      </div>
    )
  }

  if (tooBig) {
    return (
      <ViewerState kind="empty" action={<DownloadButton onDownload={onDownload} primary />}>
        This PDF is {formatSize(stat.entry.size)}, too large to show here (the limit is 64 MB).
      </ViewerState>
    )
  }
  if (error) {
    return (
      <ViewerState kind="error" action={<DownloadButton onDownload={onDownload} />}>
        {error}
      </ViewerState>
    )
  }
  if (!doc) return <ViewerState kind="loading" />
  return <PdfPager doc={doc} toolsEl={toolsEl} />
}

/** One page at a time with "Page x of y" and previous / next (buttons,
 *  arrow keys and Page Up / Down anywhere in the viewer). */
function PdfPager({ doc, toolsEl }: { doc: PdfDocument; toolsEl: HTMLElement | null }) {
  const [page, setPage] = useState(1)
  const pages = doc.numPages
  const at = Math.min(Math.max(1, page), Math.max(1, pages))
  const mainRef = useRef<HTMLDivElement | null>(null)
  const go = (p: number) => setPage(Math.max(1, Math.min(pages, p)))
  usePanelKeys(mainRef, (key) => {
    if (key === 'ArrowRight' || key === 'PageDown') go(at + 1)
    else if (key === 'ArrowLeft' || key === 'PageUp') go(at - 1)
    else return false
    return true
  })

  const tools = (
    <>
      <button
        type="button"
        className="fb-iconbtn"
        aria-label="Previous page"
        title="Previous page"
        disabled={at <= 1}
        onClick={() => go(at - 1)}
      >
        <Icon name="left" />
      </button>
      <span className="fbv-counter" data-testid="files-pdf-counter" aria-live="polite">
        Page {at} of {pages}
      </span>
      <button
        type="button"
        className="fb-iconbtn"
        aria-label="Next page"
        title="Next page"
        disabled={at >= pages}
        onClick={() => go(at + 1)}
      >
        <Icon name="right" />
      </button>
    </>
  )

  return (
    <>
      {toolsEl && createPortal(tools, toolsEl)}
      <div
        className="fbv-pdf-main"
        ref={mainRef}
        tabIndex={0}
        aria-label="Page view"
        data-testid="files-pdf"
      >
        <PdfPage doc={doc} page={at} maxWidth={1100} testId="files-pdf-canvas" />
      </div>
    </>
  )
}

/**
 * Binary files as hex: 4 KiB pages carrying the first page's generation
 * (a 409 restarts from the start), offset / hex / ASCII columns, the
 * file's type and size, and Download.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { isFilesError, readHex } from '../../../lib/folderFiles'
import { formatSize } from '../../../lib/filesUtil'
import { HEX_MAX, HEX_PAGE, hexOffset, hexRows, type HexRow } from './viewerUtil'
import { DownloadButton, Note, ViewerState } from './ViewerParts'
import type { ViewerProps } from './viewerTypes'

const PREVIEW_BYTES = 144

interface State {
  ident: string
  bytes: Uint8Array
  gen: string
  size: number
  ready: boolean
  loading: boolean
  error: string | null
}

const empty = (ident: string): State => ({
  ident,
  bytes: new Uint8Array(0),
  gen: '',
  size: 0,
  ready: false,
  loading: true,
  error: null,
})

function concat(a: Uint8Array, b: Uint8Array): Uint8Array {
  const out = new Uint8Array(a.length + b.length)
  out.set(a, 0)
  out.set(b, a.length)
  return out
}

function useHexPages(
  folderId: string,
  tree: string,
  path: string,
  generation: string,
  page: number,
  onRestart?: () => void,
) {
  const ident = `${tree}\0${path}`
  const [stored, setStored] = useState<State>(() => empty(ident))
  const state = stored.ident === ident ? stored : empty(ident)
  const live = useRef(state)
  useEffect(() => {
    live.current = state
  })
  const run = useRef(0)
  const restart = useRef(onRestart)
  useEffect(() => {
    restart.current = onRestart
  })

  const readFrom0 = useCallback(
    async (id: number, upTo: number) => {
      let bytes: Uint8Array = new Uint8Array(0)
      let gen: string | undefined
      let size = Infinity
      let restarts = 0
      while (bytes.length < Math.max(upTo, 1) && bytes.length < size) {
        try {
          const p = await readHex(folderId, tree, path, {
            offset: bytes.length,
            limit: page,
            generation: gen,
          })
          if (id !== run.current) return
          bytes = concat(bytes, p.bytes)
          gen = p.generation
          size = p.size
          if (p.bytes.length === 0) break
        } catch (e) {
          if (id !== run.current) return
          if (isFilesError(e, 'changed') && restarts < 3) {
            restarts += 1
            bytes = new Uint8Array(0)
            gen = undefined
            size = Infinity
            continue
          }
          setStored((p) => ({
            ...(p.ident === ident ? p : empty(ident)),
            loading: false,
            error: e instanceof Error ? e.message : 'Could not read this file',
          }))
          return
        }
      }
      setStored({
        ident,
        bytes,
        gen: gen ?? '',
        size: Number.isFinite(size) ? size : bytes.length,
        ready: true,
        loading: false,
        error: null,
      })
    },
    [folderId, tree, path, page, ident],
  )

  useEffect(() => {
    const id = ++run.current
    const prev = live.current
    void readFrom0(id, prev.ident === ident && prev.ready ? prev.bytes.length : 0)
  }, [readFrom0, generation, ident])

  const loadMore = useCallback(() => {
    const s = live.current
    if (!s.ready || s.loading || s.bytes.length >= s.size) return
    const id = ++run.current
    setStored((p) => ({ ...p, loading: true }))
    readHex(folderId, tree, path, { offset: s.bytes.length, limit: page, generation: s.gen }).then(
      (p) => {
        if (id !== run.current) return
        setStored((q) => ({ ...q, bytes: concat(q.bytes, p.bytes), size: p.size, loading: false }))
      },
      (e: unknown) => {
        if (id !== run.current) return
        if (isFilesError(e, 'changed')) {
          restart.current?.()
          void readFrom0(++run.current, 0)
          return
        }
        setStored((q) => ({
          ...q,
          loading: false,
          error: e instanceof Error ? e.message : 'Could not read this file',
        }))
      },
    )
  }, [folderId, tree, path, page, readFrom0])

  return { ...state, loadMore }
}

function Row({ r }: { r: HexRow }) {
  return (
    <div className="fbv-hex-row">
      <span className="fbv-off">{hexOffset(r.offset)}</span>
      {'  '}
      {r.cells.map((c, k) => (
        <span key={k} className={c === '00' ? 'fbv-z' : undefined}>
          {k === 8 ? ' ' : ''}
          {c ?? '  '}
          {k < 15 ? ' ' : ''}
        </span>
      ))}
      {'  '}
      <span className="fbv-asc">{r.ascii}</span>
    </div>
  )
}

export default function HexViewer({
  folderId,
  file,
  stat,
  mode,
  notify,
  onInfo,
  onDownload,
}: ViewerProps) {
  const preview = mode === 'preview'
  const hx = useHexPages(
    folderId,
    file.tree,
    file.path,
    stat.generation,
    preview ? PREVIEW_BYTES : HEX_PAGE,
    () => notify('The file changed while reading. Showing it again from the start.'),
  )
  const rows = useMemo(() => hexRows(hx.bytes), [hx.bytes])
  useEffect(() => {
    if (!preview) onInfo(stat.mime || null)
  }, [preview, stat.mime, onInfo])

  if (preview) {
    if (!hx.ready) return <div className="fb-pv fbv-pv-box fbv-pv-loading" />
    return (
      <div className="fb-pv fbv-pv-box" data-testid="files-preview-hex">
        <div className="fbv-pv-hex">
          {rows.slice(0, 9).map((r) => (
            <div key={r.offset}>
              <span className="fbv-off">{hexOffset(r.offset).slice(4)}</span>{' '}
              {r.cells.filter((c) => c !== null).join(' ')}
            </div>
          ))}
        </div>
      </div>
    )
  }

  if (hx.error && !hx.ready) return <ViewerState kind="error">{hx.error}</ViewerState>
  if (!hx.ready) return <ViewerState kind="loading" />
  const more = hx.bytes.length < hx.size
  const capped = hx.bytes.length >= HEX_MAX
  return (
    <>
      <Note testId="files-hex-note">
        This is a binary file, so it is shown as hex instead of text.
      </Note>
      <div className="fbv-bin">
        <div className="fbv-bin-hex" tabIndex={0} aria-label="Hex view" data-testid="files-hex">
          <div className="fbv-hex">
            <div className="fbv-hh">
              Offset{'    '}00 01 02 03 04 05 06 07{'  '}08 09 0a 0b 0c 0d 0e 0f{'  '}ASCII
            </div>
            {rows.map((r) => (
              <Row key={r.offset} r={r} />
            ))}
            <div className="fbv-hex-foot">
              {more ? (
                <>
                  Showing the first {formatSize(hx.bytes.length)} of {formatSize(hx.size)}.{' '}
                  {capped ? (
                    'Download the file to see the rest.'
                  ) : (
                    <button
                      type="button"
                      className="fb-btn fb-btn-sm"
                      onClick={hx.loadMore}
                      disabled={hx.loading}
                      data-testid="files-hex-more"
                    >
                      {hx.loading ? 'Loading…' : 'Load More'}
                    </button>
                  )}
                </>
              ) : (
                `End of file · ${hx.size.toLocaleString('en-US')} bytes`
              )}
            </div>
          </div>
        </div>
        <div className="fbv-bin-side">
          <div className="fbv-card">
            <h3>File</h3>
            <dl>
              <dt>Type</dt>
              <dd>{stat.mime || 'Unknown'}</dd>
              <dt>Size</dt>
              <dd>
                {formatSize(stat.entry.size)} ({stat.entry.size.toLocaleString('en-US')} bytes)
              </dd>
            </dl>
          </div>
          <DownloadButton onDownload={onDownload} label={`Download ${file.entry.name}`} primary />
          {hx.error && <Note warn>{hx.error}</Note>}
        </div>
      </div>
    </>
  )
}

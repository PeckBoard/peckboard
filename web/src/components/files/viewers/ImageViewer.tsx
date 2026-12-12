/**
 * Images: fit, zoom, 100 %, pan by dragging, prev / next among the
 * folder's images (buttons, arrow keys and a film strip). Pixels load
 * through an inline media grant; a failing link is re-granted once.
 */
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { Icon } from '../FilesIcons'
import type { FilesSelection } from '../types'
import { VIcon } from './ViewerIcons'
import { useGrantUrl } from './useGrant'
import type { GrantBatcher } from './grants'
import { ViewerState } from './ViewerParts'
import { usePanelKeys } from './usePanelKeys'
import type { ViewerProps } from './viewerTypes'

const isImage = (s: FilesSelection) => s.entry.class_hint === 'image'

export default function ImageViewer(props: ViewerProps) {
  return props.mode === 'preview' ? <ImagePreview {...props} /> : <ImageFull {...props} />
}

function ImagePreview({ file, stat, batcher }: ViewerProps) {
  const g = useGrantUrl(batcher, file.path, stat.generation)
  return (
    <div className="fb-pv fbv-pv-ratio fbv-checker" data-testid="files-preview-image">
      {g.url ? (
        <img src={g.url} alt={file.entry.name} onError={g.onMediaError} draggable={false} />
      ) : g.error ? (
        <span className="fbv-muted">{g.error}</span>
      ) : null}
    </div>
  )
}

function FilmThumb({
  batcher,
  sib,
  on,
  onPick,
}: {
  batcher: GrantBatcher
  sib: FilesSelection
  on: boolean
  onPick: () => void
}) {
  const g = useGrantUrl(batcher, sib.entry.size <= 5 * 1024 * 1024 ? sib.path : null, null)
  const ref = useRef<HTMLButtonElement | null>(null)
  useEffect(() => {
    if (on) ref.current?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
  }, [on])
  return (
    <button
      ref={ref}
      type="button"
      className={on ? 'fbv-on' : undefined}
      aria-label={sib.entry.name}
      aria-current={on}
      title={sib.entry.name}
      onClick={onPick}
    >
      {g.url ? (
        <img src={g.url} alt="" loading="lazy" onError={g.onMediaError} draggable={false} />
      ) : (
        <Icon name="image" />
      )}
    </button>
  )
}

function ImageFull({ file, stat, batcher, toolsEl, onInfo, siblings, onOpenFile }: ViewerProps) {
  const g = useGrantUrl(batcher, file.path, stat.generation)
  const stageRef = useRef<HTMLDivElement | null>(null)
  const [dims, setDims] = useState<{ w: number; h: number } | null>(null)
  const [zoom, setZoom] = useState<{ mode: 'fit' | 'manual'; scale: number }>({
    mode: 'fit',
    scale: 1,
  })
  const [stage, setStage] = useState({ w: 0, h: 0 })
  const drag = useRef<{ x: number; y: number; l: number; t: number } | null>(null)
  const [dragging, setDragging] = useState(false)

  const images = siblings.filter(isImage)
  const idx = images.findIndex((s) => s.path === file.path)
  const canNav = images.length > 1 && idx >= 0 && !!onOpenFile
  const go = useCallback(
    (d: number) => {
      if (!canNav || !onOpenFile) return
      onOpenFile(images[(idx + d + images.length) % images.length])
    },
    [canNav, onOpenFile, images, idx],
  )

  useLayoutEffect(() => {
    const el = stageRef.current
    if (!el) return
    const ro = new ResizeObserver(() => setStage({ w: el.clientWidth, h: el.clientHeight }))
    ro.observe(el)
    return () => ro.disconnect()
  }, [])

  const fit =
    dims && stage.w > 0 ? Math.min((stage.w - 64) / dims.w, (stage.h - 64) / dims.h, 1) : 1
  const scale = zoom.mode === 'fit' ? Math.max(fit, 0.01) : zoom.scale
  const setManual = (s: number) =>
    setZoom({ mode: 'manual', scale: Math.max(0.05, Math.min(8, s)) })

  useEffect(() => {
    if (dims) onInfo(`${dims.w} × ${dims.h}`)
  }, [dims, onInfo])

  usePanelKeys(stageRef, (key) => {
    if (key === 'ArrowRight' && canNav) go(1)
    else if (key === 'ArrowLeft' && canNav) go(-1)
    else if (key === '+' || key === '=') setManual(scale * 1.25)
    else if (key === '-') setManual(scale * 0.8)
    else if (key === '0') setZoom({ mode: 'fit', scale: 1 })
    else return false
    return true
  })

  const tools = (
    <>
      <button
        type="button"
        className="fb-iconbtn"
        aria-label="Zoom out"
        title="Zoom out (−)"
        onClick={() => setManual(scale * 0.8)}
      >
        <VIcon name="zout" />
      </button>
      <span className="fbv-zl" data-testid="files-image-zoom">
        {Math.round(scale * 100)}%
      </span>
      <button
        type="button"
        className="fb-iconbtn"
        aria-label="Zoom in"
        title="Zoom in (+)"
        onClick={() => setManual(scale * 1.25)}
      >
        <VIcon name="zin" />
      </button>
      <button
        type="button"
        className="fb-btn fb-btn-sm fbv-ghost"
        aria-pressed={zoom.mode === 'fit'}
        title="Fit to window (0)"
        onClick={() => setZoom({ mode: 'fit', scale: 1 })}
      >
        <VIcon name="fit" />
        <span className="fbv-hide-sm">Fit</span>
      </button>
      <button
        type="button"
        className="fb-btn fb-btn-sm fbv-ghost"
        aria-pressed={zoom.mode === 'manual' && zoom.scale === 1}
        title="Actual size"
        onClick={() => setZoom({ mode: 'manual', scale: 1 })}
      >
        100%
      </button>
      {canNav && (
        <>
          <div className="fbv-vsep" />
          <button
            type="button"
            className="fb-iconbtn"
            aria-label="Previous image"
            title="Previous (←)"
            onClick={() => go(-1)}
          >
            <Icon name="left" />
          </button>
          <span className="fbv-counter" data-testid="files-image-counter">
            {idx + 1} of {images.length}
          </span>
          <button
            type="button"
            className="fb-iconbtn"
            aria-label="Next image"
            title="Next (→)"
            onClick={() => go(1)}
          >
            <Icon name="right" />
          </button>
        </>
      )}
    </>
  )

  return (
    <>
      {toolsEl && createPortal(tools, toolsEl)}
      <div className="fbv-stage-wrap">
        <div
          className={`fbv-stage${dragging ? ' fbv-dragging' : ''}`}
          ref={stageRef}
          tabIndex={0}
          aria-label="Image"
          data-testid="files-image-stage"
          onPointerDown={(e) => {
            const el = stageRef.current
            if (!el || e.button !== 0) return
            drag.current = { x: e.clientX, y: e.clientY, l: el.scrollLeft, t: el.scrollTop }
            setDragging(true)
            el.setPointerCapture?.(e.pointerId)
          }}
          onPointerMove={(e) => {
            const el = stageRef.current
            const d = drag.current
            if (!el || !d) return
            el.scrollLeft = d.l - (e.clientX - d.x)
            el.scrollTop = d.t - (e.clientY - d.y)
          }}
          onPointerUp={() => {
            drag.current = null
            setDragging(false)
          }}
          onPointerCancel={() => {
            drag.current = null
            setDragging(false)
          }}
          onWheel={(e) => {
            if (!e.ctrlKey) return
            e.preventDefault()
            setManual(scale * (e.deltaY < 0 ? 1.1 : 0.9))
          }}
        >
          {g.error ? (
            <ViewerState kind="error">{g.error}</ViewerState>
          ) : g.url ? (
            <img
              className="fbv-stage-img fbv-checker"
              src={g.url}
              alt={file.entry.name}
              draggable={false}
              data-testid="files-image"
              onLoad={(e) =>
                setDims({ w: e.currentTarget.naturalWidth, h: e.currentTarget.naturalHeight })
              }
              onError={g.onMediaError}
              style={
                dims
                  ? { width: Math.round(dims.w * scale), height: Math.round(dims.h * scale) }
                  : { maxWidth: '100%', maxHeight: '100%' }
              }
            />
          ) : (
            <ViewerState kind="loading" />
          )}
        </div>
        {canNav && (
          <>
            <button
              type="button"
              className="fbv-stage-nav fbv-prev"
              aria-label="Previous image"
              onClick={() => go(-1)}
            >
              <Icon name="left" />
            </button>
            <button
              type="button"
              className="fbv-stage-nav fbv-next"
              aria-label="Next image"
              onClick={() => go(1)}
            >
              <Icon name="right" />
            </button>
          </>
        )}
      </div>
      {canNav && (
        <div className="fbv-film" aria-label="Images in this folder">
          {images.map((s, i) => (
            <FilmThumb
              key={s.path}
              batcher={batcher}
              sib={s}
              on={i === idx}
              onPick={() => onOpenFile?.(s)}
            />
          ))}
        </div>
      )}
    </>
  )
}

import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { useMediaQuery } from '../../hooks/useMediaQuery'
import { Icon } from './FilesIcons'
import type { LiveIndicatorProps, LiveIndicatorState } from './types'
import type { LiveChangeDetail, LiveChangeKind, LiveListingView } from './useLiveListing'
import '../../styles/file-browser-live.css'

const TEXT: Record<LiveIndicatorState, { label: string; title: string; tip: string }> = {
  live: { label: 'Live', title: 'Live', tip: 'Updates as files change on disk' },
  polling: {
    label: 'Polling',
    title: 'Polling every 5 s',
    tip: 'Some folders cannot be watched, so they are checked every 5 s',
  },
  off: {
    label: 'Off',
    title: 'Live Updates Off',
    tip: 'Changes on disk are not shown by themselves',
  },
  reconnecting: {
    label: 'Reconnecting',
    title: 'Reconnecting',
    tip: 'Lost the connection to Peckboard. Trying again…',
  },
  paused: { label: 'Paused', title: 'Paused', tip: 'Changes wait until you resume' },
}

const KIND: Record<LiveChangeKind, string> = {
  A: 'Created',
  M: 'Modified',
  D: 'Deleted',
  G: 'Git',
  N: 'Several',
}

function since(t: number, now: number): string {
  const s = Math.max(0, (now - t) / 1000)
  if (s < 5) return 'just now'
  if (s < 60) return `${Math.floor(s)} s ago`
  if (s < 3600) return `${Math.floor(s / 60)} min ago`
  return `${Math.floor(s / 3600)} h ago`
}

function PlayPause({ play }: { play: boolean }) {
  return (
    <svg className="fbl-ic" viewBox="0 0 24 24" aria-hidden="true">
      {play ? <path d="M8 5.5v13l10-6.5z" /> : <path d="M8 5h3v14H8zM13 5h3v14h-3z" />}
    </svg>
  )
}

/**
 * Live-update indicator in the status bar (`data-state` live / polling /
 * off / reconnecting / paused) and its popover: state and reason, Pause /
 * Resume, Refresh when off, and the last five changes.
 */
export default function LiveIndicator({ live, refetchAll }: LiveIndicatorProps) {
  const view = live as LiveListingView
  const state = live.state
  const [open, setOpen] = useState(false)
  const btnRef = useRef<HTMLButtonElement | null>(null)
  const close = useCallback((refocus: boolean) => {
    setOpen(false)
    if (refocus) btnRef.current?.focus()
  }, [])
  if (!state) return null
  const t = TEXT[state]
  const waiting = view.waiting === true
  const label = waiting ? `${t.label} · changes waiting` : t.label
  const tip = live.reason ?? t.tip
  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className="fbl-btn"
        data-state={state}
        data-testid="files-live"
        data-lease-id={view.leaseId ?? ''}
        data-epoch={view.epoch ?? 0}
        data-watermark={view.watermark ?? 0}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={`${t.label}: ${tip}${waiting ? ', changes waiting' : ''}. Show live update details`}
        title={tip}
        onClick={() => setOpen((o) => !o)}
      >
        <span className="fbl-dot" aria-hidden="true" />
        <span className="fbl-label">{label}</span>
      </button>
      {open && (
        <LivePopover
          anchor={btnRef}
          view={view}
          state={state}
          refetchAll={refetchAll}
          onClose={close}
        />
      )}
    </>
  )
}

function LivePopover({
  anchor,
  view,
  state,
  refetchAll,
  onClose,
}: {
  anchor: React.RefObject<HTMLButtonElement | null>
  view: LiveListingView
  state: LiveIndicatorState
  refetchAll: () => Promise<boolean>
  onClose: (refocus: boolean) => void
}) {
  const id = useId()
  const popRef = useRef<HTMLDivElement | null>(null)
  const toggleRef = useRef<HTMLButtonElement | null>(null)
  const isPhone = useMediaQuery('(max-width: 768px)')
  const [pos, setPos] = useState<{ right: number; bottom: number } | null>(null)
  const [now, setNow] = useState(() => Date.now())
  const [refreshing, setRefreshing] = useState(false)
  const t = TEXT[state]

  // Above the button, right-aligned; phones: full width (CSS).
  useLayoutEffect(() => {
    const place = () => {
      const b = anchor.current?.getBoundingClientRect()
      if (!b) return
      const next = {
        right: Math.max(8, window.innerWidth - b.right),
        bottom: window.innerHeight - b.top + 6,
      }
      setPos((p) => (p && p.right === next.right && p.bottom === next.bottom ? p : next))
    }
    place()
    window.addEventListener('resize', place)
    return () => window.removeEventListener('resize', place)
  }, [anchor])

  useEffect(() => {
    toggleRef.current?.focus({ preventScroll: true })
  }, [])

  useEffect(() => {
    const iv = setInterval(() => setNow(Date.now()), 5000)
    return () => clearInterval(iv)
  }, [])

  // Outside click closes without moving focus; Escape closes and refocuses.
  useEffect(() => {
    const onDown = (e: MouseEvent) => {
      const el = e.target as Node | null
      if (!el || popRef.current?.contains(el) || anchor.current?.contains(el)) return
      onClose(false)
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.preventDefault()
      e.stopPropagation()
      onClose(true)
    }
    document.addEventListener('mousedown', onDown)
    document.addEventListener('keydown', onKey, true)
    return () => {
      document.removeEventListener('mousedown', onDown)
      document.removeEventListener('keydown', onKey, true)
    }
  }, [anchor, onClose])

  const paused = state === 'paused'
  const recent = (view.recent ?? []) as LiveChangeDetail[]
  let reason: string
  if (state === 'live') reason = 'Watching this folder for changes on disk.'
  else if (paused) reason = view.waiting ? 'Changes are waiting.' : 'Nothing has changed yet.'
  else reason = view.reason ?? t.tip
  if (!/[.…]$/.test(reason)) reason += '.'

  const style = isPhone
    ? { left: 8, right: 8, bottom: pos?.bottom ?? 40 }
    : { right: pos?.right ?? 8, bottom: pos?.bottom ?? 40 }

  return createPortal(
    <div
      ref={popRef}
      className="fbl-pop"
      role="dialog"
      aria-labelledby={`${id}-h`}
      data-testid="files-live-popover"
      style={{ ...style, visibility: pos || isPhone ? 'visible' : 'hidden' }}
    >
      <div className="fbl-head">
        <span className="fbl-dot" data-state={state} aria-hidden="true" />
        <h2 id={`${id}-h`}>{t.title}</h2>
        <span className="fbl-grow" />
        <button
          type="button"
          className="fbl-iconbtn"
          aria-label="Close"
          title="Close (Esc)"
          onClick={() => onClose(true)}
        >
          <Icon name="x" />
        </button>
      </div>
      <p className="fbl-reason" data-testid="files-live-reason">
        {reason}
      </p>
      <div className="fbl-acts">
        <button
          ref={toggleRef}
          type="button"
          className={`fbl-act${paused ? ' fbl-primary' : ''}`}
          data-testid="files-live-toggle"
          onClick={() => (paused ? view.resume() : view.pause())}
        >
          <PlayPause play={paused} />
          {paused ? (view.waiting ? 'Resume and Apply' : 'Resume') : 'Pause'}
        </button>
        {state === 'off' && (
          <button
            type="button"
            className="fbl-act"
            data-testid="files-live-refresh"
            disabled={refreshing}
            onClick={() => {
              setRefreshing(true)
              void refetchAll().finally(() => setRefreshing(false))
            }}
          >
            <Icon name="refresh" />
            {refreshing ? 'Refreshing…' : 'Refresh'}
          </button>
        )}
      </div>
      <div className="fbl-h">Last Changes</div>
      {recent.length ? (
        <ul className="fbl-log" data-testid="files-live-log">
          {recent.map((c, i) => (
            <li key={`${c.at}-${i}`}>
              <span className={`fbl-k fbl-k-${c.kind}`} title={KIND[c.kind]}>
                {c.kind === 'N' ? '∗' : c.kind}
              </span>
              <span className="fbl-p" title={c.message}>
                {c.message}
              </span>
              <span className="fbl-t">{since(c.at, now)}</span>
            </li>
          ))}
        </ul>
      ) : (
        <p className="fbl-empty">No changes yet. They show up here as files change.</p>
      )}
    </div>,
    document.body,
  )
}

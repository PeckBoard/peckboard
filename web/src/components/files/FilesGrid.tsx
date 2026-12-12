import { useEffect, useMemo, useRef, type ReactNode, type RefObject } from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import type { FileItem, ItemsViewApi } from './types'
import type { Thumbnails } from './useListing'
import { EntryGlyph } from './FilesIcons'
import { itemClass, itemTitle, useContainerWidth, useHeadHeight } from './itemsView'
import {
  blockedReason,
  formatModified,
  formatSize,
  formatStamp,
  gitMarkLabel,
  typeLabel,
} from '../../lib/filesUtil'
import type { GitMark } from '../../lib/folderFiles'

export interface ItemsViewProps {
  items: FileItem[]
  selectedId: string | null
  /** Item that takes Tab focus (roving tabindex). */
  focusId: string | null
  highlighted: ReadonlySet<string>
  /** Search / Images results: show each item's folder. */
  withLocation: boolean
  /** Name search to highlight. */
  query: string
  thumbs: Thumbnails
  scrollRef: RefObject<HTMLDivElement | null>
  apiRef: { current: ItemsViewApi | null }
  isPhone: boolean
  /** Label of the tree root, used as the location of top-level results. */
  rootLabel: string
  onSelect: (item: FileItem) => void
  onOpen: (item: FileItem) => void
  /** Rendered above the items (result counts, notes). */
  header?: ReactNode
}

/** Name with the search match highlighted. */
export function MarkedName({ name, query }: { name: string; query: string }) {
  if (!query) return <>{name}</>
  const i = name.toLowerCase().indexOf(query.toLowerCase())
  if (i < 0) return <>{name}</>
  return (
    <>
      {name.slice(0, i)}
      <mark>{name.slice(i, i + query.length)}</mark>
      {name.slice(i + query.length)}
    </>
  )
}

/** Git marker: a letter badge on files, a dot on changed folders. */
export function GitMarker({ mark, variant }: { mark?: GitMark; variant: 'badge' | 'inline' }) {
  if (!mark) return null
  const { letter, title } = gitMarkLabel(mark)
  if (mark === 'changed') {
    return (
      <span
        className={`fb-git-dot fb-git-dot-${variant}`}
        title={title}
        aria-label={title}
        data-testid="files-git-dot"
      />
    )
  }
  return (
    <span
      className={`${variant === 'badge' ? 'fb-badge-git' : 'fb-gm'} fb-git-${mark}`}
      title={title}
      aria-label={title}
      data-testid="files-git-mark"
    >
      {letter}
    </span>
  )
}

/** Image thumbnail through a media grant, or the type glyph. */
export function Thumb({ item, thumbs }: { item: FileItem; thumbs: Thumbnails }) {
  const { path, entry } = item
  const want = thumbs.want
  useEffect(() => {
    want(path, entry)
  }, [want, path, entry])
  const url = thumbs.url(path, entry)
  if (url) {
    return (
      <img
        className="fb-thumb-pic"
        src={url}
        alt=""
        loading="lazy"
        decoding="async"
        draggable={false}
        onError={() => thumbs.failed(path, entry)}
        onLoad={() => thumbs.loaded(path, entry)}
        data-testid="files-thumb"
      />
    )
  }
  return <EntryGlyph entry={entry} />
}

function subLine(item: FileItem, withLocation: boolean, rootLabel: string): string {
  const e = item.entry
  const reason = blockedReason(e)
  if (reason) return reason
  const where = withLocation ? item.location || rootLabel : null
  if (e.kind === 'dir') return where ? `Folder · ${where}` : formatModified(e.mtime_ms)
  return `${formatSize(e.size)} · ${where ?? formatModified(e.mtime_ms)}`
}

type GridRow =
  | { kind: 'head'; key: string; label: string }
  | { kind: 'tiles'; key: string; first: number; items: FileItem[] }

const GAP = 6
const PAD_X = 12

/** Virtualized tile grid (folders first, then files). */
export default function FilesGrid({
  items,
  selectedId,
  focusId,
  highlighted,
  withLocation,
  query,
  thumbs,
  scrollRef,
  apiRef,
  isPhone,
  rootLabel,
  onSelect,
  onOpen,
  header,
}: ItemsViewProps) {
  const width = useContainerWidth(scrollRef)
  const tileMin = isPhone ? 104 : width && width < 900 ? 132 : 148
  const inner = Math.max(0, width - PAD_X * 2)
  const cols = Math.max(isPhone ? 3 : 1, Math.floor((inner + GAP) / (tileMin + GAP)) || 1)
  const tileW = cols ? (inner - GAP * (cols - 1)) / cols : tileMin
  const rowH = Math.round((tileW - 16) * 0.75 + 74 + GAP)

  const { rows, rowOfItem } = useMemo(() => {
    const out: GridRow[] = []
    const rowOf: number[] = []
    const dirCount = withLocation ? 0 : items.filter((i) => i.entry.kind === 'dir').length
    const groups: { label: string | null; from: number; to: number }[] =
      dirCount > 0 && dirCount < items.length
        ? [
            { label: `Folders · ${dirCount}`, from: 0, to: dirCount },
            { label: `Files · ${items.length - dirCount}`, from: dirCount, to: items.length },
          ]
        : [{ label: null, from: 0, to: items.length }]
    for (const g of groups) {
      if (g.label) out.push({ kind: 'head', key: `h:${g.label.split(' ')[0]}`, label: g.label })
      for (let i = g.from; i < g.to; i += cols) {
        const slice = items.slice(i, Math.min(i + cols, g.to))
        for (let k = 0; k < slice.length; k++) rowOf[i + k] = out.length
        out.push({ kind: 'tiles', key: `r:${slice[0].id}`, first: i, items: slice })
      }
    }
    return { rows: out, rowOfItem: rowOf }
  }, [items, cols, withLocation])

  const headRef = useRef<HTMLDivElement | null>(null)
  const scrollMargin = useHeadHeight(headRef)
  const virt = useVirtualizer({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: (i) => (rows[i]?.kind === 'head' ? 38 : rowH),
    getItemKey: (i) => rows[i]?.key ?? i,
    overscan: 3,
    scrollMargin,
  })

  useEffect(() => {
    virt.measure()
  }, [rowH, virt])

  useEffect(() => {
    apiRef.current = {
      columns: () => cols,
      focusIndex: (index) => {
        const r = rowOfItem[index]
        if (r === undefined) return
        virt.scrollToIndex(r, { align: 'auto' })
        const focus = (tries: number) => {
          const el = scrollRef.current?.querySelector<HTMLElement>(`[data-fb-index="${index}"]`)
          if (el) el.focus({ preventScroll: true })
          else if (tries > 0) requestAnimationFrame(() => focus(tries - 1))
        }
        requestAnimationFrame(() => focus(4))
      },
    }
  }, [apiRef, cols, rowOfItem, virt, scrollRef])

  return (
    <>
      <div ref={headRef} className="fb-vhead">
        {header}
      </div>
      <div
        className="fb-vlist"
        style={{ height: virt.getTotalSize() }}
        data-testid="files-grid"
        data-columns={cols}
      >
        {virt.getVirtualItems().map((v) => {
          const row = rows[v.index]
          if (!row) return null
          return (
            <div
              key={v.key}
              data-index={v.index}
              ref={virt.measureElement}
              className="fb-vrow"
              style={{ transform: `translateY(${v.start - scrollMargin}px)` }}
            >
              {row.kind === 'head' ? (
                <div className="fb-group-h">{row.label}</div>
              ) : (
                <div
                  className="fb-grid"
                  style={{ gridTemplateColumns: `repeat(${cols}, minmax(0, 1fr))` }}
                >
                  {row.items.map((item, k) => {
                    const index = row.first + k
                    const selected = item.id === selectedId
                    const isImg = !!thumbs.url(item.path, item.entry)
                    return (
                      <button
                        key={item.id}
                        type="button"
                        className={itemClass('fb-tile', item, selected, highlighted)}
                        aria-pressed={selected}
                        tabIndex={item.id === focusId ? 0 : -1}
                        title={itemTitle(item)}
                        data-fb-index={index}
                        data-fb-id={item.id}
                        data-testid={`files-item-${item.entry.name}`}
                        data-kind={item.entry.kind}
                        onClick={() => (isPhone ? onOpen(item) : onSelect(item))}
                        onDoubleClick={() => !isPhone && onOpen(item)}
                        onContextMenu={() => onSelect(item)}
                      >
                        <span className={`fb-thumb${isImg ? ' fb-thumb-img' : ''}`}>
                          <Thumb item={item} thumbs={thumbs} />
                          <GitMarker mark={item.entry.git} variant="badge" />
                        </span>
                        <span className="fb-t-name">
                          <MarkedName name={item.entry.name} query={query} />
                        </span>
                        <span
                          className="fb-t-sub"
                          title={item.entry.kind === 'file' ? formatStamp(item.entry.mtime_ms) : ''}
                        >
                          {subLine(item, withLocation, rootLabel)}
                        </span>
                        <span className="sr-only">{typeLabel(item.entry)}</span>
                      </button>
                    )
                  })}
                </div>
              )}
            </div>
          )
        })}
      </div>
    </>
  )
}

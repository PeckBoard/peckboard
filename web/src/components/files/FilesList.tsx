import { useEffect, useRef } from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import { GitMarker, MarkedName, Thumb } from './FilesGrid'
import { itemClass, itemTitle, useHeadHeight } from './itemsView'
import type { ItemsViewProps } from './FilesGrid'
import { Icon } from './FilesIcons'
import {
  blockedReason,
  formatModified,
  formatSize,
  formatStamp,
  typeLabel,
  type SortDir,
  type SortKey,
} from '../../lib/filesUtil'

interface Props extends ItemsViewProps {
  sortKey: SortKey
  sortDir: SortDir
  onSort: (key: SortKey, dir: SortDir) => void
}

const LHEAD_H = 38

const COLS: { key: SortKey; label: string; right?: boolean }[] = [
  { key: 'name', label: 'Name' },
  { key: 'modified', label: 'Modified' },
  { key: 'type', label: 'Type' },
  { key: 'size', label: 'Size', right: true },
]

/** Virtualized details list with sortable Name / Modified / Type / Size. */
export default function FilesList({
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
  sortKey,
  sortDir,
  onSort,
}: Props) {
  const rowH = isPhone ? 50 : 36
  const headRef = useRef<HTMLDivElement | null>(null)
  // The sticky column header (36 px + 2 px margin) sits between the measured
  // head block and the rows; it cannot live inside the measured block or it
  // would stop sticking at that block's edge.
  const scrollMargin = useHeadHeight(headRef) + LHEAD_H
  const virt = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => rowH,
    getItemKey: (i) => items[i]?.id ?? i,
    overscan: 8,
    scrollMargin,
  })

  useEffect(() => {
    virt.measure()
  }, [rowH, virt])

  useEffect(() => {
    apiRef.current = {
      columns: () => 1,
      focusIndex: (index) => {
        virt.scrollToIndex(index, { align: 'auto' })
        const focus = (tries: number) => {
          const el = scrollRef.current?.querySelector<HTMLElement>(`[data-fb-index="${index}"]`)
          if (el) el.focus({ preventScroll: true })
          else if (tries > 0) requestAnimationFrame(() => focus(tries - 1))
        }
        requestAnimationFrame(() => focus(4))
      },
    }
  }, [apiRef, virt, scrollRef])

  const sortButton = (c: (typeof COLS)[number]) => {
    const on = sortKey === c.key
    return (
      <button
        key={c.key}
        type="button"
        className={`fb-sorth${on ? ' fb-on' : ''}${c.right ? ' fb-r' : ''}`}
        data-sort={c.key}
        aria-label={`Sort by ${c.label}${on ? (sortDir === 1 ? ', ascending' : ', descending') : ''}`}
        data-sort-dir={on ? (sortDir === 1 ? 'ascending' : 'descending') : undefined}
        aria-sort={on ? (sortDir === 1 ? 'ascending' : 'descending') : undefined}
        onClick={() =>
          onSort(
            c.key,
            on ? (sortDir === 1 ? -1 : 1) : c.key === 'name' || c.key === 'type' ? 1 : -1,
          )
        }
        data-testid={`files-col-${c.key}`}
      >
        {c.label}
        {on && <Icon name={sortDir === 1 ? 'up' : 'arrowDown'} />}
      </button>
    )
  }

  return (
    <div className={withLocation ? 'fb-with-loc' : undefined}>
      <div ref={headRef} className="fb-vhead">
        {header}
      </div>
      <div className="fb-lhead" role="presentation">
        {sortButton(COLS[0])}
        {withLocation && <span className="fb-sorth fb-sorth-static">Folder</span>}
        {COLS.slice(1).map(sortButton)}
      </div>
      <div
        className="fb-vlist fb-rows"
        style={{ height: virt.getTotalSize() }}
        data-testid="files-list"
      >
        {virt.getVirtualItems().map((v) => {
          const item = items[v.index]
          if (!item) return null
          const e = item.entry
          const selected = item.id === selectedId
          const reason = blockedReason(e)
          return (
            <button
              key={v.key}
              type="button"
              className={`${itemClass('fb-row', item, selected, highlighted)} fb-vrow`}
              style={{ transform: `translateY(${v.start - scrollMargin}px)`, height: rowH }}
              aria-pressed={selected}
              tabIndex={item.id === focusId ? 0 : -1}
              title={itemTitle(item)}
              data-fb-index={v.index}
              data-fb-id={item.id}
              data-testid={`files-item-${e.name}`}
              data-kind={e.kind}
              onClick={() => (isPhone ? onOpen(item) : onSelect(item))}
              onDoubleClick={() => !isPhone && onOpen(item)}
              onContextMenu={() => onSelect(item)}
            >
              <span className="fb-c-name">
                <span className={`fb-ri${thumbs.url(item.path, e) ? ' fb-ri-mini' : ''}`}>
                  <Thumb item={item} thumbs={thumbs} />
                </span>
                <span className="fb-rn">
                  <MarkedName name={e.name} query={query} />
                </span>
                <GitMarker mark={e.git} variant="inline" />
                {reason && <span className="fb-row-note">{reason}</span>}
              </span>
              {withLocation && <span className="fb-c-loc">{item.location || rootLabel}</span>}
              <span className="fb-c-mod" title={formatStamp(e.mtime_ms)}>
                {formatModified(e.mtime_ms)}
              </span>
              <span className="fb-c-type">{typeLabel(e)}</span>
              <span className="fb-c-size">{e.kind === 'file' ? formatSize(e.size) : '—'}</span>
            </button>
          )
        })}
      </div>
    </div>
  )
}

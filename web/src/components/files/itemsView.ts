import { useLayoutEffect, useState, type RefObject } from 'react'
import type { FileItem } from './types'
import { blockedReason, canOpen } from '../../lib/filesUtil'

/** Shared helpers of the grid and the list (kept out of the component files
 *  so React Fast Refresh keeps working). */

export function itemTitle(item: FileItem): string {
  const reason = blockedReason(item.entry)
  return reason ? `${item.entry.name}: ${reason}` : item.entry.name
}

export function itemClass(
  base: string,
  item: FileItem,
  selected: boolean,
  highlighted: ReadonlySet<string>,
): string {
  let c = `fb-item ${base}`
  if (selected) c += ' fb-sel'
  if (!canOpen(item.entry)) c += ' fb-blocked'
  if (highlighted.has(item.id)) c += ' fb-item-new'
  return c
}

/** Bottom edge of the block above the virtual rows (part of the
 *  virtualizer's `scrollMargin`), tracked with a ResizeObserver. */
export function useHeadHeight(headRef: RefObject<HTMLElement | null>): number {
  const [h, setH] = useState(0)
  useLayoutEffect(() => {
    const el = headRef.current
    if (!el) return
    const ro = new ResizeObserver(() => setH(el.offsetTop + el.offsetHeight))
    ro.observe(el)
    return () => ro.disconnect()
  }, [headRef])
  return h
}

/** Width of the scroll container, tracked with a ResizeObserver. */
export function useContainerWidth(scrollRef: RefObject<HTMLDivElement | null>): number {
  const [width, setWidth] = useState(0)
  useLayoutEffect(() => {
    const el = scrollRef.current
    if (!el) return
    const ro = new ResizeObserver(() => setWidth(el.clientWidth))
    ro.observe(el)
    return () => ro.disconnect()
  }, [scrollRef])
  return width
}

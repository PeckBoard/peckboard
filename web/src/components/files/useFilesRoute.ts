import { useCallback, useEffect, useRef, useState } from 'react'
import {
  buildFilesUrl,
  parseFilesLocation,
  sameLocation,
  type FilesLocation,
} from '../../lib/filesUtil'

/** `history.state` key holding the page-local history index. */
const IDX_KEY = 'fbIdx'

export interface FilesRoute {
  loc: FilesLocation
  /** An earlier file-browser entry exists in this tab's history. */
  canBack: boolean
  canForward: boolean
  /** Move to a new location; `replace` rewrites the current history entry. */
  go: (patch: Partial<Omit<FilesLocation, 'folderId'>>, opts?: { replace?: boolean }) => void
  back: () => void
  forward: () => void
}

function readIdx(): number | null {
  const s = history.state as Record<string, unknown> | null
  const v = s?.[IDX_KEY]
  return typeof v === 'number' ? v : null
}

function current(folderId: string): FilesLocation {
  return (
    parseFilesLocation(window.location.pathname, window.location.search) ?? {
      folderId,
      dir: '',
      worktree: '',
      q: '',
      view: null,
    }
  )
}

/**
 * Owns everything after `/folders/<id>/files`: the directory (path segments),
 * `?worktree=`, `?q=` and `?view=`. App's router only knows the page; this
 * hook does its own `pushState` / `replaceState` and listens to `popstate`,
 * so browser back, forward and reload restore directory, worktree and search.
 * Each entry it writes carries a page-local index, which drives the header's
 * own Back / Forward buttons without ever leaving the page.
 */
export function useFilesRoute(folderId: string): FilesRoute {
  const [loc, setLoc] = useState<FilesLocation>(() => current(folderId))
  const [idx, setIdx] = useState<number>(() => readIdx() ?? 0)
  const [maxIdx, setMaxIdx] = useState<number>(() => readIdx() ?? 0)
  const locRef = useRef(loc)
  const idxRef = useRef(idx)
  // `go` never writes the address once the page is gone or the address has
  // left this folder's file browser (a late async caller would otherwise
  // overwrite the page the user moved to).
  const mounted = useRef(false)
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  // Stamp the entry we arrived on, so Back knows where the page begins.
  useEffect(() => {
    if (readIdx() === null) {
      history.replaceState({ ...(history.state ?? {}), [IDX_KEY]: 0 }, '', window.location.href)
    }
  }, [])

  useEffect(() => {
    const onPop = () => {
      const next = parseFilesLocation(window.location.pathname, window.location.search)
      if (!next || next.folderId !== folderId) return
      const i = readIdx() ?? 0
      locRef.current = next
      idxRef.current = i
      setLoc(next)
      setIdx(i)
      setMaxIdx((m) => Math.max(m, i))
    }
    window.addEventListener('popstate', onPop)
    return () => window.removeEventListener('popstate', onPop)
  }, [folderId])

  const go = useCallback<FilesRoute['go']>(
    (patch, opts) => {
      if (!mounted.current) return
      const here = parseFilesLocation(window.location.pathname, window.location.search)
      if (here?.folderId !== folderId) return
      const next: FilesLocation = { ...locRef.current, ...patch, folderId }
      if (sameLocation(next, locRef.current)) return
      const url = buildFilesUrl(next)
      if (opts?.replace) {
        history.replaceState({ ...(history.state ?? {}), [IDX_KEY]: idxRef.current }, '', url)
      } else {
        const i = idxRef.current + 1
        history.pushState({ [IDX_KEY]: i }, '', url)
        idxRef.current = i
        setIdx(i)
        setMaxIdx(i)
      }
      locRef.current = next
      setLoc(next)
    },
    [folderId],
  )

  const back = useCallback(() => {
    if (idxRef.current > 0) history.back()
  }, [])
  const forward = useCallback(() => {
    history.forward()
  }, [])

  return { loc, canBack: idx > 0, canForward: idx < maxIdx, go, back, forward }
}

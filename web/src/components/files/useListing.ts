import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  FilesApiError,
  isGrantOk,
  listDirectory,
  MAX_GRANT_BATCH,
  requestGrants,
  searchFiles,
  type Entry,
  type FileClass,
  type ListResponse,
  type SearchResponse,
} from '../../lib/folderFiles'
import { dirSlotKey, SlotOrder, wantsThumbnail } from '../../lib/filesUtil'

export interface DirSlot {
  data: ListResponse | null
  error: FilesApiError | null
  loading: boolean
}

export interface SearchSlot {
  q: string
  cls?: FileClass
  data: SearchResponse | null
  error: FilesApiError | null
  loading: boolean
}

interface UseListingOptions {
  folderId: string
  tree: string
  /** Directories whose listings are on screen (current directory and
   *  expanded tree-panel directories), reloaded by `refetchAll`. */
  listedDirectories: () => string[]
  /** A request answered 404 `invalid_tree`. */
  onTreeInvalid: () => void
  /** A directory answered 404 `not_found`. */
  onDirGone: (path: string) => void
}

export interface Listing {
  /** Listing state of a directory of the current tree. */
  dir: (path: string) => DirSlot | undefined
  /** Load (or reload) a directory; resolves `false` when the request failed
   *  or its answer was superseded. */
  load: (path: string) => Promise<boolean>
  /** Load a directory only when it has no data yet. */
  ensure: (path: string) => void
  refetchDirectory: (path: string) => Promise<boolean>
  refetchAll: () => Promise<boolean>
  search: SearchSlot | null
  runSearch: (q: string, cls?: FileClass) => Promise<boolean>
  clearSearch: () => void
}

function asError(e: unknown): FilesApiError {
  if (e instanceof FilesApiError) return e
  return new FilesApiError(0, 'network', e instanceof Error ? e.message : 'Request failed')
}

/**
 * Directory listings and search results of one folder tree, with per-slot
 * request ordering: every directory and the search result have their own
 * counter, and an answer is applied only when it is the newest request for
 * that slot and the slot still belongs to the tree shown (slots are keyed by
 * tree and path, and switching trees drops them all).
 */
export function useListing({
  folderId,
  tree,
  listedDirectories,
  onTreeInvalid,
  onDirGone,
}: UseListingOptions): Listing {
  const [dirs, setDirs] = useState<Record<string, DirSlot>>({})
  const [search, setSearch] = useState<SearchSlot | null>(null)
  const order = useRef(new SlotOrder())
  const treeRef = useRef(tree)
  const dirsRef = useRef(dirs)
  const cbs = useRef({ listedDirectories, onTreeInvalid, onDirGone })
  useEffect(() => {
    cbs.current = { listedDirectories, onTreeInvalid, onDirGone }
  })
  useEffect(() => {
    dirsRef.current = dirs
  }, [dirs])

  // A tree switch invalidates every outstanding request and every slot.
  const [shownTree, setShownTree] = useState(tree)
  if (shownTree !== tree) {
    setShownTree(tree)
    setDirs({})
    setSearch(null)
  }
  useEffect(() => {
    treeRef.current = tree
    order.current.cancelAll()
  }, [tree])

  const load = useCallback(
    async (path: string): Promise<boolean> => {
      const t = treeRef.current
      const key = dirSlotKey(t, path)
      const ticket = order.current.begin(key, key)
      setDirs((d) => ({
        ...d,
        [key]: { data: d[key]?.data ?? null, error: null, loading: true },
      }))
      try {
        const data = await listDirectory(folderId, t, path)
        if (!order.current.isCurrent(ticket, dirSlotKey(treeRef.current, path))) return false
        setDirs((d) => ({ ...d, [key]: { data, error: null, loading: false } }))
        return true
      } catch (e) {
        if (!order.current.isCurrent(ticket, dirSlotKey(treeRef.current, path))) return false
        const err = asError(e)
        setDirs((d) => ({
          ...d,
          [key]: { data: d[key]?.data ?? null, error: err, loading: false },
        }))
        if (err.code === 'invalid_tree') cbs.current.onTreeInvalid()
        else if (err.code === 'not_found') cbs.current.onDirGone(path)
        return false
      }
    },
    [folderId],
  )

  const ensure = useCallback(
    (path: string) => {
      const s = dirsRef.current[dirSlotKey(treeRef.current, path)]
      if (!s) void load(path)
    },
    [load],
  )

  const refetchAll = useCallback(async (): Promise<boolean> => {
    const paths = [...new Set(cbs.current.listedDirectories())]
    const results = await Promise.all(paths.map((p) => load(p)))
    return results.every(Boolean)
  }, [load])

  const runSearch = useCallback(
    async (q: string, cls?: FileClass): Promise<boolean> => {
      const t = treeRef.current
      const ident = `${t}\u0000${q}\u0000${cls ?? ''}`
      const ticket = order.current.begin('search', ident)
      setSearch((s) => ({
        q,
        cls,
        data: s && s.q === q && s.cls === cls ? s.data : null,
        error: null,
        loading: true,
      }))
      try {
        const data = await searchFiles(folderId, t, q, cls)
        if (!order.current.isCurrent(ticket, ident)) return false
        setSearch({ q, cls, data, error: null, loading: false })
        return true
      } catch (e) {
        if (!order.current.isCurrent(ticket, ident)) return false
        const err = asError(e)
        setSearch({ q, cls, data: null, error: err, loading: false })
        if (err.code === 'invalid_tree') cbs.current.onTreeInvalid()
        return false
      }
    },
    [folderId],
  )

  const clearSearch = useCallback(() => {
    order.current.cancel('search')
    setSearch(null)
  }, [])

  const dir = useCallback((path: string) => dirs[dirSlotKey(tree, path)], [dirs, tree])

  return useMemo(
    () => ({
      dir,
      load,
      ensure,
      refetchDirectory: load,
      refetchAll,
      search: search,
      runSearch,
      clearSearch,
    }),
    [dir, load, ensure, refetchAll, search, runSearch, clearSearch],
  )
}

// ── Thumbnails through media grants ───────────────────────────────────────

interface ThumbState {
  status: 'pending' | 'ok' | 'failed'
  url?: string
  /** A fresh grant was already requested once after a load error / 409. */
  retried: boolean
}

export interface Thumbnails {
  /** Grant URL for an image entry, `null` when it should show its icon. */
  url: (path: string, entry: Entry) => string | null | undefined
  /** Ask for a grant for a visible entry (batched, ≤ 100 per request). */
  want: (path: string, entry: Entry) => void
  /** The `<img>` failed: request a new grant once, then fall back to the icon. */
  failed: (path: string, entry: Entry) => void
  /** The `<img>` decoded: a later error may retry again. */
  loaded: (path: string, entry: Entry) => void
}

function thumbKey(tree: string, path: string, e: Entry): string {
  return `${tree}\u0000${path}\u0000${e.mtime_ms}\u0000${e.size}`
}

/**
 * Image thumbnails for the entries on screen. Each grant is its own data slot
 * (keyed by tree, path, size and mtime, so a changed file gets a new link);
 * a grant answer is applied only while it is the newest request for that key
 * and the tree is unchanged.
 */
export function useThumbnails(folderId: string, tree: string): Thumbnails {
  const [thumbs, setThumbs] = useState<Record<string, ThumbState>>({})
  const thumbsRef = useRef(thumbs)
  const treeRef = useRef(tree)
  const order = useRef(new SlotOrder())
  const queue = useRef(new Map<string, { path: string; key: string }>())
  const timer = useRef<number | undefined>(undefined)

  const [shownTree, setShownTree] = useState(tree)
  if (shownTree !== tree) {
    setShownTree(tree)
    setThumbs({})
  }
  useEffect(() => {
    treeRef.current = tree
    order.current.cancelAll()
    queue.current.clear()
  }, [tree])
  useEffect(() => {
    thumbsRef.current = thumbs
  }, [thumbs])
  useEffect(() => () => window.clearTimeout(timer.current), [])

  const flush = useCallback(() => {
    timer.current = undefined
    const t = treeRef.current
    const items = [...queue.current.values()]
    queue.current.clear()
    for (let i = 0; i < items.length; i += MAX_GRANT_BATCH) {
      const batch = items.slice(i, i + MAX_GRANT_BATCH)
      const tickets = new Map(batch.map((b) => [b.key, order.current.begin(b.key, t)]))
      requestGrants(
        folderId,
        t,
        batch.map((b) => ({ path: b.path })),
      )
        .then((res) => {
          const byPath = new Map(res.grants.map((g) => [g.path, g]))
          setThumbs((prev) => {
            const next = { ...prev }
            for (const b of batch) {
              const ticket = tickets.get(b.key)!
              if (!order.current.isCurrent(ticket, treeRef.current)) continue
              const g = byPath.get(b.path)
              next[b.key] =
                g && isGrantOk(g)
                  ? { status: 'ok', url: g.url, retried: prev[b.key]?.retried ?? false }
                  : { status: 'failed', retried: true }
            }
            return next
          })
        })
        .catch(() => {
          setThumbs((prev) => {
            const next = { ...prev }
            for (const b of batch) {
              if (order.current.isCurrent(tickets.get(b.key)!, treeRef.current))
                next[b.key] = { status: 'failed', retried: true }
            }
            return next
          })
        })
    }
  }, [folderId])

  const enqueue = useCallback(
    (path: string, key: string) => {
      queue.current.set(key, { path, key })
      if (timer.current === undefined) timer.current = window.setTimeout(flush, 30)
    },
    [flush],
  )

  const want = useCallback(
    (path: string, entry: Entry) => {
      if (!wantsThumbnail(entry)) return
      const key = thumbKey(treeRef.current, path, entry)
      if (thumbsRef.current[key] || queue.current.has(key)) return
      thumbsRef.current = { ...thumbsRef.current, [key]: { status: 'pending', retried: false } }
      setThumbs((p) => ({ ...p, [key]: { status: 'pending', retried: false } }))
      enqueue(path, key)
    },
    [enqueue],
  )

  const failed = useCallback(
    (path: string, entry: Entry) => {
      const key = thumbKey(treeRef.current, path, entry)
      const s = thumbsRef.current[key]
      if (!s || s.status !== 'ok') return
      if (s.retried) {
        setThumbs((p) => ({ ...p, [key]: { status: 'failed', retried: true } }))
        return
      }
      thumbsRef.current = { ...thumbsRef.current, [key]: { status: 'pending', retried: true } }
      setThumbs((p) => ({ ...p, [key]: { status: 'pending', retried: true } }))
      enqueue(path, key)
    },
    [enqueue],
  )

  const loaded = useCallback((path: string, entry: Entry) => {
    const key = thumbKey(treeRef.current, path, entry)
    const s = thumbsRef.current[key]
    if (s?.status === 'ok' && s.retried) {
      setThumbs((p) => ({ ...p, [key]: { ...s, retried: false } }))
    }
  }, [])

  const url = useCallback(
    (path: string, entry: Entry) => {
      if (!wantsThumbnail(entry)) return null
      const s = thumbs[thumbKey(tree, path, entry)]
      if (!s) return undefined
      if (s.status === 'failed') return null
      return s.url
    },
    [thumbs, tree],
  )

  return useMemo(() => ({ url, want, failed, loaded }), [url, want, failed, loaded])
}

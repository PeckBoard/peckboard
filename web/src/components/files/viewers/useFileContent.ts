/**
 * The stat of the previewed / open file, with request ordering and the
 * `contentController` implementation (card 5).
 *
 * - A new file discards every pending request for the previous one: the
 *   state is keyed by tree + path and a result is applied only when it
 *   answers the newest request for the same key.
 * - `revalidate()` runs `stat` again: missing → `deleted`; a new
 *   generation → the new stat (viewers reload with new grants) and
 *   `updatedAt`; unchanged → nothing. It resolves `false` only when the
 *   request failed, leaving what is shown alone.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { isFilesError, statEntry, type StatResponse } from '../../../lib/folderFiles'
import type { ContentController, ContentImpl, ContentRef, FilesSelection } from '../types'

export type ContentPhase = 'loading' | 'ready' | 'deleted' | 'error'

export interface FileContentState {
  key: string
  phase: ContentPhase
  stat: StatResponse | null
  error: string | null
  /** When `revalidate` last found a new generation. */
  updatedAt: number | null
}

export interface FileContent {
  state: FileContentState
  /** Load the stat again after an error. */
  retry: () => void
  impl: ContentImpl
}

function keyOf(file: FilesSelection | null): string {
  return file ? `${file.tree}\0${file.path}` : ''
}

function blank(key: string): FileContentState {
  return { key, phase: 'loading', stat: null, error: null, updatedAt: null }
}

function isGone(e: unknown): boolean {
  return isFilesError(e, 'not_found') || isFilesError(e, 'invalid_tree')
}

export function useFileContent(folderId: string, file: FilesSelection | null): FileContent {
  const key = keyOf(file)
  const [stored, setStored] = useState<FileContentState>(() => blank(key))
  const [attempt, setAttempt] = useState(0)
  const state = stored.key === key ? stored : blank(key)

  const live = useRef({ key, file, state, folderId })
  useEffect(() => {
    live.current = { key, file, state, folderId }
  })
  const seq = useRef(0)

  useEffect(() => {
    if (!file) return
    const id = ++seq.current
    const ctl = new AbortController()
    statEntry(folderId, file.tree, file.path, ctl.signal).then(
      (stat) => {
        if (id !== seq.current) return
        setStored({ key, phase: 'ready', stat, error: null, updatedAt: null })
      },
      (e: unknown) => {
        if (ctl.signal.aborted || id !== seq.current) return
        if (isGone(e)) setStored({ ...blank(key), phase: 'deleted' })
        else
          setStored({
            ...blank(key),
            phase: 'error',
            error: e instanceof Error ? e.message : 'Could not load this file',
          })
      },
    )
    return () => ctl.abort()
    // `file` is identified by `key`; a new object for the same file must not reload.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [folderId, key, attempt])

  const retry = useCallback(() => setAttempt((a) => a + 1), [])

  const impl = useMemo<ContentImpl>(
    () => ({
      current(): ContentRef | null {
        const { file: f, state: s } = live.current
        if (!f || s.phase !== 'ready' || !s.stat) return null
        return { tree: f.tree, path: f.path, generation: s.stat.generation }
      },
      async revalidate(): Promise<boolean> {
        const { file: f, key: k, folderId: fid } = live.current
        if (!f) return true
        const id = ++seq.current
        const stale = () => id !== seq.current || live.current.key !== k
        try {
          const stat = await statEntry(fid, f.tree, f.path)
          if (stale()) return true
          setStored((prev) => {
            const base = prev.key === k ? prev : blank(k)
            if (base.phase === 'ready' && base.stat?.generation === stat.generation) {
              return { ...base, stat }
            }
            return {
              key: k,
              phase: 'ready',
              stat,
              error: null,
              updatedAt: base.phase === 'loading' ? null : Date.now(),
            }
          })
          return true
        } catch (e) {
          if (stale()) return true
          if (isGone(e)) {
            setStored((prev) => ({
              ...(prev.key === k ? prev : blank(k)),
              phase: 'deleted',
              updatedAt: null,
            }))
            return true
          }
          // A failed request leaves what is shown alone, except a first load
          // that never finished.
          setStored((prev) =>
            prev.key === k && prev.phase !== 'loading'
              ? prev
              : { ...blank(k), phase: 'error', error: 'Could not load this file' },
          )
          return false
        }
      },
    }),
    [],
  )

  return { state, retry, impl }
}

// ── Controller registry ───────────────────────────────────────────────────

interface Slots {
  preview: ContentImpl | null
  viewer: ContentImpl | null
  detach: (() => void) | null
}

const registry = new WeakMap<ContentController, Slots>()

/**
 * Attach the preview pane's and the viewer's implementations to card 4's
 * controller as ONE implementation, so `revalidate()` covers both the
 * previewed and the open file and `current()` reports the open file first.
 */
export function useAttachContent(
  controller: ContentController,
  role: 'preview' | 'viewer',
  impl: ContentImpl | null,
): void {
  useEffect(() => {
    if (!impl) return
    let slots = registry.get(controller)
    if (!slots) {
      slots = { preview: null, viewer: null, detach: null }
      registry.set(controller, slots)
    }
    const s = slots
    s[role] = impl
    if (!s.detach) {
      s.detach = controller.attach({
        current: () => s.viewer?.current() ?? s.preview?.current() ?? null,
        revalidate: async () => {
          const parts = [s.viewer, s.preview].filter((p): p is ContentImpl => !!p)
          const results = await Promise.all(parts.map((p) => p.revalidate()))
          return results.every(Boolean)
        },
      })
    }
    return () => {
      if (s[role] === impl) s[role] = null
      if (!s.preview && !s.viewer && s.detach) {
        s.detach()
        s.detach = null
      }
    }
  }, [controller, role, impl])
}

/** "Updated just now" for a few seconds after `updatedAt`. */
export function useRecentlyUpdated(updatedAt: number | null, ms = 5000): boolean {
  const [hidden, setHidden] = useState<number | null>(null)
  useEffect(() => {
    if (!updatedAt) return
    const t = setTimeout(() => setHidden(updatedAt), Math.max(0, updatedAt + ms - Date.now()))
    return () => clearTimeout(t)
  }, [updatedAt, ms])
  return !!updatedAt && hidden !== updatedAt
}

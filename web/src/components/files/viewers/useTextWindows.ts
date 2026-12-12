import { useCallback, useEffect, useRef, useState } from 'react'
import { isFilesError, readText } from '../../../lib/folderFiles'

export interface TextWindows {
  /** Joined text of every window read so far. */
  text: string
  /** Byte offset of the next window, `null` at the end of the file. */
  next: number | null
  size: number
  lossy: boolean
  /** The first window was read. */
  ready: boolean
  loading: boolean
  error: string | null
  /** Read the next window (Load More). */
  loadMore: () => void
}

interface State {
  ident: string
  text: string
  next: number | null
  size: number
  lossy: boolean
  gen: string
  ready: boolean
  loading: boolean
  error: string | null
}

function empty(ident: string): State {
  return {
    ident,
    text: '',
    next: 0,
    size: 0,
    lossy: false,
    gen: '',
    ready: false,
    loading: true,
    error: null,
  }
}

/**
 * Windowed `/text` reads of one file. The first window's `generation` is
 * carried by every later window; a 409 (the file changed meanwhile) restarts
 * from the beginning. When `generation` (the stat the viewer shows) changes,
 * the windows are read again up to the length already shown, keeping the
 * old text on screen until the new one arrives so the scroll position stays.
 */
export function useTextWindows(
  folderId: string,
  tree: string,
  path: string,
  generation: string,
  opts: { window: number; maxAuto?: number; onRestart?: () => void },
): TextWindows {
  const ident = `${tree}\0${path}`
  const [stored, setStored] = useState<State>(() => empty(ident))
  const state = stored.ident === ident ? stored : empty(ident)
  const run = useRef(0)
  const live = useRef(state)
  useEffect(() => {
    live.current = state
  })
  const { window: win, maxAuto = 0, onRestart } = opts
  const restartRef = useRef(onRestart)
  useEffect(() => {
    restartRef.current = onRestart
  })

  /** Read from 0 until at least `upTo` bytes (or `maxAuto`) are joined. */
  const readFrom0 = useCallback(
    async (id: number, upTo: number) => {
      let text = ''
      let offset = 0
      let gen: string | undefined
      let next: number | null = 0
      let size = 0
      let lossy = false
      let restarts = 0
      const target = Math.max(upTo, maxAuto, 1)
      while (next !== null && offset < target) {
        try {
          const w = await readText(folderId, tree, path, { offset, limit: win, generation: gen })
          if (id !== run.current) return
          text += w.text
          gen = w.generation
          next = w.next_offset
          size = w.size
          lossy ||= w.lossy
          offset = next ?? size
        } catch (e) {
          if (id !== run.current) return
          if (isFilesError(e, 'changed') && restarts < 3) {
            restarts += 1
            text = ''
            offset = 0
            gen = undefined
            next = 0
            lossy = false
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
        text,
        next,
        size,
        lossy,
        gen: gen ?? '',
        ready: true,
        loading: false,
        error: null,
      })
    },
    [folderId, tree, path, win, maxAuto, ident],
  )

  // First read, and a re-read up to the shown length when the file changed.
  useEffect(() => {
    const id = ++run.current
    const prev = live.current
    const upTo = prev.ident === ident && prev.ready ? (prev.next ?? prev.size) : 0
    void readFrom0(id, upTo)
  }, [readFrom0, generation, ident])

  const loadMore = useCallback(() => {
    const s = live.current
    if (s.next === null || s.loading || !s.ready) return
    const id = ++run.current
    const ident0 = s.ident
    setStored((p) => ({ ...p, loading: true, error: null }))
    readText(folderId, tree, path, { offset: s.next, limit: win, generation: s.gen }).then(
      (w) => {
        if (id !== run.current) return
        setStored((p) =>
          p.ident !== ident0
            ? p
            : {
                ...p,
                text: p.text + w.text,
                next: w.next_offset,
                size: w.size,
                lossy: p.lossy || w.lossy,
                loading: false,
              },
        )
      },
      (e: unknown) => {
        if (id !== run.current) return
        if (isFilesError(e, 'changed')) {
          restartRef.current?.()
          const again = ++run.current
          void readFrom0(again, 0)
          return
        }
        setStored((p) => ({
          ...p,
          loading: false,
          error: e instanceof Error ? e.message : 'Could not read this file',
        }))
      },
    )
  }, [folderId, tree, path, win, readFrom0])

  return {
    text: state.text,
    next: state.next,
    size: state.size,
    lossy: state.lossy,
    ready: state.ready,
    loading: state.loading,
    error: state.error,
    loadMore,
  }
}

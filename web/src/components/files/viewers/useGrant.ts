import { useCallback, useEffect, useState } from 'react'
import type { GrantBatcher } from './grants'

export interface GrantUrl {
  /** The raw link, or `null` while it is being requested. */
  url: string | null
  error: string | null
  /** Call from the element's `error` event (403 / 409 / network): asks for a
   *  new grant once, then reports the error. */
  onMediaError: () => void
}

/**
 * An inline grant for `path` at `generation`. A new generation (the file
 * changed) always gets a new grant; a failing link is re-granted once.
 */
export function useGrantUrl(
  batcher: GrantBatcher | null,
  path: string | null,
  generation: string | null,
): GrantUrl {
  const base = `${path ?? ''}\0${generation ?? ''}`
  const [attempt, setAttempt] = useState({ base, n: 0 })
  const n = attempt.base === base ? attempt.n : 0
  const ident = `${base}\0${n}`
  const [res, setRes] = useState<{ ident: string; url: string | null; error: string | null }>({
    ident: '',
    url: null,
    error: null,
  })

  useEffect(() => {
    if (!batcher || path === null) return
    let alive = true
    batcher.get(path, { fresh: n > 0, version: generation ?? undefined }).then(
      (g) => alive && setRes({ ident, url: g.url, error: null }),
      (e: unknown) =>
        alive &&
        setRes({
          ident,
          url: null,
          error: e instanceof Error ? e.message : 'Could not get a link for this file',
        }),
    )
    return () => {
      alive = false
    }
  }, [batcher, path, generation, n, ident])

  const onMediaError = useCallback(() => {
    if (n >= 1) {
      setRes((r) =>
        r.ident === ident ? { ...r, url: null, error: 'Could not load this file' } : r,
      )
      return
    }
    setAttempt({ base, n: n + 1 })
  }, [base, ident, n])

  const current = res.ident === ident
  return {
    url: current ? res.url : null,
    error: current ? res.error : null,
    onMediaError,
  }
}

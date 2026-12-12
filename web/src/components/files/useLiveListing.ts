import { useMemo } from 'react'
import type { LiveListing, UseLiveListingOptions } from './types'

const noop = () => {}
const EMPTY: ReadonlySet<string> = new Set()

/**
 * Live updates of the shown listings (lease, WebSocket frames, reconcile).
 * Card 4 stub: not running (`state: null`). Card 7 implements it.
 */
export function useLiveListing(opts: UseLiveListingOptions): LiveListing {
  void opts
  return useMemo(
    () => ({
      state: null,
      paused: false,
      pause: noop,
      resume: noop,
      recent: [],
      highlighted: EMPTY,
    }),
    [],
  )
}

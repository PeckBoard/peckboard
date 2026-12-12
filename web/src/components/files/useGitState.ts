import { useMemo } from 'react'
import type { GitState, UseGitStateOptions } from './types'

const noop = () => {}
const resolved = () => Promise.resolve(true)
const noMain = () => null

/**
 * Repos, worktrees and git counts of the folder. Card 4 stub: no trees,
 * `refresh` resolves `true`, `mainTreeOf` returns `null`, `onTreeInvalid`
 * does nothing. Card 6 implements it.
 */
export function useGitState(opts: UseGitStateOptions): GitState {
  void opts
  return useMemo(
    () => ({ trees: null, refresh: resolved, mainTreeOf: noMain, onTreeInvalid: noop }),
    [],
  )
}

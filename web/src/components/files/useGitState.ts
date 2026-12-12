import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  isFilesError,
  listTrees,
  statEntry,
  type RepoRow,
  type TreesResponse,
  type WorktreeRow,
} from '../../lib/folderFiles'
import { parentPath } from '../../lib/filesUtil'
import type { GitState, SwitchTreeOptions, UseGitStateOptions } from './types'

// ── Pure helpers over the `trees` roster ────────────────────────────────────

export interface TreeHit {
  repo: RepoRow
  row: WorktreeRow
}

/** The repo and worktree row of a folder-relative tree path, or `null`. */
export function findTree(trees: TreesResponse | null, tree: string): TreeHit | null {
  if (!trees) return null
  for (const repo of trees.repos) {
    const row = repo.worktrees.find((w) => w.path === tree)
    if (row) return { repo, row }
  }
  return null
}

/** Main worktree of `tree`'s repo in `trees`, or `null`. */
export function mainTreeIn(trees: TreesResponse | null, tree: string): string | null {
  const hit = findTree(trees, tree)
  return hit?.repo.worktrees.find((w) => w.main)?.path ?? null
}

/** Short commit id for display. */
export function shortHead(head: string | null): string {
  return head ? head.slice(0, 7) : ''
}

/** Branch name, `detached 1a2b3c4` for a detached HEAD, else the directory. */
export function branchLabel(row: WorktreeRow): string {
  if (row.branch) return row.branch
  if (row.head) return `detached ${shortHead(row.head)}`
  return row.path.split('/').pop() || 'folder root'
}

/** `repo / branch` for a nested repo, `branch` for the folder's own repo. */
export function treeLabel(hit: TreeHit): string {
  const b = branchLabel(hit.row)
  return hit.repo.path ? `${hit.repo.name} / ${b}` : b
}

/** `3 changes`, `1 change`, `clean`; `null` when the count is unknown. */
export function changesLabel(n: number | null): string | null {
  if (n === null) return null
  return n === 0 ? 'clean' : `${n} change${n === 1 ? '' : 's'}`
}

/** Plain label for a worktree state other than `ok`. */
export function stateLabel(row: WorktreeRow): string | null {
  switch (row.state) {
    case 'unborn':
      return 'No commits yet'
    case 'missing':
      return 'Missing'
    case 'timeout':
      return 'Timed out'
    case 'unavailable':
      return 'Git unavailable'
    default:
      return null
  }
}

/**
 * `dir` if it is a directory in `tree`, else its nearest existing parent
 * (`""` at worst). A failure other than "not found" keeps `dir` and leaves the
 * fallback to the listing.
 */
export async function nearestDirIn(folderId: string, tree: string, dir: string): Promise<string> {
  let p = dir
  while (p) {
    try {
      const st = await statEntry(folderId, tree, p)
      if (st.entry.kind === 'dir') return p
    } catch (e) {
      if (!isFilesError(e, 'not_found')) return dir
    }
    p = parentPath(p)
  }
  return ''
}

/**
 * The repo a tree that is no longer in the roster most likely belonged to,
 * judged by where it sits: inside one of a repo's checkouts (for example
 * `<repo>/.peckboard/worktrees/x`, longest checkout path wins), else next to
 * one of a repo's linked worktrees, else the repo at the folder root. Used
 * only when no roster was loaded before the tree vanished.
 */
export function repoByPlace(trees: TreesResponse, tree: string): RepoRow | null {
  const parent = parentPath(tree)
  let best: RepoRow | null = null
  let bestScore = 0
  for (const repo of trees.repos) {
    for (const w of repo.worktrees) {
      let score = 0
      if (w.path && tree.startsWith(`${w.path}/`)) score = 3 + w.path.length
      else if (!w.main && w.path !== tree && parentPath(w.path) === parent) score = 2
      else if (w.path === '') score = 1
      if (score > bestScore) {
        best = repo
        bestScore = score
      }
    }
  }
  return best
}

export interface SwitchKeepingDir {
  folderId: string
  /** Target tree. */
  tree: string
  /** Directory shown now (tree-relative). */
  dir: string
  /** Display label of the target tree. */
  label: string
  onSwitchTree: (tree: string, opts?: SwitchTreeOptions) => void
  notify: (message: string) => void
  /** False once the switch is stale (a newer switch or navigation, or the
   *  page is gone); it then does nothing. */
  stillWanted: () => boolean
  replace?: boolean
  /** Toast shown when the directory exists in the target (default: "Now showing …"). */
  message?: string
}

/** Switch worktree, keeping the directory when it exists there and falling
 *  back to its nearest existing parent with a toast otherwise. Resolves
 *  `true` when the switch was applied. */
export async function switchTreeKeepingDir(o: SwitchKeepingDir): Promise<boolean> {
  const target = await nearestDirIn(o.folderId, o.tree, o.dir)
  if (!o.stillWanted()) return false
  o.onSwitchTree(o.tree, { dir: target, replace: o.replace })
  if (target !== o.dir) {
    const where = target ? `“${target}”` : 'the top folder'
    o.notify(`“${o.dir}” isn’t in ${o.label}, so you’re in ${where} instead.`)
  } else {
    o.notify(o.message ?? `Now showing ${o.label}`)
  }
  return true
}

// ── Views refreshed by `refresh()` (the open Changed / Compare list) ────────

type ViewRefresher = { current: () => Promise<boolean> }

/** Open views per folder (one file browser per folder is on screen). */
const gitViews = new Map<string, Set<ViewRefresher>>()

function viewsOf(folderId: string): Set<ViewRefresher> {
  let set = gitViews.get(folderId)
  if (!set) {
    set = new Set()
    gitViews.set(folderId, set)
  }
  return set
}

/** Register a view whose data `git.refresh()` must reload as well. `load`
 *  resolves `false` when its request failed. */
export function useGitViewRefresher(folderId: string, load: () => Promise<boolean>): void {
  const ref = useRef<ViewRefresher>({ current: load })
  useEffect(() => {
    ref.current.current = load
  }, [load])
  useEffect(() => {
    const views = viewsOf(folderId)
    const entry = ref.current
    views.add(entry)
    return () => {
      views.delete(entry)
    }
  }, [folderId])
}

// ── The hook ──────────────────────────────────────────────────────────────────────

/** A worktree switch asked for by the switcher or the banner. */
export interface SwitchRequest {
  tree: string
  /** Directory shown now; kept when it exists in `tree`. */
  dir: string
  /** Display label of the target tree. */
  label: string
  message?: string
}

/** Card 4's `UseGitStateOptions` plus two optional page operations. */
export interface FilesGitOptions extends UseGitStateOptions {
  /** Reload the shown listings (used when `onTreeInvalid` finds the tree
   *  still usable, so the page leaves its "Worktree Not Found" state). */
  refetchAll?: () => Promise<boolean>
  /** Close the desktop preview pane; called after every applied switch. */
  closePreview?: () => void
}

/** Card 4's `GitState` plus what card 6's own components use. */
export interface FilesGitState extends GitState {
  /** The roster has never loaded and the last attempt failed. */
  failed: boolean
  /** Load the roster again now (after `failed`). */
  retry(): void
  /** Switch tree keeping the directory (nearest existing parent otherwise).
   *  Dropped when a newer switch or navigation happened meanwhile, or the
   *  page is gone. */
  switchTo(r: SwitchRequest): Promise<void>
}

/** Delays between automatic retries of a failed first roster load. */
const RETRY_MS = [2000, 5000, 15000]

const here = () => window.location.pathname + window.location.search

/**
 * Repos, worktrees and git counts of the folder (`GET .../trees`).
 *
 *  - `trees` loads on mount and after every tree switch; a failed load is
 *    retried after 2, 5 and 15 s, and `failed` / `retry()` let the switcher
 *    offer a manual retry meanwhile.
 *  - `refresh()` reloads the roster and every registered changed / compare
 *    view; `false` if any of those requests failed.
 *  - `mainTreeOf(tree)` is the main checkout of the tree's repo.
 *  - `onTreeInvalid()` (a listing answered `invalid_tree`) re-runs discovery
 *    (`refresh=1`). If the selected tree is gone or `missing`, it toasts and
 *    switches to the main checkout of the repo it belonged to (taken from the
 *    roster held BEFORE the refresh, so a tree that vanished from the roster
 *    still finds its repo; without one, from where the tree sits), or to the
 *    folder root when that repo is gone too. If the tree is still usable it
 *    reloads the listings instead.
 *  - Every switch (`switchTo`, `onTreeInvalid`) takes a new switch token and
 *    remembers the address it started from. Its result is applied only if it
 *    is still the newest switch, the page is still mounted and the address
 *    has not changed meanwhile, so a slow answer never rewrites the address
 *    after the user moved on.
 */
export function useGitState({
  folderId,
  tree,
  onSwitchTree,
  notify,
  refetchAll,
  closePreview,
}: FilesGitOptions): FilesGitState {
  const [trees, setTrees] = useState<TreesResponse | null>(null)
  const [failed, setFailed] = useState(false)
  const [retryTick, setRetryTick] = useState(0)
  const latest = useRef({ tree, trees, onSwitchTree, notify, refetchAll, closePreview })
  useEffect(() => {
    latest.current = { ...latest.current, tree, onSwitchTree, notify, refetchAll, closePreview }
  })
  const seq = useRef(0)
  const json = useRef('')
  const alive = useRef(false)
  const switchToken = useRef(0)
  useEffect(() => {
    alive.current = true
    return () => {
      alive.current = false
    }
  }, [])

  /** Start a switch: the returned check is true only while this is the
   *  newest switch, the page is mounted and the address is unchanged. */
  const begin = useCallback(() => {
    const n = ++switchToken.current
    const at = here()
    return () => alive.current && n === switchToken.current && here() === at
  }, [])

  /** Apply roster response `n` unless a newer request was made since. */
  const apply = useCallback((n: number, t: TreesResponse) => {
    if (n !== seq.current || !alive.current) return
    setFailed(false)
    const text = JSON.stringify(t)
    if (text === json.current) return
    json.current = text
    latest.current.trees = t
    setTrees(t)
  }, [])

  /** Fetch and apply the roster; the response (even a superseded one) or
   *  `null` on failure. */
  const loadTrees = useCallback(
    (refresh: boolean): Promise<TreesResponse | null> => {
      const n = ++seq.current
      return listTrees(folderId, refresh).then(
        (t) => {
          apply(n, t)
          return t
        },
        () => null,
      )
    },
    [folderId, apply],
  )

  // First load and every tree change; a failure is retried with backoff.
  useEffect(() => {
    let cancelled = false
    let timer: number | undefined
    let attempt = 0
    const run = () => {
      const n = ++seq.current
      listTrees(folderId).then(
        (t) => {
          if (!cancelled) apply(n, t)
        },
        () => {
          if (cancelled) return
          if (latest.current.trees === null) setFailed(true)
          const delay = RETRY_MS[attempt++]
          if (delay !== undefined) timer = window.setTimeout(run, delay)
        },
      )
    }
    run()
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [folderId, apply, tree, retryTick])

  const retry = useCallback(() => {
    setFailed(false)
    setRetryTick((t) => t + 1)
  }, [])

  const refresh = useCallback(async (): Promise<boolean> => {
    const results = await Promise.all([
      loadTrees(false).then((t) => t !== null),
      ...[...viewsOf(folderId)].map((v) => v.current().catch(() => false)),
    ])
    return results.every(Boolean)
  }, [loadTrees, folderId])

  const switchTo = useCallback(
    async (r: SwitchRequest): Promise<void> => {
      const stillWanted = begin()
      const done = await switchTreeKeepingDir({
        folderId,
        tree: r.tree,
        dir: r.dir,
        label: r.label,
        message: r.message,
        onSwitchTree: (t, o) => latest.current.onSwitchTree(t, o),
        notify: (m) => latest.current.notify(m),
        stillWanted,
      })
      if (done) latest.current.closePreview?.()
    },
    [folderId, begin],
  )

  const recovering = useRef<string | null>(null)
  const onTreeInvalid = useCallback(() => {
    const cur = latest.current.tree
    if (cur === '' || recovering.current === cur) return
    recovering.current = cur
    const stillWanted = begin()
    const before = latest.current.trees
    const repoBefore = findTree(before, cur)?.repo.path ?? null
    void (async () => {
      try {
        const after = await loadTrees(true)
        if (!stillWanted()) return
        const l = latest.current
        let target = ''
        let label = 'the folder root'
        if (after) {
          const hit = findTree(after, cur)
          if (hit && hit.row.state !== 'missing') {
            // Still there (e.g. created within discovery's cache window):
            // no switch, but leave the "Worktree Not Found" state.
            void l.refetchAll?.()
            return
          }
          const repoPath =
            repoBefore ?? hit?.repo.path ?? (before ? null : repoByPlace(after, cur)?.path) ?? null
          const repo = after.repos.find((r) => r.path === repoPath)
          const main = repo?.worktrees.find((w) => w.main && w.state !== 'missing')
          if (repo && main && main.path !== cur) {
            target = main.path
            label = treeLabel({ repo, row: main })
          }
        } else {
          // The refresh itself failed. The listing already answered
          // `invalid_tree`, so this is not a transient failure: fall back
          // using the roster held before.
          const main = mainTreeIn(before, cur)
          const hit = main !== null ? findTree(before, main) : null
          if (hit && main !== cur) {
            target = hit.row.path
            label = treeLabel(hit)
          }
        }
        l.notify(`This worktree is no longer there. Showing ${label}.`)
        l.onSwitchTree(target, { replace: true })
        l.closePreview?.()
      } finally {
        if (recovering.current === cur) recovering.current = null
      }
    })()
  }, [loadTrees, begin])

  return useMemo(
    () => ({
      trees,
      refresh,
      mainTreeOf: (t: string) => mainTreeIn(trees, t),
      onTreeInvalid,
      failed: failed && trees === null,
      retry,
      switchTo,
    }),
    [trees, refresh, onTreeInvalid, failed, retry, switchTo],
  )
}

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
  /** False once a newer switch was asked for; the old one then does nothing. */
  stillWanted?: () => boolean
  replace?: boolean
  /** Toast shown when the directory exists in the target (default: "Now showing …"). */
  message?: string
}

/** Switch worktree, keeping the directory when it exists there and falling
 *  back to its nearest existing parent with a toast otherwise. */
export async function switchTreeKeepingDir(o: SwitchKeepingDir): Promise<void> {
  const target = await nearestDirIn(o.folderId, o.tree, o.dir)
  if (o.stillWanted && !o.stillWanted()) return
  o.onSwitchTree(o.tree, { dir: target, replace: o.replace })
  if (target !== o.dir) {
    const where = target ? `“${target}”` : 'the top folder'
    o.notify(`“${o.dir}” isn’t in ${o.label}, so you’re in ${where} instead.`)
  } else {
    o.notify(o.message ?? `Now showing ${o.label}`)
  }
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

/**
 * Repos, worktrees and git counts of the folder (`GET .../trees`).
 *
 *  - `trees` loads on mount and after every tree switch.
 *  - `refresh()` reloads the roster and every registered changed / compare
 *    view; `false` if any of those requests failed.
 *  - `mainTreeOf(tree)` is the main checkout of the tree's repo.
 *  - `onTreeInvalid()` (a listing answered `invalid_tree`) re-runs discovery
 *    (`refresh=1`). If the selected tree is gone or `missing`, it toasts and
 *    switches to the main checkout of the repo it belonged to (taken from the
 *    roster held BEFORE the refresh, so a tree that vanished from the roster
 *    still finds its repo), or to the folder root when that repo is gone too.
 */
export function useGitState({
  folderId,
  tree,
  onSwitchTree,
  notify,
}: UseGitStateOptions): GitState {
  const [trees, setTrees] = useState<TreesResponse | null>(null)
  const latest = useRef({ tree, trees, onSwitchTree, notify })
  useEffect(() => {
    latest.current = { ...latest.current, tree, onSwitchTree, notify }
  })
  const seq = useRef(0)
  const json = useRef('')

  /** Apply roster response `n` unless a newer request was made since. */
  const apply = useCallback((n: number, t: TreesResponse) => {
    if (n !== seq.current) return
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

  useEffect(() => {
    const n = ++seq.current
    listTrees(folderId).then(
      (t) => apply(n, t),
      () => {},
    )
  }, [folderId, apply, tree])

  const refresh = useCallback(async (): Promise<boolean> => {
    const results = await Promise.all([
      loadTrees(false).then((t) => t !== null),
      ...[...viewsOf(folderId)].map((v) => v.current().catch(() => false)),
    ])
    return results.every(Boolean)
  }, [loadTrees, folderId])

  const recovering = useRef<string | null>(null)
  const onTreeInvalid = useCallback(() => {
    const cur = latest.current.tree
    if (cur === '' || recovering.current === cur) return
    recovering.current = cur
    const before = latest.current.trees
    const repoBefore = findTree(before, cur)?.repo.path ?? null
    void (async () => {
      try {
        const after = await loadTrees(true)
        const l = latest.current
        if (l.tree !== cur) return
        let target = ''
        let label = 'the folder root'
        if (after) {
          const hit = findTree(after, cur)
          if (hit && hit.row.state !== 'missing') return
          const repoPath = repoBefore ?? hit?.repo.path ?? null
          const repo = after.repos.find((r) => r.path === repoPath)
          const main = repo?.worktrees.find((w) => w.main && w.state !== 'missing')
          if (repo && main && main.path !== cur) {
            target = main.path
            label = treeLabel({ repo, row: main })
          }
        } else {
          const main = mainTreeIn(before, cur)
          const hit = main !== null ? findTree(before, main) : null
          if (hit && main !== cur) {
            target = hit.row.path
            label = treeLabel(hit)
          }
        }
        l.notify(`This worktree is no longer there. Showing ${label}.`)
        l.onSwitchTree(target, { replace: true })
      } finally {
        recovering.current = null
      }
    })()
  }, [loadTrees])

  return useMemo(
    () => ({
      trees,
      refresh,
      mainTreeOf: (t: string) => mainTreeIn(trees, t),
      onTreeInvalid,
    }),
    [trees, refresh, onTreeInvalid],
  )
}

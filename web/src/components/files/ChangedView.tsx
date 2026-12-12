import { useCallback, useEffect, useRef, useState } from 'react'
import EmptyState from '../EmptyState'
import {
  isFilesError,
  listChanges,
  statEntry,
  type ChangeStatus,
  type ChangedFile,
  type ChangesResponse,
} from '../../lib/folderFiles'
import { baseName, parentPath } from '../../lib/filesUtil'
import { FileGlyph, Icon } from './FilesIcons'
import { GitIcon } from './WorktreeSwitcher'
import { branchLabel, findTree, mainTreeIn, useGitViewRefresher } from './useGitState'
import type { ChangedViewProps, GitSlotProps } from './types'

/**
 * Git views of the file browser:
 *
 *  - `ChangedView` (default): "Changed by Git" (`changes?tree`) or "Compare
 *    With Main" (`changes?tree&base=<main tree>`), shown in place of the
 *    directory (`?view=changed|compare`). Deleted files are greyed and not
 *    openable; renames read "old → new"; `available:false` shows the reason.
 *    `git.refresh()` reloads the open list too.
 *  - `ChangedQuickAccess`: the "Changed by Git" row in Quick Access.
 *  - `CompareWithMainButton`: the command-bar button (linked worktrees).
 *  - `GitStatusSummary`: "branch · N changes" in the status bar.
 */

const LETTER: Record<ChangeStatus, string> = {
  modified: 'M',
  added: 'A',
  untracked: 'U',
  renamed: 'R',
  deleted: 'D',
  conflicted: 'C',
}

const CHANGED_TITLE: Record<ChangeStatus, string> = {
  modified: 'Modified',
  added: 'Added, not committed yet',
  untracked: 'New, not tracked by Git yet',
  renamed: 'Renamed',
  deleted: 'Deleted',
  conflicted: 'Merge conflict',
}

const COMPARE_TITLE: Record<ChangeStatus, string> = {
  modified: 'Changed compared with main',
  added: 'Only in this worktree',
  untracked: 'Only in this worktree',
  renamed: 'Renamed compared with main',
  deleted: 'Deleted here, only in main',
  conflicted: 'Merge conflict',
}

interface Loaded {
  key: string
  data?: ChangesResponse
  error?: string
  /** The request answered 404 `invalid_tree`. */
  invalid?: boolean
}

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e)
}

export default function ChangedView(props: ChangedViewProps) {
  const { folderId, tree, git, section, onShowSection, onOpenFile, onNavigate, notify } = props
  const trees = git.trees
  const hit = findTree(trees, tree)
  const mainPath = mainTreeIn(trees, tree)
  const main = mainPath !== null ? findTree(trees, mainPath) : null
  const compare = section === 'compare'
  const blocked: 'loading' | 'nogit' | 'main' | null = !trees
    ? 'loading'
    : !hit
      ? 'nogit'
      : compare && hit.row.main
        ? 'main'
        : null
  // Every discovered repo has a main row, so `mainPath` is set whenever
  // compare is not `blocked`. (The template literal tells the React Compiler
  // that `base` is a primitive, so `run` below stays memoized.)
  const base = compare && mainPath !== null ? `${mainPath}` : undefined
  const key = `${tree}\n${section}\n${base ?? ''}`

  const [loaded, setLoaded] = useState<Loaded | null>(null)
  const [busy, setBusy] = useState(false)
  const seq = useRef(0)
  const onTreeInvalid = git.onTreeInvalid

  // One request for the current key; `null` while it cannot run yet.
  const run = useCallback((): Promise<Loaded | null> => {
    if (blocked || (compare && base === undefined)) return Promise.resolve(null)
    return listChanges(folderId, tree, base).then(
      (data): Loaded => ({ key, data }),
      (e: unknown): Loaded => ({
        key,
        error: errorText(e),
        invalid: isFilesError(e, 'invalid_tree'),
      }),
    )
  }, [blocked, folderId, tree, compare, base, key])

  useEffect(() => {
    const n = ++seq.current
    void run().then((r) => {
      if (!r || n !== seq.current) return
      setLoaded(r)
      if (r.invalid) onTreeInvalid()
    })
  }, [run, onTreeInvalid])

  /** Reload (Refresh button, `git.refresh()`); `false` when the request failed. */
  const load = useCallback(async (): Promise<boolean> => {
    const n = ++seq.current
    const r = await run()
    if (!r) return true
    if (n === seq.current) {
      setLoaded(r)
      if (r.invalid) onTreeInvalid()
    }
    return !r.error
  }, [run, onTreeInvalid])
  useGitViewRefresher(folderId, load)

  const refreshNow = () => {
    setBusy(true)
    void load().finally(() => setBusy(false))
  }

  const openFile = async (f: ChangedFile) => {
    try {
      const st = await statEntry(folderId, tree, f.path)
      if (st.entry.kind !== 'file') {
        notify(`“${baseName(f.path)}” cannot be opened`)
        return
      }
      onOpenFile({ tree, path: f.path, entry: st.entry })
    } catch (e) {
      notify(
        isFilesError(e, 'not_found')
          ? `“${baseName(f.path)}” is no longer there`
          : `Could not open “${baseName(f.path)}”`,
      )
    }
  }

  const title = compare ? 'Compare With Main' : 'Changed by Git'
  const back = () => onShowSection(null)

  if (blocked === 'nogit') {
    return (
      <div className="fb-empty">
        <EmptyState
          testId="files-changed-unavailable"
          title="Git Is Not Available Here"
          body="This folder is not a Git checkout, so there are no Git changes to show."
          actionLabel="Show Files"
          onAction={back}
        />
      </div>
    )
  }
  if (blocked === 'main') {
    return (
      <div className="fb-empty">
        <EmptyState
          testId="files-compare-main-only"
          title="This Is the Main Checkout"
          body="Compare With Main works on linked worktrees. Pick one from the worktree button first."
          actionLabel="Show Files"
          onAction={back}
        />
      </div>
    )
  }

  const cur = loaded && loaded.key === key ? loaded : null
  if (!cur) {
    return (
      <div
        className="fbg-changes-loading"
        role="status"
        aria-label={`Loading ${title}`}
        data-testid="files-changed-loading"
      >
        {Array.from({ length: 6 }, (_, i) => (
          <span key={i} className="fbg-skel-row" />
        ))}
      </div>
    )
  }

  const refreshBtn = (
    <button
      type="button"
      className="fb-btn fb-btn-sm"
      onClick={refreshNow}
      disabled={busy}
      data-testid="files-changed-refresh"
    >
      <Icon name="refresh" />
      Refresh
    </button>
  )

  if (cur.error && !cur.data) {
    return (
      <div className="fb-empty">
        <EmptyState
          testId="files-changed-error"
          title={`Could Not Load ${title}`}
          body={cur.error}
          actionLabel="Retry"
          onAction={refreshNow}
          actionTestId="files-changed-retry"
        />
      </div>
    )
  }
  const data = cur.data as ChangesResponse
  const branch = hit ? branchLabel(hit.row) : ''
  const mainBranch = main ? branchLabel(main.row) : 'main'

  if (!data.available) {
    return (
      <div className="fb-empty">
        <EmptyState
          testId="files-changed-not-available"
          title={compare ? 'Cannot Compare Right Now' : 'Git Changes Are Not Available'}
          body={data.reason ?? 'Git could not report changes for this worktree.'}
        >
          <div className="fb-empty-acts">
            {refreshBtn}
            <button type="button" className="fb-btn fb-btn-sm" onClick={back}>
              Show Files
            </button>
          </div>
        </EmptyState>
      </div>
    )
  }

  const files = data.files
  const titles = compare ? COMPARE_TITLE : CHANGED_TITLE

  return (
    <div className="fbg-changes" data-testid="files-changed-view" data-section={section}>
      <div className="fb-list-meta" data-testid="files-changed-meta">
        <span className="fbg-meta-ic">
          <GitIcon name={compare ? 'compare' : 'git'} />
        </span>
        <span>
          <b>
            {files.length} file{files.length === 1 ? '' : 's'}
          </b>{' '}
          {compare ? (
            <>
              in <code className="fbg-code">{branch}</code> differ from{' '}
              <code className="fbg-code">{mainBranch}</code>
            </>
          ) : (
            <>
              changed in <code className="fbg-code">{branch}</code>
            </>
          )}
          {data.truncated && ' (first 5,000 only)'}
        </span>
        <span className="fb-sp" />
        {cur.error && <span className="fbg-meta-err">Could not refresh</span>}
        {refreshBtn}
      </div>
      {files.length === 0 ? (
        <div className="fb-empty">
          <EmptyState
            testId="files-changed-empty"
            title={compare ? 'No Differences' : 'No Changes'}
            body={
              compare
                ? `${branch} has the same files as ${mainBranch}.`
                : `Everything in ${branch} matches its last commit.`
            }
          />
        </div>
      ) : (
        <ul className="fbg-chg-list" aria-label={title} data-testid="files-changed-list">
          {files.map((f) => {
            const deleted = f.status === 'deleted'
            const dir = parentPath(f.path)
            return (
              <li
                key={`${f.status}:${f.old_path ?? ''}:${f.path}`}
                className={`fbg-chg-row${deleted ? ' fbg-deleted' : ''}`}
                data-testid={`files-changed-row-${f.path}`}
                data-status={f.status}
              >
                <button
                  type="button"
                  className="fbg-chg-main"
                  aria-disabled={deleted || undefined}
                  title={deleted ? `${f.path}: ${titles.deleted}` : `Open ${f.path}`}
                  onClick={() =>
                    deleted
                      ? notify(
                          compare
                            ? `“${baseName(f.path)}” is only in ${mainBranch}`
                            : `“${baseName(f.path)}” was deleted, so it cannot be opened`,
                        )
                      : void openFile(f)
                  }
                >
                  <span
                    className={`fb-gm fb-git-${f.status} fbg-gm-${f.status}`}
                    title={titles[f.status]}
                    aria-hidden="true"
                  >
                    {LETTER[f.status]}
                  </span>
                  <span className="fbg-ri">
                    <FileGlyph entry={{ name: baseName(f.path), class_hint: null }} />
                  </span>
                  <span className="fbg-chg-name">
                    {f.status === 'renamed' && f.old_path ? (
                      <>
                        <span className="fbg-old">{f.old_path}</span>
                        <span className="fbg-arrow" aria-hidden="true">
                          {' → '}
                        </span>
                        <span className="sr-only"> renamed to </span>
                        <span>{f.path}</span>
                      </>
                    ) : (
                      <>
                        <span className="fbg-fname">{baseName(f.path)}</span>
                        {dir && <span className="fbg-fdir">{dir}</span>}
                      </>
                    )}
                  </span>
                  <span className="fbg-chg-status">{titles[f.status]}</span>
                </button>
                {deleted ? (
                  <span className="fbg-chg-gap" aria-hidden="true" />
                ) : (
                  <button
                    type="button"
                    className="fb-iconbtn fb-sm"
                    onClick={() => onNavigate(dir, { select: f.path })}
                    aria-label={`Show ${f.path} in its folder`}
                    title="Show in folder"
                  >
                    <Icon name="folderline" />
                  </button>
                )}
              </li>
            )
          })}
        </ul>
      )}
    </div>
  )
}

/** "Changed by Git" in Quick Access, with the current worktree's count. */
export function ChangedQuickAccess({ git, tree, section, onShowSection }: GitSlotProps) {
  const hit = findTree(git.trees, tree)
  if (!hit) return null
  const active = section === 'changed'
  const n = hit.row.state === 'ok' ? hit.row.changes : null
  return (
    <button
      type="button"
      className={`fb-nav-item${active ? ' fb-active' : ''}`}
      aria-current={active ? 'page' : undefined}
      onClick={() => onShowSection('changed')}
      data-testid="files-quick-changed"
    >
      <span className="fb-ni">
        <GitIcon name="git" />
      </span>
      <span className="fb-nl">Changed by Git</span>
      {n ? (
        <span className="fbg-qa-count" data-testid="files-quick-changed-count">
          {n}
        </span>
      ) : null}
    </button>
  )
}

/** "Compare With Main" in the command bar; enabled on linked worktrees. */
export function CompareWithMainButton({ git, tree, section, onShowSection }: GitSlotProps) {
  const hit = findTree(git.trees, tree)
  if (!hit) return null
  const on = section === 'compare'
  const isMain = hit.row.main
  return (
    <button
      type="button"
      className="fb-cmd fbg-cmp"
      aria-pressed={on}
      aria-disabled={isMain || undefined}
      title={
        isMain
          ? 'Compare With Main: switch to a linked worktree first'
          : on
            ? 'Show all files again'
            : `Show only files in ${branchLabel(hit.row)} that differ from main`
      }
      onClick={() => {
        if (isMain) return
        onShowSection(on ? null : 'compare')
      }}
      data-testid="files-compare"
    >
      <GitIcon name="compare" />
      <span className="fb-cmd-label fbg-cmp-label">Compare With Main</span>
    </button>
  )
}

/** "branch · N changes" in the status bar. */
export function GitStatusSummary({ git, tree }: GitSlotProps) {
  const hit = findTree(git.trees, tree)
  if (!hit) return null
  const row = hit.row
  let tail: string
  if (row.state === 'ok')
    tail =
      row.changes === null
        ? 'changes unknown'
        : row.changes === 0
          ? 'clean'
          : `${row.changes} change${row.changes === 1 ? '' : 's'}`
  else if (row.state === 'unborn') tail = 'no commits yet'
  else if (row.state === 'timeout') tail = 'Git timed out'
  else if (row.state === 'missing') tail = 'missing'
  else tail = 'Git unavailable'
  return (
    <span
      className="fbg-sb"
      data-testid="files-git-summary"
      title={`Worktree ${row.path || '(folder root)'}`}
    >
      <GitIcon name="branch" />
      <span className="fbg-sb-branch">{branchLabel(row)}</span>
      <span aria-hidden="true">·</span>
      <span>{tail}</span>
    </span>
  )
}

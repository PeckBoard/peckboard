import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { useMediaQuery } from '../../hooks/useMediaQuery'
import type { RepoRow, TreesResponse, WorktreeRow } from '../../lib/folderFiles'
import { formatModified, formatStamp } from '../../lib/filesUtil'
import { Icon } from './FilesIcons'
import {
  branchLabel,
  changesLabel,
  findTree,
  shortHead,
  stateLabel,
  switchTreeKeepingDir,
  treeLabel,
} from './useGitState'
import type { WorktreeSwitcherProps } from './types'
import '../../styles/file-browser-git.css'

const GIT_ICONS = {
  branch: (
    <>
      <circle cx="6" cy="5" r="2" />
      <circle cx="6" cy="19" r="2" />
      <circle cx="18" cy="7" r="2" />
      <path d="M6 7v10M18 9c0 4-6 3-11 8" />
    </>
  ),
  git: (
    <>
      <circle cx="6" cy="6" r="2.2" />
      <circle cx="6" cy="18" r="2.2" />
      <circle cx="18" cy="9" r="2.2" />
      <path d="M6 8.2v7.6M18 11.2c0 3-3 3.8-6 3.8H8" />
    </>
  ),
  compare: (
    <>
      <circle cx="18" cy="18" r="2.5" />
      <circle cx="6" cy="6" r="2.5" />
      <path d="M13 6h3a2 2 0 0 1 2 2v7.5M11 18H8a2 2 0 0 1-2-2V8.5" />
      <path d="M15.5 8.5L13 6l2.5-2.5M8.5 15.5L11 18l-2.5 2.5" />
    </>
  ),
  session: <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />,
  card: (
    <>
      <rect x="3" y="3" width="7" height="18" rx="1" />
      <rect x="14" y="3" width="7" height="11" rx="1" />
    </>
  ),
  check: <path d="M5 12.5l4.5 4.5L19 7" />,
  folder: <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />,
}

export type GitIconName = keyof typeof GIT_ICONS

/** Git stroke icons from the mockup (branch, git, compare, card, session, …). */
export function GitIcon({ name, className }: { name: GitIconName; className?: string }) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.8}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={className}
      aria-hidden="true"
      focusable="false"
    >
      {GIT_ICONS[name]}
    </svg>
  )
}

/** One row of the list: a worktree, or the folder root when it is not a repo. */
interface Option {
  key: string
  /** Folder-relative tree path (`""` = folder root). */
  path: string
  repo: RepoRow | null
  row: WorktreeRow | null
  label: string
  disabled: boolean
  /** Lower-cased text the filter matches. */
  search: string
}

interface Group {
  id: string
  name: string
  path: string
  count: string
  options: Option[]
}

function ownerOf(row: WorktreeRow): { kind: 'card' | 'session'; name: string } | null {
  if (row.card_title) return { kind: 'card', name: row.card_title }
  if (row.session_name) return { kind: 'session', name: row.session_name }
  return null
}

function buildGroups(trees: TreesResponse): Group[] {
  const groups: Group[] = []
  if (!trees.root_is_repo) {
    groups.push({
      id: 'root',
      name: 'Folder',
      path: '(folder root)',
      count: 'Not a Git checkout',
      options: [
        {
          key: 'root',
          path: '',
          repo: null,
          row: null,
          label: 'Folder root',
          disabled: false,
          search: 'folder root',
        },
      ],
    })
  }
  for (const repo of trees.repos) {
    const rows = [...repo.worktrees].sort((a, b) => Number(b.main) - Number(a.main))
    const linked = rows.filter((w) => !w.main).length
    groups.push({
      id: `r:${repo.path}`,
      name: repo.name,
      path: repo.path || '(folder root)',
      count: linked
        ? `${linked} linked ${linked === 1 ? 'worktree' : 'worktrees'}`
        : 'No linked worktrees',
      options: rows.map((row) => {
        const owner = ownerOf(row)
        return {
          key: `w:${row.path}`,
          path: row.path,
          repo,
          row,
          label: treeLabel({ repo, row }),
          disabled: row.state === 'missing',
          search: [
            branchLabel(row),
            row.path || '(folder root)',
            owner?.name ?? '',
            repo.name,
            shortHead(row.head),
          ]
            .join('\n')
            .toLowerCase(),
        }
      }),
    })
  }
  return groups
}

/** `text` with the first match of `q` wrapped in `<mark>`. */
function hl(text: string, q: string): ReactNode {
  const i = q ? text.toLowerCase().indexOf(q) : -1
  if (i < 0) return text
  return (
    <>
      {text.slice(0, i)}
      <mark>{text.slice(i, i + q.length)}</mark>
      {text.slice(i + q.length)}
    </>
  )
}

/**
 * Worktree switcher in the header: the current branch (plus "Linked" on a
 * linked worktree) opening a searchable list of the folder's repos and
 * worktrees, grouped by repo, main checkout first. A bottom sheet on phones.
 * Not rendered when the folder holds no repo. The choice lives in
 * `?worktree=` (through `onSwitchTree`); the directory is kept when it exists
 * in the new tree, else its nearest existing parent with a toast.
 */
export default function WorktreeSwitcher({
  git,
  tree,
  folderId,
  directory,
  onSwitchTree,
  notify,
}: WorktreeSwitcherProps) {
  const trees = git.trees
  const [open, setOpen] = useState(false)
  const btnRef = useRef<HTMLButtonElement | null>(null)
  const switchSeq = useRef(0)
  const isPhone = useMediaQuery('(max-width: 768px)')

  if (!trees || trees.repos.length === 0) return null

  const hit = findTree(trees, tree)
  const linked = !!hit && !hit.row.main
  const name = hit ? branchLabel(hit.row) : tree ? tree.split('/').pop() || tree : 'Folder root'
  const repoName = hit && hit.repo.path ? hit.repo.name : null
  const full = hit ? treeLabel(hit) : name
  const what = !hit
    ? tree
      ? 'not a Git checkout'
      : 'folder root, not a Git checkout'
    : linked
      ? `linked worktree at ${hit.row.path}`
      : 'main checkout'

  const close = (refocus: boolean) => {
    setOpen(false)
    if (refocus) btnRef.current?.focus()
  }

  const choose = (o: Option) => {
    close(true)
    if (o.disabled || o.path === tree) return
    const n = ++switchSeq.current
    void switchTreeKeepingDir({
      folderId,
      tree: o.path,
      dir: directory,
      label: o.label,
      onSwitchTree,
      notify,
      stillWanted: () => n === switchSeq.current,
      message: `Now showing ${o.label}${o.row && !o.row.main ? ' (linked worktree)' : ''}`,
    })
  }

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={`fbg-btn${linked ? ' fbg-linked' : ''}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={`Worktree: ${full}, ${what}. Switch worktree`}
        title={`Worktree: ${full} (${what}). Click to switch.`}
        onClick={() => setOpen((o) => !o)}
        onKeyDown={(e) => {
          if (!open && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) {
            e.preventDefault()
            setOpen(true)
          }
        }}
        data-testid="files-worktree-button"
      >
        <GitIcon name={hit ? 'branch' : 'folder'} className="fbg-ic" />
        {repoName && (
          <>
            <span className="fbg-repo">{repoName}</span>
            <span className="fbg-slash">/</span>
          </>
        )}
        <span className="fbg-name" data-testid="files-worktree-name">
          {name}
        </span>
        {linked && <span className="fbg-tag">Linked</span>}
        <Icon name="down" className="fbg-caret" />
      </button>
      {open && (
        <WorktreePopover
          trees={trees}
          tree={tree}
          anchor={btnRef}
          isPhone={isPhone}
          onChoose={choose}
          onClose={close}
        />
      )}
    </>
  )
}

function WorktreePopover({
  trees,
  tree,
  anchor,
  isPhone,
  onChoose,
  onClose,
}: {
  trees: TreesResponse
  tree: string
  anchor: React.RefObject<HTMLButtonElement | null>
  isPhone: boolean
  onChoose: (o: Option) => void
  onClose: (refocus: boolean) => void
}) {
  const baseId = useId().replace(/:/g, '')
  const popRef = useRef<HTMLDivElement | null>(null)
  const listRef = useRef<HTMLDivElement | null>(null)
  const inputRef = useRef<HTMLInputElement | null>(null)
  const [query, setQuery] = useState('')
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null)
  const groups = useMemo(() => buildGroups(trees), [trees])
  const all = useMemo(() => groups.flatMap((g) => g.options), [groups])
  const q = query.trim().toLowerCase()
  const shownGroups = groups
    .map((g) => ({ ...g, options: q ? g.options.filter((o) => o.search.includes(q)) : g.options }))
    .filter((g) => g.options.length > 0)
  const shown = shownGroups.flatMap((g) => g.options)
  const selectable = shown.filter((o) => !o.disabled)
  const [activeKey, setActiveKey] = useState<string | null>(
    () => all.find((o) => o.path === tree && !o.disabled)?.key ?? null,
  )
  const active = selectable.find((o) => o.key === activeKey) ?? selectable[0] ?? null
  const activeIdx = active ? shown.indexOf(active) : -1
  const multi = groups.length > 1
  const outside = trees.repos.reduce((n, r) => n + r.outside_count, 0)
  const repoCount = trees.repos.length
  const worktreeCount = trees.repos.reduce((n, r) => n + r.worktrees.length, 0)

  // Desktop: hang under the trigger, clamped to the viewport. Phones: sheet.
  useLayoutEffect(() => {
    const place = () => {
      const btn = anchor.current
      const pop = popRef.current
      if (!btn || !pop || isPhone) {
        setPos(null)
        return
      }
      const r = btn.getBoundingClientRect()
      const left = Math.max(8, Math.min(r.left, window.innerWidth - pop.offsetWidth - 8))
      setPos((p) =>
        p && p.left === left && p.top === r.bottom + 6 ? p : { left, top: r.bottom + 6 },
      )
    }
    place()
    window.addEventListener('resize', place)
    return () => window.removeEventListener('resize', place)
  }, [anchor, isPhone])

  // Focus the filter once the popover is placed (a `visibility: hidden`
  // element cannot take focus).
  const placed = isPhone || pos !== null
  const focused = useRef(false)
  useEffect(() => {
    if (!placed || focused.current) return
    focused.current = true
    inputRef.current?.focus({ preventScroll: true })
  }, [placed])

  // A click outside the popover (and outside its trigger, which toggles)
  // closes it without moving focus.
  useEffect(() => {
    const onDown = (e: MouseEvent) => {
      const t = e.target as Node | null
      if (!t || popRef.current?.contains(t) || anchor.current?.contains(t)) return
      onClose(false)
    }
    document.addEventListener('mousedown', onDown)
    return () => document.removeEventListener('mousedown', onDown)
  }, [anchor, onClose])

  // Keep the keyboard cursor in view (and its repo heading, for a first row).
  useEffect(() => {
    if (!active) return
    const el = document.getElementById(`${baseId}-o-${activeIdx}`)
    if (!el) return
    const head = el.parentElement?.querySelector('.fbg-group')
    if (head && head.nextElementSibling === el) head.scrollIntoView({ block: 'nearest' })
    el.scrollIntoView({ block: 'nearest' })
  }, [active, activeIdx, baseId])

  const move = (delta: number | 'first' | 'last') => {
    const n = selectable.length
    if (!n) return
    const i = active ? selectable.indexOf(active) : -1
    const next = delta === 'first' ? 0 : delta === 'last' ? n - 1 : (i + delta + n) % n
    setActiveKey(selectable[next].key)
  }

  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault()
      e.stopPropagation()
      onClose(true)
    } else if (e.key === 'ArrowDown') {
      e.preventDefault()
      move(1)
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      move(-1)
    } else if (e.key === 'PageDown' || e.key === 'End') {
      if (e.key === 'End' && e.target === inputRef.current && query) return
      e.preventDefault()
      move('last')
    } else if (e.key === 'PageUp' || e.key === 'Home') {
      if (e.key === 'Home' && e.target === inputRef.current && query) return
      e.preventDefault()
      move('first')
    } else if (e.key === 'Enter' && e.target === inputRef.current) {
      e.preventDefault()
      if (active) onChoose(active)
    }
  }

  const style: React.CSSProperties | undefined = isPhone
    ? undefined
    : pos
      ? { left: pos.left, top: pos.top }
      : { visibility: 'hidden', left: 0, top: 0 }

  const optionRow = (o: Option) => {
    const i = shown.indexOf(o)
    const cur = o.path === tree
    const isActive = o === active
    const row = o.row
    const owner = row ? ownerOf(row) : null
    const st = row ? stateLabel(row) : null
    const chg = row && row.state === 'ok' ? changesLabel(row.changes) : null
    const cls = `fbg-opt${cur ? ' fbg-current' : ''}${isActive ? ' fbg-active' : ''}${o.disabled ? ' fbg-disabled' : ''}`
    return (
      <div
        key={o.key}
        id={`${baseId}-o-${i}`}
        role="option"
        className={cls}
        aria-selected={isActive}
        aria-disabled={o.disabled || undefined}
        title={o.disabled ? 'Its directory is gone, so it cannot be opened' : undefined}
        onMouseDown={(e) => e.preventDefault()}
        onMouseMove={() => !o.disabled && o.key !== activeKey && setActiveKey(o.key)}
        onClick={() => !o.disabled && onChoose(o)}
        data-testid={`files-worktree-option-${o.path || '(root)'}`}
        data-state={row?.state ?? 'plain'}
      >
        <span className={`fbg-oic${row?.main ? ' fbg-main' : ''}`}>
          <GitIcon name={row ? 'branch' : 'folder'} />
        </span>
        <span className="fbg-omain">
          <span className="fbg-l1">
            <span className="fbg-obranch">{hl(row ? branchLabel(row) : o.label, q)}</span>
            {row?.main && <span className="fbg-pill">Main checkout</span>}
            {st && (
              <span
                className={`fbg-pill fbg-state fbg-state-${row?.state}`}
                data-testid="files-worktree-state"
              >
                {st}
              </span>
            )}
            {owner && (
              <span
                className="fbg-owner"
                title={`${owner.kind === 'card' ? 'Card' : 'Session'}: ${owner.name}`}
              >
                <GitIcon name={owner.kind} />
                <span>{hl(owner.name, q)}</span>
              </span>
            )}
          </span>
          <span className="fbg-l2">
            {row && <span className="fbg-opath">{hl(o.path || '(folder root)', q)}</span>}
            {row?.head && (
              <>
                <span className="fbg-dot1" aria-hidden="true">
                  ·
                </span>
                <span className="fbg-sha" title="HEAD commit">
                  {shortHead(row.head)}
                </span>
              </>
            )}
            {row?.last_commit_ms ? (
              <>
                <span aria-hidden="true">·</span>
                <span className="fbg-ago" title={`Last commit ${formatStamp(row.last_commit_ms)}`}>
                  {formatModified(row.last_commit_ms)}
                </span>
              </>
            ) : null}
            {!row && <span>The whole folder, with every repo in it</span>}
          </span>
        </span>
        <span className="fbg-oright">
          {chg && (
            <span
              className={`fbg-chg${row && row.changes ? ' fbg-dirty' : ''}`}
              data-testid="files-worktree-changes"
            >
              {chg}
            </span>
          )}
          <span className="fbg-check">
            {cur && (
              <>
                <GitIcon name="check" />
                <span className="sr-only">Current worktree</span>
              </>
            )}
          </span>
        </span>
      </div>
    )
  }

  return createPortal(
    <>
      {isPhone && <div className="fbg-scrim" onClick={() => onClose(false)} aria-hidden="true" />}
      <div
        ref={popRef}
        className={`fbg-pop${isPhone ? ' fbg-sheet' : ''}`}
        role="dialog"
        aria-label="Switch worktree"
        style={style}
        onKeyDown={onKey}
        onBlur={(e) => {
          const next = e.relatedTarget as Node | null
          if (next && !popRef.current?.contains(next) && !anchor.current?.contains(next)) {
            onClose(false)
          }
        }}
        data-testid="files-worktree-popover"
      >
        <div className="fbg-grab" aria-hidden="true" />
        <div className="fbg-head">
          <h2 className="fbg-title">Worktrees</h2>
          <span className="fbg-count">
            {q
              ? `${shown.length} of ${worktreeCount}`
              : `${worktreeCount} in ${repoCount} ${repoCount === 1 ? 'repo' : 'repos'}`}
          </span>
          <span className="fb-sp" />
          <button
            type="button"
            className="fbg-iconbtn"
            onClick={() => onClose(true)}
            aria-label="Close worktree list"
            title="Close (Esc)"
          >
            <Icon name="x" />
          </button>
        </div>
        <div className="fbg-search">
          <Icon name="search" />
          <input
            ref={inputRef}
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls={`${baseId}-list`}
            aria-activedescendant={active ? `${baseId}-o-${activeIdx}` : undefined}
            aria-autocomplete="list"
            aria-label="Search worktrees by branch, path or owner"
            placeholder="Search worktrees…"
            autoComplete="off"
            spellCheck={false}
            value={query}
            onChange={(e) => {
              setQuery(e.target.value)
              setActiveKey(null)
              if (listRef.current) listRef.current.scrollTop = 0
            }}
            data-testid="files-worktree-search"
          />
        </div>
        <div
          ref={listRef}
          className="fbg-list"
          id={`${baseId}-list`}
          role="listbox"
          aria-label="Worktrees"
          data-testid="files-worktree-list"
        >
          {shown.length === 0 ? (
            <div className="fbg-empty" data-testid="files-worktree-empty">
              <GitIcon name="branch" />
              <b>No worktrees found</b>
              <span>No branch, path or owner contains “{query.trim()}”.</span>
              <button
                type="button"
                className="fb-btn"
                onClick={() => {
                  setQuery('')
                  inputRef.current?.focus()
                }}
              >
                Clear Search
              </button>
            </div>
          ) : (
            shownGroups.map((g, gi) => (
              <div
                key={g.id}
                role="group"
                aria-labelledby={multi ? `${baseId}-g-${gi}` : undefined}
                aria-label={multi ? undefined : g.name}
                data-testid={`files-worktree-group-${g.name}`}
              >
                {multi && (
                  <div className="fbg-group" id={`${baseId}-g-${gi}`}>
                    <span className="fbg-gname">{g.name}</span>
                    <span className="fbg-gpath">{g.path}</span>
                    <span className="fbg-gcount">{g.count}</span>
                  </div>
                )}
                {g.options.map(optionRow)}
              </div>
            ))
          )}
        </div>
        <div className="fbg-foot">
          <span className="fbg-keys">
            <kbd>↑</kbd>
            <kbd>↓</kbd> move · <kbd>Enter</kbd> switch · <kbd>Esc</kbd> close
          </span>
          <span className="fb-sp" />
          {outside > 0 && (
            <span className="fbg-outside" data-testid="files-worktree-outside">
              {outside} {outside === 1 ? 'worktree' : 'worktrees'} outside this folder{' '}
              {outside === 1 ? 'is' : 'are'} not shown
            </span>
          )}
        </div>
      </div>
    </>,
    document.body,
  )
}

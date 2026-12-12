import { MenuButton, type MenuItem } from '../Dropdown'
import type { TreesResponse, WorktreeRow } from '../../lib/folderFiles'
import { formatModified } from '../../lib/filesUtil'
import { Icon } from './FilesIcons'
import {
  branchLabel,
  changesLabel,
  findTree,
  shortHead,
  stateLabel,
  treeLabel,
  type FilesGitState,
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

function ownerText(row: WorktreeRow): string | null {
  if (row.card_title) return `Card: ${row.card_title}`
  if (row.session_name) return `Session: ${row.session_name}`
  return null
}

type Choose = (path: string, label: string, linked: boolean) => void

/**
 * The switcher's rows as shared `MenuItem`s: one group per repo (plus a
 * "Folder" group with a "Folder root" row when the folder root is not a
 * repo), headings only when there is more than one group, main checkout
 * first. Label = branch; hint = changes or a state label; description =
 * "Main checkout" · path · short head · last commit, then the owning card or
 * session on a second line. The filter matches branch, hint, path, owner,
 * repo and short head. `missing` rows are disabled.
 */
function worktreeItems(trees: TreesResponse, tree: string, choose: Choose): MenuItem[] {
  const multi = trees.repos.length + (trees.root_is_repo ? 0 : 1) > 1
  const items: MenuItem[] = []
  if (!trees.root_is_repo) {
    items.push({
      label: 'Folder root',
      hint: 'Not a Git checkout',
      description: 'The whole folder, with every repo in it',
      active: tree === '',
      onSelect: () => choose('', 'the folder root', false),
      searchText: '(folder root)',
      group: multi ? { id: 'root', label: 'Folder' } : undefined,
      testId: 'files-worktree-option-(root)',
    })
  }
  for (const repo of trees.repos) {
    const rows = [...repo.worktrees].sort((a, b) => Number(b.main) - Number(a.main))
    const linked = rows.filter((w) => !w.main).length
    const group = multi
      ? {
          id: `r:${repo.path}`,
          // The path, not just the name: two nested repos may share a name.
          label: repo.path || `${repo.name} (folder root)`,
          tag: linked ? `${linked} linked` : undefined,
        }
      : undefined
    for (const row of rows) {
      const owner = ownerText(row)
      const where = [
        row.main ? 'Main checkout' : null,
        row.path || '(folder root)',
        shortHead(row.head),
        row.last_commit_ms ? `last commit ${formatModified(row.last_commit_ms)}` : null,
      ]
        .filter(Boolean)
        .join(' · ')
      const label = treeLabel({ repo, row })
      items.push({
        label: branchLabel(row),
        hint:
          stateLabel(row) ?? (row.state === 'ok' ? changesLabel(row.changes) : null) ?? undefined,
        description: owner ? `${where}\n${owner}` : where,
        active: row.path === tree,
        disabled: row.state === 'missing',
        onSelect: () => choose(row.path, label, !row.main),
        searchText: [row.path || '(folder root)', owner ?? '', repo.name, shortHead(row.head)].join(
          ' ',
        ),
        group,
        testId: `files-worktree-option-${row.path || '(root)'}`,
      })
    }
  }
  return items
}

/**
 * Worktree switcher in the header: the current branch (plus "Linked" on a
 * linked worktree) opening the shared searchable `MenuButton` listbox of the
 * folder's repos and worktrees. A bottom sheet on phones (CSS on
 * `.fbg-switch-menu`). Not rendered when the folder holds no repo; while the
 * roster cannot be loaded it offers a Retry. The choice lives in `?worktree=`
 * (through `git.switchTo`, which keeps the directory when it exists in the
 * new tree and drops a switch the user has moved on from).
 */
export default function WorktreeSwitcher({
  git,
  tree,
  directory,
}: Omit<WorktreeSwitcherProps, 'git'> & { git: FilesGitState }) {
  const trees = git.trees
  if (!trees) {
    if (!git.failed) return null
    return (
      <button
        type="button"
        className="fbg-btn fbg-retry"
        onClick={git.retry}
        title="The worktree list could not be loaded. Try again."
        data-testid="files-worktree-retry"
      >
        <GitIcon name="branch" className="fbg-ic" />
        <span>Worktrees unavailable</span>
        <span className="fbg-retry-l">Retry</span>
      </button>
    )
  }
  if (trees.repos.length === 0) return null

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

  const choose: Choose = (path, label, isLinked) => {
    if (path === tree) return
    void git.switchTo({
      tree: path,
      dir: directory,
      label,
      message: `Now showing ${label}${isLinked ? ' (linked worktree)' : ''}`,
    })
  }
  const outside = trees.repos.reduce((n, r) => n + r.outside_count, 0)

  return (
    <MenuButton
      items={worktreeItems(trees, tree, choose)}
      searchable
      haspopup="listbox"
      align="left"
      triggerClassName={`fbg-btn${linked ? ' fbg-linked' : ''}`}
      ariaLabel={`Worktree: ${full}, ${what}. Switch worktree`}
      title={`Worktree: ${full} (${what}). Click to switch.`}
      testId="files-worktree-button"
      searchPlaceholder="Filter by branch, path or owner"
      searchTestId="files-worktree-search"
      listLabel="Worktrees"
      minWidth={360}
      popupClassName="fbg-switch-menu"
      footer={
        outside > 0 ? (
          <span data-testid="files-worktree-outside">
            {outside} {outside === 1 ? 'worktree' : 'worktrees'} outside this folder{' '}
            {outside === 1 ? 'is' : 'are'} not shown
          </span>
        ) : undefined
      }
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
    </MenuButton>
  )
}

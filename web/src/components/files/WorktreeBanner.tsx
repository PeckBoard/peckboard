import { useRef, useState } from 'react'
import { Icon } from './FilesIcons'
import { GitIcon } from './WorktreeSwitcher'
import { branchLabel, findTree, switchTreeKeepingDir, treeLabel } from './useGitState'
import type { WorktreeBannerProps } from './types'

/**
 * One-line banner under the header on a linked worktree: which branch and
 * path is shown, who owns it (card or session), "Back to Main" (the main
 * checkout of the same repo) and a dismiss button (per tree, for this visit).
 */
export default function WorktreeBanner({
  git,
  tree,
  folderId,
  directory,
  onSwitchTree,
  notify,
}: WorktreeBannerProps) {
  const [hidden, setHidden] = useState<ReadonlySet<string>>(() => new Set())
  const seq = useRef(0)
  const hit = findTree(git.trees, tree)
  if (!hit || hit.row.main || hidden.has(tree)) return null

  const row = hit.row
  const mainPath = git.mainTreeOf(tree)
  const main = mainPath !== null ? findTree(git.trees, mainPath) : null
  const owner = row.card_title
    ? { kind: 'Card', name: row.card_title }
    : row.session_name
      ? { kind: 'Session', name: row.session_name }
      : null

  const backToMain = () => {
    if (!main) return
    const n = ++seq.current
    void switchTreeKeepingDir({
      folderId,
      tree: main.row.path,
      dir: directory,
      label: treeLabel(main),
      onSwitchTree,
      notify,
      stillWanted: () => n === seq.current,
    })
  }

  return (
    <div
      className="fbg-banner"
      role="note"
      aria-label="Linked worktree"
      data-testid="files-worktree-banner"
    >
      <GitIcon name="branch" />
      <span className="fbg-banner-text">
        <span className="fbg-banner-pre">Viewing linked worktree </span>
        <b>{branchLabel(row)}</b>
        <span className="fbg-banner-path">
          {' '}
          at <code>{row.path}</code>
        </span>
        <span className="fbg-banner-sep" aria-hidden="true">
          ·
        </span>
        {owner ? (
          <span data-testid="files-worktree-banner-owner">
            {owner.kind} <b className="fbg-banner-owner">{owner.name}</b>
          </span>
        ) : (
          <span>No session or card owns it</span>
        )}
      </span>
      {main && (
        <button
          type="button"
          className="fb-btn fb-btn-sm"
          onClick={backToMain}
          title={`Show ${treeLabel(main)}, the main checkout`}
          data-testid="files-worktree-back-to-main"
        >
          Back to Main
        </button>
      )}
      <button
        type="button"
        className="fb-iconbtn fb-sm"
        onClick={() => setHidden((h) => new Set(h).add(tree))}
        aria-label="Hide this notice"
        title="Hide this notice"
        data-testid="files-worktree-banner-dismiss"
      >
        <Icon name="x" />
      </button>
    </div>
  )
}

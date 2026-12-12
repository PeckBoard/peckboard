import EmptyState from '../EmptyState'
import type { ChangedViewProps, GitSlotProps } from './types'

/**
 * Git views of the file browser. Card 4 stubs; card 6 replaces this file.
 *
 *  - `ChangedView` (default): the "Changed by Git" / "Compare With Main"
 *    list shown in place of the directory (`?view=changed|compare`).
 *  - `ChangedQuickAccess`: extra Quick Access rows in the tree panel.
 *  - `CompareWithMainButton`: the command-bar button.
 *  - `GitStatusSummary`: "branch · N changes" in the status bar.
 */
export default function ChangedView({ onShowSection }: ChangedViewProps) {
  return (
    <EmptyState
      testId="files-changed-unavailable"
      title="Git Changes Are Not Available"
      body="This view is not available yet."
      actionLabel="Show Files"
      onAction={() => onShowSection(null)}
    />
  )
}

export function ChangedQuickAccess(props: GitSlotProps) {
  void props
  return null
}

export function CompareWithMainButton(props: GitSlotProps) {
  void props
  return null
}

export function GitStatusSummary(props: GitSlotProps) {
  void props
  return null
}

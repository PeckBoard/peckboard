import type { ReactNode } from 'react'
import type { FilesViewMode } from '../../store/filesPrefs'

interface Props {
  count: number
  /** Size label of the selection (`folder` for a directory). */
  selected: string | null
  hiddenCount: number
  /** Note from the server (`Git status is still loading`, …). */
  note: string | null
  viewMode: FilesViewMode
  /** "branch · N changes" slot (card 6). */
  gitSlot: ReactNode
  /** Live-update indicator slot (card 7). */
  liveSlot: ReactNode
}

/** Status bar: item count, selection, hidden count, git summary, view mode,
 *  live indicator. */
export default function FilesStatusBar({
  count,
  selected,
  hiddenCount,
  note,
  viewMode,
  gitSlot,
  liveSlot,
}: Props) {
  return (
    <footer className="fb-statusbar" data-testid="files-status">
      <div className="fb-sb-main" aria-live="polite">
        <span data-testid="files-status-count">
          {count} item{count === 1 ? '' : 's'}
        </span>
        {selected && <span>1 selected · {selected}</span>}
        {hiddenCount > 0 && <span className="fb-sb-extra">{hiddenCount} hidden</span>}
        {note && <span className="fb-sb-extra fb-sb-note">{note}</span>}
      </div>
      <span className="fb-sp" />
      {gitSlot}
      <span className="fb-sb-extra">{viewMode === 'grid' ? 'Grid' : 'List'} view</span>
      {liveSlot}
    </footer>
  )
}

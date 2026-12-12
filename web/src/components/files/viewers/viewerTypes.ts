import type { StatResponse } from '../../../lib/folderFiles'
import type { FilesSelection } from '../types'
import type { GrantBatcher } from './grants'

export type ViewerMode = 'full' | 'preview'

/** Props every viewer receives from `ViewerBody`. */
export interface ViewerProps {
  folderId: string
  file: FilesSelection
  /** Authoritative stat; a new `generation` means the file changed. */
  stat: StatResponse
  mode: ViewerMode
  batcher: GrantBatcher
  notify: (message: string) => void
  /** Header slot for viewer tools (zoom, pages); `null` in the preview. */
  toolsEl: HTMLElement | null
  /** Extra fact for the header's sub line ("120 lines", "640 × 480"). */
  onInfo: (info: string | null) => void
  /** Download the file (attachment grant). */
  onDownload: () => void
  /** Openable files of the listing (image prev / next). */
  siblings: FilesSelection[]
  onOpenFile?: (file: FilesSelection) => void
}

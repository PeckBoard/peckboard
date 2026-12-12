import type { ReactNode } from 'react'
import { MenuButton, type MenuItem } from '../Dropdown'
import { Icon } from './FilesIcons'
import type { SortDir, SortKey } from '../../lib/filesUtil'
import type { FilesViewMode } from '../../store/filesPrefs'

const SORT_NAMES: Record<SortKey, string> = {
  name: 'Name',
  modified: 'Modified',
  type: 'Type',
  size: 'Size',
}

interface Props {
  canOpen: boolean
  canCopy: boolean
  onOpen: () => void
  onCopyPath: () => void
  sortKey: SortKey
  sortDir: SortDir
  onSort: (key: SortKey, dir: SortDir) => void
  viewMode: FilesViewMode
  onViewMode: (mode: FilesViewMode) => void
  showHidden: boolean
  onToggleHidden: () => void
  previewOpen: boolean
  onTogglePreview: () => void
  /** Compare With Main slot (card 6). */
  compareSlot: ReactNode
}

/** Command bar over the listing: Open, Copy Path, Sort, Grid / List,
 *  Compare With Main (slot), the "Read-only" pill, Hidden files, Preview. */
export default function FilesCommandBar({
  canOpen,
  canCopy,
  onOpen,
  onCopyPath,
  sortKey,
  sortDir,
  onSort,
  viewMode,
  onViewMode,
  showHidden,
  onToggleHidden,
  previewOpen,
  onTogglePreview,
  compareSlot,
}: Props) {
  const sortItems: MenuItem[] = [
    ...(Object.keys(SORT_NAMES) as SortKey[]).map((k) => ({
      label: SORT_NAMES[k],
      active: sortKey === k,
      onSelect: () => onSort(k, k === sortKey ? sortDir : k === 'name' || k === 'type' ? 1 : -1),
      testId: `files-sort-${k}`,
    })),
    { divider: true },
    {
      label: 'Ascending',
      active: sortDir === 1,
      onSelect: () => onSort(sortKey, 1),
      testId: 'files-sort-asc',
    },
    {
      label: 'Descending',
      active: sortDir === -1,
      onSelect: () => onSort(sortKey, -1),
      testId: 'files-sort-desc',
    },
  ]

  return (
    <div className="fb-cmdbar" role="toolbar" aria-label="File commands">
      <button
        type="button"
        className="fb-cmd"
        onClick={onOpen}
        disabled={!canOpen}
        title="Open (Enter)"
        data-testid="files-cmd-open"
      >
        <Icon name="open" />
        <span className="fb-cmd-label">Open</span>
      </button>
      <button
        type="button"
        className="fb-cmd"
        onClick={onCopyPath}
        disabled={!canCopy}
        title="Copy path"
        data-testid="files-cmd-copy"
      >
        <Icon name="copy" />
        <span className="fb-cmd-label">Copy Path</span>
      </button>
      <div className="fb-vsep" />
      <MenuButton
        items={sortItems}
        ariaLabel={`Sort: ${SORT_NAMES[sortKey]}`}
        title="Sort"
        triggerClassName="fb-cmd"
        align="left"
        testId="files-sort"
      >
        <Icon name="sort" />
        <span className="fb-cmd-label">Sort: {SORT_NAMES[sortKey]}</span>
        <Icon name="down" className="fb-caret" />
      </MenuButton>
      <div className="fb-seg" role="group" aria-label="Listing">
        <button
          type="button"
          aria-pressed={viewMode === 'grid'}
          onClick={() => onViewMode('grid')}
          title="Grid"
          aria-label="Grid"
          data-testid="files-view-grid"
        >
          <Icon name="grid" />
          <span className="fb-cmd-label">Grid</span>
        </button>
        <button
          type="button"
          aria-pressed={viewMode === 'list'}
          onClick={() => onViewMode('list')}
          title="Details list"
          aria-label="List"
          data-testid="files-view-list"
        >
          <Icon name="list" />
          <span className="fb-cmd-label">List</span>
        </button>
      </div>
      {compareSlot}
      <div className="fb-spacer" />
      <span
        className="fb-ro-pill"
        title="This file browser can look at files but not change them"
        data-testid="files-readonly"
      >
        Read-only
      </span>
      <button
        type="button"
        className="fb-cmd fb-cmd-hidden"
        aria-pressed={showHidden}
        onClick={onToggleHidden}
        title={showHidden ? 'Hide hidden files' : 'Show hidden files'}
        aria-label="Hidden files"
        data-testid="files-hidden-toggle"
      >
        <Icon name={showHidden ? 'eye' : 'eyeoff'} />
        <span className="fb-cmd-label">Hidden files</span>
      </button>
      <button
        type="button"
        className="fb-cmd fb-cmd-pane"
        aria-pressed={previewOpen}
        onClick={onTogglePreview}
        title={previewOpen ? 'Hide preview pane' : 'Show preview pane'}
        aria-label="Preview"
        data-testid="files-preview-toggle"
      >
        <Icon name="pane" />
        <span className="fb-cmd-label">Preview</span>
      </button>
    </div>
  )
}

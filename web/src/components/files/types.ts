/**
 * Slot contracts of the folder file browser (`/folders/<id>/files`).
 *
 * `FilesPage` (card 4) renders every slot and passes it the props declared
 * here; cards 5-7 replace the stub components and hooks without touching any
 * other card-4 file (`FilesPage` may only change the lines that pass props to
 * their own components). The awaitable operations resolve `false` when any
 * request they made failed.
 */
import type { Entry, FileClass, TreesResponse } from '../../lib/folderFiles'
import type { FilesSection } from '../../lib/filesUtil'

/** The selected (or open) item, identified by tree and tree-relative path. */
export interface FilesSelection {
  tree: string
  /** Tree-relative path of the item. */
  path: string
  /** The listing / search row it came from. */
  entry: Entry
}

/** Options for `onNavigate`. */
export interface NavigateOptions {
  /** Path of an item to select after the directory loads. */
  select?: string
  /** Replace the history entry instead of pushing one. */
  replace?: boolean
}

/** Options for `onSwitchTree`. */
export interface SwitchTreeOptions {
  /** Directory to show in the new tree (default: keep the current one if it
   *  exists there, else its nearest existing parent). */
  dir?: string
  replace?: boolean
}

/** Props every slot receives. */
export interface FilesSlotProps {
  folderId: string
  /** Display name of the registered folder. */
  folderName: string
  /** Folder-relative tree (`?worktree=`); `""` = folder root. */
  tree: string
  /** Tree-relative directory shown. */
  directory: string
  selection: FilesSelection | null
  /** Show a directory of the current tree. */
  onNavigate: (dir: string, opts?: NavigateOptions) => void
  /** Select an item of the current listing by tree-relative path (`null` clears). */
  onSelect: (path: string | null) => void
  /** Switch to another worktree. */
  onSwitchTree: (tree: string, opts?: SwitchTreeOptions) => void
  /** Reload one shown directory listing (through the per-slot ordering rule). */
  refetchDirectory: (path: string) => Promise<boolean>
  /** Reload every shown listing and every expanded tree-panel directory of
   *  the current tree; `true` only if all succeeded. */
  refetchAll: () => Promise<boolean>
  /** Directories on screen: the current one, the directory of the previewed
   *  or open file, then the visible expanded tree-panel ones; de-duplicated,
   *  at most 64 (the oldest expanded ones are dropped first). */
  shownDirectories: () => string[]
  /** Show a short toast. */
  notify: (message: string) => void
}

// ── Content controller (card 4 creates it, card 5 implements it) ────────────

export interface ContentRef {
  tree: string
  path: string
  generation: string
}

export interface ContentImpl {
  /** The previewed or open file and the generation shown, or `null`. */
  current(): ContentRef | null
  /** `stat` it again and apply the result; `false` when the request failed. */
  revalidate(): Promise<boolean>
}

export interface ContentController extends ContentImpl {
  /** Install the implementation (preview pane / viewer). Returns a detach
   *  function; the latest attached implementation wins. */
  attach(impl: ContentImpl): () => void
}

/** Card 4's controller: reports no file and resolves `true` until a slot
 *  attaches an implementation. */
export function createContentController(): ContentController {
  const stack: ContentImpl[] = []
  const top = () => stack[stack.length - 1]
  return {
    current: () => top()?.current() ?? null,
    revalidate: () => top()?.revalidate() ?? Promise.resolve(true),
    attach(impl) {
      stack.push(impl)
      return () => {
        const i = stack.lastIndexOf(impl)
        if (i >= 0) stack.splice(i, 1)
      }
    },
  }
}

// ── Git (card 6) ──────────────────────────────────────────────────────────

export interface GitState {
  /** Repos and worktrees, or `null` before the first load / without git. */
  trees: TreesResponse | null
  /** Reload trees, counts and the open changed / compare view. */
  refresh(): Promise<boolean>
  /** Main worktree of `tree`'s repo, or `null`. */
  mainTreeOf(tree: string): string | null
  /** Called by card 4 when a listing answers 404 `invalid_tree`. Card 6
   *  refreshes the roster and switches away from a vanished tree. */
  onTreeInvalid(): void
}

export interface UseGitStateOptions {
  folderId: string
  tree: string
  onSwitchTree: (tree: string, opts?: SwitchTreeOptions) => void
  notify: (message: string) => void
}

// ── Live updates (card 7) ─────────────────────────────────────────────────

export type LiveIndicatorState = 'live' | 'polling' | 'off' | 'reconnecting' | 'paused'

export interface LiveChange {
  at: number
  message: string
}

export interface LiveListing {
  /** `null` while live updates are not running (card 4 stub). */
  state: LiveIndicatorState | null
  /** Server reason for `polling` / `off`. */
  reason?: string
  paused: boolean
  pause(): void
  resume(): void
  /** Last changes, newest first (at most five shown). */
  recent: LiveChange[]
  /** Row ids (`listingRowId`) to highlight briefly as new. */
  highlighted: ReadonlySet<string>
}

export interface UseLiveListingOptions {
  folderId: string
  tree: string
  /** False while the page cannot browse (error state, not admin). */
  enabled: boolean
  refetchAll: () => Promise<boolean>
  refetchDirectory: (path: string) => Promise<boolean>
  shownDirectories: () => string[]
  contentController: ContentController
  git: GitState
  onSwitchTree: (tree: string, opts?: SwitchTreeOptions) => void
  notify: (message: string) => void
}

// ── Slot component props ──────────────────────────────────────────────────

export interface FilePreviewPaneProps extends FilesSlotProps {
  /** Open the selection in the full viewer (or enter it when a directory). */
  onOpen: () => void
  onClose: () => void
  contentController: ContentController
}

export interface FileViewerProps extends FilesSlotProps {
  /** The open file, or `null` when the viewer is closed. */
  file: FilesSelection | null
  onClose: () => void
  /** Open another file of the same folder (prev / next among images). */
  onOpenFile: (file: FilesSelection) => void
  /** Files of the listing shown, in display order (for prev / next). */
  siblings: FilesSelection[]
  contentController: ContentController
}

export interface WorktreeSwitcherProps extends FilesSlotProps {
  git: GitState
}

export interface WorktreeBannerProps extends FilesSlotProps {
  git: GitState
}

export interface ChangedViewProps extends FilesSlotProps {
  git: GitState
  /** `changed` = Changed by Git; `compare` = Compare With Main. */
  section: Extract<FilesSection, 'changed' | 'compare'>
  /** Show a section (`null` = back to the directory). */
  onShowSection: (section: FilesSection | null) => void
  /** Open a file from the list in the viewer. */
  onOpenFile: (file: FilesSelection) => void
}

/** Extra Quick Access rows / command-bar buttons / status text the git card adds. */
export interface GitSlotProps extends FilesSlotProps {
  git: GitState
  /** Section shown, so the slot can mark itself active. */
  section: FilesSection | null
  onShowSection: (section: FilesSection | null) => void
}

export interface LiveIndicatorProps {
  live: LiveListing
  /** Reload everything shown (the `off` state's Refresh button). */
  refetchAll: () => Promise<boolean>
}

/** Thumbnail / file class hints shared by grid, list and preview. */
export type EntryClass = FileClass | 'folder' | 'link' | 'other'

/** One row / tile of the grid or list. */
export interface FileItem {
  /** Row identity: `listingRowId` (directory) or `searchRowId` (search, Images). */
  id: string
  /** Tree-relative path. */
  path: string
  entry: Entry
  /** Folder the item lives in, shown in search / Images results. */
  location?: string
}

/** Imperative handle of the grid / list, used by keyboard navigation. */
export interface ItemsViewApi {
  /** Columns per row (1 for the list). */
  columns(): number
  /** Scroll item `index` into view and focus it. */
  focusIndex(index: number): void
}

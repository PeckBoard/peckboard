import { create } from 'zustand'
import type { SortDir, SortKey } from '../lib/filesUtil'

const STORAGE_KEY = 'peckboard_files_prefs'

export type FilesViewMode = 'grid' | 'list'

export const TREE_MIN_WIDTH = 168
export const TREE_MAX_WIDTH = 340
export const TREE_DEFAULT_WIDTH = 216

interface Prefs {
  viewMode: FilesViewMode
  showHidden: boolean
  /** Preview pane on wide screens. Phones always start with it closed. */
  previewOpen: boolean
  sortKey: SortKey
  sortDir: SortDir
  treeWidth: number
  treeCollapsed: boolean
}

const DEFAULTS: Prefs = {
  viewMode: 'grid',
  showHidden: false,
  previewOpen: true,
  sortKey: 'name',
  sortDir: 1,
  treeWidth: TREE_DEFAULT_WIDTH,
  treeCollapsed: false,
}

export function clampTreeWidth(w: number): number {
  if (!Number.isFinite(w)) return TREE_DEFAULT_WIDTH
  return Math.min(TREE_MAX_WIDTH, Math.max(TREE_MIN_WIDTH, Math.round(w)))
}

function readPrefs(): Prefs {
  try {
    const raw = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? '{}') as Partial<Prefs>
    return {
      viewMode: raw.viewMode === 'list' ? 'list' : 'grid',
      showHidden: raw.showHidden === true,
      previewOpen: raw.previewOpen !== false,
      sortKey: (['name', 'modified', 'type', 'size'] as const).includes(raw.sortKey as SortKey)
        ? (raw.sortKey as SortKey)
        : 'name',
      sortDir: raw.sortDir === -1 ? -1 : 1,
      treeWidth: clampTreeWidth(raw.treeWidth ?? TREE_DEFAULT_WIDTH),
      treeCollapsed: raw.treeCollapsed === true,
    }
  } catch {
    return { ...DEFAULTS }
  }
}

interface FilesPrefsState extends Prefs {
  set: (patch: Partial<Prefs>) => void
}

/** File browser view preferences (grid / list, hidden files, preview pane,
 *  sort, tree panel width and collapse), kept in localStorage like
 *  `firstVisitHints`: per browser, not worth a server round-trip. */
export const useFilesPrefsStore = create<FilesPrefsState>((set, get) => ({
  ...readPrefs(),
  set: (patch) => {
    const next: Prefs = { ...pick(get()), ...patch }
    next.treeWidth = clampTreeWidth(next.treeWidth)
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(next))
    } catch {
      /* private mode: kept for this page load only */
    }
    set(next)
  },
}))

function pick(s: FilesPrefsState): Prefs {
  return {
    viewMode: s.viewMode,
    showHidden: s.showHidden,
    previewOpen: s.previewOpen,
    sortKey: s.sortKey,
    sortDir: s.sortDir,
    treeWidth: s.treeWidth,
    treeCollapsed: s.treeCollapsed,
  }
}

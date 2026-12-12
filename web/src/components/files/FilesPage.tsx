import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useAuthStore } from '../../store/auth'
import { useFoldersStore } from '../../store/folders'
import { useFilesPrefsStore } from '../../store/filesPrefs'
import { useMediaQuery } from '../../hooks/useMediaQuery'
import { useContextMenu } from '../../hooks/useContextMenu'
import EmptyState from '../EmptyState'
import Toast from '../Toast'
import type { MenuItem } from '../Dropdown'
import type { FileClass } from '../../lib/folderFiles'
import {
  ancestorsOf,
  baseName,
  blockedReason,
  canOpen,
  compareNames,
  formatSize,
  joinPath,
  listingRowId,
  moveIndex,
  parentPath,
  searchRowId,
  sortEntries,
  visibleEntries,
  type FilesSection,
  type SortDir,
  type SortKey,
} from '../../lib/filesUtil'
import { useFilesRoute } from './useFilesRoute'
import { useListing, useThumbnails } from './useListing'
import FilesHeader from './FilesHeader'
import FilesCommandBar from './FilesCommandBar'
import FilesTreePanel from './FilesTreePanel'
import FilesGrid from './FilesGrid'
import FilesList from './FilesList'
import FilesStatusBar from './FilesStatusBar'
import { Icon } from './FilesIcons'
import FilePreviewPane from './FilePreviewPane'
import FileViewer from './FileViewer'
import WorktreeSwitcher from './WorktreeSwitcher'
import WorktreeBanner from './WorktreeBanner'
import ChangedView, {
  ChangedQuickAccess,
  CompareWithMainButton,
  GitStatusSummary,
} from './ChangedView'
import LiveIndicator from './LiveIndicator'
import { useGitState } from './useGitState'
import { useLiveListing } from './useLiveListing'
import {
  createContentController,
  type FileItem,
  type FilesSelection,
  type FilesSlotProps,
  type ItemsViewApi,
  type NavigateOptions,
  type SwitchTreeOptions,
} from './types'

interface Props {
  folderId: string
  /** Back to the Folders page. */
  onBack: () => void
}

/**
 * Read-only file browser for a registered folder (`/folders/<id>/files`),
 * admins only. Lazily loaded by `App.tsx`; everything after `/files` in the
 * URL is owned by `useFilesRoute`.
 */
export default function FilesPage({ folderId, onBack }: Props) {
  const user = useAuthStore((s) => s.user)
  if (!user) {
    return (
      <div className="fb-page">
        <div className="chat-loading">
          <div className="loading-spinner" />
        </div>
      </div>
    )
  }
  if (user.role !== 'admin') {
    return (
      <PageNotice
        onBack={onBack}
        testId="files-admins-only"
        title="Admins Only"
        body="The file browser shows files on the server, so only an admin can open it."
      />
    )
  }
  return <FilesBrowser key={folderId} folderId={folderId} onBack={onBack} />
}

/** A whole-page notice with the header's ‹ Folders button. */
function PageNotice({
  onBack,
  testId,
  title,
  body,
  actionLabel,
  onAction,
}: {
  onBack: () => void
  testId: string
  title: string
  body: string
  actionLabel?: string
  onAction?: () => void
}) {
  return (
    <div className="fb-page" data-testid="files-page">
      <div className="fb-app">
        <nav className="fb-navbar" aria-label="File navigation">
          <button
            type="button"
            className="fb-btn fb-pb-back"
            onClick={onBack}
            aria-label="Back to Folders"
            data-testid="files-back-to-folders"
          >
            <Icon name="left" />
            <span className="fb-pb-back-l">Folders</span>
          </button>
        </nav>
        <div className="fb-notice">
          <EmptyState
            testId={testId}
            title={title}
            body={body}
            actionLabel={actionLabel ?? 'Back to Folders'}
            onAction={onAction ?? onBack}
            art={
              <span className="fb-notice-art" aria-hidden="true">
                <Icon name="lock" />
              </span>
            }
          />
        </div>
      </div>
    </div>
  )
}

type Mode = 'dir' | 'search' | 'images' | 'git'

/** Expanded tree-panel directories whose ancestors are all expanded. */
function visibleExpanded(exp: ReadonlySet<string>): string[] {
  return [...exp].filter((p) => ancestorsOf(p).every((a) => exp.has(a)))
}

function withAncestors(exp: ReadonlySet<string>, dir: string): Set<string> {
  const need = ['', ...ancestorsOf(dir)]
  if (need.every((p) => exp.has(p))) return exp as Set<string>
  const next = new Set(exp)
  for (const p of need) next.add(p)
  return next
}

function isHiddenPath(path: string): boolean {
  return path.split('/').some((s) => s.startsWith('.'))
}

function FilesBrowser({ folderId, onBack }: Props) {
  const route = useFilesRoute(folderId)
  const { loc, go } = route
  const tree = loc.worktree
  const dir = loc.dir
  const q = loc.q
  const view = loc.view
  const mode: Mode =
    view === 'changed' || view === 'compare'
      ? 'git'
      : q
        ? 'search'
        : view === 'images'
          ? 'images'
          : 'dir'
  const searchCls: FileClass | undefined = view === 'images' ? 'image' : undefined

  const prefs = useFilesPrefsStore()
  const setPrefs = prefs.set
  const isPhone = useMediaQuery('(max-width: 768px)')

  const folders = useFoldersStore((s) => s.folders)
  const fetchFolders = useFoldersStore((s) => s.fetchFolders)
  const [foldersLoaded, setFoldersLoaded] = useState(false)
  useEffect(() => {
    let alive = true
    void fetchFolders().finally(() => {
      if (alive) setFoldersLoaded(true)
    })
    return () => {
      alive = false
    }
  }, [fetchFolders])
  const folder = folders.find((f) => f.id === folderId)
  const folderName = folder?.name ?? 'Folder'

  const [toast, setToast] = useState<{ id: number; message: string } | null>(null)
  const notify = useCallback((message: string) => setToast({ id: Date.now(), message }), [])
  const dismissToast = useCallback(() => setToast(null), [])

  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [openFile, setOpenFile] = useState<FilesSelection | null>(null)
  const [phonePreview, setPhonePreview] = useState(false)
  const [sheetOpen, setSheetOpen] = useState(false)
  const [rootGone, setRootGone] = useState(false)
  const [expanded, setExpanded] = useState<Set<string>>(() => withAncestors(new Set(), dir))
  const [searchText, setSearchText] = useState(q)
  const [contentController] = useState(createContentController)

  // Location changes from outside (popstate, tree switch) adjust local state.
  const [prevDir, setPrevDir] = useState(dir)
  if (prevDir !== dir) {
    setPrevDir(dir)
    setExpanded((e) => withAncestors(e, dir))
  }
  const [prevQ, setPrevQ] = useState(q)
  if (prevQ !== q) {
    setPrevQ(q)
    setSearchText(q)
  }
  const [prevTree, setPrevTree] = useState(tree)
  if (prevTree !== tree) {
    setPrevTree(tree)
    setExpanded(withAncestors(new Set(), dir))
    setSelectedId(null)
    setOpenFile(null)
  }

  const pageRef = useRef<HTMLDivElement | null>(null)
  const scrollRef = useRef<HTMLDivElement | null>(null)
  const searchRef = useRef<HTMLInputElement | null>(null)
  const apiRef = useRef<ItemsViewApi | null>(null)
  const focusPending = useRef(false)

  // Latest values for callbacks handed to slots (stable identities).
  const latest = useRef({ tree, dir, expanded, selectionPath: null as string | null, openFile })

  const listedDirectories = useCallback(() => {
    const l = latest.current
    return [...new Set([l.dir, ...visibleExpanded(l.expanded)])]
  }, [])
  const shownDirectories = useCallback(() => {
    const l = latest.current
    const extra = [l.selectionPath, l.openFile?.path]
      .filter((p): p is string => typeof p === 'string')
      .map(parentPath)
    const head = [...new Set([l.dir, ...extra])]
    const exp = visibleExpanded(l.expanded).filter((p) => !head.includes(p))
    const room = Math.max(0, 64 - head.length)
    return [...head, ...exp.slice(Math.max(0, exp.length - room))]
  }, [])

  const onDirGone = useCallback(
    (path: string) => {
      const l = latest.current
      if (path === l.dir) {
        if (path === '') {
          setRootGone(true)
          return
        }
        notify(`“${baseName(path)}” is no longer there. Showing the folder above it.`)
        go({ dir: parentPath(path) }, { replace: true })
      } else {
        setExpanded((e) => {
          if (!e.has(path)) return e
          const n = new Set(e)
          n.delete(path)
          return n
        })
      }
    },
    [go, notify],
  )

  const onSwitchTree = useCallback(
    (next: string, opts?: SwitchTreeOptions) => {
      go(
        { worktree: next, dir: opts?.dir ?? latest.current.dir, q: '', view: null },
        { replace: opts?.replace },
      )
      setSelectedId(null)
      setOpenFile(null)
      setPhonePreview(false)
    },
    [go],
  )

  const git = useGitState({
    folderId,
    tree,
    onSwitchTree,
    notify,
    refetchAll: () => listing.refetchAll(),
    closePreview: () => {
      if (!isPhone) setPrefs({ previewOpen: false })
    },
  })
  const listing = useListing({
    folderId,
    tree,
    listedDirectories,
    onTreeInvalid: git.onTreeInvalid,
    onDirGone,
  })
  const thumbs = useThumbnails(folderId, tree)
  const { load, ensure, runSearch, clearSearch } = listing

  // Current directory: always (re)load on navigation.
  useEffect(() => {
    void load(dir)
  }, [load, dir, tree])

  // Expanded tree-panel directories: load once.
  useEffect(() => {
    for (const p of visibleExpanded(expanded)) if (p !== dir) ensure(p)
  }, [ensure, expanded, dir, tree])

  // Search / Images results.
  useEffect(() => {
    if (mode === 'search') void runSearch(q, searchCls)
    else if (mode === 'images') void runSearch('', 'image')
    else clearSearch()
  }, [mode, q, searchCls, tree, runSearch, clearSearch])

  // Typing in the search box: debounce into `?q=` (the first character pushes
  // a history entry, later ones replace it).
  useEffect(() => {
    const text = searchText.trim()
    if (text === q) return
    const t = window.setTimeout(() => {
      go({ q: text }, { replace: !!q && !!text })
      setSelectedId(null)
    }, 250)
    return () => window.clearTimeout(t)
  }, [searchText, q, go])

  const dirSlot = listing.dir(dir)
  const search = listing.search
  const searchSlot =
    search && search.q === (mode === 'images' ? '' : q) && search.cls === searchCls ? search : null

  const items: FileItem[] = useMemo(() => {
    if (mode === 'dir') {
      const entries = visibleEntries(dirSlot?.data?.entries ?? [], prefs.showHidden)
      return sortEntries(entries, prefs.sortKey, prefs.sortDir).map((e) => ({
        id: listingRowId(tree, dir, e.key),
        path: joinPath(dir, e.name),
        entry: e,
      }))
    }
    if (mode === 'search' || mode === 'images') {
      const matches = searchSlot?.data?.matches ?? []
      const vis = prefs.showHidden ? matches : matches.filter((m) => !isHiddenPath(m.path))
      return sortEntries(vis, prefs.sortKey, prefs.sortDir).map((m) => ({
        id: searchRowId(tree, m.path),
        path: m.path,
        entry: m,
        location: parentPath(m.path),
      }))
    }
    return []
  }, [mode, dirSlot, searchSlot, prefs.showHidden, prefs.sortKey, prefs.sortDir, tree, dir])

  const selectedIndex = items.findIndex((i) => i.id === selectedId)
  const selectedItem = selectedIndex >= 0 ? items[selectedIndex] : null
  const selection: FilesSelection | null = useMemo(
    () => (selectedItem ? { tree, path: selectedItem.path, entry: selectedItem.entry } : null),
    [selectedItem, tree],
  )

  useEffect(() => {
    latest.current = {
      tree,
      dir,
      expanded,
      selectionPath: selection?.path ?? null,
      openFile,
    }
  })

  const itemsRef = useRef(items)
  useEffect(() => {
    itemsRef.current = items
  }, [items])

  // ── Navigation ───────────────────────────────────────────────────────────

  const focusListSoon = useCallback(() => {
    requestAnimationFrame(() => scrollRef.current?.focus({ preventScroll: true }))
  }, [])

  const navigateTo = useCallback(
    (nextDir: string, opts?: NavigateOptions) => {
      go({ dir: nextDir, q: '', view: null }, { replace: opts?.replace })
      setSelectedId(
        opts?.select
          ? listingRowId(latest.current.tree, nextDir, `u:${baseName(opts.select)}`)
          : null,
      )
      if (opts?.select) focusPending.current = true
      setSheetOpen(false)
    },
    [go],
  )

  const selectByPath = useCallback((path: string | null) => {
    if (path === null) {
      setSelectedId(null)
      return
    }
    const hit = itemsRef.current.find((i) => i.path === path)
    setSelectedId(hit ? hit.id : null)
  }, [])

  const showSection = useCallback(
    (section: FilesSection | null) => {
      go({ view: section, q: '' })
      setSelectedId(null)
      setSheetOpen(false)
    },
    [go],
  )

  const canUp = mode !== 'dir' || dir !== ''
  const goUp = () => {
    if (mode !== 'dir') {
      go({ q: '', view: null })
      setSelectedId(null)
      return
    }
    if (dir) navigateTo(parentPath(dir), { select: dir })
  }

  const openItem = (item: FileItem) => {
    const e = item.entry
    if (!canOpen(e)) {
      setSelectedId(item.id)
      notify(blockedReason(e) ?? 'This item cannot be opened')
      return
    }
    if (e.kind === 'dir') {
      navigateTo(item.path)
      focusListSoon()
      return
    }
    setSelectedId(item.id)
    setOpenFile({ tree, path: item.path, entry: e })
  }

  const copyPath = (path: string) => {
    if (!navigator.clipboard) {
      notify('Copying is not available here')
      return
    }
    void navigator.clipboard.writeText(path).then(
      () => notify('Path copied'),
      () => notify('Could not copy the path'),
    )
  }

  const onSort = (key: SortKey, d: SortDir) => setPrefs({ sortKey: key, sortDir: d })

  // Return focus to the selected row after going up a level.
  useEffect(() => {
    if (focusPending.current && selectedIndex >= 0) {
      focusPending.current = false
      apiRef.current?.focusIndex(selectedIndex)
    }
  }, [selectedIndex, items])

  // A new location starts at the top.
  useEffect(() => {
    if (scrollRef.current) scrollRef.current.scrollTop = 0
  }, [tree, dir, mode, q])

  // ── Keyboard (only while focus is inside the page) ───────────────────────

  const keyHandler = useRef<(e: KeyboardEvent) => void>(() => {})
  useEffect(() => {
    keyHandler.current = (e: KeyboardEvent) => {
      const root = pageRef.current
      const t = e.target as HTMLElement | null
      if (!root || !t || !root.contains(t)) return
      if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey) return
      if (t.closest('.terminal-pane') || document.querySelector('.modal-backdrop')) return
      const tag = t.tagName
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || t.isContentEditable) return
      const inListing = !!t.closest('.fb-scroll')
      switch (e.key) {
        case '/':
          e.preventDefault()
          searchRef.current?.focus()
          return
        case 'Backspace':
          if (!canUp) return
          e.preventDefault()
          goUp()
          focusListSoon()
          return
        case 'Escape':
          if (isPhone && sheetOpen) {
            e.preventDefault()
            setSheetOpen(false)
          } else if (selectedId) {
            e.preventDefault()
            setSelectedId(null)
          }
          return
        case 'Enter':
          if (!inListing || !selectedItem) return
          e.preventDefault()
          openItem(selectedItem)
          return
        case 'ArrowUp':
        case 'ArrowDown':
        case 'ArrowLeft':
        case 'ArrowRight':
        case 'Home':
        case 'End': {
          if (!inListing || items.length === 0) return
          e.preventDefault()
          const cols = apiRef.current?.columns() ?? 1
          const next = moveIndex(e.key, selectedIndex, items.length, cols)
          if (next < 0) return
          setSelectedId(items[next].id)
          apiRef.current?.focusIndex(next)
          return
        }
      }
    }
  })
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => keyHandler.current(e)
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [])

  // ── Context menu on items ────────────────────────────────────────────────

  const ctx = useContextMenu(() => {
    if (!selectedItem) return []
    const it = selectedItem
    return [
      { label: 'Open', onSelect: () => openItem(it), disabled: !canOpen(it.entry) },
      { label: 'Copy Path', onSelect: () => copyPath(it.path) },
      {
        label: 'Show in Folder',
        hidden: mode === 'dir',
        onSelect: () => navigateTo(parentPath(it.path), { select: it.path }),
      },
    ]
  })

  // ── Slots ────────────────────────────────────────────────────────────────

  const refetchDirectory = listing.refetchDirectory
  const refetchAll = listing.refetchAll
  const slotProps: FilesSlotProps = {
    folderId,
    folderName,
    tree,
    directory: dir,
    selection,
    onNavigate: navigateTo,
    onSelect: selectByPath,
    onSwitchTree,
    refetchDirectory,
    refetchAll,
    shownDirectories,
    notify,
  }
  const gitSlotProps = { ...slotProps, git, section: view, onShowSection: showSection }

  const errorCode = dirSlot?.error?.code ?? searchSlot?.error?.code
  const unsupported = errorCode === 'unsupported_platform'
  const folderMissing = rootGone || (foldersLoaded && !folder)

  const live = useLiveListing({
    folderId,
    tree,
    enabled: !unsupported && !folderMissing,
    refetchAll,
    refetchDirectory,
    shownDirectories,
    contentController,
    git,
    onSwitchTree,
    notify,
    listingOf: (p: string) => listing.dir(p)?.data,
  })

  if (folderMissing) {
    return (
      <PageNotice
        onBack={onBack}
        testId="files-folder-missing"
        title="Folder Not Found"
        body="This folder is not registered any more, or its directory is gone."
      />
    )
  }
  if (unsupported) {
    return (
      <PageNotice
        onBack={onBack}
        testId="files-unsupported"
        title="Not Available on This Server"
        body={dirSlot?.error?.message ?? 'The file browser is not available on this platform yet'}
      />
    )
  }

  // ── Breadcrumb subfolder menus ───────────────────────────────────────────

  const subfolders = (path: string): MenuItem[] | null => {
    const slot = listing.dir(path)
    if (!slot?.data) return null
    const here = dir === path ? null : dir
    return slot.data.entries
      .filter((e) => e.kind === 'dir' && !e.unsupported && (prefs.showHidden || !e.hidden))
      .sort((a, b) => compareNames(a.name, b.name))
      .map((e) => {
        const p = joinPath(path, e.name)
        return {
          label: e.name,
          active: here !== null && (here === p || here.startsWith(`${p}/`)),
          onSelect: () => navigateTo(p),
          testId: `files-crumb-item-${e.name}`,
        }
      })
  }

  // ── Content ──────────────────────────────────────────────────────────────

  const previewShown = isPhone ? phonePreview : prefs.previewOpen
  const panelOpen = isPhone ? sheetOpen : !prefs.treeCollapsed
  const rootLabel = folderName
  const sectionLabel = view === 'images' ? 'Images' : null

  const resultsMeta = (count: number, truncated: boolean, skipped: number) => (
    <div className="fb-list-meta" data-testid="files-results-meta">
      <span>
        <b>
          {count} result{count === 1 ? '' : 's'}
        </b>{' '}
        {mode === 'images' ? 'images' : ''} in {rootLabel}
        {truncated && ' (first results only)'}
        {skipped > 0 && ` · ${skipped} with unreadable names left out`}
      </span>
      <span className="fb-sp" />
      <span className="fb-manual-note">Results don’t update live</span>
      <button
        type="button"
        className="fb-btn fb-btn-sm"
        onClick={() => void runSearch(mode === 'images' ? '' : q, searchCls)}
        data-testid="files-results-refresh"
      >
        <Icon name="refresh" />
        Refresh
      </button>
    </div>
  )

  let content: ReactNode
  if (mode === 'git') {
    content = (
      <ChangedView
        {...slotProps}
        git={git}
        section={view as 'changed' | 'compare'}
        onShowSection={showSection}
        onOpenFile={setOpenFile}
      />
    )
  } else {
    const slot = mode === 'dir' ? dirSlot : searchSlot
    const err = slot?.error
    if (!slot?.data && err) {
      const invalidTree = err.code === 'invalid_tree'
      content = (
        <div className="fb-empty">
          <EmptyState
            testId="files-error"
            title={invalidTree ? 'Worktree Not Found' : 'Could Not Load This Folder'}
            body={invalidTree ? 'This worktree is no longer in the folder.' : err.message}
            actionLabel={invalidTree ? 'Show the Folder Root' : 'Retry'}
            onAction={() => {
              if (invalidTree) onSwitchTree('', { dir: '' })
              else if (mode === 'dir') void load(dir)
              else void runSearch(mode === 'images' ? '' : q, searchCls)
            }}
            actionTestId="files-error-retry"
          />
        </div>
      )
    } else if (!slot?.data) {
      content = (
        <div
          className="fb-skel"
          role="status"
          aria-label="Loading files"
          data-testid="files-loading"
        >
          {Array.from({ length: 12 }, (_, i) => (
            <span key={i} className="fb-skel-tile">
              <span className="fb-skel-thumb" />
              <span className="fb-skel-line" />
              <span className="fb-skel-line fb-skel-short" />
            </span>
          ))}
        </div>
      )
    } else if (items.length === 0) {
      if (mode === 'search') {
        content = (
          <div className="fb-empty">
            <EmptyState
              testId="files-no-results"
              title={`No Files Match “${q}”`}
              body={`Nothing in ${rootLabel} has that in its name${prefs.showHidden ? '' : ', and hidden files are not shown'}. Try a shorter name.`}
              actionLabel="Clear Search"
              onAction={() => go({ q: '' })}
              actionTestId="files-clear-search"
            >
              <div className="fb-empty-acts">
                {!prefs.showHidden && (
                  <button
                    type="button"
                    className="fb-btn"
                    onClick={() => setPrefs({ showHidden: true })}
                  >
                    <Icon name="eye" />
                    Include Hidden Files
                  </button>
                )}
                <button
                  type="button"
                  className="fb-btn"
                  onClick={() => void runSearch(q, searchCls)}
                  data-testid="files-results-refresh"
                >
                  <Icon name="refresh" />
                  Refresh
                </button>
              </div>
            </EmptyState>
          </div>
        )
      } else if (mode === 'images') {
        content = (
          <div className="fb-empty">
            <EmptyState
              testId="files-no-images"
              title="No Images"
              body={`No image files were found in ${rootLabel}.`}
              actionLabel="Refresh"
              onAction={() => void runSearch('', 'image')}
            />
          </div>
        )
      } else {
        const onlyHidden = (dirSlot?.data?.entries.length ?? 0) > 0
        content = (
          <div className="fb-empty">
            <EmptyState
              testId="files-empty"
              title={onlyHidden ? 'Only Hidden Files Here' : 'This Folder Is Empty'}
              body={
                onlyHidden
                  ? 'Everything in this folder is hidden. Turn on hidden files to see it.'
                  : `Nothing is in ${dir ? baseName(dir) : rootLabel} yet. Files you or your agents add here show up here.`
              }
              actionLabel={onlyHidden ? 'Show Hidden Files' : dir ? 'Go Up' : undefined}
              onAction={onlyHidden ? () => setPrefs({ showHidden: true }) : dir ? goUp : undefined}
            />
          </div>
        )
      }
    } else {
      const truncated = mode === 'dir' && dirSlot?.data?.truncated
      const header =
        mode === 'dir' ? (
          truncated ? (
            <div className="fb-note" data-testid="files-truncated">
              <Icon name="info" />
              Showing the first 5,000 items of this folder.
            </div>
          ) : null
        ) : (
          resultsMeta(
            items.length,
            !!searchSlot?.data?.truncated,
            searchSlot?.data?.skipped_names ?? 0,
          )
        )
      const viewProps = {
        items,
        selectedId,
        focusId: selectedItem?.id ?? items[0]?.id ?? null,
        highlighted: live.highlighted,
        withLocation: mode !== 'dir',
        query: mode === 'search' ? q : '',
        thumbs,
        scrollRef,
        apiRef,
        isPhone,
        rootLabel,
        onSelect: (item: FileItem) => setSelectedId(item.id),
        onOpen: openItem,
        header,
      }
      content =
        prefs.viewMode === 'grid' ? (
          <FilesGrid key={`g:${mode}`} {...viewProps} />
        ) : (
          <FilesList
            key={`l:${mode}`}
            {...viewProps}
            sortKey={prefs.sortKey}
            sortDir={prefs.sortDir}
            onSort={onSort}
          />
        )
    }
  }

  const hiddenCount =
    mode === 'dir' && !prefs.showHidden
      ? (dirSlot?.data?.entries.filter((e) => e.hidden).length ?? 0)
      : 0
  const siblings: FilesSelection[] = items
    .filter((i) => i.entry.kind === 'file' && canOpen(i.entry))
    .map((i) => ({ tree, path: i.path, entry: i.entry }))

  const appClass = `fb-app${!isPhone && prefs.treeCollapsed ? ' fb-side-collapsed' : ''}`
  const showPanel = isPhone || !prefs.treeCollapsed

  return (
    <div className="fb-page" ref={pageRef} data-testid="files-page">
      <div className={appClass}>
        <h1 className="sr-only">Files in {folderName}</h1>
        <FilesHeader
          folderName={folderName}
          onBackToFolders={onBack}
          panelOpen={panelOpen}
          onTogglePanel={() =>
            isPhone ? setSheetOpen((o) => !o) : setPrefs({ treeCollapsed: !prefs.treeCollapsed })
          }
          switcher={<WorktreeSwitcher {...slotProps} git={git} />}
          canBack={route.canBack}
          canForward={route.canForward}
          canUp={canUp}
          onBack={route.back}
          onForward={route.forward}
          onUp={goUp}
          dir={dir}
          section={mode === 'images' ? 'images' : null}
          sectionLabel={sectionLabel}
          query={q}
          onNavigate={(p) => navigateTo(p)}
          subfolders={subfolders}
          onOpenSubfolders={ensure}
          searchText={searchText}
          onSearchText={setSearchText}
          onSearchClear={() => {
            setSearchText('')
            go({ q: '' })
            searchRef.current?.focus()
          }}
          onSearchExit={() => {
            if (items.length) {
              const i = selectedIndex >= 0 ? selectedIndex : 0
              setSelectedId(items[i].id)
              apiRef.current?.focusIndex(i)
            } else scrollRef.current?.focus()
          }}
          searchRef={searchRef}
          notify={notify}
        />
        <WorktreeBanner {...slotProps} git={git} />
        <div className="fb-body">
          {showPanel && (
            <FilesTreePanel
              folderName={folderName}
              dir={dir}
              section={mode === 'images' ? 'images' : mode === 'git' ? view : null}
              searching={mode === 'search'}
              expanded={expanded}
              onToggle={(p) =>
                setExpanded((e) => {
                  const n = new Set(e)
                  if (n.has(p)) n.delete(p)
                  else n.add(p)
                  return n
                })
              }
              onNavigate={(p) => navigateTo(p)}
              onShowSection={showSection}
              dirSlot={listing.dir}
              showHidden={prefs.showHidden}
              width={prefs.treeWidth}
              onResize={(w) => setPrefs({ treeWidth: w })}
              isPhone={isPhone}
              sheetOpen={sheetOpen}
              onCloseSheet={() => setSheetOpen(false)}
              quickAccessExtra={<ChangedQuickAccess {...gitSlotProps} />}
            />
          )}
          <div className="fb-workspace">
            <section className="fb-content" aria-label="Files">
              <FilesCommandBar
                canOpen={!!selectedItem && canOpen(selectedItem.entry)}
                canCopy={!!selectedItem}
                onOpen={() => selectedItem && openItem(selectedItem)}
                onCopyPath={() => selectedItem && copyPath(selectedItem.path)}
                sortKey={prefs.sortKey}
                sortDir={prefs.sortDir}
                onSort={onSort}
                viewMode={prefs.viewMode}
                onViewMode={(m) => setPrefs({ viewMode: m })}
                showHidden={prefs.showHidden}
                onToggleHidden={() => setPrefs({ showHidden: !prefs.showHidden })}
                previewOpen={previewShown}
                onTogglePreview={() =>
                  isPhone
                    ? setPhonePreview((p) => !p)
                    : setPrefs({ previewOpen: !prefs.previewOpen })
                }
                compareSlot={<CompareWithMainButton {...gitSlotProps} />}
              />
              <div
                className="fb-scroll"
                ref={scrollRef}
                tabIndex={-1}
                onContextMenu={(e) => {
                  if ((e.target as HTMLElement).closest('[data-fb-index]'))
                    ctx.triggerProps.onContextMenu(e)
                }}
                onKeyDown={ctx.triggerProps.onKeyDown}
                data-testid="files-scroll"
              >
                {content}
              </div>
            </section>
            {previewShown && (
              <FilePreviewPane
                {...slotProps}
                contentController={contentController}
                onOpen={() => selectedItem && openItem(selectedItem)}
                onClose={() =>
                  isPhone ? setPhonePreview(false) : setPrefs({ previewOpen: false })
                }
              />
            )}
          </div>
        </div>
        <FilesStatusBar
          count={items.length}
          selected={
            selectedItem
              ? selectedItem.entry.kind === 'dir'
                ? 'folder'
                : formatSize(selectedItem.entry.size)
              : null
          }
          hiddenCount={hiddenCount}
          note={mode === 'dir' ? (dirSlot?.data?.git_note ?? null) : null}
          viewMode={prefs.viewMode}
          gitSlot={<GitStatusSummary {...gitSlotProps} />}
          liveSlot={<LiveIndicator live={live} refetchAll={refetchAll} />}
        />
      </div>
      {isPhone && sheetOpen && (
        <div className="fb-scrim" onClick={() => setSheetOpen(false)} aria-hidden="true" />
      )}
      <FileViewer
        {...slotProps}
        file={openFile}
        onClose={() => setOpenFile(null)}
        onOpenFile={setOpenFile}
        siblings={siblings}
        contentController={contentController}
      />
      {ctx.menu}
      {toast && (
        <Toast
          key={toast.id}
          message={toast.message}
          onDismiss={dismissToast}
          timeoutMs={5000}
          testId="files-toast"
        />
      )}
    </div>
  )
}

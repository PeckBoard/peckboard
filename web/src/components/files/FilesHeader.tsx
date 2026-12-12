import { useEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { MenuButton, type MenuItem } from '../Dropdown'
import { Icon } from './FilesIcons'
import { normalizeTypedPath, splitPath, type FilesSection } from '../../lib/filesUtil'

interface Props {
  folderName: string
  onBackToFolders: () => void
  /** Folder panel toggle: collapses the panel (desktop) or opens its sheet (phone). */
  panelOpen: boolean
  onTogglePanel: () => void
  /** Worktree switcher slot (card 6). */
  switcher: ReactNode
  canBack: boolean
  canForward: boolean
  canUp: boolean
  onBack: () => void
  onForward: () => void
  onUp: () => void
  /** Directory shown (tree-relative). */
  dir: string
  section: FilesSection | null
  sectionLabel: string | null
  query: string
  onNavigate: (dir: string) => void
  /** Subfolder menu items of a breadcrumb segment (`null` = not loaded yet). */
  subfolders: (path: string) => MenuItem[] | null
  /** Load a segment's subfolders when its menu opens. */
  onOpenSubfolders: (path: string) => void
  searchText: string
  onSearchText: (text: string) => void
  onSearchClear: () => void
  /** Arrow Down from the search box moves into the listing. */
  onSearchExit: () => void
  searchRef: RefObject<HTMLInputElement | null>
  notify: (message: string) => void
}

/**
 * Header row: ‹ Folders, panel toggle, worktree switcher, back / forward /
 * up, a typeable breadcrumb whose chevrons list each segment's subfolders,
 * and name search.
 */
export default function FilesHeader({
  folderName,
  onBackToFolders,
  panelOpen,
  onTogglePanel,
  switcher,
  canBack,
  canForward,
  canUp,
  onBack,
  onForward,
  onUp,
  dir,
  section,
  sectionLabel,
  query,
  onNavigate,
  subfolders,
  onOpenSubfolders,
  searchText,
  onSearchText,
  onSearchClear,
  onSearchExit,
  searchRef,
  notify,
}: Props) {
  const [editing, setEditing] = useState(false)
  const [typed, setTyped] = useState('')
  const inputRef = useRef<HTMLInputElement | null>(null)
  const crumbsRef = useRef<HTMLDivElement | null>(null)

  // Keep the deepest segment in view when the path is longer than the bar.
  useEffect(() => {
    const el = crumbsRef.current
    if (el) el.scrollLeft = el.scrollWidth
  }, [dir, section, query])

  useEffect(() => {
    if (editing) inputRef.current?.select()
  }, [editing])

  const startEditing = () => {
    setTyped(`/${dir}`)
    setEditing(true)
  }
  const submitTyped = () => {
    const path = normalizeTypedPath(typed)
    if (path === null) {
      notify('That path is outside this folder')
      return
    }
    setEditing(false)
    onNavigate(path)
  }

  // A section (Images) replaces the location: Home › Images.
  const parts = section ? [] : splitPath(dir)
  const chain = [
    { path: '', name: folderName },
    ...parts.map((name, i) => ({ path: parts.slice(0, i + 1).join('/'), name })),
  ]

  const chevron = (path: string, name: string) => {
    const items = subfolders(path)
    return (
      <MenuButton
        items={items ?? []}
        ariaLabel={`Folders in ${name}`}
        title={`Folders in ${name}`}
        triggerClassName="fb-crumb-dd"
        align="left"
        emptyLabel={items === null ? 'Loading…' : 'No subfolders'}
        searchable={(items?.length ?? 0) > 12}
        searchPlaceholder="Filter folders…"
        listLabel={`Folders in ${name}`}
        onOpen={() => onOpenSubfolders(path)}
        testId={`files-crumb-menu-${path || 'root'}`}
      >
        <Icon name="chev" />
      </MenuButton>
    )
  }

  return (
    <nav className="fb-navbar" aria-label="File navigation">
      <button
        type="button"
        className="fb-btn fb-pb-back"
        onClick={onBackToFolders}
        aria-label="Back to Folders"
        title="Back to Folders"
        data-testid="files-back-to-folders"
      >
        <Icon name="left" />
        <span className="fb-pb-back-l">Folders</span>
      </button>
      <button
        type="button"
        className="fb-iconbtn fb-side-tgl"
        onClick={onTogglePanel}
        aria-pressed={panelOpen}
        aria-label={panelOpen ? 'Hide folder panel' : 'Show folder panel'}
        title={panelOpen ? 'Hide folder panel' : 'Show folder panel'}
        data-testid="files-panel-toggle"
      >
        <Icon name="sidebar" />
      </button>
      {switcher}
      <div className="fb-vsep fb-nav-sep" />
      <div className="fb-navgroup">
        <button
          type="button"
          className="fb-iconbtn"
          onClick={onBack}
          disabled={!canBack}
          aria-label="Back"
          title="Back"
          data-testid="files-nav-back"
        >
          <Icon name="left" />
        </button>
        <button
          type="button"
          className="fb-iconbtn"
          onClick={onForward}
          disabled={!canForward}
          aria-label="Forward"
          title="Forward"
          data-testid="files-nav-forward"
        >
          <Icon name="right" />
        </button>
        <button
          type="button"
          className="fb-iconbtn"
          onClick={onUp}
          disabled={!canUp}
          aria-label="Up one level"
          title="Up one level (Backspace)"
          data-testid="files-nav-up"
        >
          <Icon name="up" />
        </button>
      </div>
      <div className={`fb-address${editing ? ' fb-editing' : ''}`} data-testid="files-address">
        {editing ? (
          <input
            ref={inputRef}
            className="fb-addr-input"
            aria-label="Folder path"
            spellCheck={false}
            autoComplete="off"
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
            onBlur={() => setEditing(false)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                submitTyped()
              } else if (e.key === 'Escape') {
                e.preventDefault()
                e.stopPropagation()
                setEditing(false)
              }
            }}
            data-testid="files-address-input"
          />
        ) : (
          <>
            <div className="fb-crumbs" ref={crumbsRef} data-testid="files-breadcrumb">
              {chain.map((c, i) => {
                const last = i === chain.length - 1
                const current = last && !section && !query
                return (
                  <span className="fb-crumb-seg" key={c.path || '/'}>
                    <button
                      type="button"
                      className="fb-crumb"
                      aria-current={current ? 'page' : undefined}
                      onClick={() => onNavigate(c.path)}
                      data-testid={`files-crumb-${c.path || 'root'}`}
                    >
                      {i === 0 && <Icon name="home" />}
                      {c.name}
                    </button>
                    {chevron(c.path, c.name)}
                  </span>
                )
              })}
              {section && sectionLabel && (
                <span className="fb-crumb" aria-current="page">
                  {section === 'images' && <Icon name="image" />}
                  {sectionLabel}
                </span>
              )}
              {query && <span className="fb-crumb-chip">Search results for “{query}”</span>}
            </div>
            <button
              type="button"
              className="fb-addr-fill"
              onClick={startEditing}
              aria-label="Type a path"
              title="Click to type a path"
              data-testid="files-address-fill"
            />
          </>
        )}
      </div>
      <div className="fb-search" role="search">
        <Icon name="search" />
        <input
          ref={searchRef}
          type="search"
          placeholder={`Search ${folderName}`}
          aria-label="Search files by name"
          autoComplete="off"
          spellCheck={false}
          value={searchText}
          onChange={(e) => onSearchText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Escape') {
              e.preventDefault()
              if (searchText) onSearchClear()
              else onSearchExit()
            } else if (e.key === 'ArrowDown') {
              e.preventDefault()
              onSearchExit()
            }
          }}
          data-testid="files-search"
        />
        {searchText ? (
          <button
            type="button"
            className="fb-iconbtn fb-sm"
            onClick={onSearchClear}
            aria-label="Clear search"
            data-testid="files-search-clear"
          >
            <Icon name="x" />
          </button>
        ) : (
          <span className="fb-kbd" aria-hidden="true">
            /
          </span>
        )}
      </div>
    </nav>
  )
}

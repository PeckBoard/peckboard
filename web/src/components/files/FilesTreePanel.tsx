import { useRef, type ReactNode } from 'react'
import { FolderGlyph, Icon } from './FilesIcons'
import type { DirSlot } from './useListing'
import { compareNames, joinPath, type FilesSection } from '../../lib/filesUtil'
import { TREE_MAX_WIDTH, TREE_MIN_WIDTH, clampTreeWidth } from '../../store/filesPrefs'

interface Props {
  folderName: string
  /** Directory shown (tree-relative). */
  dir: string
  section: FilesSection | null
  searching: boolean
  expanded: ReadonlySet<string>
  onToggle: (path: string) => void
  onNavigate: (dir: string) => void
  onShowSection: (section: FilesSection | null) => void
  dirSlot: (path: string) => DirSlot | undefined
  showHidden: boolean
  width: number
  onResize: (width: number) => void
  /** Phone layout: the panel is a slide-over sheet. */
  isPhone: boolean
  sheetOpen: boolean
  onCloseSheet: () => void
  /** Extra Quick Access rows (Changed by Git, card 6). */
  quickAccessExtra: ReactNode
}

/**
 * Folder panel: Quick Access (Home, Images, plus the git card's rows) and a
 * lazily loaded folder tree. Collapsible and resizable (168-340 px) with a
 * page-local splitter; a slide-over sheet on phones.
 */
export default function FilesTreePanel({
  folderName,
  dir,
  section,
  searching,
  expanded,
  onToggle,
  onNavigate,
  onShowSection,
  dirSlot,
  showHidden,
  width,
  onResize,
  isPhone,
  sheetOpen,
  onCloseSheet,
  quickAccessExtra,
}: Props) {
  const drag = useRef<{ x: number; w: number } | null>(null)
  const panelRef = useRef<HTMLElement | null>(null)

  const onPointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    e.preventDefault()
    e.currentTarget.setPointerCapture(e.pointerId)
    drag.current = { x: e.clientX, w: width }
    panelRef.current?.closest('.fb-app')?.classList.add('fb-resizing')
  }
  const onPointerMove = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!drag.current) return
    onResize(clampTreeWidth(drag.current.w + e.clientX - drag.current.x))
  }
  const endDrag = (e: React.PointerEvent<HTMLDivElement>) => {
    if (!drag.current) return
    drag.current = null
    e.currentTarget.releasePointerCapture?.(e.pointerId)
    panelRef.current?.closest('.fb-app')?.classList.remove('fb-resizing')
  }
  const onResizerKey = (e: React.KeyboardEvent<HTMLDivElement>) => {
    const step = e.shiftKey ? 48 : 16
    if (e.key === 'ArrowLeft') onResize(clampTreeWidth(width - step))
    else if (e.key === 'ArrowRight') onResize(clampTreeWidth(width + step))
    else if (e.key === 'Home') onResize(TREE_MIN_WIDTH)
    else if (e.key === 'End') onResize(TREE_MAX_WIDTH)
    else return
    e.preventDefault()
    e.stopPropagation()
  }

  const homeActive = !section && !searching && dir === ''

  const node = (path: string, name: string, depth: number): ReactNode => {
    const slot = dirSlot(path)
    const open = expanded.has(path)
    const subs = (slot?.data?.entries ?? [])
      .filter((e) => e.kind === 'dir' && !e.unsupported && (showHidden || !e.hidden))
      .sort((a, b) => compareNames(a.name, b.name))
    const known = !!slot?.data
    const leaf = known && subs.length === 0
    const active = !section && !searching && dir === path
    return (
      <div key={path || '/'}>
        <div className="fb-tree-row" style={{ paddingLeft: depth * 14 }}>
          <button
            type="button"
            className={`fb-twisty${open ? ' fb-open' : ''}${leaf ? ' fb-none' : ''}`}
            onClick={() => onToggle(path)}
            aria-label={`${open ? 'Collapse' : 'Expand'} ${name}`}
            aria-expanded={open}
            tabIndex={leaf ? -1 : 0}
            aria-hidden={leaf || undefined}
            data-testid={`files-tree-toggle-${path || 'root'}`}
          >
            <Icon name="chev" />
          </button>
          <button
            type="button"
            className={`fb-nav-item${active ? ' fb-active' : ''}`}
            aria-current={active ? 'page' : undefined}
            onClick={() => onNavigate(path)}
            title={name}
            data-testid={`files-tree-${path || 'root'}`}
          >
            <span className="fb-ni fb-ni-folder">
              <FolderGlyph empty={leaf && (slot?.data?.entries.length ?? 0) === 0} />
            </span>
            <span className="fb-nl">{name}</span>
          </button>
        </div>
        {open && slot?.loading && !slot.data && (
          <div className="fb-tree-note" style={{ paddingLeft: depth * 14 + 34 }}>
            Loading…
          </div>
        )}
        {open && slot?.error && !slot.data && (
          <div className="fb-tree-note" style={{ paddingLeft: depth * 14 + 34 }}>
            Could not load
          </div>
        )}
        {open && subs.map((e) => node(joinPath(path, e.name), e.name, depth + 1))}
      </div>
    )
  }

  const hidden = isPhone ? !sheetOpen : false
  return (
    <aside
      ref={panelRef}
      className={`fb-sidebar${isPhone && sheetOpen ? ' fb-sheet-open' : ''}`}
      aria-label="Folder panel"
      style={isPhone ? undefined : { width }}
      data-testid="files-tree-panel"
      aria-hidden={hidden || undefined}
      inert={hidden || undefined}
    >
      <div className="fb-sheet-head">
        <b>{folderName}</b>
        <button
          type="button"
          className="fb-iconbtn"
          onClick={onCloseSheet}
          aria-label="Close folder panel"
          title="Close (Esc)"
          data-testid="files-sheet-close"
        >
          <Icon name="x" />
        </button>
      </div>
      <div className="fb-side-scroll">
        <div className="fb-side-h">Quick Access</div>
        <button
          type="button"
          className={`fb-nav-item${homeActive ? ' fb-active' : ''}`}
          onClick={() => onNavigate('')}
          data-testid="files-quick-home"
        >
          <span className="fb-ni">
            <Icon name="home" />
          </span>
          <span className="fb-nl">Home</span>
        </button>
        <button
          type="button"
          className={`fb-nav-item${section === 'images' ? ' fb-active' : ''}`}
          aria-current={section === 'images' ? 'page' : undefined}
          onClick={() => onShowSection('images')}
          data-testid="files-quick-images"
        >
          <span className="fb-ni">
            <Icon name="image" />
          </span>
          <span className="fb-nl">Images</span>
        </button>
        {quickAccessExtra}
        <div className="fb-side-h">Folders</div>
        <div className="fb-tree">{node('', folderName, 0)}</div>
      </div>
      {!isPhone && (
        <div
          className="fb-resizer"
          role="separator"
          tabIndex={0}
          aria-orientation="vertical"
          aria-label="Resize folder panel"
          aria-valuemin={TREE_MIN_WIDTH}
          aria-valuemax={TREE_MAX_WIDTH}
          aria-valuenow={width}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={endDrag}
          onPointerCancel={endDrag}
          onKeyDown={onResizerKey}
          data-testid="files-tree-resizer"
        />
      )}
    </aside>
  )
}

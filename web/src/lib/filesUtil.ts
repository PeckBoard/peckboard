/**
 * Pure helpers for the folder file browser: paths, the page URL, sorting,
 * labels and per-slot request ordering. No DOM, no fetch — covered by
 * `web/e2e/tests/files-util.spec.ts`.
 */
import type { Entry, FileClass, GitMark } from './folderFiles'

// ── Paths ─────────────────────────────────────────────────────────────────

/** Tree-relative directory/file paths use `/`, no leading or trailing slash;
 *  `""` is the tree root. */
export function joinPath(dir: string, name: string): string {
  return dir ? `${dir}/${name}` : name
}

export function parentPath(path: string): string {
  const i = path.lastIndexOf('/')
  return i < 0 ? '' : path.slice(0, i)
}

export function baseName(path: string): string {
  const i = path.lastIndexOf('/')
  return i < 0 ? path : path.slice(i + 1)
}

export function splitPath(path: string): string[] {
  return path ? path.split('/') : []
}

/** Every ancestor of `path`, root first, excluding `path` itself:
 *  `a/b/c` → `["", "a", "a/b"]`. */
export function ancestorsOf(path: string): string[] {
  const parts = splitPath(path)
  const out: string[] = []
  for (let i = 0; i < parts.length; i++) out.push(parts.slice(0, i).join('/'))
  return out
}

/** True when `path` is `dir` or lies under it. */
export function isWithin(path: string, dir: string): boolean {
  return dir === '' || path === dir || path.startsWith(`${dir}/`)
}

/**
 * Normalise a path the user typed in the address bar: `\` → `/`, repeated
 * and edge slashes dropped, `.` segments removed. Returns `null` for a path
 * that tries to leave the tree (`..`) or names `.git`, which the server
 * refuses anyway.
 */
export function normalizeTypedPath(input: string): string | null {
  const parts: string[] = []
  for (const raw of input.replace(/\\/g, '/').split('/')) {
    const seg = raw.trim() === '' ? '' : raw
    if (seg === '' || seg === '.') continue
    if (seg === '..') return null
    if (seg.toLowerCase() === '.git') return null
    parts.push(seg)
  }
  return parts.join('/')
}

// ── Page URL ──────────────────────────────────────────────────────────────

/** Sections that replace the directory listing. Card 4 builds `images`;
 *  `changed` and `compare` belong to the git card. */
export type FilesSection = 'images' | 'changed' | 'compare'

const SECTIONS: readonly FilesSection[] = ['images', 'changed', 'compare']

export interface FilesLocation {
  folderId: string
  /** Tree-relative directory shown. */
  dir: string
  /** Folder-relative worktree path (`?worktree=`); `""` = folder root. */
  worktree: string
  /** Name search (`?q=`); `""` = none. */
  q: string
  /** Section (`?view=`) shown instead of the directory; `null` = directory. */
  view: FilesSection | null
}

/** Parse `/folders/<id>/files[/<dir…>]?worktree=&q=&view=`. Returns `null`
 *  when the pathname is not a files page. */
export function parseFilesLocation(pathname: string, search: string): FilesLocation | null {
  const segs = pathname.split('/').filter(Boolean)
  if (segs[0] !== 'folders' || !segs[1] || segs[2] !== 'files') return null
  let dirParts: string[]
  try {
    dirParts = segs.slice(3).map((s) => decodeURIComponent(s))
  } catch {
    dirParts = []
  }
  const dir = normalizeTypedPath(dirParts.join('/')) ?? ''
  const sp = new URLSearchParams(search)
  const view = sp.get('view')
  let worktree = sp.get('worktree') ?? ''
  worktree = normalizeTypedPath(worktree) ?? ''
  let folderId = segs[1]
  try {
    folderId = decodeURIComponent(segs[1])
  } catch {
    /* keep raw */
  }
  return {
    folderId,
    dir,
    worktree,
    q: sp.get('q') ?? '',
    view: SECTIONS.includes(view as FilesSection) ? (view as FilesSection) : null,
  }
}

/** Inverse of `parseFilesLocation`; each directory segment is encoded on its own. */
export function buildFilesUrl(loc: FilesLocation): string {
  let url = `/folders/${encodeURIComponent(loc.folderId)}/files`
  for (const seg of splitPath(loc.dir)) url += `/${encodeURIComponent(seg)}`
  const sp = new URLSearchParams()
  if (loc.worktree) sp.set('worktree', loc.worktree)
  if (loc.q) sp.set('q', loc.q)
  if (loc.view) sp.set('view', loc.view)
  const s = sp.toString()
  return s ? `${url}?${s}` : url
}

export function sameLocation(a: FilesLocation, b: FilesLocation): boolean {
  return (
    a.folderId === b.folderId &&
    a.dir === b.dir &&
    a.worktree === b.worktree &&
    a.q === b.q &&
    a.view === b.view
  )
}

// ── Sorting and filtering ─────────────────────────────────────────────────

export type SortKey = 'name' | 'modified' | 'type' | 'size'
export type SortDir = 1 | -1

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' })

/** Name order ignores one leading dot, so `.env` sorts with `env`. */
export function compareNames(a: string, b: string): number {
  return collator.compare(a.replace(/^\./, ''), b.replace(/^\./, '')) || collator.compare(a, b)
}

/** Directories first, then by `key` in `dir` order; ties broken by name. */
export function sortEntries<T extends Entry>(
  entries: readonly T[],
  key: SortKey,
  dir: SortDir,
): T[] {
  return [...entries].sort((a, b) => {
    const ad = a.kind === 'dir'
    const bd = b.kind === 'dir'
    if (ad !== bd) return ad ? -1 : 1
    let c = 0
    if (key === 'size') c = a.size - b.size
    else if (key === 'modified') c = b.mtime_ms - a.mtime_ms
    else if (key === 'type') c = collator.compare(typeLabel(a), typeLabel(b))
    if (c === 0 && key !== 'name') return compareNames(a.name, b.name)
    if (key === 'name') c = compareNames(a.name, b.name)
    return c * dir
  })
}

export function visibleEntries<T extends Entry>(entries: readonly T[], showHidden: boolean): T[] {
  return showHidden ? [...entries] : entries.filter((e) => !e.hidden)
}

// ── Labels ────────────────────────────────────────────────────────────────

export function extOf(name: string): string {
  const i = name.lastIndexOf('.')
  return i > 0 ? name.slice(i + 1).toLowerCase() : ''
}

const TYPE_NAMES: Record<string, string> = {
  rs: 'Rust source',
  ts: 'TypeScript',
  tsx: 'TypeScript (React)',
  js: 'JavaScript',
  jsx: 'JavaScript (React)',
  mjs: 'JavaScript',
  cjs: 'JavaScript',
  py: 'Python script',
  go: 'Go source',
  java: 'Java source',
  kt: 'Kotlin source',
  c: 'C source',
  h: 'C header',
  cpp: 'C++ source',
  hpp: 'C++ header',
  cs: 'C# source',
  rb: 'Ruby script',
  php: 'PHP script',
  sh: 'Shell script',
  bash: 'Shell script',
  zsh: 'Shell script',
  sql: 'SQL',
  css: 'Stylesheet',
  scss: 'Stylesheet',
  html: 'HTML document',
  htm: 'HTML document',
  json: 'JSON',
  toml: 'TOML',
  yaml: 'YAML',
  yml: 'YAML',
  xml: 'XML',
  md: 'Markdown',
  markdown: 'Markdown',
  txt: 'Text document',
  log: 'Log file',
  csv: 'CSV table',
  tsv: 'TSV table',
  pdf: 'PDF document',
  png: 'PNG image',
  jpg: 'JPEG image',
  jpeg: 'JPEG image',
  gif: 'GIF image',
  webp: 'WebP image',
  svg: 'SVG image',
  avif: 'AVIF image',
  bmp: 'Bitmap image',
  ico: 'Icon',
  mp4: 'MP4 video',
  webm: 'WebM video',
  mov: 'QuickTime video',
  mkv: 'Matroska video',
  mp3: 'MP3 audio',
  wav: 'WAV audio',
  ogg: 'Ogg audio',
  flac: 'FLAC audio',
  m4a: 'M4A audio',
  zip: 'Zip archive',
  gz: 'Gzip archive',
  tgz: 'Gzip archive',
  tar: 'Tar archive',
  xz: 'XZ archive',
  '7z': '7-Zip archive',
  lock: 'Lock file',
  db: 'Database',
  sqlite: 'SQLite database',
  wasm: 'WebAssembly',
  exe: 'Program',
  so: 'Shared library',
  dll: 'Shared library',
}

const CLASS_NAMES: Record<FileClass, string> = {
  image: 'Image',
  code: 'Source file',
  markdown: 'Markdown',
  csv: 'CSV table',
  text: 'Text document',
  pdf: 'PDF document',
  video: 'Video',
  audio: 'Audio',
  archive: 'Archive',
  binary: 'File',
}

/** Human type column / preview label for an entry. */
export function typeLabel(e: Pick<Entry, 'name' | 'kind' | 'class_hint'>): string {
  if (e.kind === 'dir') return 'Folder'
  if (e.kind === 'symlink') return 'Link'
  if (e.kind === 'other') return 'Special file'
  const ext = extOf(e.name)
  if (TYPE_NAMES[ext]) return TYPE_NAMES[ext]
  if (e.class_hint) return CLASS_NAMES[e.class_hint]
  return ext ? `${ext.toUpperCase()} file` : 'File'
}

/** Binary-unit size: `0 B`, `812 B`, `2.4 KB`, `13 MB`, `1.2 GB`. */
export function formatSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—'
  if (bytes < 1024) return `${bytes} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let v = bytes / 1024
  let i = 0
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024
    i++
  }
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`
}

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']

/** Relative modified time: `Just now`, `5 min ago`, `3 h ago`, `Yesterday`,
 *  `4 days ago`, then a date (`12 Mar` this year, `12 Mar 2024` before). */
export function formatModified(ms: number, now: number = Date.now()): string {
  if (!ms) return '—'
  const diff = now - ms
  if (diff < 60_000) return 'Just now'
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)} min ago`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)} h ago`
  if (diff < 2 * 86_400_000) return 'Yesterday'
  if (diff < 7 * 86_400_000) return `${Math.floor(diff / 86_400_000)} days ago`
  const d = new Date(ms)
  const year = new Date(now).getFullYear() === d.getFullYear() ? '' : ` ${d.getFullYear()}`
  return `${d.getDate()} ${MONTHS[d.getMonth()]}${year}`
}

/** Full timestamp for a tooltip: `12 Mar 2026, 14:05`. */
export function formatStamp(ms: number): string {
  if (!ms) return ''
  const d = new Date(ms)
  const hh = String(d.getHours()).padStart(2, '0')
  const mm = String(d.getMinutes()).padStart(2, '0')
  return `${d.getDate()} ${MONTHS[d.getMonth()]} ${d.getFullYear()}, ${hh}:${mm}`
}

/** One-letter marker and title for a git status. */
export function gitMarkLabel(mark: GitMark): { letter: string; title: string } {
  switch (mark) {
    case 'modified':
      return { letter: 'M', title: 'Modified since the last commit' }
    case 'added':
      return { letter: 'A', title: 'Added, not committed yet' }
    case 'untracked':
      return { letter: 'U', title: 'New, not tracked by Git yet' }
    case 'renamed':
      return { letter: 'R', title: 'Renamed, not committed yet' }
    case 'conflicted':
      return { letter: 'C', title: 'Merge conflict' }
    case 'changed':
      return { letter: '•', title: 'Contains changes' }
  }
}

// ── What may be done with an entry ────────────────────────────────────────

/** Only regular files and directories with a UTF-8 name can be opened. */
export function canOpen(e: Pick<Entry, 'kind' | 'unsupported'>): boolean {
  return (e.kind === 'file' || e.kind === 'dir') && !e.unsupported
}

/** Why an entry cannot be opened, for its tooltip / sub line. */
export function blockedReason(e: Pick<Entry, 'kind' | 'unsupported'>): string | null {
  if (e.unsupported) return 'Name is not valid text; cannot be opened'
  if (e.kind === 'symlink') return 'Link, not followed'
  if (e.kind === 'other') return 'Special file; cannot be opened'
  return null
}

export const THUMB_MAX_BYTES = 5 * 1024 * 1024

/** Files that get an image thumbnail through a media grant. */
export function wantsThumbnail(
  e: Pick<Entry, 'kind' | 'class_hint' | 'size' | 'unsupported'>,
): boolean {
  return (
    e.kind === 'file' && !e.unsupported && e.class_hint === 'image' && e.size <= THUMB_MAX_BYTES
  )
}

// ── Identity and request ordering ─────────────────────────────────────────

/** Row identity in a directory listing: tree, directory and `Entry.key`. */
export function listingRowId(tree: string, dir: string, key: string): string {
  return `${tree}\u0000${dir}\u0000${key}`
}

/** Row identity in search / Images results: tree and the match's full path. */
export function searchRowId(tree: string, path: string): string {
  return `${tree}\u0000\u0001${path}`
}

/** Cache key of one directory listing. */
export function dirSlotKey(tree: string, dir: string): string {
  return `${tree}\u0000${dir}`
}

export interface SlotTicket {
  slot: string
  seq: number
  /** What the slot showed when the request started (tree + path). */
  ident: string
}

/**
 * Per-slot request ordering. Each data slot (a directory listing, the search
 * result, the selected file's stat, a media grant) has its own counter:
 * `begin` hands out a ticket, and a response may be applied only while
 * `isCurrent(ticket, ident)` — it is the newest request for that slot and the
 * slot still shows the same tree and path.
 */
export class SlotOrder {
  private seqs = new Map<string, number>()

  begin(slot: string, ident: string): SlotTicket {
    const seq = (this.seqs.get(slot) ?? 0) + 1
    this.seqs.set(slot, seq)
    return { slot, seq, ident }
  }

  isCurrent(ticket: SlotTicket, ident: string): boolean {
    return this.seqs.get(ticket.slot) === ticket.seq && ticket.ident === ident
  }

  /** Invalidate every outstanding request for `slot`. */
  cancel(slot: string): void {
    this.seqs.set(slot, (this.seqs.get(slot) ?? 0) + 1)
  }

  /** Invalidate every outstanding request of every slot. */
  cancelAll(): void {
    for (const k of this.seqs.keys()) this.cancel(k)
  }
}

/** Index to move to for a keyboard key in a grid of `cols` columns
 *  (`cols` = 1 for the list). Returns `current` when the key does nothing. */
export function moveIndex(key: string, current: number, count: number, cols: number): number {
  if (count <= 0) return -1
  if (current < 0) return key === 'End' ? count - 1 : 0
  const c = Math.max(1, cols)
  let next: number
  switch (key) {
    case 'ArrowRight':
      next = c > 1 ? current + 1 : current
      break
    case 'ArrowLeft':
      next = c > 1 ? current - 1 : current
      break
    case 'ArrowDown':
      next = current + c
      break
    case 'ArrowUp':
      next = current - c
      break
    case 'Home':
      next = 0
      break
    case 'End':
      next = count - 1
      break
    default:
      return current
  }
  return next < 0 || next >= count ? current : next
}

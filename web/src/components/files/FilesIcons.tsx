/**
 * Stroke icons and file-type glyphs of the file browser, ported from the
 * approved mockup (`design/file-browser/01b-explorer-in-peckboard.html`).
 * The app has no icon library; these stay page-local.
 */
import type { ReactNode } from 'react'
import type { Entry } from '../../lib/folderFiles'
import { extOf } from '../../lib/filesUtil'

const P: Record<string, ReactNode> = {
  left: <path d="M15 5l-7 7 7 7" />,
  right: <path d="M9 5l7 7-7 7" />,
  up: <path d="M12 19V5M5 12l7-7 7 7" />,
  down: <path d="M6 9l6 6 6-6" />,
  arrowDown: <path d="M12 5v14M5 12l7 7 7-7" />,
  refresh: (
    <>
      <path d="M20 11a8 8 0 1 0-2.3 5.7" />
      <path d="M20 4v7h-7" />
    </>
  ),
  search: (
    <>
      <circle cx="11" cy="11" r="7" />
      <path d="M20 20l-4-4" />
    </>
  ),
  x: <path d="M6 6l12 12M18 6L6 18" />,
  chev: <path d="M9 6l6 6-6 6" />,
  grid: (
    <>
      <rect x="4" y="4" width="7" height="7" rx="1.5" />
      <rect x="13" y="4" width="7" height="7" rx="1.5" />
      <rect x="4" y="13" width="7" height="7" rx="1.5" />
      <rect x="13" y="13" width="7" height="7" rx="1.5" />
    </>
  ),
  list: (
    <>
      <path d="M9 6h11M9 12h11M9 18h11" />
      <circle cx="4.5" cy="6" r="1" />
      <circle cx="4.5" cy="12" r="1" />
      <circle cx="4.5" cy="18" r="1" />
    </>
  ),
  eye: (
    <>
      <path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12z" />
      <circle cx="12" cy="12" r="3" />
    </>
  ),
  eyeoff: (
    <path d="M3 3l18 18M10.6 5.1A10 10 0 0 1 12 5c6.5 0 10 7 10 7a17 17 0 0 1-3.2 4.1M6.6 6.6C3.8 8.4 2 12 2 12s3.5 7 10 7a9.7 9.7 0 0 0 5.4-1.6M9.9 9.9a3 3 0 0 0 4.2 4.2" />
  ),
  pane: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <path d="M15 4v16" />
    </>
  ),
  sort: <path d="M7 4v16M3 16l4 4 4-4M17 20V4M13 8l4-4 4 4" />,
  open: <path d="M14 4h6v6M20 4l-9 9M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" />,
  copy: (
    <>
      <rect x="8" y="8" width="12" height="12" rx="2" />
      <path d="M16 8V5a1 1 0 0 0-1-1H5a1 1 0 0 0-1 1v10a1 1 0 0 0 1 1h3" />
    </>
  ),
  home: <path d="M4 11l8-7 8 7v9a1 1 0 0 1-1 1h-4v-6H9v6H5a1 1 0 0 1-1-1z" />,
  image: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <circle cx="9" cy="10" r="2" />
      <path d="M21 16l-5-5-9 9" />
    </>
  ),
  info: (
    <>
      <circle cx="12" cy="12" r="9" />
      <path d="M12 11v6M12 7.5v.01" />
    </>
  ),
  warn: (
    <>
      <path d="M12 3l10 18H2z" />
      <path d="M12 10v5M12 18v.01" />
    </>
  ),
  link: (
    <>
      <path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7" />
      <path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7" />
    </>
  ),
  sidebar: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2.5" />
      <path d="M9 4v16M5.5 8h1.5M5.5 11h1.5" />
    </>
  ),
  file: (
    <>
      <path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z" />
      <path d="M14 3v5h5" />
    </>
  ),
  lock: (
    <>
      <rect x="5" y="11" width="14" height="10" rx="2" />
      <path d="M8 11V8a4 4 0 0 1 8 0v3" />
    </>
  ),
  folderline: (
    <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />
  ),
}

export type IconName = keyof typeof P

/** A 24-grid stroke icon; decorative (`aria-hidden`). */
export function Icon({ name, className }: { name: IconName; className?: string }) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.8}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={className}
      aria-hidden="true"
      focusable="false"
    >
      {P[name]}
    </svg>
  )
}

const BADGE: Record<string, [string, string]> = {
  md: ['MD', '#3f83f8'],
  rs: ['RS', '#d9733f'],
  tsx: ['TSX', '#2f7ff0'],
  ts: ['TS', '#2f7ff0'],
  js: ['JS', '#c9a400'],
  jsx: ['JSX', '#c9a400'],
  py: ['PY', '#3572a5'],
  go: ['GO', '#00add8'],
  css: ['CSS', '#9b51e0'],
  html: ['HTML', '#e34c26'],
  toml: ['TOML', '#6b7a90'],
  yaml: ['YAML', '#6b7a90'],
  yml: ['YML', '#6b7a90'],
  json: ['JSON', '#c08f00'],
  txt: ['TXT', '#6b7a90'],
  csv: ['CSV', '#16a34a'],
  pdf: ['PDF', '#e5484d'],
  zip: ['ZIP', '#d97706'],
  gz: ['GZ', '#d97706'],
  wav: ['WAV', '#db2777'],
  mp3: ['MP3', '#db2777'],
  mp4: ['MP4', '#7c3aed'],
  webm: ['WEBM', '#7c3aed'],
  log: ['LOG', '#5b6b80'],
  png: ['PNG', '#0891b2'],
  jpg: ['JPG', '#0891b2'],
  jpeg: ['JPG', '#0891b2'],
  gif: ['GIF', '#0891b2'],
  webp: ['WEBP', '#0891b2'],
  svg: ['SVG', '#f97316'],
  sh: ['SH', '#4b5563'],
  lock: ['LOCK', '#6b7a90'],
}

const CLASS_BADGE: Record<string, [string, string]> = {
  image: ['IMG', '#0891b2'],
  video: ['VID', '#7c3aed'],
  audio: ['AUD', '#db2777'],
  archive: ['ARC', '#d97706'],
  pdf: ['PDF', '#e5484d'],
  csv: ['CSV', '#16a34a'],
  markdown: ['MD', '#3f83f8'],
  code: ['CODE', '#2f7ff0'],
  text: ['TXT', '#6b7a90'],
  binary: ['BIN', '#64748b'],
}

function DocLines() {
  return (
    <>
      <rect x="11" y="15" width="14" height="2.4" rx="1.2" fill="var(--fb-doc-line)" />
      <rect x="11" y="20" width="22" height="2.4" rx="1.2" fill="var(--fb-doc-line)" />
      <rect x="11" y="25" width="18" height="2.4" rx="1.2" fill="var(--fb-doc-line)" />
    </>
  )
}

function CodeLines({ color }: { color: string }) {
  return (
    <>
      <rect x="11" y="13" width="8" height="2.4" rx="1.2" fill={color} />
      <rect x="21" y="13" width="12" height="2.4" rx="1.2" fill="var(--fb-doc-line)" />
      <rect x="15" y="18" width="14" height="2.4" rx="1.2" fill="var(--fb-doc-line)" />
      <rect x="15" y="23" width="6" height="2.4" rx="1.2" fill={color} opacity=".6" />
      <rect x="23" y="23" width="12" height="2.4" rx="1.2" fill="var(--fb-doc-line)" />
      <rect x="11" y="28" width="5" height="2.4" rx="1.2" fill="var(--fb-doc-line)" />
    </>
  )
}

function ClassArt({ cls }: { cls: string | null }) {
  switch (cls) {
    case 'video':
      return (
        <>
          <rect x="11" y="10" width="26" height="18" rx="3" fill="#7c3aed" opacity=".18" />
          <path d="M21 14v10l8-5z" fill="#7c3aed" />
        </>
      )
    case 'audio':
      return (
        <path
          d="M21 13v11.5a3 3 0 1 1-2-2.8V13l9-2v9.5a3 3 0 1 1-2-2.8V14z"
          fill="#db2777"
          opacity=".85"
        />
      )
    case 'pdf':
      return (
        <path
          d="M14 26c4-9 6-13 5-15s-4 0-2 5 8 8 12 8 3-3-2-2-11 4-13 4z"
          fill="none"
          stroke="#e5484d"
          strokeWidth="1.6"
          strokeLinejoin="round"
        />
      )
    case 'archive':
      return (
        <>
          <rect x="20" y="3" width="5" height="3" fill="#d97706" />
          <rect x="25" y="6" width="5" height="3" fill="#d97706" />
          <rect x="20" y="9" width="5" height="3" fill="#d97706" />
          <rect x="25" y="12" width="5" height="3" fill="#d97706" />
          <rect x="20" y="15" width="5" height="3" fill="#d97706" />
          <rect
            x="21"
            y="20"
            width="8"
            height="9"
            rx="2"
            fill="none"
            stroke="#d97706"
            strokeWidth="1.8"
          />
        </>
      )
    case 'csv':
      return (
        <>
          <rect
            x="11"
            y="12"
            width="26"
            height="17"
            rx="2"
            fill="none"
            stroke="#16a34a"
            strokeWidth="1.5"
          />
          <path d="M11 18h26M11 23.5h26M20 12v17M28.5 12v17" stroke="#16a34a" strokeWidth="1.2" />
        </>
      )
    case 'markdown':
      return (
        <path
          d="M12 27V15l5 6 5-6v12M30 15v12M26 23l4 4 4-4"
          fill="none"
          stroke="#3f83f8"
          strokeWidth="2.2"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      )
    case 'image':
      return (
        <>
          <rect x="11" y="11" width="26" height="18" rx="2.5" fill="#0891b2" opacity=".14" />
          <circle cx="18" cy="17" r="2.6" fill="#0891b2" />
          <path d="M11 27l8-7 5 4 5-5 8 8" fill="none" stroke="#0891b2" strokeWidth="1.8" />
        </>
      )
    default:
      return <DocLines />
  }
}

/** Document glyph with a coloured type badge (`.fb-fi`). */
export function FileGlyph({ entry }: { entry: Pick<Entry, 'name' | 'class_hint'> }) {
  const ext = extOf(entry.name)
  const cls = entry.class_hint
  const [label, color] = BADGE[ext] ??
    (cls ? CLASS_BADGE[cls] : undefined) ?? [
      ext && ext.length <= 4 ? ext.toUpperCase() : 'FILE',
      '#6b7a90',
    ]
  const w = Math.max(18, label.length * 6.4 + 7)
  return (
    <svg viewBox="0 0 48 56" className="fb-fi" aria-hidden="true" focusable="false">
      <path
        d="M9 2.5h21l13 13V50a3.5 3.5 0 0 1-3.5 3.5H9A3.5 3.5 0 0 1 5.5 50V6A3.5 3.5 0 0 1 9 2.5z"
        fill="var(--fb-doc-bg)"
        stroke="var(--fb-doc-stroke)"
      />
      <path
        d="M30 2.5V12a3.5 3.5 0 0 0 3.5 3.5H43"
        fill="var(--fb-doc-fold)"
        stroke="var(--fb-doc-stroke)"
      />
      {cls === 'code' ? <CodeLines color={color} /> : <ClassArt cls={cls} />}
      <rect x="2" y="34" width={w} height="13" rx="3" fill={color} />
      <text
        x={2 + w / 2}
        y="43.4"
        textAnchor="middle"
        fontFamily="system-ui,Segoe UI,sans-serif"
        fontSize="8.2"
        fontWeight="800"
        fill="#fff"
        letterSpacing=".2"
      >
        {label}
      </text>
    </svg>
  )
}

/** Folder glyph (`.fb-fo`); `empty` drops the paper inside. */
export function FolderGlyph({ empty = false }: { empty?: boolean }) {
  return (
    <svg viewBox="0 0 56 46" className="fb-fo" aria-hidden="true" focusable="false">
      <path
        d="M3 7.5A3.5 3.5 0 0 1 6.5 4h13.2l4.8 4.8h25A3.5 3.5 0 0 1 53 12.3V39a3.5 3.5 0 0 1-3.5 3.5h-43A3.5 3.5 0 0 1 3 39z"
        fill="var(--fb-folder-back)"
      />
      {!empty && (
        <>
          <rect x="8" y="11" width="40" height="22" rx="2" fill="var(--fb-folder-paper)" />
          <rect x="11" y="13.5" width="34" height="2" rx="1" fill="var(--fb-doc-line)" />
        </>
      )}
      <path
        d="M3 18a3.5 3.5 0 0 1 3.5-3.5h43A3.5 3.5 0 0 1 53 18v21a3.5 3.5 0 0 1-3.5 3.5h-43A3.5 3.5 0 0 1 3 39z"
        fill="var(--fb-folder-front)"
      />
      <path d="M6.5 15.5h43" stroke="#fff" strokeOpacity=".45" strokeWidth="1" />
    </svg>
  )
}

/** Glyph for a link or special file: a document with a corner mark. */
export function SpecialGlyph({ kind }: { kind: 'symlink' | 'other' }) {
  return (
    <svg viewBox="0 0 48 56" className="fb-fi" aria-hidden="true" focusable="false">
      <path
        d="M9 2.5h21l13 13V50a3.5 3.5 0 0 1-3.5 3.5H9A3.5 3.5 0 0 1 5.5 50V6A3.5 3.5 0 0 1 9 2.5z"
        fill="var(--fb-doc-bg)"
        stroke="var(--fb-doc-stroke)"
        strokeDasharray="3 2"
      />
      <g
        transform="translate(12 16) scale(1)"
        fill="none"
        stroke="var(--text3)"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
      >
        {kind === 'symlink' ? (
          <>
            <path d="M9 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7" />
            <path d="M13 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7" />
          </>
        ) : (
          <>
            <circle cx="12" cy="12" r="9" />
            <path d="M12 7v6M12 16.5v.01" />
          </>
        )}
      </g>
    </svg>
  )
}

/** The right glyph for any entry. */
export function EntryGlyph({ entry }: { entry: Entry }) {
  if (entry.kind === 'dir') return <FolderGlyph />
  if (entry.kind === 'symlink' || entry.kind === 'other') return <SpecialGlyph kind={entry.kind} />
  return <FileGlyph entry={entry} />
}

/**
 * Viewer-only stroke icons from the approved mockup that the shared
 * `FilesIcons` set does not carry (zoom, fit, download, media, table).
 */
import type { ReactNode } from 'react'
import { Icon } from '../FilesIcons'

const V: Record<string, ReactNode> = {
  zin: (
    <>
      <circle cx="11" cy="11" r="7" />
      <path d="M20 20l-4-4M8 11h6M11 8v6" />
    </>
  ),
  zout: (
    <>
      <circle cx="11" cy="11" r="7" />
      <path d="M20 20l-4-4M8 11h6" />
    </>
  ),
  fit: (
    <path d="M4 9V5a1 1 0 0 1 1-1h4M15 4h4a1 1 0 0 1 1 1v4M20 15v4a1 1 0 0 1-1 1h-4M9 20H5a1 1 0 0 1-1-1v-4" />
  ),
  download: <path d="M12 4v11M7 10l5 5 5-5M5 20h14" />,
  table: (
    <>
      <rect x="3" y="4" width="18" height="16" rx="2" />
      <path d="M3 10h18M9 10v10" />
    </>
  ),
  note: (
    <>
      <path d="M9 18V5l11-2v13" />
      <circle cx="6.5" cy="18" r="2.5" />
      <circle cx="17.5" cy="16" r="2.5" />
    </>
  ),
  archive: (
    <>
      <rect x="3" y="4" width="18" height="5" rx="1.5" />
      <path d="M5 9v10a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1V9M10 13h4" />
    </>
  ),
  code: <path d="M8 7l-5 5 5 5M16 7l5 5-5 5M14 4l-4 16" />,
}

/** A viewer icon; falls back to the shared set for other names. */
export function VIcon({ name, className }: { name: string; className?: string }) {
  const p = V[name]
  if (!p) return <Icon name={name} className={className} />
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
      {p}
    </svg>
  )
}

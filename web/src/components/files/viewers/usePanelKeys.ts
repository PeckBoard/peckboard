import { useEffect, useRef, type RefObject } from 'react'
import { isTopDialog } from '../../../hooks/useDialogFocus'

/**
 * Viewer keys (arrows, zoom) wherever focus is inside the viewer panel, not
 * only on the stage, and while focus fell back to `<body>` (a prev / next
 * remounts the viewer and drops the focused button). Acts only while the
 * `.modal` around `anchor` is the top dialog; ignores text inputs, media
 * controls and modified keys. `handler` returns `true` when it used the key.
 */
export function usePanelKeys(
  anchor: RefObject<HTMLElement | null>,
  handler: (key: string) => boolean,
): void {
  const latest = useRef(handler)
  useEffect(() => {
    latest.current = handler
  })
  useEffect(() => {
    const panel = anchor.current?.closest<HTMLElement>('.modal')
    if (!panel) return
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey) return
      if (!isTopDialog(panel)) return
      const t = e.target as HTMLElement | null
      if (t && t !== document.body && !panel.contains(t)) return
      if (t?.closest('input, textarea, select, video, audio, [contenteditable="true"]')) return
      if (latest.current(e.key)) e.preventDefault()
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [anchor])
}

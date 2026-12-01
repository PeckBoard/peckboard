import { useCallback } from 'react'

/**
 * Callback ref for a horizontal scroller: marks it with `data-fade-start` /
 * `data-fade-end` ("true" while content is hidden past that edge), so CSS
 * can fade that edge as a "there is more" hint. Writes the attributes
 * straight to the DOM — no React state, no re-render on scroll.
 *
 * Re-measures on scroll, on the scroller's own resize, and when a child
 * changes size or is added / removed (a status label growing, a chip
 * appearing). A callback ref (React 19 cleanup form) rather than an effect,
 * so it attaches whenever the element mounts — e.g. after a loading state.
 */
export function useEdgeFade<T extends HTMLElement>() {
  return useCallback((el: T | null) => {
    if (!el) return
    const update = () => {
      const max = el.scrollWidth - el.clientWidth
      const start = max > 1 && el.scrollLeft > 1
      const end = max > 1 && el.scrollLeft < max - 1
      if (el.dataset.fadeStart !== String(start)) el.dataset.fadeStart = String(start)
      if (el.dataset.fadeEnd !== String(end)) el.dataset.fadeEnd = String(end)
    }
    update()
    el.addEventListener('scroll', update, { passive: true })
    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(update) : null
    const observeAll = () => {
      if (!ro) return
      ro.disconnect()
      ro.observe(el)
      for (const child of Array.from(el.children)) ro.observe(child)
    }
    observeAll()
    const mo =
      typeof MutationObserver !== 'undefined'
        ? new MutationObserver(() => {
            observeAll()
            update()
          })
        : null
    mo?.observe(el, { childList: true })
    return () => {
      el.removeEventListener('scroll', update)
      ro?.disconnect()
      mo?.disconnect()
    }
  }, [])
}

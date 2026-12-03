import type { Page } from '@playwright/test'

/** A network response can finish before its JSON consumer commits to React. */
export async function observeJsonPaint(page: Page, pathname: string, minRangeMs = 0) {
  await page.addInitScript(
    ({ pathname, minRangeMs }) => {
      const read = Response.prototype.json
      Response.prototype.json = async function () {
        const data = await read.call(this)
        const url = new URL(this.url)
        const span = Number(url.searchParams.get('to')) - Number(url.searchParams.get('from'))
        if (url.pathname === pathname && span >= minRangeMs) {
          requestAnimationFrame(() =>
            requestAnimationFrame(() => {
              const root = document.documentElement
              root.dataset.jsonPaintCount = String(Number(root.dataset.jsonPaintCount ?? 0) + 1)
            }),
          )
        }
        return data
      }
    },
    { pathname, minRangeMs },
  )
}

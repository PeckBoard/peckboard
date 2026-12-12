/**
 * Media grants for the viewers: a per-tree batcher (one `POST .../grants`
 * per tick, at most 100 items) with a short-lived cache, and Download.
 *
 * Grant URLs are only ever used by `<img>`, `<video>`, `<audio>`, `fetch`
 * and downloads, never opened as a document or framed.
 */
import {
  MAX_GRANT_BATCH,
  isGrantOk,
  requestGrants,
  type GrantDisposition,
  type GrantOk,
} from '../../../lib/folderFiles'
import { baseName } from '../../../lib/filesUtil'

/** Grants live 5 minutes on the server; reuse one for at most 4. */
const CACHE_MS = 4 * 60 * 1000

interface Pending {
  path: string
  disposition: GrantDisposition
  resolve: (g: GrantOk) => void
  reject: (e: Error) => void
}

export class GrantError extends Error {}

export class GrantBatcher {
  readonly folderId: string
  readonly tree: string
  private queue: Pending[] = []
  private timer: ReturnType<typeof setTimeout> | null = null
  private cache = new Map<string, { grant: GrantOk; at: number }>()

  constructor(folderId: string, tree: string) {
    this.folderId = folderId
    this.tree = tree
  }

  /** A grant for `path`. `fresh` skips the cache (after a 403 / 409 / error);
   *  `version` (for example the file's generation) keys the cache entry. */
  get(
    path: string,
    opts: { disposition?: GrantDisposition; fresh?: boolean; version?: string } = {},
  ): Promise<GrantOk> {
    const disposition = opts.disposition ?? 'inline'
    const key = `${disposition}\0${path}\0${opts.version ?? ''}`
    const hit = this.cache.get(key)
    if (!opts.fresh && hit && Date.now() - hit.at < CACHE_MS) return Promise.resolve(hit.grant)
    return new Promise<GrantOk>((resolve, reject) => {
      this.queue.push({
        path,
        disposition,
        resolve: (g) => {
          this.cache.set(key, { grant: g, at: Date.now() })
          resolve(g)
        },
        reject,
      })
      if (!this.timer) this.timer = setTimeout(() => this.flush(), 16)
    })
  }

  private flush() {
    this.timer = null
    const all = this.queue
    this.queue = []
    for (let at = 0; at < all.length; at += MAX_GRANT_BATCH) {
      const batch = all.slice(at, at + MAX_GRANT_BATCH)
      requestGrants(
        this.folderId,
        this.tree,
        batch.map((p) => ({ path: p.path, disposition: p.disposition })),
      ).then(
        (res) => {
          batch.forEach((p, k) => {
            const g = res.grants[k]
            if (g && isGrantOk(g)) p.resolve(g)
            else p.reject(new GrantError(g && 'error' in g ? g.error : 'No link for this file'))
          })
        },
        (e: unknown) => {
          const err = e instanceof Error ? e : new Error('Could not get a link for this file')
          batch.forEach((p) => p.reject(err))
        },
      )
    }
  }
}

/** Download a file of the tree through an attachment grant. */
export async function downloadFile(batcher: GrantBatcher, path: string): Promise<void> {
  const g = await batcher.get(path, { disposition: 'attachment', fresh: true })
  const a = document.createElement('a')
  a.href = g.url
  a.download = baseName(path)
  a.rel = 'noopener'
  a.style.display = 'none'
  document.body.appendChild(a)
  a.click()
  a.remove()
}

/**
 * Client for the read-only folder file browser API
 * (`/api/folders/<id>/files/...`, admin only). Types follow the API contract
 * in `design/file-browser/BUILD-PLAN.md` and the shapes recorded by cards 1-3
 * in `design/file-browser/HANDOFF.md`.
 *
 * Every fetcher throws `FilesApiError` on a non-2xx answer; its `code`
 * (`invalid_tree`, `not_found`, `changed`, `unsupported_platform`, …) tells a
 * vanished worktree from a vanished directory.
 */
import { authedFetch } from '../store/auth'

export type EntryKind = 'file' | 'dir' | 'symlink' | 'other'

export type FileClass =
  | 'image'
  | 'code'
  | 'markdown'
  | 'csv'
  | 'text'
  | 'pdf'
  | 'video'
  | 'audio'
  | 'archive'
  | 'binary'

/** Git status of one entry. Directories only ever carry `changed`. */
export type GitMark = 'modified' | 'added' | 'untracked' | 'renamed' | 'conflicted' | 'changed'

export interface Entry {
  name: string
  /** Stable, collision-free identity within the directory (`u:<name>` or `b:<hex>`). */
  key: string
  kind: EntryKind
  size: number
  mtime_ms: number
  hidden: boolean
  /** From the extension; `null` for anything that is not a file. */
  class_hint: FileClass | null
  /** Name is not valid UTF-8: shown with a lossy name, never opened. */
  unsupported?: boolean
  git?: GitMark
}

export interface ListResponse {
  entries: Entry[]
  truncated: boolean
  git_note?: string
}

export interface StatResponse {
  entry: Entry
  mime: string
  /** Authoritative class; `null` for a directory. */
  class: FileClass | null
  text: boolean
  generation: string
}

export interface TextWindow {
  text: string
  offset: number
  next_offset: number | null
  size: number
  generation: string
  lossy: boolean
}

export interface HexPage {
  bytes: Uint8Array
  generation: string
  size: number
}

export interface ArchiveEntry {
  path: string
  size: number
  compressed: number
  dir: boolean
}

export interface ArchiveResponse {
  entries: ArchiveEntry[]
  truncated: boolean
  note?: string
}

/** A search hit: an `Entry` plus its tree-relative `path` (the row identity). */
export interface SearchMatch extends Entry {
  path: string
}

export interface SearchResponse {
  matches: SearchMatch[]
  truncated: boolean
  /** Matches left out because a path component is not valid UTF-8. */
  skipped_names: number
}

export type GrantDisposition = 'inline' | 'attachment'

export interface GrantRequestItem {
  path: string
  disposition?: GrantDisposition
}

export interface GrantOk {
  path: string
  url: string
  generation: string
}

export interface GrantErr {
  path: string
  error: string
}

export type GrantResult = GrantOk | GrantErr

export interface GrantsResponse {
  grants: GrantResult[]
  expires_ms: number
}

export function isGrantOk(g: GrantResult): g is GrantOk {
  return 'url' in g
}

export type TreeState = 'ok' | 'unborn' | 'missing' | 'timeout' | 'unavailable'

export interface WorktreeRow {
  /** Folder-relative path; `""` is the folder root. */
  path: string
  branch: string | null
  head: string | null
  main: boolean
  state: TreeState
  changes: number | null
  last_commit_ms: number | null
  card_id: string | null
  card_title: string | null
  session_id: string | null
  session_name: string | null
}

export interface RepoRow {
  path: string
  name: string
  outside_count: number
  worktrees: WorktreeRow[]
}

export interface TreesResponse {
  repos: RepoRow[]
  root_is_repo: boolean
  truncated: boolean
}

export type ChangeStatus = 'modified' | 'added' | 'untracked' | 'renamed' | 'deleted' | 'conflicted'

export interface ChangedFile {
  path: string
  status: ChangeStatus
  old_path?: string
}

export interface ChangesResponse {
  available: boolean
  reason?: string
  files: ChangedFile[]
  truncated: boolean
}

export type LeaseMode = 'live' | 'polling' | 'off'

export interface LeaseRequest {
  /** Omit for a new lease. */
  lease_id?: string
  epoch: number
  tree: string
  /** Tree-relative directories (`""` = tree root), at most 64. */
  dirs: string[]
}

export interface LeaseReply {
  lease_id: string
  epoch: number
  seq: number
  mode: LeaseMode
  /** Present only for `polling` and `off`. */
  reason?: string
  /** A new lease was made: the client must refetch everything it shows. */
  reset?: boolean
}

/** `data` of a `folder-files-changed` WebSocket frame. */
export interface FilesChangedFrame {
  lease_id: string
  epoch: number
  seq: number
  tree: string
  dirs: string[]
  git: boolean
  count: number
  mode: LeaseMode
  stale?: boolean
  tree_gone?: boolean
}

/** `data` of a `files-lease-ready` WebSocket frame. */
export interface LeaseReadyFrame {
  lease_id: string
  seq: number
}

/** WebSocket topic of a lease (`files-lease:<id>`). */
export function leaseTopic(leaseId: string): string {
  return `files-lease:${leaseId}`
}

export const MAX_GRANT_BATCH = 100
export const MAX_LEASE_DIRS = 64

/** A failed file-browser request. `status` 0 = network failure. */
export class FilesApiError extends Error {
  readonly status: number
  readonly code: string
  constructor(status: number, code: string, message: string) {
    super(message)
    this.name = 'FilesApiError'
    this.status = status
    this.code = code
  }
}

export function isFilesError(e: unknown, code?: string): e is FilesApiError {
  return e instanceof FilesApiError && (code === undefined || e.code === code)
}

function base(folderId: string): string {
  return `/api/folders/${encodeURIComponent(folderId)}/files`
}

function qs(params: Record<string, string | number | undefined | null>): string {
  const sp = new URLSearchParams()
  for (const [k, v] of Object.entries(params)) {
    if (v === undefined || v === null) continue
    sp.set(k, String(v))
  }
  return sp.toString()
}

async function send(url: string, init?: RequestInit): Promise<Response> {
  let res: Response
  try {
    res = await authedFetch(url, init)
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') throw e
    throw new FilesApiError(0, 'network', 'Could not reach the server')
  }
  if (!res.ok) {
    const body = (await res.json().catch(() => null)) as { error?: string; code?: string } | null
    throw new FilesApiError(
      res.status,
      body?.code ?? (res.status === 403 ? 'forbidden' : 'http_error'),
      body?.error ?? `Request failed (${res.status})`,
    )
  }
  return res
}

async function getJson<T>(url: string, signal?: AbortSignal): Promise<T> {
  const res = await send(url, { signal })
  return (await res.json()) as T
}

/** One directory, not recursive (cap 5 000 entries). */
export function listDirectory(
  folderId: string,
  tree: string,
  path: string,
  signal?: AbortSignal,
): Promise<ListResponse> {
  return getJson(`${base(folderId)}/list?${qs({ tree, path })}`, signal)
}

/** One entry with its authoritative class and current generation. */
export function statEntry(
  folderId: string,
  tree: string,
  path: string,
  signal?: AbortSignal,
): Promise<StatResponse> {
  return getJson(`${base(folderId)}/stat?${qs({ tree, path })}`, signal)
}

/** A window of a text file; `limit` 1 KiB … 1 MiB. 409 `changed` when
 *  `generation` no longer matches. */
export function readText(
  folderId: string,
  tree: string,
  path: string,
  opts: { offset?: number; limit?: number; generation?: string; signal?: AbortSignal } = {},
): Promise<TextWindow> {
  return getJson(
    `${base(folderId)}/text?${qs({
      tree,
      path,
      offset: opts.offset ?? 0,
      limit: opts.limit,
      generation: opts.generation,
    })}`,
    opts.signal,
  )
}

/** Raw bytes for the hex view (`limit` ≤ 64 KiB). */
export async function readHex(
  folderId: string,
  tree: string,
  path: string,
  opts: { offset?: number; limit?: number; generation?: string; signal?: AbortSignal } = {},
): Promise<HexPage> {
  const res = await send(
    `${base(folderId)}/hex?${qs({
      tree,
      path,
      offset: opts.offset ?? 0,
      limit: opts.limit,
      generation: opts.generation,
    })}`,
    { signal: opts.signal },
  )
  const bytes = new Uint8Array(await res.arrayBuffer())
  return {
    bytes,
    generation: res.headers.get('X-File-Generation') ?? '',
    size: Number(res.headers.get('X-File-Size') ?? bytes.length),
  }
}

/** Entry list of a zip file (cap 5 000). */
export function listArchive(
  folderId: string,
  tree: string,
  path: string,
  signal?: AbortSignal,
): Promise<ArchiveResponse> {
  return getJson(`${base(folderId)}/archive?${qs({ tree, path })}`, signal)
}

/** Name search under the whole tree; `cls` narrows to one `class_hint`
 *  (Images = `cls: 'image'` with an empty `q`). */
export function searchFiles(
  folderId: string,
  tree: string,
  q: string,
  cls?: FileClass,
  signal?: AbortSignal,
): Promise<SearchResponse> {
  return getJson(`${base(folderId)}/search?${qs({ tree, q, class: cls })}`, signal)
}

/** Media links for `<img>` / `<video>` / downloads (batch ≤ 100). A bad item
 *  comes back as a per-item `error`. */
export function requestGrants(
  folderId: string,
  tree: string,
  items: GrantRequestItem[],
  signal?: AbortSignal,
): Promise<GrantsResponse> {
  return send(`${base(folderId)}/grants`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      tree,
      items: items.map((i) => ({ path: i.path, disposition: i.disposition ?? 'inline' })),
    }),
    signal,
  }).then((r) => r.json() as Promise<GrantsResponse>)
}

/** Repos and worktrees inside the folder; `refresh` re-runs discovery. */
export function listTrees(
  folderId: string,
  refresh = false,
  signal?: AbortSignal,
): Promise<TreesResponse> {
  return getJson(`${base(folderId)}/trees${refresh ? '?refresh=1' : ''}`, signal)
}

/** Changed files of `tree`, or its differences from the `base` tree. */
export function listChanges(
  folderId: string,
  tree: string,
  baseTree?: string,
  signal?: AbortSignal,
): Promise<ChangesResponse> {
  return getJson(`${base(folderId)}/changes?${qs({ tree, base: baseTree })}`, signal)
}

/** Create, renew or re-target a live-update lease. */
export function postLease(
  folderId: string,
  req: LeaseRequest,
  signal?: AbortSignal,
): Promise<LeaseReply> {
  return send(`${base(folderId)}/watch`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(req),
    signal,
  }).then((r) => r.json() as Promise<LeaseReply>)
}

/** Drop a lease (best effort; survives page unload through `keepalive`). */
export async function deleteLease(folderId: string, leaseId: string): Promise<void> {
  try {
    await authedFetch(`${base(folderId)}/watch/${encodeURIComponent(leaseId)}`, {
      method: 'DELETE',
      keepalive: true,
    })
  } catch {
    /* best effort */
  }
}

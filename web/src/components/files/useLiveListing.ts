/**
 * Live updates of the folder file browser (card 7 of
 * `design/file-browser/BUILD-PLAN.md`).
 *
 * One lease per tab (`POST .../watch`), its WebSocket topic
 * `files-lease:<id>`, and the change frames the server sends on it:
 *
 *  - **Lease lifecycle.** Lease requests are serialized (one in flight, the
 *    newest directory set wins) and tagged with a request number; a reply is
 *    used only when it answers the latest request. `epoch` starts at 1 and
 *    grows whenever the tree or the leased directories change. On mount, on
 *    becoming visible, after a WebSocket reconnect and after a tree switch:
 *    POST → subscribe → wait for `files-lease-ready` → reconcile → POST
 *    again. The first reply and every `reset` reply are adopted (new topic,
 *    watermark 0). Renewal every 30 s; release on hidden / unmount.
 *  - **Reconcile.** `refetchAll()`, `contentController.revalidate()` and
 *    `git.refresh()`; the watermark moves to the pass's target only when all
 *    three succeed. Frames arriving meanwhile are kept and applied after it.
 *    A failed pass leaves the indicator `reconnecting` and is retried at the
 *    next renewal.
 *  - **Frames.** Older lease / epoch and `seq` ≤ watermark are ignored; a
 *    gap, `stale` or a lease resync forces a reconcile; a contiguous frame
 *    refetches the shown directories it names (all shown listings plus git
 *    state on `git:true`) and moves the watermark when they succeeded.
 *    `tree_gone` hands over to `git.onTreeInvalid()` regardless of `seq`.
 *  - **Pause.** Nothing on screen changes: frames, replies, resyncs and
 *    reconnects only mark the view dirty; Resume runs one reconcile (a held
 *    `tree_gone` first).
 */
import { useEffect, useState } from 'react'
import {
  deleteLease,
  isFilesError,
  leaseTopic,
  MAX_LEASE_DIRS,
  postLease,
  type Entry,
  type FilesChangedFrame,
  type LeaseMode,
  type LeaseReadyFrame,
  type LeaseReply,
  type ListResponse,
} from '../../lib/folderFiles'
import { baseName, joinPath, listingRowId, parentPath } from '../../lib/filesUtil'
import { useUiStore } from '../../store/ui'
import { useWsStore } from '../../store/ws'
import type { LiveChange, LiveIndicatorState, LiveListing, UseLiveListingOptions } from './types'

/** Renewal period of the lease (the server sweeps after 75 s). */
export const RENEW_MS = 30_000
/** Wait for `files-lease-ready` before subscribing again. */
export const READY_TIMEOUT_MS = 5_000
/** Retry of a lease request that failed before any lease was ready. */
const RETRY_MS = 5_000
/** How long a new or changed row stays highlighted. */
const HIGHLIGHT_MS = 2_400
/** Above this many changes in a frame: one toast, no per-row highlight. */
const BURST = 10
const RECENT_MAX = 5

export interface LiveListingOptions extends UseLiveListingOptions {
  /** The current listing of a shown directory (to tell new and changed rows
   *  after a frame's refetch). */
  listingOf?: (dir: string) => ListResponse | null | undefined
}

export type LiveChangeKind = 'A' | 'M' | 'D' | 'G' | 'N'

export interface LiveChangeDetail extends LiveChange {
  /** Created, modified, deleted, git state, or a summary line. */
  kind: LiveChangeKind
}

/** What the hook publishes: the slot contract plus details the indicator
 *  shows (and the e2e spec reads from `data-*` attributes). */
export interface LiveListingView extends LiveListing {
  recent: LiveChangeDetail[]
  /** Paused with changes waiting. */
  waiting: boolean
  leaseId: string | null
  epoch: number
  watermark: number
}

type ReadyResult = { seq: number } | 'denied' | 'abort'

interface ReadyWaiter {
  leaseId: string
  resolve: (r: ReadyResult | 'timeout') => void
}

interface PendingDiff {
  dir: string
  before: ListResponse
  at: number
}

function sameView(a: LiveListingView, b: LiveListingView): boolean {
  return (
    a.state === b.state &&
    a.reason === b.reason &&
    a.paused === b.paused &&
    a.waiting === b.waiting &&
    a.recent === b.recent &&
    a.highlighted === b.highlighted &&
    a.leaseId === b.leaseId &&
    a.epoch === b.epoch &&
    a.watermark === b.watermark
  )
}

function dirLabel(dir: string): string {
  return dir === '' ? 'the top folder' : `“${baseName(dir)}”`
}

function reducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  )
}

const EMPTY_SET: ReadonlySet<string> = new Set()

/**
 * The live-update engine of one page. Plain class so the async protocol is
 * easy to follow; the hook below feeds it the latest options and turns its
 * `publish()` into React state.
 */
class LiveEngine {
  opts: LiveListingOptions
  private readonly onView: (v: LiveListingView) => void

  // Lifetime: bumped by stop(); every await re-checks it.
  private life = 0
  private running = false
  private connected = true

  // Lease.
  private leaseId: string | null = null
  private epoch = 0
  private sentKey = ''
  private sentDirs: string[] = []
  private reqNo = 0
  private mode: LeaseMode | null = null
  private serverReason: string | undefined
  private topic: string | null = null

  // Sequence state.
  private watermark = 0
  private ready = false
  private passOk = false
  private failedTarget: number | null = null
  private leaseFailed = false
  private readyWaiter: ReadyWaiter | null = null

  // Lease request queue.
  private queueBusy = false
  private wantSequence = false
  private wantRenew = false
  private renewGit = false
  private renewTimer: ReturnType<typeof setInterval> | null = null
  private retryTimer: ReturnType<typeof setTimeout> | null = null

  // Serial work chain: reconcile passes and frame applications.
  private busy = 0
  private chain: Promise<void> = Promise.resolve()
  private kept: FilesChangedFrame[] = []

  // Pause.
  private paused = false
  private dirty = false
  private pendingTarget = 0
  private pendingTreeGone = false

  // Presentation.
  private recent: LiveChangeDetail[] = []
  private highlighted: ReadonlySet<string> = EMPTY_SET
  private highlightTimer: ReturnType<typeof setTimeout> | null = null
  private pendingDiffs: PendingDiff[] = []
  private view: LiveListingView

  constructor(opts: LiveListingOptions, onView: (v: LiveListingView) => void) {
    this.opts = opts
    this.onView = onView
    this.view = this.compute()
  }

  // ── Public controls ────────────────────────────────────────────────────

  /** Latest options (every render), then finish pending row diffs and
   *  re-target the lease if the shown directories changed. */
  update(opts: LiveListingOptions): void {
    this.opts = opts
    this.afterRender()
    this.dirsMaybeChanged()
  }
  current(): LiveListingView {
    return this.view
  }

  start(): void {
    if (this.running) return
    this.running = true
    this.life++
    this.ready = false
    this.passOk = false
    this.failedTarget = null
    this.leaseFailed = false
    this.kept = []
    const life = this.life
    this.renewTimer = setInterval(() => {
      if (life !== this.life) return
      this.wantRenew = true
      this.renewGit = true
      this.kick()
    }, RENEW_MS)
    this.wantSequence = true
    this.kick()
    this.publish()
  }

  /** Stop the lifetime. `release`: also drop the lease (hidden, unmount,
   *  page disabled); a tree switch keeps it and raises `epoch` instead. */
  stop(release: boolean): void {
    if (!this.running && !release) return
    this.running = false
    this.life++
    if (this.renewTimer) clearInterval(this.renewTimer)
    if (this.retryTimer) clearTimeout(this.retryTimer)
    this.renewTimer = null
    this.retryTimer = null
    this.readyWaiter?.resolve('abort')
    this.readyWaiter = null
    this.wantSequence = false
    this.wantRenew = false
    this.kept = []
    this.ready = false
    this.passOk = false
    this.pendingDiffs = []
    if (release) {
      this.releaseTopic()
      if (this.leaseId) deleteLease(this.opts.folderId, this.leaseId)
      this.leaseId = null
      this.sentKey = ''
      this.sentDirs = []
      this.watermark = 0
      this.mode = null
    }
    this.publish()
  }

  setConnected(connected: boolean): void {
    if (connected === this.connected) return
    this.connected = connected
    if (!connected) {
      // The subscription died with the socket.
      this.ready = false
      this.passOk = false
    } else if (this.running) {
      this.wantSequence = true
      this.kick()
    }
    this.publish()
  }

  pause(): void {
    if (this.paused) return
    this.paused = true
    this.publish()
  }

  resume(): void {
    if (!this.paused) return
    this.paused = false
    const treeGone = this.pendingTreeGone
    const dirty = this.dirty
    const target = this.pendingTarget
    this.pendingTreeGone = false
    this.dirty = false
    this.pendingTarget = 0
    this.publish()
    if (!this.running) return
    // A worktree removal held while paused goes first (review-7 note 2).
    if (treeGone) this.opts.git.onTreeInvalid()
    if (dirty || this.kept.length > 0) {
      const t = Math.max(target, this.watermark, ...this.kept.map((f) => f.seq))
      this.kept = []
      // One reconcile for everything that waited. Without a ready lease the
      // running sequence reconciles when its barrier passes.
      if (this.ready) {
        void this.run(async () => {
          await this.pass(t)
        })
      }
    }
  }

  /** Directories on screen may have changed: re-target the lease. */
  dirsMaybeChanged(): void {
    if (!this.running) return
    const { tree, dirs } = this.leaseTarget()
    if (this.keyOf(tree, dirs) === this.sentKey) return
    this.wantRenew = true
    this.kick()
  }

  // ── Window events ──────────────────────────────────────────────────────

  onReady(d: LeaseReadyFrame | undefined): void {
    if (!d || !this.readyWaiter || d.lease_id !== this.readyWaiter.leaseId) return
    this.readyWaiter.resolve({ seq: typeof d.seq === 'number' ? d.seq : 0 })
  }

  onDenied(sessionId: string | undefined): void {
    if (!this.leaseId || sessionId !== leaseTopic(this.leaseId)) return
    if (this.readyWaiter) {
      this.readyWaiter.resolve('denied')
      return
    }
    // Refused outside a barrier (the store's own resubscribe after a
    // reconnect): ask for a fresh lease.
    this.dropLease()
    if (this.running) {
      this.wantSequence = true
      this.kick()
    }
  }

  onResync(sessionId: string | undefined): void {
    if (!this.running || !this.leaseId || sessionId !== leaseTopic(this.leaseId)) return
    if (this.paused) {
      this.markDirty(this.watermark)
      return
    }
    if (!this.ready) return
    void this.run(async () => {
      await this.pass(Math.max(this.watermark, ...this.kept.map((f) => f.seq)))
    }).then(() => {
      this.wantRenew = true
      this.kick()
    })
  }

  onFrame(f: FilesChangedFrame | undefined): void {
    if (!f || !this.running || !this.leaseId) return
    if (f.lease_id !== this.leaseId || typeof f.seq !== 'number') return
    if (f.epoch < this.epoch) return
    if (f.tree_gone) {
      // Acted on whenever it arrives for the current lease, regardless of
      // `seq`; held while paused. Card 6 switches away when the tree is
      // really gone (a new lifetime then makes the rest obsolete); the frame
      // also carries `stale`, handled below like any other.
      if (this.paused) {
        this.pendingTreeGone = true
        this.markDirty(f.seq)
        return
      }
      this.opts.git.onTreeInvalid()
    }
    if (f.mode && f.mode !== this.mode) {
      this.mode = f.mode
      this.publish()
    }
    if (f.seq <= this.watermark) return
    if (this.paused) {
      this.markDirty(f.seq)
      return
    }
    if (!this.ready || this.busy > 0) {
      this.kept.push(f)
      return
    }
    void this.run(() => this.applyFrame(f))
  }

  /** Called after every render of the page: finish the new / changed row
   *  diff of refetched directories once their new listing is shown. */
  afterRender(): void {
    if (this.pendingDiffs.length === 0) return
    const of = this.opts.listingOf
    if (!of) {
      this.pendingDiffs = []
      return
    }
    const tree = this.opts.tree
    const ids = new Set<string>()
    const changes: LiveChangeDetail[] = []
    const left: PendingDiff[] = []
    for (const p of this.pendingDiffs) {
      const now = of(p.dir)
      if (!now || now === p.before) {
        if (Date.now() - p.at < 10_000) left.push(p)
        continue
      }
      const old = new Map<string, Entry>(p.before.entries.map((e) => [e.key, e]))
      for (const e of now.entries) {
        const was = old.get(e.key)
        old.delete(e.key)
        if (!was) {
          ids.add(listingRowId(tree, p.dir, e.key))
          changes.push({ at: Date.now(), kind: 'A', message: joinPath(p.dir, e.name) })
        } else if (
          e.kind === 'file' &&
          (was.size !== e.size || was.mtime_ms !== e.mtime_ms || was.kind !== e.kind)
        ) {
          ids.add(listingRowId(tree, p.dir, e.key))
          changes.push({ at: Date.now(), kind: 'M', message: joinPath(p.dir, e.name) })
        }
      }
      for (const e of old.values()) {
        changes.push({ at: Date.now(), kind: 'D', message: joinPath(p.dir, e.name) })
      }
    }
    this.pendingDiffs = left
    if (changes.length) this.log(...changes)
    // Many rows at once (a catch-up after a reconnect or Resume) flash none.
    if (ids.size && ids.size <= BURST && !reducedMotion()) this.flash(ids)
    else if (changes.length) this.publish()
  }

  // ── Lease queue ────────────────────────────────────────────────────────

  private kick(): void {
    if (this.queueBusy || !this.running) return
    this.queueBusy = true
    const life = this.life
    void (async () => {
      try {
        while (life === this.life && (this.wantSequence || this.wantRenew)) {
          if (this.wantSequence) {
            this.wantSequence = false
            this.wantRenew = false
            this.renewGit = false
            await this.sequence(life)
          } else {
            this.wantRenew = false
            const git = this.renewGit
            this.renewGit = false
            await this.renew(life, git)
          }
        }
      } finally {
        this.queueBusy = false
        // A stop() + start() while this loop was awaiting left work queued
        // for the new lifetime.
        if (life !== this.life && this.running && (this.wantSequence || this.wantRenew)) {
          this.kick()
        }
      }
    })()
  }

  private leaseTarget(): { tree: string; dirs: string[] } {
    const dirs = [...new Set(this.opts.shownDirectories())].slice(0, MAX_LEASE_DIRS)
    return { tree: this.opts.tree, dirs }
  }

  private keyOf(tree: string, dirs: string[]): string {
    return `${tree}\u0000${[...dirs].sort().join('\u0000')}`
  }

  /** One lease request. `null` when obsolete, `'invalid'` after a 404
   *  `invalid_tree` (handed to `onTreeInvalid`), `'error'` on any other
   *  failure. */
  private async post(
    life: number,
  ): Promise<{ reply: LeaseReply; added: string[] } | 'invalid' | 'error' | null> {
    const { tree, dirs } = this.leaseTarget()
    const key = this.keyOf(tree, dirs)
    const prev = new Set(this.sentDirs)
    if (key !== this.sentKey) {
      this.epoch += 1
      this.sentKey = key
      this.sentDirs = dirs
    }
    const added = dirs.filter((d) => !prev.has(d))
    const n = ++this.reqNo
    try {
      const reply = await postLease(this.opts.folderId, {
        lease_id: this.leaseId ?? undefined,
        epoch: this.epoch,
        tree,
        dirs,
      })
      if (life !== this.life || n !== this.reqNo) return null
      this.leaseFailed = false
      return { reply, added }
    } catch (e) {
      if (life !== this.life || n !== this.reqNo) return null
      if (isFilesError(e, 'invalid_tree')) {
        // Never retried as a transient failure: card 6 switches trees, and
        // the tree switch starts a new lifetime.
        this.opts.git.onTreeInvalid()
        return 'invalid'
      }
      this.leaseFailed = true
      this.publish()
      return 'error'
    }
  }

  /** Apply a reply: `adopted` (first or reset), `current`, or `ignored`. */
  private take(reply: LeaseReply): 'adopted' | 'current' | 'ignored' {
    if (!this.leaseId || reply.reset) {
      this.leaseId = reply.lease_id
      if (typeof reply.epoch === 'number') this.epoch = Math.max(this.epoch, reply.epoch)
      this.watermark = 0
      this.ready = false
      this.passOk = false
      this.failedTarget = null
      this.kept = []
      this.mode = reply.mode
      this.serverReason = reply.reason
      this.publish()
      return 'adopted'
    }
    if (reply.lease_id !== this.leaseId || reply.epoch !== this.epoch) return 'ignored'
    this.mode = reply.mode
    this.serverReason = reply.reason
    this.publish()
    return 'current'
  }

  private scheduleRetry(life: number, sequence: boolean): void {
    if (this.retryTimer) clearTimeout(this.retryTimer)
    this.retryTimer = setTimeout(() => {
      this.retryTimer = null
      if (life !== this.life) return
      if (sequence) this.wantSequence = true
      else this.wantRenew = true
      this.kick()
    }, RETRY_MS)
  }

  /** POST → subscribe → ready → reconcile → POST. */
  private async sequence(life: number): Promise<void> {
    this.ready = false
    this.passOk = false
    this.publish()
    const first = await this.post(life)
    if (first === null || first === 'invalid') return
    if (first === 'error') {
      this.scheduleRetry(life, true)
      return
    }
    if (this.take(first.reply) === 'ignored') {
      this.scheduleRetry(life, true)
      return
    }
    if (!(await this.barrier(life, first.reply.seq))) return
    const second = await this.post(life)
    if (second === null || second === 'invalid') return
    if (second === 'error') {
      this.scheduleRetry(life, false)
      return
    }
    await this.afterReply(life, second.reply)
  }

  /** Timer or re-target renewal. */
  private async renew(life: number, git: boolean): Promise<void> {
    if (!this.ready) {
      // No working subscription: start over instead.
      await this.sequence(life)
      return
    }
    const r = await this.post(life)
    if (r === null || r === 'invalid') return
    if (r === 'error') {
      this.scheduleRetry(life, false)
      return
    }
    // A pass for a retry or a reply ahead of the watermark covers listings
    // and git state already.
    const passes = this.failedTarget !== null || r.reply.seq > this.watermark
    const kind = await this.afterReply(life, r.reply)
    if (kind !== 'current' || life !== this.life) return
    if (this.paused || passes) return
    if (r.added.length) {
      // Directories just leased: a change between their listing and their
      // watch would otherwise be missed.
      const added = r.added
      void this.run(async () => {
        const shown = new Set(this.opts.shownDirectories())
        await Promise.all(
          added.filter((d) => shown.has(d)).map((d) => this.opts.refetchDirectory(d)),
        )
      })
    }
    if (git) void this.opts.git.refresh()
  }

  /** Handle a reply after the first one of a sequence: adopt (another
   *  barrier), or reconcile when it is ahead of the watermark or a pass is
   *  waiting for a retry. */
  private async afterReply(
    life: number,
    reply: LeaseReply,
  ): Promise<'adopted' | 'current' | 'ignored'> {
    const kind = this.take(reply)
    if (kind === 'adopted') {
      await this.barrier(life, reply.seq)
      return kind
    }
    if (kind === 'ignored') return kind
    if (reply.seq > this.watermark || this.failedTarget !== null) {
      const target = Math.max(reply.seq, this.failedTarget ?? 0)
      if (this.paused) this.markDirty(target)
      else await this.run(() => this.pass(target).then(() => {}))
    }
    return kind
  }

  /** Subscribe to the current lease's topic and wait for its ready frame,
   *  then run the first reconcile. `false` when the barrier did not pass. */
  private async barrier(life: number, replySeq: number): Promise<boolean> {
    const leaseId = this.leaseId
    if (!leaseId) return false
    this.ready = false
    this.passOk = false
    this.publish()
    this.holdTopic(leaseId)
    const res = await this.waitReady(life, leaseId)
    if (res === 'abort' || life !== this.life || this.leaseId !== leaseId) return false
    if (res === 'denied') {
      this.dropLease()
      this.wantSequence = true
      return false
    }
    this.ready = true
    this.publish()
    const target = Math.max(replySeq, res.seq)
    if (this.paused) {
      this.markDirty(target)
      return true
    }
    await this.run(() => this.pass(target).then(() => {}))
    return true
  }

  private async waitReady(life: number, leaseId: string): Promise<ReadyResult> {
    for (;;) {
      let timer: ReturnType<typeof setTimeout> | null = null
      const r = await new Promise<ReadyResult | 'timeout'>((resolve) => {
        this.readyWaiter = { leaseId, resolve }
        timer = setTimeout(() => resolve('timeout'), READY_TIMEOUT_MS)
      })
      if (timer) clearTimeout(timer)
      if (this.readyWaiter?.leaseId === leaseId) this.readyWaiter = null
      if (life !== this.life) return 'abort'
      if (r !== 'timeout') return r
      // Resend the subscribe frame without taking a second reference
      // (review-7 note 3).
      useWsStore.getState().resubscribe(leaseTopic(leaseId))
    }
  }

  private holdTopic(leaseId: string): void {
    const topic = leaseTopic(leaseId)
    const ws = useWsStore.getState()
    if (this.topic === topic) {
      ws.resubscribe(topic)
      return
    }
    this.releaseTopic()
    ws.subscribe(topic)
    this.topic = topic
  }

  private releaseTopic(): void {
    if (!this.topic) return
    useWsStore.getState().unsubscribe(this.topic)
    this.topic = null
  }

  private dropLease(): void {
    this.releaseTopic()
    this.leaseId = null
    this.watermark = 0
    this.ready = false
    this.passOk = false
    this.publish()
  }

  // ── Work chain: passes and frames ──────────────────────────────────────

  /** Run `task` after every earlier one; afterwards apply kept frames. */
  private run(task: () => Promise<void>): Promise<void> {
    this.busy++
    const life = this.life
    const p = this.chain.then(task).catch(() => {})
    this.chain = p.then(() => {
      this.busy--
      if (this.busy === 0 && life === this.life) this.drain()
    })
    return this.chain
  }

  private drain(): void {
    if (this.kept.length === 0 || !this.ready || !this.running) return
    const frames = this.kept.filter((f) => f.seq > this.watermark).sort((a, b) => a.seq - b.seq)
    this.kept = []
    if (frames.length === 0) return
    if (this.paused) {
      this.markDirty(frames[frames.length - 1].seq)
      return
    }
    for (const f of frames) void this.run(() => this.applyFrame(f))
  }

  private snapshot() {
    return { life: this.life, leaseId: this.leaseId, epoch: this.epoch }
  }

  private obsolete(s: { life: number; leaseId: string | null; epoch: number }): boolean {
    return s.life !== this.life || s.leaseId !== this.leaseId || s.epoch !== this.epoch
  }

  /** One reconcile pass towards `target`. Paused: only marks dirty. */
  private async pass(target: number): Promise<boolean> {
    if (this.paused) {
      this.markDirty(target)
      return true
    }
    for (let attempt = 0; attempt < 3; attempt++) {
      const snap = this.snapshot()
      const o = this.opts
      // What is shown now, to log (and briefly mark) what the pass changes.
      const before: PendingDiff[] = []
      if (o.listingOf) {
        for (const d of new Set(o.shownDirectories())) {
          const cur = o.listingOf(d)
          if (cur) before.push(this.diffOf(d, cur))
        }
      }
      const results = await Promise.all([
        o.refetchAll().catch(() => false),
        o.contentController.revalidate().catch(() => false),
        o.git.refresh().catch(() => false),
      ])
      if (snap.life !== this.life || snap.leaseId !== this.leaseId) return false
      // Only the directory set moved on (navigation): run it again for the
      // new set rather than publishing for the old one.
      if (snap.epoch !== this.epoch) continue
      const ok = results.every(Boolean)
      if (ok) this.pendingDiffs.push(...before)
      this.settle(target, ok)
      return ok
    }
    return false
  }

  private settle(target: number, ok: boolean): void {
    if (ok) {
      this.watermark = Math.max(this.watermark, target)
      this.failedTarget = null
      if (this.ready) this.passOk = true
    } else {
      this.failedTarget = Math.max(this.failedTarget ?? 0, target)
    }
    this.publish()
  }

  private async applyFrame(f: FilesChangedFrame): Promise<void> {
    if (!this.leaseId || f.lease_id !== this.leaseId || f.epoch < this.epoch) return
    if (f.seq <= this.watermark) return
    if (this.paused) {
      this.markDirty(f.seq)
      return
    }
    if (f.seq !== this.watermark + 1 || f.stale) {
      await this.pass(Math.max(f.seq, ...this.kept.map((k) => k.seq)))
      this.wantRenew = true
      this.kick()
      return
    }
    const snap = this.snapshot()
    const o = this.opts
    const shownList = [...new Set(o.shownDirectories())]
    const shown = new Set(shownList)
    const dirs = f.dirs ?? []
    const named = dirs.filter((d) => shown.has(d))
    // Staging changes markers without changing any entry: on `git:true`
    // every shown listing of the tree is reloaded, plus the git roster and
    // the open changed / compare view. Each directory is requested once
    // (a second request for the same slot would supersede the first).
    const refetch = f.git ? shownList : named
    const of = o.listingOf
    const burst = (f.count ?? 0) > BURST
    const before: PendingDiff[] = []
    if (!burst && of) {
      for (const d of named) {
        const cur = of(d)
        if (cur) before.push(this.diffOf(d, cur))
      }
    }
    const tasks: Promise<boolean>[] = refetch.map((d) => o.refetchDirectory(d))
    if (f.git) tasks.push(o.git.refresh())
    // A file change in a shown directory also moves the change counts in
    // the switcher and the status bar; only a git hint makes it part of the
    // frame's success (the counts are corrected at every renewal anyway).
    else if (named.length > 0) void o.git.refresh().catch(() => false)
    const content = o.contentController.current()
    if (
      content &&
      content.tree === o.tree &&
      (named.length > 0 || dirs.includes(parentPath(content.path)))
    ) {
      tasks.push(o.contentController.revalidate())
    }
    const results = await Promise.all(tasks.map((t) => t.catch(() => false)))
    if (this.obsolete(snap)) return
    const ok = results.every(Boolean)
    if (!ok) {
      this.settle(f.seq, false)
      return
    }
    this.watermark = f.seq
    if (burst) {
      const msg =
        dirs.length <= 1
          ? `${f.count} files changed in ${dirLabel(dirs[0] ?? '')}`
          : `${f.count} files changed in ${dirs.length} folders`
      o.notify(msg)
      this.log({ at: Date.now(), kind: 'N', message: msg })
    } else {
      this.pendingDiffs.push(...before)
      if (f.git && named.length === 0) {
        this.log({ at: Date.now(), kind: 'G', message: 'Git status changed' })
      }
    }
    this.publish()
  }

  private diffOf(dir: string, before: ListResponse): PendingDiff {
    return { dir, before, at: Date.now() }
  }

  private markDirty(target: number): void {
    this.dirty = true
    this.pendingTarget = Math.max(this.pendingTarget, target)
    this.publish()
  }

  // ── Presentation ───────────────────────────────────────────────────────

  private log(...changes: LiveChangeDetail[]): void {
    this.recent = [...changes.reverse(), ...this.recent].slice(0, RECENT_MAX)
  }

  private flash(ids: Set<string>): void {
    this.highlighted = new Set([...this.highlighted, ...ids])
    if (this.highlightTimer) clearTimeout(this.highlightTimer)
    this.highlightTimer = setTimeout(() => {
      this.highlighted = EMPTY_SET
      this.highlightTimer = null
      this.publish()
    }, HIGHLIGHT_MS)
    this.publish()
  }

  private compute(): LiveListingView {
    let state: LiveIndicatorState | null = null
    let reason: string | undefined
    if (this.running) {
      if (this.paused) {
        state = 'paused'
      } else if (!this.connected) {
        state = 'reconnecting'
        reason = 'Lost the connection to Peckboard. Trying again…'
      } else if (this.leaseFailed) {
        state = 'reconnecting'
        reason = 'Could not reach the file watcher. Trying again…'
      } else if (!this.ready || !this.passOk) {
        state = 'reconnecting'
        reason = 'Connecting to live updates…'
      } else if (this.failedTarget !== null) {
        state = 'reconnecting'
        reason = 'Could not refresh what is shown. Trying again at the next check.'
      } else {
        state = this.mode ?? 'reconnecting'
        reason = this.mode === 'live' ? undefined : this.serverReason
      }
    }
    return {
      state,
      reason,
      paused: this.paused,
      waiting: this.paused && this.dirty,
      pause: () => this.pause(),
      resume: () => this.resume(),
      recent: this.recent,
      highlighted: this.highlighted,
      leaseId: this.leaseId,
      epoch: this.epoch,
      watermark: this.watermark,
    }
  }

  private publish(): void {
    const next = this.compute()
    if (sameView(next, this.view)) return
    this.view = next
    this.onView(next)
  }

  dispose(): void {
    if (this.highlightTimer) clearTimeout(this.highlightTimer)
    this.stop(true)
  }
}

function usePageVisible(): boolean {
  const [visible, setVisible] = useState(
    () => typeof document === 'undefined' || document.visibilityState !== 'hidden',
  )
  useEffect(() => {
    const on = () => setVisible(document.visibilityState !== 'hidden')
    document.addEventListener('visibilitychange', on)
    return () => document.removeEventListener('visibilitychange', on)
  }, [])
  return visible
}

/**
 * Live updates of the shown listings, preview, viewer and git state. See the
 * file comment for the protocol.
 */
export function useLiveListing(opts: LiveListingOptions): LiveListingView {
  const [view, setView] = useState<LiveListingView | null>(null)
  const [engine] = useState(() => new LiveEngine(opts, setView))

  const connected = useUiStore((s) => s.connected)
  const visible = usePageVisible()
  const { tree, enabled } = opts

  // Latest options, then the row diff of refetched directories.
  useEffect(() => {
    engine.update(opts)
  })

  // Window events re-dispatched by the WebSocket store.
  useEffect(() => {
    const onFrame = (e: Event) =>
      engine.onFrame((e as CustomEvent<FilesChangedFrame | undefined>).detail)
    const onReady = (e: Event) =>
      engine.onReady((e as CustomEvent<LeaseReadyFrame | undefined>).detail)
    const onDenied = (e: Event) =>
      engine.onDenied((e as CustomEvent<{ session_id?: string }>).detail?.session_id)
    const onResync = (e: Event) =>
      engine.onResync((e as CustomEvent<{ session_id?: string }>).detail?.session_id)
    window.addEventListener('peckboard:folder-files-changed', onFrame)
    window.addEventListener('peckboard:files-lease-ready', onReady)
    window.addEventListener('peckboard:files-lease-denied', onDenied)
    window.addEventListener('peckboard:files-resync', onResync)
    return () => {
      window.removeEventListener('peckboard:folder-files-changed', onFrame)
      window.removeEventListener('peckboard:files-lease-ready', onReady)
      window.removeEventListener('peckboard:files-lease-denied', onDenied)
      window.removeEventListener('peckboard:files-resync', onResync)
    }
  }, [engine])

  useEffect(() => {
    engine.setConnected(connected)
  }, [engine, connected])

  // One lifetime per tree while the page is visible and browsable. A tree
  // switch keeps the lease (the next request raises `epoch`); hidden,
  // disabled and unmount release it.
  const active = enabled && visible
  useEffect(() => {
    if (!active) return
    engine.start()
    return () => engine.stop(false)
  }, [engine, active, tree])
  useEffect(() => {
    if (!active) engine.stop(true)
  }, [engine, active])
  useEffect(() => () => engine.dispose(), [engine])

  return view ?? engine.current()
}

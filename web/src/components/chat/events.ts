import type { Event } from '../../types/api'
import { bareModelId } from '../../util/cost'
import { STEPS } from '../kanban/utils'
import { RELAY_FAILED_KIND, relayFailedText, stripPronunciationHints } from '../../voice/text'

// Stable empty array so subscribers don't see a new reference every render
// when there are no events yet for a given session.
export const EMPTY_EVENTS: Event[] = []

/** Option object from an AskUserQuestion, with optional description */
export interface QuestionOption {
  label: string
  description?: string
}

/** Structured question within a question event */
export interface QuestionItem {
  question: string
  header?: string
  multiSelect?: boolean
  options?: string[]
  optionObjects?: QuestionOption[]
}

/** One attachment carried by a user turn, as recorded on the `user` event. */
export interface MessageAttachment {
  filename: string
  mimeType: string
  /** Attachment id — lets the chat fetch the bytes for an inline preview. */
  id?: string
}

/** An image returned by a tool (e.g. a Playwright MCP screenshot). New
 *  events carry a blob reference `id` (served by
 *  `/api/sessions/:id/tool-images/:imageId`); legacy events persisted before
 *  the blob offload carry the base64 payload inline. */
export interface ToolImage {
  mimeType: string
  /** Inline base64 payload — legacy events only. */
  dataBase64?: string
  /** Blob reference id — fetched with auth from the tool-images route. */
  id?: string
}

/** Server-computed unified diff for an edit_file / write_file call,
 *  delivered as a `file-diff` side-channel event. */
export interface FileDiff {
  path: string
  diff: string
  added: number
  removed: number
  truncated?: boolean
  created?: boolean
}
/** A file an agent shared into the chat (`file-shared` event): a snapshot
 *  in the server's shared-files store, fetched through a signed URL. */
export interface SharedFile {
  id: string
  filename: string
  mimeType: string
  size: number
  sourcePath?: string
  origin?: 'share' | 'created' | 'generated'
  caption?: string
}

/** A display item derived from one or more raw events. */
export type DisplayItem =
  | {
      type: 'user'
      text: string
      key: string
      ts: number
      attachments?: MessageAttachment[]
      /** Set when the pre-hatcher delivered this message: the user's
       *  original text (shown expandable under the enriched message). */
      preHatchOriginal?: string
      /** True when the delivered text was enriched (differs from the
       *  original); false when the pre-hatcher passed it through. */
      preHatchEnriched?: boolean
    }
  | {
      /** A message parked by the pre-hatcher: shown as the user's bubble
       *  with a live feed of the research session's actions until the
       *  final `user` event (or any later user turn) supersedes it. */
      type: 'pre-hatch'
      text: string
      key: string
      ts: number
      /** The temp research session gathering context — the UI subscribes to
       *  its events to show the live feed. Absent on legacy `pre-ignite`
       *  events persisted before the pre-hatcher rename. */
      tempSessionId?: string
      /** The model the research session runs on. */
      model?: string
      /** Set when a later `user` event superseded this parked message —
       *  filtered out of the rendered feed. */
      superseded?: boolean
    }
  | {
      /** A `user` event injected by peckboard when a `run_background` task
       *  exits (`source: "background-task"`): rendered as a compact notice,
       *  not a user bubble — the user didn't type it. */
      type: 'background-task'
      /** The full report the agent received (status + last output lines). */
      text: string
      taskId: string
      label: string
      status: string
      exitCode: number | null
      key: string
      ts: number
    }
  | { type: 'assistant'; text: string; key: string; ts: number }
  | {
      type: 'tool'
      toolName: string
      input?: Record<string, unknown>
      /** Structured object from the mock/plugin providers, or the raw text
       *  (often JSON-in-a-string) echoed back through the Claude CLI. */
      output?: Record<string, unknown> | string
      error?: string
      images?: ToolImage[]
      isRunning: boolean
      /** Event ts (ms) of the tool start / end — drives the duration badge. */
      startTs?: number
      endTs?: number
      /** Unified diff attached from a `file-diff` event (edit/write tools). */
      diff?: FileDiff
      /** Provider tool_use id — ties an Agent/Task card to its subagent pane. */
      toolUseId?: string
      key: string
    }
  | { type: 'file-diff'; diff: FileDiff; ts: number; key: string }
  | { type: 'file-shared'; file: SharedFile; ts: number; key: string }
  | { type: 'thinking'; text: string; key: string; ts: number }
  | {
      type: 'turn-usage'
      turnSeq: number | null
      /** One entry per model that billed in this turn. */
      slices: {
        model: string
        input: number
        output: number
        cacheRead: number
        cacheCreation: number
      }[]
      outputTokens: number
      /** Context-window occupancy reported for this turn (0 = unreported). */
      contextTokens: number
      /** Occupancy change vs the previous reporting turn; null when unknown. */
      contextDelta: number | null
      /** Wall-clock from the turn's start (user send / agent start) to the
       *  usage report; null when no anchor was seen. */
      durationMs: number | null
      key: string
      ts: number
    }
  | { type: 'status'; text: string; key: string; ts: number }
  | {
      type: 'system'
      text: string
      /** Raw event payload when the event carried no human-readable text —
       *  rendered behind a <details> instead of inline. */
      detail?: Record<string, unknown>
      /** Plain text behind a <details> toggle (e.g. the git error behind a
       *  worktree downgrade). */
      detailText?: string
      /** `data-testid` of the row, for notices a test has to find. */
      testId?: string
      /** Consecutive identical notices coalesced into one row (×N badge). */
      count?: number
      key: string
      reportFolder?: string
      reportFile?: string
      ts: number
    }
  | { type: 'step'; label: string; key: string }
  | {
      type: 'agent-start'
      model: string
      effort: string
      /** Attempt number when this start follows N consecutive failed turns
       *  (orchestrator respawn / user resend) — renders a "retry N" chip. */
      retry?: number
      ts: number
      key: string
    }
  | {
      type: 'agent-crashed'
      reason: string
      /** Machine classification off the `agent-end` payload (`errorKind`),
       *  e.g. 'auth_expired' — drives remediation hints. */
      errorKind?: string
      /** True for a process crash (`status: "crashed"`); false for a turn
       *  that completed with an error result (e.g. auth failure). */
      crashed?: boolean
      /** Exit code / stderr tail off the `agent-end` payload — expandable
       *  in the crash row so debugging doesn't require the API. */
      exitCode?: number
      stderr?: string
      ts: number
      key: string
    }
  | {
      type: 'handover-aborted'
      from: string
      compaction: boolean
      /** Why the doc turn failed (provider error, e.g. an expired login's
       *  401); null for a user-initiated cancel. Drives the failed-
       *  compaction prompt (log in again / change sessions). */
      reason: string | null
      ts: number
      key: string
    }
  | { type: 'handover-start'; to: string; compaction: boolean; ts: number; key: string }
  | {
      type: 'handover'
      from: string
      to: string
      doc: string
      compaction: boolean
      recovery: boolean
      /** Same-model fresh-context restart after the conversation overflowed
       *  the context window ("Prompt is too long"). */
      overflow: boolean
      /** Estimated tokens of the carried-over transcript (0 = unknown). */
      tokens: number
      ts: number
      key: string
    }
  | { type: 'interrupt'; ts: number; key: string }
  | {
      type: 'tool-permission'
      requestId: string
      title: string
      details: string
      expiresAt: number
      decision?: 'approve' | 'deny' | 'expired'
      key: string
    }
  | {
      type: 'question'
      questionId: string
      /** ControlRequest correlation id — answers echo it as `request_id`. */
      requestId?: string
      /** ControlRequest type for generic (non-AskUserQuestion) requests. */
      requestType?: string
      questions: QuestionItem[]
      key: string
    }
  | {
      type: 'question-resolved'
      questionId: string
      questions: QuestionItem[]
      answers: Record<string, unknown>
      key: string
    }
  | {
      /** `worktree-done`: the card's git worktree was merged back into the
       *  project folder — or couldn't be. An unmerged one carries the git
       *  error and the ids the "Retry merge" button posts to. */
      type: 'worktree-merge'
      merged: boolean
      /** 'dirty' | 'conflict' | 'cleanup_failed'; absent when fully done. */
      reason?: string
      /** Git stderr / `status --porcelain` output behind `reason`. */
      detail?: string
      branch?: string
      cardId?: string
      projectId?: string
      ts: number
      key: string
    }
  | {
      /** `limit-parked`: the turn stopped on a provider usage limit and is
       *  held until `until`; it is sent again on its own then. */
      type: 'limit-parked'
      model: string
      /** RFC 3339 reset time. */
      until: string
      /** The provider's own notice. */
      reason: string
      /** False once a later `limit-resumed` lifted the park: hides the
       *  "Retry now" button. */
      active: boolean
      ts: number
      key: string
    }
  | {
      type: 'model-unavailable'
      model: string
      message: string
      retryAt: string | null
      active: boolean
      ts: number
      key: string
    }
  | {
      /** `doc-review-revision`: the reviewed document moved to a new
       *  version. The review lane renders its own receipt from this. */
      type: 'doc-revision'
      version: number | null
      note: string
      ts: number
      key: string
    }
  | {
      /** Fallback for event kinds this build doesn't recognize (plugin
       *  providers, future backend kinds): rendered as a collapsed row
       *  instead of being silently dropped. */
      type: 'unknown'
      kind: string
      data: Record<string, unknown>
      ts: number
      key: string
    }

/** Flatten a display item to the text the in-transcript search matches
 *  against. Lives next to DisplayItem so a new variant gets added to both. */
export function displayItemSearchText(item: DisplayItem): string {
  switch (item.type) {
    case 'user':
      return item.preHatchOriginal ? `${item.text}\n${item.preHatchOriginal}` : item.text
    case 'pre-hatch':
    case 'background-task':
    case 'assistant':
    case 'thinking':
    case 'status':
    case 'system':
      return item.text
    case 'model-unavailable':
      return `${item.model} ${item.message}`
    case 'limit-parked':
      return item.reason
    case 'doc-revision':
      return item.note
    case 'tool': {
      const parts = [item.toolName]
      if (item.input) parts.push(JSON.stringify(item.input))
      if (typeof item.output === 'string') parts.push(item.output)
      else if (item.output) parts.push(JSON.stringify(item.output))
      if (item.error) parts.push(item.error)
      if (item.diff) parts.push(item.diff.path, item.diff.diff)
      return parts.join('\n')
    }
    case 'file-diff':
      return `${item.diff.path}\n${item.diff.diff}`
    case 'file-shared':
      return [item.file.filename, item.file.caption ?? ''].join('\n')
    case 'step':
      return item.label
    case 'agent-start':
      return item.model
    case 'agent-crashed':
      return item.stderr ? `${item.reason}\n${item.stderr}` : item.reason
    case 'worktree-merge':
      return [item.branch, item.reason, item.detail].filter(Boolean).join('\n')
    case 'handover':
      return item.doc
    case 'tool-permission':
      return [item.title, item.details, item.decision].join('\n')
    case 'question':
    case 'question-resolved':
      return item.questions
        .map((q) => [q.header ?? '', q.question, ...(q.options ?? [])].join('\n'))
        .join('\n')
    default:
      return ''
  }
}

/** Derive agent status from events for the toolbar indicator. */
export type AgentStatus = 'idle' | 'working' | 'tool' | 'crashed' | 'error' | 'questioning'

export function deriveAgentStatus(events: Event[]): AgentStatus {
  for (let i = events.length - 1; i >= 0; i--) {
    const kind = events[i].kind
    if (kind === 'agent-end') {
      // A crashed turn ends the process too — reporting it as "Idle" told the
      // user everything was fine while an "Agent crashed" row sat right below
      // the pill. `status` is camelCase-free, but tolerate a snake_case
      // spelling in case a provider ever emits one. A Completed turn that
      // carries an `error` (the CLI's is_error result, e.g. an expired
      // login) is just as failed — 'error', not 'idle'.
      const data = events[i].data
      const status = (data.status as string) ?? (data.agent_status as string)
      if (status === 'crashed') return 'crashed'
      // A usage-limit stop is a wait, not a failure: the turn is parked
      // and sent again at the reset.
      if (data.errorKind === 'rate_limit') return 'idle'
      return typeof data.error === 'string' && data.error !== '' ? 'error' : 'idle'
    }
    if (kind === 'pre-hatch' || kind === 'pre-ignite') return 'working'
    if (kind === 'question') {
      // Check if resolved later
      const qId = events[i].id
      const resolved = events
        .slice(i + 1)
        .some(
          (e) =>
            e.kind === 'question-resolved' &&
            (e.data.question_id === qId || e.data.questionId === qId),
        )
      if (!resolved) return 'questioning'
    }
    if (kind === 'agent-tool-start') {
      // Check if ended later. Backend emits camelCase `toolUseId`; tolerate
      // the snake_case spelling too in case older events use it.
      const startData = events[i].data
      const toolUseId =
        (startData.toolUseId as string) ?? (startData.tool_use_id as string) ?? events[i].id
      const ended = events.slice(i + 1).some((e) => {
        if (e.kind !== 'agent-tool-end') return false
        const endId = (e.data.toolUseId as string) ?? (e.data.tool_use_id as string)
        return endId === toolUseId
      })
      if (!ended) return 'tool'
    }
    if (kind === 'agent-start') return 'working'
    // The user sent a message and the process hasn't reported in yet — that's
    // the same "working" the thinking indicator shows, and it clears a stale
    // `crashed` pill as soon as the next turn is dispatched.
    if (kind === 'user') return 'working'
  }
  return 'idle'
}

export function getStatusLabel(status: AgentStatus): string {
  switch (status) {
    case 'idle':
      return 'Idle'
    case 'working':
      return 'Working...'
    case 'tool':
      return 'Using tool...'
    case 'crashed':
      return 'Crashed'
    case 'error':
      return 'Error'
    case 'questioning':
      return 'Awaiting answer'
  }
}

export function getStatusDotClass(status: AgentStatus): string {
  switch (status) {
    case 'idle':
      return 'status-dot status-dot-idle'
    case 'working':
      return 'status-dot status-dot-working'
    case 'tool':
      return 'status-dot status-dot-tool'
    case 'crashed':
    case 'error':
      return 'status-dot status-dot-crashed'
    case 'questioning':
      return 'status-dot status-dot-questioning'
  }
}

/** Mark any tool blocks still flagged as running as ended (with a fallback
 * error message). Defends against the agent dying mid-tool, or any other
 * code path that drops the matching agent-tool-end. */
function closeOpenTools(
  items: DisplayItem[],
  openTools: Map<string, number>,
  reason: string,
  endTs?: number,
): void {
  for (const idx of openTools.values()) {
    const item = items[idx]
    if (item?.type === 'tool' && item.isRunning) {
      items[idx] = {
        ...item,
        isRunning: false,
        error: item.error ?? reason,
        endTs: item.endTs ?? endTs,
      }
    }
  }
  openTools.clear()
}

/**
 * Pull attachment metadata off a `user` event for the chat bubble's
 * "image attached" indicator. The backend records a rich `attachments`
 * array ({filename, mime_type}) for every provider; older events (and any
 * the FE sent before that field existed) only carry `attachmentIds`, so we
 * fall back to a bare placeholder per id. Returns undefined when the turn
 * had no attachments, so the bubble renders exactly as before.
 */
function readAttachments(ev: Event): MessageAttachment[] | undefined {
  const rich = ev.data.attachments
  if (Array.isArray(rich) && rich.length > 0) {
    return rich.map((a) => {
      const obj = (a ?? {}) as Record<string, unknown>
      return {
        filename: (obj.filename as string) ?? 'attachment',
        mimeType: (obj.mime_type as string) ?? (obj.mimeType as string) ?? '',
        id: typeof obj.id === 'string' ? obj.id : undefined,
      }
    })
  }
  const ids = ev.data.attachmentIds
  if (Array.isArray(ids) && ids.length > 0) {
    return ids.map((x) => ({
      filename: 'attachment',
      mimeType: '',
      id: typeof x === 'string' ? x : undefined,
    }))
  }
  return undefined
}

/**
 * Pull any images off an `agent-tool-end` event. Tools that return images
 * (Playwright MCP `browser_take_screenshot`, any image-returning MCP server)
 * carry them as `[{mimeType, id}]` blob references — or inline as
 * `[{mimeType, dataBase64}]` on legacy events, which must keep rendering.
 * Returns undefined when the tool returned no images, so the tool block
 * renders exactly as before.
 */
function readToolImages(ev: Event): ToolImage[] | undefined {
  const raw = ev.data.images
  if (!Array.isArray(raw) || raw.length === 0) return undefined
  const images: ToolImage[] = []
  for (const entry of raw) {
    const obj = (entry ?? {}) as Record<string, unknown>
    const dataBase64 = (obj.dataBase64 as string) ?? (obj.data_base64 as string)
    const id = typeof obj.id === 'string' && obj.id !== '' ? obj.id : undefined
    if (!dataBase64 && !id) continue
    images.push({
      mimeType: (obj.mimeType as string) ?? (obj.mime_type as string) ?? 'image/png',
      dataBase64: dataBase64 || undefined,
      id,
    })
  }
  return images.length > 0 ? images : undefined
}

/** Mutable state threaded through the incremental display fold. Owns the
 *  `items` array; consumers get a filtered copy from `foldResult` so live
 *  stream buffers and superseded pre-hatch rows never leak in. */
interface FoldState {
  items: DisplayItem[]
  /** Events consumed so far — the fold resumes from this index. */
  consumed: number
  firstEventId: string | null
  lastEventId: string | null
  assistantBuffer: string
  assistantKey: string
  assistantTs: number
  thinkingBuffer: string
  thinkingKey: string
  thinkingTs: number
  /** tool_use_id -> index in items, for tool blocks still running. */
  openTools: Map<string, number>
  /** tool_use_id -> index in items, for Agent/Task cards whose result was
   *  an async launch: the subagent keeps running after the tool-end until a
   *  `background-task-settled` system event names it. */
  backgroundTools: Map<string, number>
  pendingInterrupt: boolean
  /** Consecutive turns that ended in a failure (crash or error result) —
   *  the next agent-start renders as "retry N". */
  errorStreak: number
  /** ts of the latest `user` / `agent-start` — anchors the turn duration
   *  shown on the usage chip. */
  turnAnchorTs: number
  /** contextTokens from the previous usage report — drives the delta. */
  prevContextTokens: number
  /** question event id -> index in items, so a later `question-resolved`
   *  swaps the pending card in place. */
  questionItems: Map<string, number>
  pendingPermissions: Map<string, number>
  /** Indices of pre-hatch items not yet superseded by a later `user`. */
  livePreHatch: number[]
  /** Index of the `limit-parked` item no `limit-resumed` has lifted yet. */
  liveLimitPark: number | null
  liveModelUnavailable: number | null
}

function newFoldState(): FoldState {
  return {
    items: [],
    consumed: 0,
    firstEventId: null,
    lastEventId: null,
    assistantBuffer: '',
    assistantKey: '',
    assistantTs: 0,
    thinkingBuffer: '',
    thinkingKey: '',
    thinkingTs: 0,
    openTools: new Map(),
    backgroundTools: new Map(),
    pendingInterrupt: false,
    errorStreak: 0,
    turnAnchorTs: 0,
    prevContextTokens: 0,
    questionItems: new Map(),
    pendingPermissions: new Map(),
    livePreHatch: [],
    liveLimitPark: null,
    liveModelUnavailable: null,
  }
}

function flushThinking(st: FoldState): void {
  if (st.thinkingBuffer) {
    st.items.push({
      type: 'thinking',
      text: st.thinkingBuffer,
      key: st.thinkingKey,
      ts: st.thinkingTs,
    })
    st.thinkingBuffer = ''
    st.thinkingKey = ''
    st.thinkingTs = 0
  }
}

function flushAssistant(st: FoldState): void {
  // Thinking precedes the text it produced — keep that order in the feed.
  flushThinking(st)
  if (st.assistantBuffer) {
    st.items.push({
      type: 'assistant',
      // The voice assistant's inline pronunciation hints are for TTS only.
      text: stripPronunciationHints(st.assistantBuffer, { partialHead: true, partialTail: true }),
      key: st.assistantKey,
      ts: st.assistantTs,
    })
    st.assistantBuffer = ''
    st.assistantKey = ''
    st.assistantTs = 0
  }
}

/** Event kinds that intentionally render nothing in the chat feed, so the
 *  unknown-kind fallback must not pick them up:
 *  - `todo` snapshots drive the TodoPanel;
 *  - `question-resolved` folds into its `question` card;
 *  - `session-read` is per-open unread-sync bookkeeping;
 *  - the `*-requested` worker-intent markers accompany an already-visible
 *    MCP tool block;
 *  - `worker-finding` feeds the worker-comms panel;
 *  - `plan-proposed` / `plan-deleted` drive the plan view;
 *  - `model-switch` is the autoswitch audit record (the next `agent-start`
 *    row already shows the new model);
 *  - `auto-pause-cleared` is orchestrator bookkeeping. */
const HIDDEN_KINDS = new Set([
  'todo',
  'question-resolved',
  'session-read',
  'complete-step-requested',
  'finish-requested',
  'wont-do-requested',
  'ask-user-requested',
  'worker-finding',
  'plan-proposed',
  'plan-deleted',
  'model-switch',
  'auto-pause-cleared',
])

/** Tool cards a `file-diff` event may attach to, by bare name (Peckboard
 *  MCP file tools, the native Claude file tools, and cursor's `edit` —
 *  which writes new files too, so it covers both). */
const EDIT_TOOL_BARE_NAMES = new Set([
  'edit_file',
  'write_file',
  'Edit',
  'Write',
  'MultiEdit',
  'edit',
  'write',
])

/** A later park or a `limit-resumed` ends the standing park: its row
 *  loses the "Retry now" button. */
function deactivateLimitPark(st: FoldState): void {
  if (st.liveLimitPark === null) return
  const parked = st.items[st.liveLimitPark]
  if (parked?.type === 'limit-parked') st.items[st.liveLimitPark] = { ...parked, active: false }
  st.liveLimitPark = null
}

/** Step ids the server may still send in their older spelling. */
const STEP_ALIASES: Record<string, string> = {
  todo: 'backlog',
  'in-progress': 'in_progress',
  'wont-do': 'wont_do',
}

/** The board's label for a workflow step id; the raw id when it has none. */
function stepLabel(step: unknown): string | null {
  if (typeof step !== 'string' || step === '') return null
  const key = STEP_ALIASES[step] ?? step
  return STEPS.find((s) => s.key === key)?.label ?? step
}
function foldEvent(st: FoldState, ev: Event): void {
  const items = st.items
  if (
    [
      'agent-start',
      'handover',
      'model-switch',
      'model-failover',
      'limit-parked',
      'model-unavailable',
      'provider-unavailable',
    ].includes(ev.kind)
  ) {
    const previous = st.liveModelUnavailable === null ? null : items[st.liveModelUnavailable]
    if (previous?.type === 'model-unavailable')
      items[st.liveModelUnavailable!] = { ...previous, active: false }
    st.liveModelUnavailable = null
  }
  // A stopped turn can no longer consume a decision. A late authoritative
  // resolution can still replace the local expiry in the transcript.
  if (ev.kind === 'interrupt' || ev.kind === 'agent-end') {
    for (const index of st.pendingPermissions.values()) {
      const item = items[index]
      if (item.type === 'tool-permission' && !item.decision)
        items[index] = { ...item, decision: 'expired' }
    }
  }
  switch (ev.kind) {
    case 'user': {
      flushAssistant(st)
      st.turnAnchorTs = ev.ts
      // Any user turn supersedes earlier parked pre-hatch bubbles — the
      // enriched delivery, or the user typing past a dead pre-hatch.
      for (const idx of st.livePreHatch) {
        const it = items[idx]
        if (it.type === 'pre-hatch') items[idx] = { ...it, superseded: true }
      }
      st.livePreHatch.length = 0
      const text = (ev.data.text as string) ?? JSON.stringify(ev.data)
      // `pre_ignite` is the legacy spelling from before the pre-hatcher
      // rename — old transcripts keep rendering.
      const pi = (ev.data.pre_hatch ?? ev.data.pre_ignite) as Record<string, unknown> | undefined
      const bg = ev.data.source === 'background-task' ? ev.data.background_task : undefined
      if (bg && typeof bg === 'object') {
        const b = bg as Record<string, unknown>
        items.push({
          type: 'background-task',
          text: typeof ev.data.text === 'string' ? ev.data.text : '',
          taskId: typeof b.id === 'string' ? b.id : '',
          label: typeof b.label === 'string' ? b.label : '',
          status: typeof b.status === 'string' ? b.status : '',
          exitCode: typeof b.exit_code === 'number' ? b.exit_code : null,
          key: ev.id,
          ts: ev.ts,
        })
        break
      }
      items.push({
        type: 'user',
        text,
        key: ev.id,
        ts: ev.ts,
        attachments: readAttachments(ev),
        preHatchOriginal: typeof pi?.original === 'string' ? pi.original : undefined,
        preHatchEnriched: pi?.enriched === true,
      })
      break
    }
    case 'agent-text': {
      flushThinking(st)
      const chunk = (ev.data.text as string) ?? ''
      if (!st.assistantKey) {
        st.assistantKey = ev.id
        st.assistantTs = ev.ts
      }
      st.assistantBuffer += chunk
      break
    }
    case 'agent-thinking': {
      // Close any streaming text bubble — thinking starts its own block.
      // (thinkingBuffer is empty whenever text was streaming, so the
      // flushThinking inside flushAssistant is a no-op here.)
      if (st.assistantBuffer) flushAssistant(st)
      const chunk = (ev.data.text as string) ?? ''
      if (!st.thinkingKey) {
        st.thinkingKey = ev.id
        st.thinkingTs = ev.ts
      }
      st.thinkingBuffer += chunk
      break
    }
    case 'agent-usage': {
      flushAssistant(st)
      const turnSeq = typeof ev.data.turnSeq === 'number' ? ev.data.turnSeq : null
      const slice = {
        model: (ev.data.model as string) ?? '',
        input: (ev.data.inputTokens as number) ?? 0,
        output: (ev.data.outputTokens as number) ?? 0,
        cacheRead: (ev.data.cacheReadTokens as number) ?? 0,
        cacheCreation: (ev.data.cacheCreationTokens as number) ?? 0,
      }
      const ctx = typeof ev.data.contextTokens === 'number' ? ev.data.contextTokens : 0
      const contextDelta = ctx > 0 && st.prevContextTokens > 0 ? ctx - st.prevContextTokens : null
      if (ctx > 0) st.prevContextTokens = ctx
      const durationMs =
        st.turnAnchorTs > 0 && ev.ts >= st.turnAnchorTs ? ev.ts - st.turnAnchorTs : null
      const last = items[items.length - 1]
      if (last?.type === 'turn-usage' && last.turnSeq !== null && last.turnSeq === turnSeq) {
        // Multi-model turn: fold this model's slice into the same chip.
        // Replace rather than mutate so the memoized row re-renders.
        items[items.length - 1] = {
          ...last,
          slices: [...last.slices, slice],
          outputTokens: last.outputTokens + slice.output,
          contextTokens: ctx > 0 ? ctx : last.contextTokens,
          contextDelta: contextDelta ?? last.contextDelta,
          durationMs: durationMs ?? last.durationMs,
        }
      } else {
        items.push({
          type: 'turn-usage',
          turnSeq,
          slices: [slice],
          outputTokens: slice.output,
          contextTokens: ctx,
          contextDelta,
          durationMs,
          key: ev.id,
          ts: ev.ts,
        })
      }
      break
    }
    case 'agent-tool-start': {
      flushAssistant(st)
      const toolName = (ev.data.name as string) ?? (ev.data.tool_name as string) ?? 'tool'
      const input = (ev.data.input as Record<string, unknown>) ?? undefined
      const toolUseId = (ev.data.toolUseId as string) ?? (ev.data.tool_use_id as string) ?? ev.id
      // Skip the second start for a tool that is still running: Claude emits
      // both a streaming and a snapshot start. Only while it is open, though:
      // Codex numbers items per turn (`item_0`, `item_1`, ...), so a later
      // turn reuses ids, and treating those as duplicates dropped the start
      // and left the end as an unnamed "Tool" row.
      if (st.openTools.has(toolUseId)) break
      const idx = items.length
      items.push({
        type: 'tool',
        toolName,
        input,
        isRunning: true,
        key: ev.id,
        startTs: ev.ts,
        toolUseId,
      })
      st.openTools.set(toolUseId, idx)
      break
    }
    case 'agent-tool-end': {
      flushAssistant(st)
      const toolUseId = (ev.data.toolUseId as string) ?? (ev.data.tool_use_id as string) ?? ''
      const images = readToolImages(ev)
      const idx = st.openTools.get(toolUseId)
      if (idx !== undefined) {
        const existing = items[idx] as Extract<DisplayItem, { type: 'tool' }>
        const errorText = ev.data.error as string | undefined
        const output = (ev.data.output as Record<string, unknown> | string) ?? undefined
        // A background Agent/Task launch returns at once while the subagent
        // keeps running; the card stays running until the settle event.
        const background =
          !errorText &&
          isNativeAgentTool(existing.toolName) &&
          isBackgroundAgentLaunch(existing.input, output)
        items[idx] = {
          ...existing,
          isRunning: background,
          output,
          error: errorText,
          images,
          endTs: background ? undefined : ev.ts,
        }
        st.openTools.delete(toolUseId)
        if (background) st.backgroundTools.set(toolUseId, idx)
      } else {
        const toolName = (ev.data.name as string) ?? (ev.data.tool_name as string) ?? 'tool'
        const errorText = ev.data.error as string | undefined
        const output = (ev.data.output as Record<string, unknown> | string) ?? undefined
        items.push({
          type: 'tool',
          toolName,
          output,
          error: errorText,
          images,
          isRunning: false,
          key: ev.id,
          toolUseId: toolUseId || undefined,
        })
      }
      break
    }
    case 'agent-start': {
      flushAssistant(st)
      st.pendingInterrupt = false
      st.turnAnchorTs = ev.ts
      const model = (ev.data.model as string) ?? 'default'
      // Strip provider prefix / @account for display
      const displayModel = bareModelId(model)
      const effort = (ev.data.effort as string) ?? ''
      items.push({
        type: 'agent-start',
        model: displayModel,
        effort,
        retry: st.errorStreak > 0 ? st.errorStreak : undefined,
        ts: ev.ts,
        key: ev.id,
      })
      break
    }
    case 'agent-end': {
      flushAssistant(st)
      closeOpenTools(items, st.openTools, 'agent ended before tool completed', ev.ts)
      if (agentEndKillsBackground(ev)) {
        for (const idx of st.backgroundTools.values()) {
          const item = items[idx]
          if (item?.type === 'tool' && item.isRunning) {
            items[idx] = { ...item, isRunning: false, endTs: ev.ts }
          }
        }
        st.backgroundTools.clear()
      }
      const reason = (ev.data.reason as string) ?? 'unknown error'
      const wasInterrupted = st.pendingInterrupt && reason === 'interrupted'
      st.pendingInterrupt = false
      if (wasInterrupted) {
        st.errorStreak = 0
        break
      }
      const crashed = (ev.data.status as string) === 'crashed'
      // A Completed turn can still carry an error (the CLI's is_error
      // result, e.g. an expired login's 401) — render it as a failure,
      // not as the green ready line.
      const errorText =
        typeof ev.data.error === 'string' && ev.data.error !== '' ? ev.data.error : undefined
      if (crashed || errorText !== undefined) {
        const exitCode = typeof ev.data.exitCode === 'number' ? ev.data.exitCode : undefined
        const stderr =
          typeof ev.data.stderr === 'string' && ev.data.stderr.trim() !== ''
            ? ev.data.stderr
            : undefined
        const errorKind =
          typeof ev.data.errorKind === 'string' && ev.data.errorKind !== ''
            ? ev.data.errorKind
            : undefined
        // A usage-limit stop is not a failed attempt: the turn is sent
        // again at the reset, and that start is not a "retry N".
        if (errorKind !== 'rate_limit') st.errorStreak += 1
        items.push({
          type: 'agent-crashed',
          reason: crashed ? reason : (errorText ?? reason),
          errorKind,
          crashed,
          exitCode,
          stderr,
          key: ev.id,
          ts: ev.ts,
        })
      } else {
        st.errorStreak = 0
        items.push({
          type: 'status',
          text: 'Ready for your next message.',
          key: ev.id,
          ts: ev.ts,
        })
      }
      break
    }
    case 'auth-parked': {
      // The turn is held in the durable queue until a working credential
      // shows up. Rendered as a plain notice under the failure row that
      // caused it; the remediation link and the Retry now button live on
      // that row.
      flushAssistant(st)
      items.push({
        type: 'system',
        text: 'Turn paused, waiting for a working login. It runs again on its own once the account is updated.',
        key: ev.id,
        ts: ev.ts,
      })
      break
    }
    case 'auth-resumed': {
      flushAssistant(st)
      const trigger = (ev.data.trigger as string) ?? ''
      const text =
        trigger === 'account-updated'
          ? 'Account updated. Retrying the paused turn.'
          : trigger === 'manual'
            ? 'Retrying the paused turn.'
            : 'Retrying the turn under a fresh agent process.'
      items.push({ type: 'system', text, key: ev.id, ts: ev.ts })
      break
    }
    case 'model-unavailable':
    case 'provider-unavailable': {
      flushAssistant(st)
      st.liveModelUnavailable = items.length
      const reason = typeof ev.data.reason === 'string' ? ev.data.reason : ''
      const message = typeof ev.data.message === 'string' ? ev.data.message : reason
      const label =
        ev.data.kind === 'quota'
          ? 'Usage or credit limit reached. '
          : ev.data.kind === 'capacity'
            ? 'Provider is at capacity. '
            : 'Model unavailable. '
      items.push({
        type: 'model-unavailable',
        model: typeof ev.data.model === 'string' ? ev.data.model : '',
        message: label + message,
        retryAt: typeof ev.data.retry_at === 'string' ? ev.data.retry_at : null,
        active: true,
        ts: ev.ts,
        key: ev.id,
      })
      break
    }
    case 'model-failover': {
      flushAssistant(st)
      deactivateLimitPark(st)
      const reason =
        ev.data.trigger === 'failure_before_side_effects'
          ? ' The provider became unavailable before any tool work started.'
          : ev.data.trigger === 'before_dispatch'
            ? ' The selected model was unavailable before the turn started.'
            : ''
      items.push({
        type: 'system',
        text: `Automatically switched from ${String(ev.data.from ?? 'the unavailable model')} to ${String(ev.data.to ?? 'an available model')}.${reason}`,
        testId: 'chat-model-failover',
        ts: ev.ts,
        key: ev.id,
      })
      break
    }
    case 'limit-parked': {
      // The turn stopped on a provider usage limit and waits in the durable
      // queue for the reset. The row carries "Retry now" for as long as no
      // `limit-resumed` follows it.
      flushAssistant(st)
      deactivateLimitPark(st)
      st.liveLimitPark = items.length
      items.push({
        type: 'limit-parked',
        model: typeof ev.data.model === 'string' ? ev.data.model : '',
        until: typeof ev.data.until === 'string' ? ev.data.until : '',
        reason: typeof ev.data.reason === 'string' ? ev.data.reason : '',
        active: true,
        ts: ev.ts,
        key: ev.id,
      })
      break
    }
    case 'limit-resumed': {
      flushAssistant(st)
      deactivateLimitPark(st)
      items.push({
        type: 'system',
        text: ev.data.trigger === 'manual' ? 'Retrying now.' : 'Limit reset — continuing.',
        testId: 'chat-limit-resumed',
        key: ev.id,
        ts: ev.ts,
      })
      break
    }
    case RELAY_FAILED_KIND: {
      // A hand-off or scheduled task that could not be started for this
      // assistant: one plain line, not the raw-payload fallback row.
      flushAssistant(st)
      items.push({
        type: 'system',
        text: relayFailedText(ev.data),
        testId: 'chat-voice-relay-failed',
        key: ev.id,
        ts: ev.ts,
      })
      break
    }
    case 'worker-no-progress': {
      flushAssistant(st)
      items.push({
        type: 'system',
        text: 'The agent ended its turn without moving the card forward.',
        key: ev.id,
        ts: ev.ts,
      })
      break
    }
    case 'worktree-downgrade': {
      flushAssistant(st)
      const reason = typeof ev.data.reason === 'string' ? ev.data.reason.trim() : ''
      items.push({
        type: 'system',
        text: "Couldn't create a separate working copy for this card, so the agent is using the main project folder.",
        detailText: reason || undefined,
        testId: 'chat-worktree-downgrade',
        key: ev.id,
        ts: ev.ts,
      })
      break
    }
    case 'doc-review-revision': {
      flushAssistant(st)
      items.push({
        type: 'doc-revision',
        version: typeof ev.data.version === 'number' ? ev.data.version : null,
        note: typeof ev.data.note === 'string' ? ev.data.note.trim() : '',
        ts: ev.ts,
        key: ev.id,
      })
      break
    }
    case 'conversation-reset': {
      // The provider refused to resume the conversation this session was
      // on (its store no longer has it), so the turn was re-run cold. The
      // transcript above is intact; the model's memory of it is not.
      // `transcript-pruned`: the retention sweep removed the saved
      // conversation of a session unused for `days` days.
      flushAssistant(st)
      items.push({
        type: 'system',
        text:
          ev.data.reason === 'transcript-pruned'
            ? `This session was not used for ${Number(ev.data.days) || 'many'} days, so the automatic cleanup removed the agent's saved conversation. Everything above is still here, but the agent starts fresh and no longer remembers it.`
            : 'The earlier conversation could not be resumed, so this session continues in a fresh one. Everything above is still here, but the agent no longer remembers it.',
        key: ev.id,
        ts: ev.ts,
      })
      break
    }
    case 'context-overflow-stuck': {
      // The fresh-context retry after a "Prompt is too long" overflowed
      // too; nothing more happens automatically.
      flushAssistant(st)
      items.push({
        type: 'system',
        text: 'The context limit was hit again right after a fresh-context retry, so it was not retried automatically. Clear the session and send a short summary of the goal and progress to continue.',
        key: ev.id,
        ts: ev.ts,
      })
      break
    }
    case 'interrupt': {
      flushAssistant(st)
      closeOpenTools(items, st.openTools, 'interrupted', ev.ts)
      items.push({ type: 'interrupt', ts: ev.ts, key: ev.id })
      st.pendingInterrupt = true
      break
    }
    case 'handover-start': {
      flushAssistant(st)
      const to = (ev.data.to as string) ?? 'the new model'
      const compaction = (ev.data.compaction as boolean) ?? false
      items.push({ type: 'handover-start', to, compaction, ts: ev.ts, key: ev.id })
      break
    }
    case 'handover': {
      flushAssistant(st)
      st.prevContextTokens = 0
      // A handover restarts the conversation — the next start is a fresh
      // attempt, not a retry of the failed streak.
      st.errorStreak = 0
      items.push({
        type: 'handover',
        from: (ev.data.from as string) ?? '',
        to: (ev.data.to as string) ?? '',
        doc: (ev.data.doc as string) ?? '',
        compaction: (ev.data.compaction as boolean) ?? false,
        recovery: (ev.data.recovery as boolean) ?? false,
        overflow: (ev.data.overflow as boolean) ?? false,
        tokens: typeof ev.data.tokens === 'number' ? ev.data.tokens : 0,
        ts: ev.ts,
        key: ev.id,
      })
      break
    }
    case 'handover-aborted': {
      flushAssistant(st)
      items.push({
        type: 'handover-aborted',
        from: (ev.data.from as string) ?? '',
        compaction: (ev.data.compaction as boolean) ?? false,
        reason: typeof ev.data.reason === 'string' && ev.data.reason !== '' ? ev.data.reason : null,
        ts: ev.ts,
        key: ev.id,
      })
      break
    }
    case 'system': {
      flushAssistant(st)
      const settled = backgroundSettlement(ev)
      if (settled) {
        for (const id of settled.toolUseIds) {
          const idx = st.backgroundTools.get(id)
          if (idx === undefined) continue
          const item = items[idx]
          if (item?.type === 'tool') items[idx] = { ...item, isRunning: false, endTs: ev.ts }
          st.backgroundTools.delete(id)
        }
      }
      const rawText =
        typeof ev.data.text === 'string'
          ? ev.data.text
          : typeof ev.data.message === 'string'
            ? ev.data.message
            : undefined
      // A plugin provider (or a future backend kind) can emit a `system`
      // event carrying neither field. Stringifying the payload dumps a raw
      // object blob into the feed next to an ℹ️ icon; label the row instead
      // and park the payload behind the same <details> treatment the
      // unrecognized-event row uses.
      const text = rawText ?? 'System notice'
      const detail = rawText === undefined ? ev.data : undefined
      const reportFolder = ev.data.reportFolder as string | undefined
      const reportFile = ev.data.reportFile as string | undefined
      const last = items[items.length - 1]
      if (
        last?.type === 'system' &&
        last.text === text &&
        !last.detail &&
        !detail &&
        !last.reportFolder &&
        !reportFolder
      ) {
        // Coalesce runs of identical notices — N heartbeats become one row.
        items[items.length - 1] = { ...last, count: (last.count ?? 1) + 1, ts: ev.ts }
      } else {
        items.push({
          type: 'system',
          text,
          detail,
          key: ev.id,
          reportFolder,
          reportFile,
          ts: ev.ts,
        })
      }
      break
    }
    case 'step-change': {
      flushAssistant(st)
      // The server sends `{from, to}`; `step` / `label` is the older shape.
      const from = stepLabel(ev.data.from)
      const to = stepLabel(ev.data.to)
      const label = to
        ? from
          ? `${from} → ${to}`
          : to
        : ((ev.data.step as string) ?? (ev.data.label as string) ?? 'Step')
      items.push({ type: 'step', label, key: ev.id })
      break
    }
    case 'file-diff': {
      flushAssistant(st)
      const d = ev.data as Record<string, unknown>
      if (typeof d.path !== 'string' || typeof d.diff !== 'string') break
      const diff: FileDiff = {
        path: d.path,
        diff: d.diff,
        added: typeof d.added === 'number' ? d.added : 0,
        removed: typeof d.removed === 'number' ? d.removed : 0,
        truncated: d.truncated === true,
        created: d.created === true,
      }
      // Attach to a matching edit/write tool card. Parallel multi-file
      // edits interleave, so the owner isn't necessarily the most recent
      // tool row — scan back across the whole open-tool window and match
      // by path; fall back to a standalone card when nothing matches.
      let attached = false
      const openIdxs = [...st.openTools.values()]
      const floor = openIdxs.length > 0 ? Math.min(...openIdxs) : items.length - 1
      for (let i = items.length - 1; i >= Math.max(0, floor); i--) {
        const it = items[i]
        if (it.type !== 'tool' || it.diff) continue
        const bare = it.toolName.replace(/^mcp__.+?__/, '')
        if (!EDIT_TOOL_BARE_NAMES.has(bare)) continue
        const inputPath = it.input?.path ?? it.input?.file_path
        if (inputPath === diff.path) {
          items[i] = { ...it, diff }
          attached = true
          break
        }
      }
      if (!attached) {
        items.push({ type: 'file-diff', diff, ts: ev.ts, key: ev.id })
      }
      break
    }
    case 'file-shared': {
      flushAssistant(st)
      const d = ev.data as Record<string, unknown>
      if (typeof d.id !== 'string' || typeof d.filename !== 'string') break
      const origin = d.origin
      const file: SharedFile = {
        id: d.id,
        filename: d.filename,
        mimeType: typeof d.mimeType === 'string' ? d.mimeType : 'application/octet-stream',
        size: typeof d.size === 'number' ? d.size : 0,
        sourcePath: typeof d.sourcePath === 'string' ? d.sourcePath : undefined,
        origin:
          origin === 'share' || origin === 'created' || origin === 'generated' ? origin : undefined,
        caption: typeof d.caption === 'string' ? d.caption : undefined,
      }
      items.push({ type: 'file-shared', file, ts: ev.ts, key: ev.id })
      break
    }
    case 'tool-permission-requested': {
      const { request_id, title, details, expires_at } = ev.data
      if (typeof request_id !== 'string' || !request_id || typeof title !== 'string') break
      if (st.pendingPermissions.has(request_id)) break
      flushAssistant(st)
      st.pendingPermissions.set(request_id, items.length)
      items.push({
        type: 'tool-permission',
        requestId: request_id,
        title,
        details: typeof details === 'string' ? details : '',
        expiresAt: typeof expires_at === 'string' ? Date.parse(expires_at) || 0 : 0,
        key: ev.id,
      })
      break
    }
    case 'tool-permission-resolved': {
      const { request_id, decision } = ev.data
      if (typeof request_id !== 'string') break
      if (decision !== 'approve' && decision !== 'deny' && decision !== 'expired') break
      const index = st.pendingPermissions.get(request_id)
      if (index === undefined) break
      const item = items[index]
      if (item.type === 'tool-permission') {
        items[index] = { ...item, decision }
      }
      st.pendingPermissions.delete(request_id)
      break
    }
    case 'question': {
      flushAssistant(st)
      const requestId = typeof ev.data.requestId === 'string' ? ev.data.requestId : undefined
      const requestType = typeof ev.data.requestType === 'string' ? ev.data.requestType : undefined
      // Parse questions array from event data; generic ControlRequests
      // (no `questions`) carry their text in `payload` instead — render
      // its fields rather than the raw event JSON.
      let questions: QuestionItem[]
      if (Array.isArray(ev.data.questions)) {
        questions = (ev.data.questions as QuestionItem[]).map((q) => ({
          question: q.question ?? '',
          header: q.header,
          multiSelect: q.multiSelect,
          options: q.options,
          optionObjects: q.optionObjects,
        }))
      } else {
        const payload =
          ev.data.payload && typeof ev.data.payload === 'object' && !Array.isArray(ev.data.payload)
            ? (ev.data.payload as Record<string, unknown>)
            : undefined
        const direct =
          (typeof payload?.text === 'string' && payload.text) ||
          (typeof payload?.question === 'string' && payload.question) ||
          (typeof ev.data.text === 'string' && ev.data.text) ||
          (typeof ev.data.question === 'string' && ev.data.question) ||
          ''
        const text = direct
          ? direct
          : payload
            ? Object.entries(payload)
                .map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`)
                .join('\n')
            : JSON.stringify(ev.data)
        const header = requestType && requestType !== 'question' ? requestType : undefined
        questions = [{ question: text, header }]
      }
      st.questionItems.set(ev.id, items.length)
      if (requestId) st.questionItems.set(requestId, items.length)
      items.push({
        type: 'question',
        questionId: ev.id,
        requestId,
        requestType,
        questions,
        key: ev.id,
      })
      break
    }
    case 'question-resolved': {
      // Swap the pending question card in place. A resolution whose
      // question sits on an unloaded older page renders nothing — same
      // as the previous full-rebuild behaviour.
      const qId = (ev.data.question_id as string) ?? (ev.data.questionId as string) ?? ''
      const reqId = (ev.data.request_id as string) ?? (ev.data.requestId as string) ?? ''
      const idx = st.questionItems.get(qId) ?? (reqId ? st.questionItems.get(reqId) : undefined)
      if (idx === undefined) break
      const existing = items[idx]
      if (existing.type !== 'question') break
      items[idx] = {
        type: 'question-resolved',
        questionId: existing.questionId,
        questions: existing.questions,
        answers: (ev.data.answers as Record<string, unknown>) ?? {},
        key: existing.key,
      }
      break
    }
    // `pre-ignite` is the legacy event kind from before the pre-hatcher
    // rename — old transcripts render identically (minus the live feed).
    case 'pre-hatch':
    case 'pre-ignite': {
      flushAssistant(st)
      const text = (ev.data.text as string) ?? ''
      st.livePreHatch.push(items.length)
      items.push({
        type: 'pre-hatch',
        text,
        key: ev.id,
        ts: ev.ts,
        tempSessionId:
          typeof ev.data.temp_session_id === 'string' ? ev.data.temp_session_id : undefined,
        model: typeof ev.data.model === 'string' ? ev.data.model : undefined,
      })
      break
    }
    case 'worktree-done': {
      flushAssistant(st)
      const str = (k: string): string | undefined =>
        typeof ev.data[k] === 'string' ? (ev.data[k] as string) : undefined
      items.push({
        type: 'worktree-merge',
        merged: ev.data.merged === true,
        reason: str('reason'),
        detail: str('detail'),
        branch: str('branch'),
        cardId: str('cardId'),
        projectId: str('projectId'),
        ts: ev.ts,
        key: ev.id,
      })
      break
    }
    default: {
      if (HIDDEN_KINDS.has(ev.kind)) break
      // Unknown kinds (plugin providers, future backends) render a
      // collapsed fallback row instead of disappearing.
      flushAssistant(st)
      items.push({ type: 'unknown', kind: ev.kind, data: ev.data, ts: ev.ts, key: ev.id })
      break
    }
  }
}

function foldResult(st: FoldState): DisplayItem[] {
  const out: DisplayItem[] = []
  for (const it of st.items) {
    if (it.type === 'pre-hatch' && it.superseded) continue
    out.push(it)
  }
  // Live stream buffers render as trailing rows without being committed,
  // so the next chunk keeps growing the same bubble. Keys are the first
  // chunk's event id — stable across renders and across the final flush.
  if (st.thinkingBuffer) {
    out.push({ type: 'thinking', text: st.thinkingBuffer, key: st.thinkingKey, ts: st.thinkingTs })
  }
  if (st.assistantBuffer) {
    out.push({
      type: 'assistant',
      // Hints are TTS-only; a hint still streaming in hides until closed.
      text: stripPronunciationHints(st.assistantBuffer, { partialHead: true, partialTail: true }),
      key: st.assistantKey,
      ts: st.assistantTs,
    })
  }
  return out
}

/**
 * Incremental display-item builder. Returns a function that folds a
 * session's event list into display items, reusing all work from the
 * previous call when the new list is an append-only extension (the common
 * case: one WS event — or one token chunk — at a time). Any other shape
 * (session switch, "Load older" prepend, snapshot merge) is detected via
 * the first/last consumed event ids and triggers a full rebuild.
 *
 * Item object identity is stable across calls unless the item actually
 * changed, so `React.memo` rows skip re-rendering untouched history.
 */
export function createDisplayItemsFolder(opts?: {
  /** Fold only the events of the Claude-native subagent spawned by this
   *  Agent/Task tool_use id. Unset = the top-level feed, which leaves those
   *  events out (they render in the subagent's own pane). */
  subagentOf?: string
}): (events: Event[]) => DisplayItem[] {
  const subagentOf = opts?.subagentOf
  let st = newFoldState()
  return (events: Event[]) => {
    const stale =
      st.consumed > 0 &&
      (events.length < st.consumed ||
        events[0]?.id !== st.firstEventId ||
        events[st.consumed - 1]?.id !== st.lastEventId)
    if (stale) st = newFoldState()
    for (let i = st.consumed; i < events.length; i++) {
      const parent = parentToolUseIdOf(events[i])
      if (subagentOf === undefined ? parent !== null : parent !== subagentOf) continue
      foldEvent(st, events[i])
    }
    st.consumed = events.length
    st.firstEventId = events.length > 0 ? events[0].id : null
    st.lastEventId = events.length > 0 ? events[events.length - 1].id : null
    return foldResult(st)
  }
}

/** The Agent/Task tool_use id a Claude-native subagent event streams under,
 *  or null for a top-level event. */
export function parentToolUseIdOf(ev: Event): string | null {
  const p = ev.data?.parentToolUseId
  return typeof p === 'string' && p !== '' ? p : null
}

/** Bare tool names of Claude's built-in subagent launcher. */
const NATIVE_AGENT_TOOLS = new Set(['Agent', 'Task'])

export function isNativeAgentTool(toolName: string): boolean {
  return NATIVE_AGENT_TOOLS.has(toolName.replace(/^mcp__.+?__/, ''))
}

/** One subagent a parent session launched, in launch order. */
export type SubagentRef =
  | {
      kind: 'native'
      toolUseId: string
      description: string
      subagentType: string
      /** Launched with `run_in_background` (or the tool result was an async
       *  launch): stays running past its tool-end and past a clean turn end
       *  until a settle event names it. */
      background: boolean
      running: boolean
      error: boolean
    }
  | { kind: 'session'; sessionId: string }
const SUBAGENT_ID_RE = /"subagent_session_id"\s*:\s*"([^"]+)"/

/** `subagent_session_id` from a spawn_subagent tool result — a structured
 *  object (mock/plugin providers) or JSON text echoed by the CLI. */
function spawnedSessionId(output: unknown): string | null {
  if (output && typeof output === 'object') {
    const id = (output as Record<string, unknown>).subagent_session_id
    if (typeof id === 'string' && id) return id
    return SUBAGENT_ID_RE.exec(JSON.stringify(output))?.[1] ?? null
  }
  if (typeof output === 'string') return SUBAGENT_ID_RE.exec(output)?.[1] ?? null
  return null
}

/** Whether an Agent/Task call ran its subagent in the background: asked for
 *  via `run_in_background`, or the tool result is the CLI's immediate async
 *  launch receipt rather than the subagent's report. */
export function isBackgroundAgentLaunch(input: unknown, output: unknown): boolean {
  if (
    input &&
    typeof input === 'object' &&
    (input as Record<string, unknown>).run_in_background === true
  ) {
    return true
  }
  if (output === undefined || output === null) return false
  const text = typeof output === 'string' ? output : JSON.stringify(output)
  return /async_launched|async agent launched/i.test(text)
}

/** Plugin `system` subtypes that report background tasks no longer running:
 *  one task settling (its notification arrived / it was stopped), or the
 *  whole set killed when the agent process was torn down. */
const BACKGROUND_SETTLED_SUBTYPES = new Set(['background-task-settled', 'background-subagents'])

/** The launching tool_use_ids a plugin `system` event reports as settled,
 *  or null for any other event. `failed` when the settle status reads as a
 *  failure. Event data shape: `{ subtype, detail: { tool_use_id | tool_use_ids, status } }`. */
export function backgroundSettlement(ev: Event): { toolUseIds: string[]; failed: boolean } | null {
  if (ev.kind !== 'system') return null
  const subtype = ev.data.subtype
  if (typeof subtype !== 'string' || !BACKGROUND_SETTLED_SUBTYPES.has(subtype)) return null
  const detail =
    ev.data.detail && typeof ev.data.detail === 'object'
      ? (ev.data.detail as Record<string, unknown>)
      : {}
  const toolUseIds: string[] = []
  if (typeof detail.tool_use_id === 'string' && detail.tool_use_id) {
    toolUseIds.push(detail.tool_use_id)
  }
  if (Array.isArray(detail.tool_use_ids)) {
    for (const x of detail.tool_use_ids) if (typeof x === 'string' && x) toolUseIds.push(x)
  }
  const status = typeof detail.status === 'string' ? detail.status : ''
  return { toolUseIds, failed: /fail|error|crash/i.test(status) }
}

/** An `agent-end` that took the agent process down with it — crash, error
 *  result, or interrupt — so its background subagents died too. A clean
 *  end lingers for them instead, and they settle on their own. */
export function agentEndKillsBackground(ev: Event): boolean {
  const status = (ev.data.status as string) ?? (ev.data.agent_status as string)
  if (status === 'crashed') return true
  if (typeof ev.data.error === 'string' && ev.data.error !== '') return true
  return ev.data.reason === 'interrupted'
}

/** Every subagent visible in a parent's event stream: Claude-native Agent /
 *  Task calls (top-level only) and Peckboard spawn_subagent children. */
export function collectSubagents(events: Event[]): SubagentRef[] {
  const out: SubagentRef[] = []
  const native = new Map<string, number>()
  const sessions = new Set<string>()
  const finishNative = (idx: number, error: boolean) => {
    const cur = out[idx]
    if (cur.kind === 'native' && cur.running) out[idx] = { ...cur, running: false, error }
  }
  for (const ev of events) {
    if (parentToolUseIdOf(ev) !== null) continue
    if (ev.kind === 'agent-tool-start') {
      const name = (ev.data.name as string) ?? (ev.data.tool_name as string) ?? ''
      const id = (ev.data.toolUseId as string) ?? (ev.data.tool_use_id as string) ?? ''
      if (!id || !isNativeAgentTool(name) || native.has(id)) continue
      const input = (ev.data.input as Record<string, unknown>) ?? {}
      native.set(id, out.length)
      out.push({
        kind: 'native',
        toolUseId: id,
        description: typeof input.description === 'string' ? input.description : '',
        subagentType: typeof input.subagent_type === 'string' ? input.subagent_type : '',
        background: input.run_in_background === true,
        running: true,
        error: false,
      })
    } else if (ev.kind === 'agent-tool-end') {
      const id = (ev.data.toolUseId as string) ?? (ev.data.tool_use_id as string) ?? ''
      const idx = native.get(id)
      if (idx !== undefined) {
        const cur = out[idx]
        if (cur.kind === 'native') {
          const error = !!ev.data.error
          // The tool-end of a background launch is only the launch receipt;
          // the subagent runs on until a settle event names it.
          const background =
            !error && (cur.background || isBackgroundAgentLaunch(undefined, ev.data.output))
          out[idx] = { ...cur, background, running: background, error }
        }
        continue
      }
      const child = spawnedSessionId(ev.data.output)
      if (child && !sessions.has(child)) {
        sessions.add(child)
        out.push({ kind: 'session', sessionId: child })
      }
    } else if (ev.kind === 'system') {
      const settled = backgroundSettlement(ev)
      if (!settled) continue
      for (const id of settled.toolUseIds) {
        const idx = native.get(id)
        if (idx !== undefined) finishNative(idx, settled.failed)
      }
    } else if (ev.kind === 'agent-end') {
      // A turn end leaves no foreground subagent running. Background ones
      // outlive a clean end (the process lingers for them) but not a crash,
      // error or interrupt, which kill the process.
      const all = agentEndKillsBackground(ev)
      for (const [, idx] of native) {
        const cur = out[idx]
        if (cur.kind === 'native' && cur.running && (all || !cur.background))
          finishNative(idx, false)
      }
    }
  }
  return out
}

/** One-shot build — a fresh fold over the full list. */
export function buildDisplayItems(events: Event[]): DisplayItem[] {
  return createDisplayItemsFolder()(events)
}
/**
 * The newest question still awaiting an answer, as the display item a
 * question card renders — or null when the last question was answered (or
 * dismissed, or there never was one).
 *
 * Folds that single event rather than re-parsing the payload, so an
 * AskUserQuestion, a generic control request and a bare `{text}` all read
 * the same here as they do in the chat feed. Used by surfaces that pin the
 * question outside the feed (the review screen shows it above the document).
 */
export function findOpenQuestion(
  events: Event[],
): Extract<DisplayItem, { type: 'question' }> | null {
  for (let i = events.length - 1; i >= 0; i--) {
    const ev = events[i]
    if (ev.kind !== 'question') continue
    const answered = events
      .slice(i + 1)
      .some(
        (e) =>
          e.kind === 'question-resolved' &&
          (e.data.question_id === ev.id || e.data.questionId === ev.id),
      )
    if (answered) return null
    const st = newFoldState()
    foldEvent(st, ev)
    const item = st.items[0]
    return item?.type === 'question' ? item : null
  }
  return null
}

export function formatTime(ts: number): string {
  if (!ts) return ''
  return new Date(ts).toLocaleTimeString([], {
    hour: 'numeric',
    minute: '2-digit',
    second: '2-digit',
  })
}

// Lives in `utils/limitReset` so the voice transcript can share it.
export { formatLimitReset } from '../../utils/limitReset'

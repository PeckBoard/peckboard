import {
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import { highlightPlugins } from './markdownHighlight'
import SafeMarkdown from './SafeMarkdown'
import type {
  CostTable,
  Event,
  HeldMessage,
  QueuedMessage,
  RecoveryPreview,
  Session,
} from '../types/api'
import { authedFetch } from '../store/auth'
import { useWsStore } from '../store/ws'
import { useSessionsStore, type PendingUserMessage } from '../store/sessions'
import {
  effortOptionsForModel,
  effortSelectOptions,
  sessionModelPatch,
  imagesAllowedForModel,
  interruptAffordanceForModel,
  modelThinks,
  providerForModel,
  useResourcesStore,
  type ProviderInfo,
  type ModelInfo,
} from '../store/resources'
import { useUsageStore } from '../store/usage'
import { bareModelId, usageCost } from '../util/cost'
import { downloadTranscript } from '../util/transcript'
import InputBar, { type ComposerHandle } from './InputBar'
import StarterPrompts from './StarterPrompts'
import ToolUseBlock, { CopyButton } from './ToolUseBlock'
import DiffBlock from './DiffBlock'
import SharedFileCard from './SharedFileCard'
import LinkPreviews from './LinkPreview'
import ConfirmDialog from './ConfirmDialog'
import ModelSwitchDialog, { type ModelSwitchMode } from './ModelSwitchDialog'
import Modal from './Modal'
import RenameModal from './RenameModal'
import SessionMemoryModal from './SessionMemoryModal'
import SessionSkillsModal from './skills/SessionSkillsModal'
import { MenuButton, type MenuItem } from './Dropdown'
import ModelPicker from './ModelPicker'
import UnavailableModelSwitch from './UnavailableModelSwitch'
import TodoPanel from './TodoPanel'
import {
  BackgroundTaskNotice,
  BackgroundTasksButton,
  BackgroundTasksPanel,
} from './chat/BackgroundTasks'
import { useBackgroundPanel } from '../hooks/useBackgroundPanel'
import { useEdgeFade } from '../hooks/useEdgeFade'
import PreHatchActivity from './chat/PreHatchActivity'
import { chatMarkdownComponents } from './chat/markdown'
import {
  PendingQuestionRow,
  QuestionCard,
  QuestionModal,
  ResolvedQuestionCard,
} from './chat/QuestionCard'
import ToolPermissionCard from './chat/ToolPermissionCard'
import { useQuestionModalSlot } from '../hooks/useQuestionModalSlot'
import { fetchPlanId, openPlan } from '../lib/plan'
import { PLUGIN_EVAL_INIT_PROMPT } from '../lib/pluginEvals'
import { openReport } from '../lib/reports'
import { describeActionError } from '../utils/actionError'
import { parseTodoItems, latestTodoSnapshot, type TodoItem } from '../types/todo'
import {
  EMPTY_EVENTS,
  createDisplayItemsFolder,
  deriveAgentStatus,
  displayItemSearchText,
  formatLimitReset,
  formatTime,
  getStatusDotClass,
  getStatusLabel,
  type AgentStatus,
  type DisplayItem,
  type MessageAttachment,
} from './chat/events'

// Coarse announcement key: `working` and `tool` collapse into one "busy"
// state so an agentic turn that runs ten tools doesn't announce twenty
// times. Only a change of key is worth speaking.
type AnnounceKey = 'busy' | 'idle' | 'crashed' | 'error' | 'questioning'
function announceKey(status: AgentStatus): AnnounceKey {
  return status === 'working' || status === 'tool' ? 'busy' : status
}

function announcementFor(key: AnnounceKey, hasReply: boolean): string {
  switch (key) {
    case 'busy':
      return 'Agent working'
    case 'idle':
      // Turn boundary only: the reply itself is NOT echoed here. A polite
      // region that repeats the message body duplicates every word in the
      // accessibility tree, and a long agent reply read start-to-finish is
      // exactly the chattiness this region has to avoid. "There is a reply"
      // is the cue; the conversation region below holds the text to read.
      return hasReply ? 'Agent replied' : 'Agent finished'
    case 'crashed':
      // Deliberately NOT the visible row's "Agent crashed" wording: the
      // announcement is a second copy of that string in the DOM, and specs
      // (plus users searching the page) should not see it twice.
      return 'The agent stopped unexpectedly'
    case 'error':
      return 'The agent turn failed'
    case 'questioning':
      return 'Agent is awaiting your answer'
  }
}

// Stable empty array so the memoized `todos` keeps referential equality
// when there are no todos (avoids re-renders of TodoPanel and a
// fresh-array warning from React fast refresh).
const EMPTY_TODOS: TodoItem[] = []
const EMPTY_PENDING_MESSAGES: PendingUserMessage[] = []
// Stable empty match list — a fresh [] per render would re-fire the
// search effects that depend on it.
const NO_MATCHES: number[] = []
/** Live stopwatch; isolated so the 1s tick re-renders only this span. */
function ElapsedSince({ since }: { since: number }) {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(id)
  }, [])
  const s = Math.max(0, Math.floor((now - since) / 1000))
  const mm = Math.floor(s / 60)
  return <span className="chat-thinking-elapsed">{mm > 0 ? `${mm}m ${s % 60}s` : `${s}s`}</span>
}
/** No event at all for this long while the agent is "working" means the turn
 *  is very likely dead (dispatch failed, the process died before emitting, a
 *  dropped WS frame) — long enough that a merely slow model never trips it. */
const STALL_MS = 90_000

/** True once `sinceTs` is older than `thresholdMs` while `active`. `activityKey`
 *  is the newest event's seq: the stall is stored against the key that produced
 *  it, so the very next event clears it in the same render as it arrives — no
 *  setState in the effect body, no cascading render. */
function useStalled(
  active: boolean,
  activityKey: number,
  sinceTs: number,
  thresholdMs: number,
): boolean {
  const [stalledKey, setStalledKey] = useState<number | null>(null)
  useEffect(() => {
    if (!active || sinceTs <= 0) return
    const remaining = Math.max(0, sinceTs + thresholdMs - Date.now())
    const id = setTimeout(() => setStalledKey(activityKey), remaining)
    return () => clearTimeout(id)
  }, [active, activityKey, sinceTs, thresholdMs])
  return active && sinceTs > 0 && stalledKey === activityKey
}

/** Compact duration for the usage chip: 3s, 1m 12s. */
function formatTurnDuration(ms: number): string {
  const s = Math.round(ms / 1000)
  if (s < 60) return `${s}s`
  return `${Math.floor(s / 60)}m ${s % 60}s`
}

/** Heuristic: render a user message as markdown only when it contains
 *  markdown constructs — plain prose keeps its typed line breaks via the
 *  bubble's pre-wrap. Raw HTML stays escaped either way (SafeMarkdown). */
const USER_MARKDOWN_RE =
  /```|^#{1,6}\s|\*\*|__|^\s*[-*+]\s+\S|^\s*\d+\.\s+\S|\[[^\]]+\]\([^)]+\)|`[^`]+`|^>\s/m

// Interactive-session context prompt: the banner appears once context
// occupancy reaches this, and after "Continue" reappears each time it grows
// another CONTEXT_PROMPT_STEP. Interactive sessions are never auto-compacted
// — the user chooses (compact / clear / continue). Workers auto-compact
// server-side at 200k instead and never see the banner.
const CONTEXT_PROMPT_THRESHOLD = 150_000
const CONTEXT_PROMPT_STEP = 20_000

/** A plugin-contributed full-page entry for the session page (manifest
 *  `session_items`), surfaced as a toolbar button. */
interface PluginItem {
  plugin: string
  id: string
  label: string
}

interface ChatViewProps {
  sessionId: string
  onOpenTodos?: () => void
  /** Plugin session-page entries to surface as toolbar buttons. */
  pluginItems?: PluginItem[]
  /** Open a plugin entry's full-page view by its item id. */
  onOpenPlugin?: (itemId: string) => void
  /** Slim chrome for a split pane: the pane header already names the
   *  session, so the toolbar drops its `h1`. */
  compact?: boolean
  /** Extra toolbar controls (e.g. the subagent-panes toggle). */
  toolbarExtras?: React.ReactNode
  /** Handle window-level shortcuts (Ctrl/Cmd+F). Split layouts enable it
   *  only on the focused pane so one keypress opens one search bar. */
  shortcutsEnabled?: boolean
}

/**
 * One image attachment that self-upgrades from a chip to a thumbnail: the
 * attachments API needs the auth header, so the bytes are fetched and
 * swapped in as an object URL (no plain <img src>). Any failure leaves the
 * plain chip. Click opens the shared lightbox.
 */
function AttachmentThumb({
  sessionId,
  id,
  filename,
}: {
  sessionId: string
  id: string
  filename: string
}) {
  const [url, setUrl] = useState<string | null>(null)
  const [open, setOpen] = useState(false)
  useEffect(() => {
    let objectUrl: string | null = null
    let cancelled = false
    authedFetch(`/api/sessions/${sessionId}/attachments/${id}`)
      .then((r) => (r.ok ? r.blob() : Promise.reject(new Error(String(r.status)))))
      .then((b) => {
        const u = URL.createObjectURL(b)
        if (cancelled) {
          URL.revokeObjectURL(u)
          return
        }
        objectUrl = u
        setUrl(u)
      })
      .catch(() => {
        // Deleted/stale upload — keep the chip.
      })
    return () => {
      cancelled = true
      if (objectUrl) URL.revokeObjectURL(objectUrl)
    }
  }, [sessionId, id])
  if (!url) {
    return (
      <span className="attachment-chip">
        <span className="attachment-chip-icon">{'\u{1F5BC}\u{FE0F}'}</span>
        <span className="attachment-chip-name">{filename}</span>
      </span>
    )
  }
  return (
    <>
      <button
        type="button"
        className="tool-image-thumb"
        onClick={() => setOpen(true)}
        aria-label={`Open ${filename}`}
        data-testid="attachment-thumb"
      >
        <img src={url} alt={filename} loading="lazy" />
      </button>
      {open && (
        <Modal
          onClose={() => setOpen(false)}
          className="image-lightbox"
          backdropClassName="image-lightbox-backdrop"
        >
          <img src={url} alt={filename} className="image-lightbox-img" />
        </Modal>
      )}
    </>
  )
}

/**
 * Attachments under a user message. Image attachments with a recorded id
 * render as inline thumbnails (fetched with auth); anything else keeps the
 * filename chip. The chips come off the persisted `user` event, so a
 * message shows what it carried regardless of provider.
 */
function MessageAttachments({
  sessionId,
  attachments,
}: {
  sessionId: string
  attachments?: MessageAttachment[]
}) {
  if (!attachments || attachments.length === 0) return null
  return (
    <div className="attachment-chips chat-attachment-chips" data-testid="message-attachments">
      {attachments.map((att, i) =>
        att.id && att.mimeType.startsWith('image/') ? (
          <AttachmentThumb
            key={`${att.id}-${i}`}
            sessionId={sessionId}
            id={att.id}
            filename={att.filename}
          />
        ) : (
          <span key={`${att.filename}-${i}`} className="attachment-chip">
            <span className="attachment-chip-icon">
              {att.mimeType.startsWith('image/') ? '\u{1F5BC}\u{FE0F}' : '\u{1F4CE}'}
            </span>
            <span className="attachment-chip-name">{att.filename}</span>
          </span>
        ),
      )}
    </div>
  )
}

/**
 * Remediation shown under a turn that failed to authenticate.
 *
 * The turn itself is already parked server-side and replays on its own the
 * moment the account's credential changes, so the primary instruction is
 * "go fix the account". The button is the escape hatch for a fix Peckboard
 * can't observe — a host-level login, a proxy, a corrected clock — and a
 * 409 from it just means there was nothing left parked.
 */
function AuthFailureRemedy({ sessionId }: { sessionId: string }) {
  const retryAuth = useSessionsStore((s) => s.retryAuth)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const retry = async () => {
    setBusy(true)
    setError(null)
    try {
      await retryAuth(sessionId)
    } catch (e) {
      setError(describeActionError(e, 'Failed to retry'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="chat-handover-failed" role="alert" data-testid="chat-crash-auth-remedy">
      <span>
        The account&apos;s login expired.{' '}
        <a href="/settings/providers">
          Add or refresh an account in Settings → Providers &amp; Accounts
        </a>
        . The turn is held and runs again on its own once you do.
      </span>
      <button
        type="button"
        className="btn-secondary btn-sm"
        onClick={() => void retry()}
        disabled={busy}
        data-testid="chat-crash-auth-retry"
      >
        {busy ? 'Retrying…' : 'Retry now'}
      </button>
      {error && <span className="chat-handover-failed-reason">{error}</span>}
    </div>
  )
}

/**
 * A turn parked on a provider usage limit (`limit-parked`).
 *
 * The server sends the message again by itself at the reset, so the line
 * says when. "Retry now" is for a limit the user knows is already over (a
 * plan upgrade, a reset Peckboard misread); it shows only while no
 * `limit-resumed` followed, and a 409 just means nothing was parked any
 * more.
 */
function LimitParkedRow({
  item,
  sessionId,
}: {
  item: Extract<DisplayItem, { type: 'limit-parked' }>
  sessionId: string
}) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const retry = async () => {
    setBusy(true)
    setError(null)
    try {
      const res = await authedFetch(`/api/sessions/${sessionId}/retry-limit`, { method: 'POST' })
      if (!res.ok && res.status !== 409) {
        const data = (await res.json().catch(() => ({}))) as { error?: string }
        throw new Error(data?.error || `HTTP ${res.status}`)
      }
    } catch (e) {
      setError(describeActionError(e, 'Failed to retry'))
    } finally {
      setBusy(false)
    }
  }

  const when = formatLimitReset(item.until)
  return (
    <div className="chat-row chat-row-system">
      <div
        className="chat-handover-failed chat-limit-parked"
        role="status"
        data-testid="chat-limit-parked"
        title={item.reason || undefined}
      >
        <span>
          Usage limit reached. This message will be sent again when the limit resets
          {when ? ` at ${when}` : ''}.
        </span>
        {item.active && (
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => void retry()}
            disabled={busy}
            data-testid="chat-limit-retry"
          >
            {busy ? 'Retrying…' : 'Retry now'}
          </button>
        )}
        {error && <span className="chat-handover-failed-reason">{error}</span>}
        {item.active && <UnavailableModelSwitch sessionId={sessionId} model={item.model} />}
      </div>
    </div>
  )
}
/**
 * One feed row. Memoized: the incremental fold keeps item identity stable
 * for untouched history, so a streamed token chunk re-renders only the
 * growing bubble instead of every mounted row.
 */
export const ChatRow = memo(function ChatRow({
  item,
  sessionId,
  costTable,
  onAnswerQuestion,
}: {
  item: DisplayItem
  sessionId: string
  costTable: CostTable
  /** When set, an open question renders as the compact "Input needed"
   *  row that opens the session's question modal; when absent (read-only
   *  echoes such as the subagent pane) it renders the full inline card. */
  onAnswerQuestion?: () => void
}) {
  switch (item.type) {
    case 'user':
      return (
        <div className="chat-row chat-row-user">
          <div className="chat-bubble chat-bubble-user">
            <CopyButton text={item.text} className="chat-bubble-copy" label="Copy message" />
            {item.preHatchEnriched && (
              <div
                className="chat-prehatch-badge"
                title="This message was enriched by the pre-hatcher before dispatch"
              >
                ⚡ pre-hatched
              </div>
            )}
            {USER_MARKDOWN_RE.test(item.text) ? (
              <SafeMarkdown
                className="chat-markdown chat-user-markdown"
                rehypePlugins={highlightPlugins}
                components={chatMarkdownComponents}
              >
                {item.text}
              </SafeMarkdown>
            ) : (
              item.text
            )}
            {item.preHatchEnriched && item.preHatchOriginal && (
              <details className="chat-prehatch-original" data-testid="chat-prehatch-original">
                <summary>Original message</summary>
                <div className="chat-prehatch-original-text">{item.preHatchOriginal}</div>
              </details>
            )}
            <MessageAttachments sessionId={sessionId} attachments={item.attachments} />
            <LinkPreviews text={item.text} />
            <div className="chat-time chat-time-user">{formatTime(item.ts)}</div>
          </div>
        </div>
      )
    case 'pre-hatch':
      return (
        <div className="chat-row chat-row-user">
          <div
            className="chat-bubble chat-bubble-user chat-bubble-prehatch"
            data-testid="chat-prehatch"
          >
            {item.text}
            <PreHatchActivity
              tempSessionId={item.tempSessionId}
              model={item.model}
              sessionId={sessionId}
            />
            <div className="chat-time chat-time-user">{formatTime(item.ts)}</div>
          </div>
        </div>
      )
    case 'assistant':
      return (
        <div className="chat-row chat-row-assistant">
          <div className="chat-bubble chat-bubble-assistant">
            <CopyButton text={item.text} className="chat-bubble-copy" label="Copy message" />
            <SafeMarkdown
              className="chat-markdown"
              rehypePlugins={highlightPlugins}
              components={chatMarkdownComponents}
            >
              {item.text}
            </SafeMarkdown>
            <LinkPreviews text={item.text} />
            <div className="chat-time">{formatTime(item.ts)}</div>
          </div>
        </div>
      )
    case 'agent-start':
      return (
        <div className="chat-row chat-row-system">
          <div className="chat-agent-start">
            <span className="chat-agent-start-label">Agent started</span>
            <span className="chat-agent-start-detail">
              {item.model}
              {item.effort ? `, ${item.effort}` : ''}
            </span>
            {item.retry !== undefined && (
              <span
                className="chat-retry-chip"
                data-testid="chat-retry-chip"
                title={`Attempt ${item.retry + 1} — ${
                  item.retry === 1 ? 'the previous turn' : `the previous ${item.retry} turns`
                } failed`}
              >
                retry {item.retry}
              </span>
            )}
            <span className="chat-agent-start-time">{formatTime(item.ts)}</span>
          </div>
        </div>
      )
    case 'interrupt':
      return (
        <div className="chat-row chat-row-system">
          <div className="chat-agent-start">
            <span className="chat-agent-start-label">Agent interrupted</span>
            <span className="chat-agent-start-time">{formatTime(item.ts)}</span>
          </div>
        </div>
      )
    case 'agent-crashed': {
      // Plain row, no bubble/icon — mirrors `agent-start` and
      // `interrupt` so all agent lifecycle notices read the same.
      // The reason sits in the detail chip; exit code and stderr
      // (when the `agent-end` payload carried them) expand below
      // for debugging without leaving the chat. Auth failures get a
      // remediation line pointing at Settings → Providers & Accounts.
      const hasStderr = typeof item.stderr === 'string' && item.stderr !== ''
      const authFailure = item.errorKind === 'auth_expired'
      // A usage-limit stop is a wait, not a crash: neutral label, and the
      // `limit-parked` line below it says when the turn runs again.
      const limitStop = item.errorKind === 'rate_limit'
      return (
        <div className="chat-row chat-row-system">
          <div
            className={`chat-crash-row${limitStop ? ' chat-worktree-row-ok' : ''}`}
            data-testid={limitStop ? 'chat-limit-stop' : undefined}
          >
            <div className="chat-agent-start">
              <span className="chat-agent-start-label">
                {limitStop
                  ? 'Stopped: usage limit reached'
                  : item.crashed === false
                    ? 'Agent failed'
                    : 'Agent crashed'}
              </span>
              <span className={`chat-agent-start-detail${limitStop ? '' : ' chat-crash-reason'}`}>
                {item.reason}
                {item.exitCode !== undefined ? ` (exit ${item.exitCode})` : ''}
              </span>
              <span className="chat-agent-start-time">{formatTime(item.ts)}</span>
            </div>
            {hasStderr && (
              <details className="chat-crash-details" data-testid="chat-crash-details">
                <summary>stderr</summary>
                <pre className="tool-pre tool-pre-stderr">{item.stderr}</pre>
              </details>
            )}
            {authFailure && <AuthFailureRemedy sessionId={sessionId} />}
          </div>
        </div>
      )
    }
    case 'handover-start':
      return (
        <div className="chat-row chat-row-system">
          <div className="chat-agent-start">
            <span className="chat-agent-start-label">
              {item.compaction ? 'Compaction' : 'Handover'}
            </span>
            <span className="chat-agent-start-detail">
              {item.compaction
                ? 'summarizing context to free the window'
                : `preparing context for ${bareModelId(item.to)}`}
            </span>
            <span className="chat-agent-start-time">{formatTime(item.ts)}</span>
          </div>
        </div>
      )
    case 'handover-aborted': {
      // A reason means the doc turn FAILED (e.g. an expired login's
      // 401) rather than being user-cancelled. The context is safe
      // either way, but a failed compaction leaves the session
      // stuck near the window limit — so spell out the ways
      // forward: log in again from Settings and retry, or clear /
      // switch sessions at the cost of this context.
      const failed = item.reason !== null
      return (
        <div className="chat-row chat-row-system">
          <div className="chat-agent-start">
            <span className="chat-agent-start-label">
              {item.compaction
                ? failed
                  ? 'Compaction failed'
                  : 'Compaction cancelled'
                : failed
                  ? 'Model switch failed'
                  : 'Switch cancelled'}
            </span>
            <span className="chat-agent-start-detail">
              {item.compaction
                ? 'context left intact'
                : `staying on ${bareModelId(item.from)} — context kept`}
            </span>
            <span className="chat-agent-start-time">{formatTime(item.ts)}</span>
          </div>
          {failed && (
            <div className="chat-handover-failed" role="alert" data-testid="chat-handover-failed">
              <span className="chat-handover-failed-reason">{item.reason}</span>
              <span>
                {item.compaction
                  ? 'Nothing was compacted and no context was lost. If your login expired, '
                  : 'The model was not switched. If your login expired, '}
                <a href="/settings/providers">log in again from Settings</a>
                {item.compaction
                  ? ' and retry the compaction — or clear / switch sessions, accepting that this context will be lost.'
                  : ' and retry.'}
              </span>
            </div>
          )}
        </div>
      )
    }
    case 'handover':
      return (
        <div className="chat-row chat-row-system">
          <details className="chat-handover" data-testid="chat-handover">
            <summary className="chat-handover-summary">
              <span className="chat-handover-icon" aria-hidden="true">
                {'↔️'}
              </span>
              <span>
                {item.overflow
                  ? `Context limit reached — continued with a fresh context (history carried over${item.tokens > 0 ? `, ~${item.tokens.toLocaleString()} tokens` : ''})`
                  : item.compaction
                    ? 'Context compacted'
                    : item.recovery
                      ? `Transcript sent to ${bareModelId(item.to)} (recovery)`
                      : `Context handed over to ${bareModelId(item.to)}`}
              </span>
              <span className="chat-handover-time">{formatTime(item.ts)}</span>
            </summary>
            <SafeMarkdown
              className="chat-markdown chat-handover-doc"
              components={chatMarkdownComponents}
              rehypePlugins={highlightPlugins}
            >
              {item.doc}
            </SafeMarkdown>
          </details>
        </div>
      )
    case 'tool':
      return (
        <div className="chat-row chat-row-tool">
          <ToolUseBlock
            sessionId={sessionId}
            toolName={item.toolName}
            input={item.input}
            output={item.output}
            error={item.error}
            images={item.images}
            isRunning={item.isRunning}
            startTs={item.startTs}
            endTs={item.endTs}
            diff={item.diff}
            toolUseId={item.toolUseId}
          />
        </div>
      )
    case 'turn-usage': {
      const usd = item.slices.reduce(
        (sum, s) =>
          sum +
          usageCost(costTable, s.model || null, {
            input_tokens: s.input,
            output_tokens: s.output,
            cache_read_tokens: s.cacheRead,
            cache_creation_tokens: s.cacheCreation,
          }),
        0,
      )
      const cost = usd >= 0.005 ? `$${usd.toFixed(2)}` : usd > 0 ? '<$0.01' : ''
      const out =
        item.outputTokens >= 1000
          ? `${(item.outputTokens / 1000).toFixed(1)}k`
          : String(item.outputTokens)
      const kfmt = (n: number) => (n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n))
      const delta =
        item.contextDelta !== null && item.contextDelta !== 0
          ? ` (${item.contextDelta > 0 ? '+' : '−'}${kfmt(Math.abs(item.contextDelta))})`
          : ''
      return (
        <div className="chat-row chat-row-usage">
          <span
            className="chat-turn-usage"
            title={item.slices
              .map((s) => s.model)
              .filter(Boolean)
              .join(', ')}
          >
            {cost && <span>{cost}</span>}
            <span>{out} tok out</span>
            {item.durationMs !== null && item.durationMs >= 1000 && (
              <span>{formatTurnDuration(item.durationMs)}</span>
            )}
            {item.contextTokens > 0 && (
              <span title="Context-window occupancy after this turn (change vs the previous turn)">
                {kfmt(item.contextTokens)} ctx
                {delta}
              </span>
            )}
          </span>
        </div>
      )
    }
    case 'thinking':
      return (
        <div className="chat-row chat-row-system">
          <details className="chat-thinking-block" data-testid="chat-thinking-block">
            <summary className="chat-thinking-summary">
              <span aria-hidden="true">{'\u{1F4AD}'}</span>
              <span>Thought process</span>
            </summary>
            <div className="chat-thinking-body">
              <SafeMarkdown className="chat-markdown chat-thinking-markdown">
                {item.text}
              </SafeMarkdown>
            </div>
          </details>
        </div>
      )
    case 'file-diff':
      return (
        <div className="chat-row chat-row-tool">
          <DiffBlock diff={item.diff} />
        </div>
      )
    case 'file-shared':
      return (
        <div className="chat-row chat-row-tool">
          <SharedFileCard sessionId={sessionId} file={item.file} />
        </div>
      )
    case 'status':
      return (
        <div className="chat-row chat-row-system">
          <div className="chat-ready-notice">
            <span>{item.text}</span>
            <span className="chat-ready-time">{formatTime(item.ts)}</span>
          </div>
        </div>
      )
    case 'system':
      return (
        <div className="chat-row chat-row-system">
          {item.reportFolder && item.reportFile ? (
            <button
              className="chat-report-chip"
              data-testid="chat-report-chip"
              onClick={() => openReport(item.reportFolder!, item.reportFile!)}
            >
              <span className="chat-report-chip-icon">{'\u{1F4C4}'}</span>
              <span className="chat-report-chip-body">
                <span className="chat-report-chip-title">{item.text}</span>
                <span className="chat-report-chip-folder">{item.reportFolder}</span>
              </span>
            </button>
          ) : item.detail ? (
            // The event carried no human-readable text. Show a label, not the
            // stringified payload — that stays one click away.
            <details className="chat-unknown-event" data-testid="chat-system-detail">
              <summary className="chat-unknown-summary">
                <span className="chat-unknown-kind">{'ℹ️'}</span>
                <span className="chat-unknown-label">{item.text}</span>
                <span className="chat-agent-start-time">{formatTime(item.ts)}</span>
              </summary>
              <pre className="chat-unknown-json">{JSON.stringify(item.detail, null, 2)}</pre>
            </details>
          ) : item.detailText ? (
            // Plain-language notice with the technical reason one click away.
            <div className="chat-crash-row chat-worktree-row-ok" data-testid={item.testId}>
              <div className="chat-system-notice">
                <span className="chat-system-notice-icon">{'ℹ️'}</span>
                <span>{item.text}</span>
              </div>
              <details className="chat-crash-details">
                <summary>Details</summary>
                <pre className="tool-pre">{item.detailText}</pre>
              </details>
            </div>
          ) : (
            <div className="chat-system-notice" data-testid={item.testId}>
              <span className="chat-system-notice-icon">{'ℹ️'}</span>
              <span>{item.text}</span>
              {(item.count ?? 1) > 1 && (
                <span className="chat-system-notice-count">×{item.count}</span>
              )}
            </div>
          )}
        </div>
      )
    case 'model-unavailable':
      return (
        <div className="chat-row chat-row-system">
          <div
            className="chat-handover-failed chat-limit-parked"
            role="status"
            data-testid="chat-model-unavailable"
          >
            <span>{item.message}</span>
            {item.retryAt && <span>Retry after {new Date(item.retryAt).toLocaleString()}.</span>}
            {item.active && <UnavailableModelSwitch sessionId={sessionId} model={item.model} />}
          </div>
        </div>
      )
    case 'limit-parked':
      return <LimitParkedRow item={item} sessionId={sessionId} />
    case 'doc-revision':
      return (
        <div className="chat-row chat-row-system">
          <div className="chat-system-notice" data-testid="chat-doc-revision">
            <span className="chat-system-notice-icon">{'ℹ️'}</span>
            <span>
              {item.version !== null
                ? `Document updated to version ${item.version}.`
                : 'Document updated.'}
              {item.note ? ` ${item.note}` : ''}
            </span>
          </div>
        </div>
      )
    case 'step':
      return (
        <div className="chat-row chat-row-step">
          <div className="chat-step-divider">
            <span>{item.label}</span>
          </div>
        </div>
      )
    case 'tool-permission':
      return (
        <div className="chat-row chat-row-system">
          <ToolPermissionCard sessionId={sessionId} item={item} />
        </div>
      )
    case 'question':
      return (
        <div className="chat-row chat-row-system">
          {onAnswerQuestion ? (
            <PendingQuestionRow questions={item.questions} onAnswer={onAnswerQuestion} />
          ) : (
            <QuestionCard
              sessionId={sessionId}
              questionId={item.questionId}
              requestId={item.requestId}
              questions={item.questions}
            />
          )}
        </div>
      )
    case 'question-resolved':
      return (
        <div className="chat-row chat-row-system">
          <ResolvedQuestionCard questions={item.questions} answers={item.answers} />
        </div>
      )
    case 'worktree-merge':
      return <WorktreeMergeRow item={item} />
    case 'background-task':
      return <BackgroundTaskNotice item={item} sessionId={sessionId} />
    case 'unknown':
      // Fallback for event kinds this build doesn't recognize (plugin
      // providers, future backend kinds) — visible, with the payload on
      // demand instead of a silently dropped event.
      return (
        <div className="chat-row chat-row-system">
          <details className="chat-unknown-event" data-testid="chat-unknown-event">
            <summary className="chat-unknown-summary">
              <span className="chat-unknown-kind">{item.kind}</span>
              <span className="chat-unknown-label">unrecognized event</span>
              <span className="chat-agent-start-time">{formatTime(item.ts)}</span>
            </summary>
            <pre className="chat-unknown-json">{JSON.stringify(item.data, null, 2)}</pre>
          </details>
        </div>
      )
  }
})

/** `worktree-done` notice. A worktree that couldn't be merged (dirty tree,
 *  conflict) or couldn't be cleaned up keeps its git output in a <details>
 *  and offers a retry, so a resolved conflict doesn't have to wait for the
 *  janitor to notice the worktree went clean. */
const WORKTREE_REASON_LABEL: Record<string, string> = {
  dirty: 'uncommitted changes in the worktree',
  conflict: 'merge conflict',
  cleanup_failed: 'the worktree could not be removed',
  worktree_missing: 'the worktree was removed before its commits were merged',
}

function WorktreeMergeRow({ item }: { item: Extract<DisplayItem, { type: 'worktree-merge' }> }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [resolved, setResolved] = useState(false)
  const pending = item.reason !== undefined
  const canRetry = Boolean(item.cardId && item.projectId)

  const retry = async () => {
    if (!item.cardId || !item.projectId) return
    setBusy(true)
    setError(null)
    try {
      const res = await authedFetch(
        `/api/projects/${item.projectId}/cards/${item.cardId}/retry-merge`,
        { method: 'POST' },
      )
      const data = (await res.json().catch(() => ({}))) as { error?: string }
      if (!res.ok) throw new Error(data?.error || `HTTP ${res.status}`)
      setResolved(true)
    } catch (e) {
      setError(describeActionError(e, "Couldn't merge the worktree."))
    } finally {
      setBusy(false)
    }
  }

  // Once it merges, the row stops reading as an error: neutral label, no
  // stale reason chip.
  const alert = pending && !resolved
  const label = !alert
    ? 'Worktree merged'
    : item.merged
      ? 'Worktree cleanup failed'
      : 'Worktree not merged'

  return (
    <div className="chat-row chat-row-system">
      <div
        className={`chat-crash-row${alert ? '' : ' chat-worktree-row-ok'}`}
        data-testid="chat-worktree-merge"
      >
        <div className="chat-agent-start">
          <span className="chat-agent-start-label">{label}</span>
          <span className="chat-agent-start-detail">
            {[
              item.branch,
              alert && item.reason && (WORKTREE_REASON_LABEL[item.reason] ?? item.reason),
            ]
              .filter(Boolean)
              .join(' — ')}
          </span>
          <span className="chat-agent-start-time">{formatTime(item.ts)}</span>
        </div>
        {item.detail && !resolved && (
          <details className="chat-crash-details" data-testid="chat-worktree-detail">
            <summary>git output</summary>
            <pre className="tool-pre tool-pre-stderr">{item.detail}</pre>
          </details>
        )}
        {pending && !resolved && canRetry && (
          <div className="chat-worktree-actions">
            <span>Resolve it in the worktree, then merge it back.</span>
            <button
              type="button"
              className="btn-secondary btn-sm"
              onClick={() => void retry()}
              disabled={busy}
              data-testid="chat-worktree-retry"
            >
              {busy ? 'Merging…' : 'Retry merge'}
            </button>
          </div>
        )}
        {resolved && (
          <div className="chat-worktree-actions" data-testid="chat-worktree-retry-ok">
            <span>Merged — the worktree and its branch are cleaned up.</span>
          </div>
        )}
        {error && (
          <div
            className="chat-handover-failed"
            role="alert"
            data-testid="chat-worktree-retry-error"
          >
            <span className="chat-handover-failed-reason">{error}</span>
          </div>
        )}
      </div>
    </div>
  )
}
/** A confirm-gated session action. `run` rejects on failure; the dialog
 *  stays open and shows the reason (or `failMessage` when the thrown
 *  value isn't human-readable) so the user can retry in place. */
type ConfirmActionState = {
  title: string
  message: string
  confirmLabel?: string
  testId?: string
  failMessage: string
  /** Render the Compact dialog's "Continue with" model picker. A flag, not
   *  a render callback: the picker must read live state, and this object
   *  is built once when the dialog opens. */
  compactModelPicker?: boolean
  run: () => Promise<void>
}

/** Human text for the backend's `sealed_reason` codes; unknown codes render
 *  verbatim. */
const SEALED_REASONS: Record<string, string> = {
  superseded: 'The card moved on — a newer run picked it up.',
  moved_to_backlog: 'The card was moved back to backlog — it starts over in a new session.',
  moved_to_todo: 'The card was moved back to todo — it starts over in a new session.',
  external_mcp: 'External OAuth client — its tool calls show here; no agent runs in this session.',
}
export default function ChatView({
  sessionId,
  onOpenTodos,
  pluginItems,
  onOpenPlugin,
  compact = false,
  toolbarExtras,
  shortcutsEnabled = true,
}: ChatViewProps) {
  const events = useSessionsStore((s) => s.eventsBySession[sessionId] ?? EMPTY_EVENTS)
  const loading = useSessionsStore((s) => s.loadingEventsBySession[sessionId] ?? true)
  const eventsError = useSessionsStore((s) => s.eventsErrorBySession[sessionId] ?? false)
  const fetchEvents = useSessionsStore((s) => s.fetchEvents)
  const fetchOlderEvents = useSessionsStore((s) => s.fetchOlderEvents)
  const loadingOlderEvents = useSessionsStore(
    (s) => s.loadingOlderEventsBySession[sessionId] ?? false,
  )
  const hasMoreOlderEvents = useSessionsStore(
    (s) => s.hasMoreOlderEventsBySession[sessionId] ?? false,
  )
  const olderEventsError = useSessionsStore((s) => s.olderEventsErrorBySession[sessionId] ?? false)
  const appendEvent = useSessionsStore((s) => s.appendEvent)
  const pendingUserMessages = useSessionsStore(
    (s) => s.pendingUserMessages[sessionId] ?? EMPTY_PENDING_MESSAGES,
  )
  const prunePendingUserMessages = useSessionsStore((s) => s.prunePendingUserMessages)
  // Starter prompts fill the composer through this handle (never send).
  const composerRef = useRef<ComposerHandle>(null)
  const costTable = useUsageStore((s) => s.costTable)
  const fetchCostTable = useUsageStore((s) => s.fetchCostTable)
  useEffect(() => {
    void fetchCostTable()
  }, [fetchCostTable])
  const [sessionDetail, setSessionDetail] = useState<Session | null>(null)
  const [planId, setPlanId] = useState<string | null>(null)
  useEffect(() => {
    let cancelled = false
    void fetchPlanId({ sessionId }).then((id) => {
      if (!cancelled) setPlanId(id)
    })
    return () => {
      cancelled = true
    }
  }, [sessionId, events.length])
  const [confirmAction, setConfirmAction] = useState<ConfirmActionState | null>(null)
  // In-flight / failed state of the confirmed action. A failure used to
  // close the dialog silently, which looked exactly like success.
  const [confirmBusy, setConfirmBusy] = useState(false)
  const [confirmError, setConfirmError] = useState<string | null>(null)
  const [memoryOpen, setMemoryOpen] = useState(false)
  const [skillsOpen, setSkillsOpen] = useState(false)
  const [renameOpen, setRenameOpen] = useState(false)
  // Inline interrupt request in flight — locks the button so repeated
  // clicking can't stack interrupts on the agent.
  const [interrupting, setInterrupting] = useState(false)
  const [availableModels, setAvailableModels] = useState<ModelInfo[]>([])
  const [availableProviders, setAvailableProviders] = useState<ProviderInfo[]>([])
  const [modelsError, setModelsError] = useState(false)
  const systemPrompts = useResourcesStore((s) => s.systemPrompts)
  const fetchSystemPrompts = useResourcesStore((s) => s.fetchSystemPrompts)
  const appDefaultModel = useResourcesStore((s) => s.defaultModel)
  const fetchDefaultModel = useResourcesStore((s) => s.fetchDefaultModel)
  useEffect(() => {
    void fetchDefaultModel()
  }, [fetchDefaultModel])
  const [loadedTodos, setLoadedTodos] = useState<TodoItem[]>([])
  // Session id whose session-detail / todo-snapshot fetch failed. The
  // chat itself still works, so this only drives a retry banner rather
  // than blocking the view. Stored as the failing session id (not a
  // boolean) so an error from a previous session never bleeds into the
  // current one. Bumping `metaRetryNonce` re-runs both fetch effects.
  const [detailErrorFor, setDetailErrorFor] = useState<string | null>(null)
  const [todosErrorFor, setTodosErrorFor] = useState<string | null>(null)
  const [metaRetryNonce, setMetaRetryNonce] = useState(0)
  const metaError = detailErrorFor === sessionId || todosErrorFor === sessionId
  // Message from a refused session PATCH (e.g. 409 "agent is mid-turn"
  // on a provider/account switch). Cleared on the next successful patch
  // or by the dismiss button.
  const [patchError, setPatchError] = useState<string | null>(null)
  // Cross-provider/account model switch awaiting the user's choice
  // (handover / recovery / force / clear).
  const [pendingModelSwitch, setPendingModelSwitch] = useState<string | null>(null)
  const [switchMode, setSwitchMode] = useState<ModelSwitchMode>('handover')
  const [recoveryPreview, setRecoveryPreview] = useState<RecoveryPreview | null>(null)
  const [recoveryPreviewError, setRecoveryPreviewError] = useState<string | null>(null)
  const [switchBusy, setSwitchBusy] = useState(false)
  const [switchError, setSwitchError] = useState<string | null>(null)
  // Suppression floor for the interactive context prompt: the banner shows
  // once contextTokens reaches `until`. Picking Continue bumps it by
  // CONTEXT_PROMPT_STEP so the choice returns as the window keeps filling.
  // `boundary` pins the dismissal to the conversation segment it was made in
  // (the seq of the last handover event, null before any): a compaction or
  // model switch starts a fresh window, so an old dismissal no longer applies.
  const [ctxPromptDismissal, setCtxPromptDismissal] = useState<{
    boundary: number | null
    until: number
  } | null>(null)
  const scrollRef = useRef<HTMLDivElement>(null)
  const userScrolledUp = useRef(false)
  /** Session switch wants the viewport pinned to the newest message.
   *  With cached events rendering instantly, the content swap fires a
   *  clamped scroll event at the OLD session's scrollTop before the
   *  virtualizer has measured the new rows — which used to flag
   *  `userScrolledUp` and strand the viewport mid-transcript. While
   *  this is set, scroll events re-snap instead of flagging; it clears
   *  on the first observation of an at-bottom viewport. */
  const pendingSwitchSnap = useRef(false)
  // Jump-to-latest pill: `userScrolledUp` mirrored into state (refs don't
  // re-render) plus "content arrived below the viewport while scrolled up".
  const [scrolledUp, setScrolledUp] = useState(false)
  const [newBelow, setNewBelow] = useState(false)
  // In-transcript search state (see the search block further down).
  const [searchOpen, setSearchOpen] = useState(false)
  const [searchQuery, setSearchQuery] = useState('')
  const [activeMatch, setActiveMatch] = useState(0)
  const [loadingAllHistory, setLoadingAllHistory] = useState(false)
  const searchInputRef = useRef<HTMLInputElement>(null)
  const chipsRef = useEdgeFade<HTMLDivElement>()

  const subscribe = useWsStore((s) => s.subscribe)
  /** Set when the server refused this session's live stream. Streaming is
   *  the only thing refused — the turn still runs and the events land in the
   *  log — so the pane says so and offers a reload instead of leaving an
   *  optimistic bubble on "Sending..." forever. */
  const streamDeniedReason = useWsStore((s) => s.deniedSessions[sessionId])
  const unsubscribe = useWsStore((s) => s.unsubscribe)
  const addEventListener = useWsStore((s) => s.addEventListener)
  const removeEventListener = useWsStore((s) => s.removeEventListener)
  const renameSession = useSessionsStore((s) => s.renameSession)
  const clearSession = useSessionsStore((s) => s.clearSession)
  const deleteSession = useSessionsStore((s) => s.deleteSession)
  const interruptSession = useSessionsStore((s) => s.interruptSession)
  const terminateAgent = useSessionsStore((s) => s.terminateAgent)
  const bgPanel = useBackgroundPanel(sessionId)

  // A sealed session is a finished card run: its transcript is read-only,
  // so the composer and every agent control (model / effort / clear /
  // terminate) give way to a banner.
  const sealed = !!sessionDetail?.sealed_at
  // Fetch session detail on mount
  useEffect(() => {
    let cancelled = false
    authedFetch(`/api/sessions/${sessionId}`)
      .then((res) => {
        if (!res.ok) throw new Error(`session fetch failed: ${res.status}`)
        return res.json()
      })
      .then((data: Session) => {
        if (!cancelled) {
          setSessionDetail(data)
          setDetailErrorFor(null)
        }
      })
      .catch(() => {
        if (!cancelled) setDetailErrorFor(sessionId)
      })
    return () => {
      cancelled = true
    }
  }, [sessionId, metaRetryNonce])

  // Fetch the current todo snapshot on load so a freshly opened session shows
  // existing todos before any live `todo` event arrives over the WS.
  useEffect(() => {
    let cancelled = false
    authedFetch(`/api/sessions/${sessionId}/todos`)
      .then((res) => {
        if (!res.ok) throw new Error(`todos fetch failed: ${res.status}`)
        return res.json()
      })
      .then((data) => {
        // Always set (the endpoint returns `{ todos: [] }` for a fresh
        // session), so switching sessions clears any prior snapshot.
        if (!cancelled) {
          setLoadedTodos(parseTodoItems(data?.todos))
          setTodosErrorFor(null)
        }
      })
      .catch(() => {
        if (!cancelled) setTodosErrorFor(sessionId)
      })
    return () => {
      cancelled = true
    }
  }, [sessionId, metaRetryNonce])

  // Listen for the server's `session-cleared` broadcast and drop the
  // cached snapshot. Without this the panel keeps rendering pre-clear
  // todos until the user navigates away — the load-time fetch above
  // only runs on sessionId change, not on a same-session wipe.
  // Also zero the seeded context occupancy and re-arm the context prompt:
  // the events list empties, so the badge would otherwise fall back to the
  // stale pre-clear `sessionDetail.context_tokens`.
  useEffect(() => {
    const onCleared = (e: CustomEvent<{ sessionId: string }>) => {
      if (e.detail?.sessionId !== sessionId) return
      setLoadedTodos([])
      setSessionDetail((prev) => (prev ? { ...prev, context_tokens: 0 } : prev))
      setCtxPromptDismissal(null)
    }
    window.addEventListener('peckboard:session-cleared', onCleared as EventListener)
    return () => {
      window.removeEventListener('peckboard:session-cleared', onCleared as EventListener)
    }
  }, [sessionId])
  // Reflect server-pushed session updates (the async model-switch handover
  // flip lands here): refresh the local detail so the model label and the
  // composer's disabled-during-handover state track the backend without a
  // manual refetch.
  useEffect(() => {
    const onUpdated = (e: CustomEvent<{ session_id: string; data: Session }>) => {
      if (e.detail?.session_id !== sessionId) return
      const updated = e.detail?.data
      if (updated && typeof updated === 'object') setSessionDetail(updated)
    }
    window.addEventListener('peckboard:session-updated', onUpdated as EventListener)
    return () => {
      window.removeEventListener('peckboard:session-updated', onUpdated as EventListener)
    }
  }, [sessionId])

  // Load the model catalogue once per session mount so the 3-dot menu's
  // "Model" submenu has options ready the first time the user opens it.
  useEffect(() => {
    if (availableModels.length > 0 || modelsError) return
    authedFetch('/api/models')
      .then((res) => {
        if (!res.ok) throw new Error(`models fetch failed: ${res.status}`)
        return res.json()
      })
      .then((data) => {
        if (data && Array.isArray(data.models)) {
          setAvailableModels(data.models as ModelInfo[])
          if (Array.isArray(data.providers)) {
            setAvailableProviders(data.providers as ProviderInfo[])
          }
        } else {
          setModelsError(true)
        }
      })
      .catch(() => setModelsError(true))
  }, [availableModels.length, modelsError])

  // Token/cost preview for recovery mode. Fetched when the switch dialog
  // opens so the user sees the bill before confirming. Cancelled if they
  // pick a different target or close the dialog.
  useEffect(() => {
    if (!pendingModelSwitch) {
      setRecoveryPreview(null)
      setRecoveryPreviewError(null)
      return
    }
    let cancelled = false
    setRecoveryPreview(null)
    setRecoveryPreviewError(null)
    const qs = new URLSearchParams({ model: pendingModelSwitch })
    authedFetch(`/api/sessions/${sessionId}/recovery-preview?${qs.toString()}`)
      .then(async (res) => {
        const body = (await res.json().catch(() => null)) as
          | (RecoveryPreview & { error?: string })
          | null
        if (cancelled) return
        if (!res.ok) {
          setRecoveryPreviewError(body?.error ?? `preview failed (${res.status})`)
          return
        }
        if (body && typeof body.tokens === 'number') {
          setRecoveryPreview(body)
        } else {
          setRecoveryPreviewError('preview failed')
        }
      })
      .catch(() => {
        if (!cancelled) setRecoveryPreviewError("Couldn't estimate token cost.")
      })
    return () => {
      cancelled = true
    }
  }, [pendingModelSwitch, sessionId])
  // Load named system prompts once per mount so the 3-dot menu's
  // "System prompt" submenu has options ready the first time it opens.
  useEffect(() => {
    fetchSystemPrompts()
  }, [fetchSystemPrompts])

  // Fetch initial events; a session switch also resets the scroll/pill/
  // search state that described the previous transcript.
  useEffect(() => {
    userScrolledUp.current = false
    pendingSwitchSnap.current = true
    setScrolledUp(false)
    setNewBelow(false)
    setSearchOpen(false)
    setSearchQuery('')
    setActiveMatch(0)
    fetchEvents(sessionId)
  }, [sessionId, fetchEvents])

  // Subscribe to WS events for this session
  useEffect(() => {
    subscribe(sessionId)

    const listener = (event: Event) => {
      if (event.session_id === sessionId) {
        appendEvent(event)
      }
    }

    addEventListener(listener)

    return () => {
      removeEventListener(listener)
      unsubscribe(sessionId)
    }
  }, [sessionId, subscribe, unsubscribe, addEventListener, removeEventListener, appendEvent])

  // Sweep orphaned optimistic bubbles every 10s. Normally the matching
  // WS `user` event arrives within a few hundred ms and clears the
  // pending entry; if the POST succeeded but the broadcast was lost
  // (server crash mid-flight, etc.) the bubble would otherwise stick
  // around with no way to clear it. 60s is generous — anything older
  // than that is almost certainly orphaned.
  useEffect(() => {
    const tick = window.setInterval(() => {
      prunePendingUserMessages(60_000)
    }, 10_000)
    return () => window.clearInterval(tick)
  }, [prunePendingUserMessages])

  // Display items via the incremental fold — appends (one WS event or one
  // token chunk at a time) reuse all prior work instead of an O(n) rebuild
  // per render. Session switches and "Load older" prepends are detected by
  // the folder and trigger a one-off full rebuild.
  const foldRef = useRef<((evs: Event[]) => DisplayItem[]) | null>(null)
  if (foldRef.current === null) foldRef.current = createDisplayItemsFolder()
  const fold = foldRef.current
  const displayItems = useMemo(() => fold(events), [fold, events])

  // The newest question still awaiting an answer. The fold swaps a question
  // item for its resolution in place, so the last `question` item IS the
  // open one; the scan is one type check per item from the end.
  const openQuestion = useMemo(() => {
    for (let i = displayItems.length - 1; i >= 0; i--) {
      const it = displayItems[i]
      if (it.type === 'question') return it
    }
    return null
  }, [displayItems])
  // Escape / backdrop put the modal away for THIS question only — the next
  // one opens again. "Answer" on the feed's row brings it back, and is how
  // an unfocused split pane (no auto-open) gets to the question at all.
  const [hiddenQuestionId, setHiddenQuestionId] = useState<string | null>(null)
  const [forcedQuestionId, setForcedQuestionId] = useState<string | null>(null)
  const wantQuestionModal =
    openQuestion !== null &&
    (forcedQuestionId === openQuestion.questionId ||
      (shortcutsEnabled && hiddenQuestionId !== openQuestion.questionId))
  const questionSlotId = useId()
  const showQuestionModal = useQuestionModalSlot(questionSlotId, wantQuestionModal)
  const hideQuestionModal = useCallback(() => {
    if (!openQuestion) return
    setHiddenQuestionId(openQuestion.questionId)
    setForcedQuestionId(null)
  }, [openQuestion])
  // Whichever row was clicked, the modal shows the OPEN question (the
  // newest); an older one still unanswered has no modal of its own.
  const answerQuestion = useCallback(() => {
    if (!openQuestion) return
    setHiddenQuestionId(null)
    setForcedQuestionId(openQuestion.questionId)
  }, [openQuestion])

  // Windowed rendering: only rows near the viewport mount. Rows are
  // measured (heights vary: markdown, tool blocks, diagrams) and keyed by
  // item key so measurements survive "Load older" prepends.
  const listWrapRef = useRef<HTMLDivElement>(null)
  const [listOffset, setListOffset] = useState(0)
  const rowVirtualizer = useVirtualizer({
    count: displayItems.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 64,
    overscan: 12,
    getItemKey: (i) => displayItems[i].key,
    scrollMargin: listOffset,
    // Chat mode: on prepends ("Load older") and appends the virtualizer
    // re-anchors on the first visible row's key inside its layout effect,
    // so older pages splice in above without moving what's on screen.
    anchorTo: 'end',
  })
  // The virtual list starts below the "Load older" button inside the same
  // scroll container; keep the virtualizer's origin in sync with it.
  useLayoutEffect(() => {
    const el = scrollRef.current
    const wrap = listWrapRef.current
    if (!el || !wrap) return
    setListOffset(wrap.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop)
  }, [hasMoreOlderEvents, displayItems.length])
  const virtualTotal = rowVirtualizer.getTotalSize()
  const handleLoadOlder = useCallback(() => {
    void fetchOlderEvents(sessionId)
  }, [fetchOlderEvents, sessionId])

  // Scroll handling
  const handleScroll = useCallback(() => {
    const el = scrollRef.current
    if (!el) return
    const threshold = 60
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < threshold
    // Session-switch settle window: scroll events here are the browser
    // clamping/measuring the swapped-in transcript, not user intent.
    // Re-pin to the bottom instead of flagging scrolled-up; the first
    // at-bottom observation ends the window and normal rules resume.
    if (pendingSwitchSnap.current) {
      if (atBottom) {
        pendingSwitchSnap.current = false
      } else {
        el.scrollTop = el.scrollHeight
        return
      }
    }
    userScrolledUp.current = !atBottom
    setScrolledUp(!atBottom)
    if (atBottom) setNewBelow(false)
    // Prefetch the next history page while the user is still ~2 screens
    // from the top, so it lands before a fling reaches the edge (hitting
    // scrollTop 0 first stops momentum dead, then the page pops in). The
    // store's loading flag debounces a fast scroll to one page at a time;
    // the manual button stays as the keyboard-reachable fallback and
    // carries the error/retry state.
    const prefetchZone = Math.max(800, el.clientHeight * 2)
    if (
      el.scrollTop < prefetchZone &&
      hasMoreOlderEvents &&
      !loadingOlderEvents &&
      !olderEventsError
    ) {
      handleLoadOlder()
    }
  }, [hasMoreOlderEvents, loadingOlderEvents, olderEventsError, handleLoadOlder])

  // Arm the jump-to-latest pill when content arrived below the viewport
  // while the user was scrolled up. A "Load older" prepend grows the list
  // too but leaves the newest event unchanged — only a new tail counts.
  const prevLastEventId = useRef<Event['id'] | null>(null)
  useEffect(() => {
    const last = events.length > 0 ? events[events.length - 1].id : null
    const prev = prevLastEventId.current
    prevLastEventId.current = last
    if (last !== null && prev !== null && last !== prev && userScrolledUp.current) {
      setNewBelow(true)
    }
  }, [events])

  // Pin to the bottom before paint. A post-paint effect let one frame
  // show the unpinned position (new rows, remeasured heights), then
  // snapped — the visible flicker. Scrolled-up viewports are left alone:
  // the virtualizer's `anchorTo: 'end'` keeps them steady across
  // prepends and appends.
  useLayoutEffect(() => {
    const el = scrollRef.current
    if (!el) return
    if (pendingSwitchSnap.current) {
      // Settling a session switch: pin to the newest message, overriding
      // any scrolled-up flag the content swap's clamped scroll event
      // managed to set before this effect ran. Cleared immediately — the
      // guard only needs to cover the swap commit itself; leaving it
      // armed would fight the user's (or a test's) first upward scroll.
      pendingSwitchSnap.current = false
      userScrolledUp.current = false
      setScrolledUp(false)
      setNewBelow(false)
      el.scrollTop = el.scrollHeight
    } else if (!userScrolledUp.current) {
      el.scrollTop = el.scrollHeight
    }
  }, [events, virtualTotal])

  // A split pane resizing around the feed (a subagent pane sliding in, a
  // divider drag) changes the viewport without a new event or row
  // measurement, so the pin above never re-runs and the newest message
  // ends up below the fold. Re-pin on resize unless the user scrolled up.
  const feedMounted = events.length > 0 || (!loading && !eventsError)
  useEffect(() => {
    const el = scrollRef.current
    if (!el || !feedMounted || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(() => {
      if (!userScrolledUp.current) el.scrollTop = el.scrollHeight
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [feedMounted])

  const jumpToLatest = useCallback(() => {
    const el = scrollRef.current
    if (!el) return
    userScrolledUp.current = false
    setScrolledUp(false)
    setNewBelow(false)
    el.scrollTop = el.scrollHeight
  }, [])

  // ─── In-transcript search ─── the virtualized feed unmounts off-screen
  // rows, so the browser's own Ctrl+F can't see them; this searches the
  // loaded event list instead and scrolls the virtualizer to each match.
  const searchMatches = useMemo(() => {
    const q = searchQuery.trim().toLowerCase()
    if (!searchOpen || q === '') return NO_MATCHES
    const out: number[] = []
    for (let i = 0; i < displayItems.length; i++) {
      if (displayItemSearchText(displayItems[i]).toLowerCase().includes(q)) out.push(i)
    }
    return out
  }, [searchOpen, searchQuery, displayItems])

  const gotoMatch = useCallback(
    (next: number) => {
      if (searchMatches.length === 0) return
      const idx = ((next % searchMatches.length) + searchMatches.length) % searchMatches.length
      setActiveMatch(idx)
      // Reading a match is an explicit scroll-away — don't let the
      // autoscroll snap the viewport back to the bottom mid-navigation.
      userScrolledUp.current = true
      setScrolledUp(true)
      rowVirtualizer.scrollToIndex(searchMatches[idx], { align: 'center' })
    },
    [searchMatches, rowVirtualizer],
  )

  // Jump to the first match when the query changes. Guarded by the
  // last-jumped query so live appends (which rebuild `searchMatches`)
  // only clamp the active index instead of yanking back to match 1.
  const lastJumpedQuery = useRef('')
  useEffect(() => {
    const q = searchQuery.trim().toLowerCase()
    if (!searchOpen || q === '') {
      lastJumpedQuery.current = ''
      return
    }
    if (lastJumpedQuery.current === q) {
      if (activeMatch >= searchMatches.length) {
        setActiveMatch(Math.max(0, searchMatches.length - 1))
      }
      return
    }
    lastJumpedQuery.current = q
    setActiveMatch(0)
    if (searchMatches.length > 0) {
      userScrolledUp.current = true
      setScrolledUp(true)
      rowVirtualizer.scrollToIndex(searchMatches[0], { align: 'center' })
    }
  }, [searchOpen, searchQuery, searchMatches, activeMatch, rowVirtualizer])

  const openSearch = useCallback(() => {
    setSearchOpen(true)
    // The input mounts on the state flip; focus it after paint.
    window.requestAnimationFrame(() => searchInputRef.current?.select())
  }, [])
  const closeSearch = useCallback(() => {
    setSearchOpen(false)
    setSearchQuery('')
    setActiveMatch(0)
  }, [])

  // Ctrl/Cmd+F while a chat is open searches the transcript, not the DOM.
  useEffect(() => {
    if (!shortcutsEnabled) return
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'f') {
        e.preventDefault()
        setSearchOpen(true)
        window.requestAnimationFrame(() => searchInputRef.current?.select())
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [shortcutsEnabled])

  // "Load full history": page through the remaining backlog so matches
  // cover the whole conversation, not just what's loaded. Stops on error
  // (the load-older banner takes over); the iteration cap is a backstop.
  const loadAllHistory = useCallback(async () => {
    setLoadingAllHistory(true)
    try {
      for (let i = 0; i < 500; i++) {
        const st = useSessionsStore.getState()
        if (st.hasMoreOlderEventsBySession[sessionId] === false) break
        if (st.olderEventsErrorBySession[sessionId]) break
        await fetchOlderEvents(sessionId)
      }
    } finally {
      setLoadingAllHistory(false)
    }
  }, [fetchOlderEvents, sessionId])

  // Queued-turn indicator. While the agent is mid-turn, sends are parked
  // in the durable per-session FIFO (the backend never interrupts a
  // working agent); each row renders as a chip with a "Send now" (force
  // through, interrupts) and a remove button. The backend broadcasts
  // `queue` WS frames (store/ws.ts re-dispatches them as `peckboard:queue`
  // window events); every frame just triggers a refetch of the durable
  // list, so the chips reflect exactly what will be delivered.
  const [queuedMessages, setQueuedMessages] = useState<QueuedMessage[]>([])
  useEffect(() => {
    let cancelled = false
    setQueuedMessages([])
    const refresh = () => {
      authedFetch(`/api/sessions/${sessionId}/queue`)
        .then((res) => (res.ok ? res.json() : null))
        .then((data: { messages?: QueuedMessage[] } | null) => {
          if (!cancelled) setQueuedMessages(Array.isArray(data?.messages) ? data.messages : [])
        })
        .catch(() => {})
    }
    refresh()
    const onQueue = (e: CustomEvent<{ session_id?: string }>) => {
      if (e.detail?.session_id !== sessionId) return
      refresh()
    }
    window.addEventListener('peckboard:queue', onQueue as EventListener)
    return () => {
      cancelled = true
      window.removeEventListener('peckboard:queue', onQueue as EventListener)
    }
  }, [sessionId])

  // Optimistically drop the chip on click; the WS `queue` frame refetch
  // corrects if the request lost a race (e.g. the drain delivered it).
  const forceQueuedMessage = useCallback(
    (id: number) => {
      setQueuedMessages((prev) => prev.filter((m) => m.id !== id))
      void authedFetch(`/api/sessions/${sessionId}/queue/${id}/force`, { method: 'POST' }).catch(
        () => {},
      )
    },
    [sessionId],
  )
  const removeQueuedMessage = useCallback(
    (id: number) => {
      setQueuedMessages((prev) => prev.filter((m) => m.id !== id))
      void authedFetch(`/api/sessions/${sessionId}/queue/${id}`, { method: 'DELETE' }).catch(
        () => {},
      )
    },
    [sessionId],
  )
  const queuedTexts = useMemo(() => new Set(queuedMessages.map((m) => m.text)), [queuedMessages])
  // A turn parked on a usage limit sits in the same queue, but it is not
  // waiting for the agent: the limit line above it says when it goes out,
  // and its "Retry now" is the way to send it sooner.
  const limitParked = useMemo(
    () => displayItems.some((i) => i.type === 'limit-parked' && i.active),
    [displayItems],
  )

  // Focus mode: messages other sessions sent this chat while the user was
  // talking to it are held server-side (`service::chat_focus`) and released
  // when the user pauses. `focus-held` WS frames trigger a refetch; "Show
  // now" delivers them at once, as their own turn.
  const [heldItems, setHeldItems] = useState<HeldMessage[]>([])
  useEffect(() => {
    let cancelled = false
    setHeldItems([])
    const refresh = () => {
      authedFetch(`/api/sessions/${sessionId}/held`)
        .then((res) => (res.ok ? res.json() : null))
        .then((data: { items?: HeldMessage[] } | null) => {
          if (!cancelled) setHeldItems(Array.isArray(data?.items) ? data.items : [])
        })
        .catch(() => {})
    }
    refresh()
    const onHeld = (e: CustomEvent<{ session_id?: string }>) => {
      if (e.detail?.session_id !== sessionId) return
      refresh()
    }
    window.addEventListener('peckboard:focus-held', onHeld as EventListener)
    return () => {
      cancelled = true
      window.removeEventListener('peckboard:focus-held', onHeld as EventListener)
    }
  }, [sessionId])
  const releaseHeld = useCallback(() => {
    setHeldItems([])
    void authedFetch(`/api/sessions/${sessionId}/held/release`, { method: 'POST' }).catch(() => {})
  }, [sessionId])
  const heldSources = useMemo(
    () => Array.from(new Set(heldItems.map((h) => h.source_name))).join(', '),
    [heldItems],
  )

  // Live `todo` events are authoritative once any arrive; before then, fall
  // back to the snapshot fetched at load time. After a clear (events loaded
  // but empty) the snapshot must also go away — without the explicit empty
  // check the panel would keep rendering `loadedTodos` from the pre-clear
  // mount and never disappear.
  const todos = useMemo(() => {
    const snap = latestTodoSnapshot(events)
    if (snap) return snap
    if (!loading && events.length === 0) return EMPTY_TODOS
    return loadedTodos
  }, [events, loadedTodos, loading])

  // Latest context-window occupancy — live from the turn's `agent-usage`
  // events, seeded by the session fetch. Drives the toolbar context badge.
  // A `handover` event (compaction or model switch) restarts the
  // conversation, so anything recorded before it — including the
  // doc-generation turn's full-context usage — no longer describes the
  // window: occupancy is 0 until the fresh conversation's first turn.
  const contextTokens = useMemo(() => {
    for (let i = events.length - 1; i >= 0; i--) {
      const ev = events[i]
      if (ev.kind === 'handover') return 0
      if (ev.kind !== 'agent-usage') continue
      const ctx = (ev.data?.contextTokens as number) ?? 0
      if (ctx > 0) return ctx
    }
    return sessionDetail?.context_tokens ?? 0
  }, [events, sessionDetail])

  // The context prompt's suppression floor only applies within the
  // conversation segment it was dismissed in — the Compact/Clear buttons
  // bump it past the pre-compact occupancy, which would otherwise mute the
  // banner well past 150k in the fresh conversation.
  const lastHandoverSeq = useMemo(() => {
    for (let i = events.length - 1; i >= 0; i--) {
      if (events[i].kind === 'handover') return events[i].seq
    }
    return null
  }, [events])
  const ctxPromptDismissedUntil =
    ctxPromptDismissal && ctxPromptDismissal.boundary === lastHandoverSeq
      ? ctxPromptDismissal.until
      : CONTEXT_PROMPT_THRESHOLD
  const dismissCtxPrompt = () =>
    setCtxPromptDismissal({ boundary: lastHandoverSeq, until: contextTokens + CONTEXT_PROMPT_STEP })

  // Determine if agent is working (includes waiting for CLI to start after user sends)
  const { agentWorking, workingSince } = (() => {
    for (let i = events.length - 1; i >= 0; i--) {
      const ev = events[i]
      if (ev.kind === 'agent-start') return { agentWorking: true, workingSince: ev.ts }
      if (ev.kind === 'agent-end') return { agentWorking: false, workingSince: 0 }
      // User sent a message but CLI hasn't started yet — still "working"
      if (ev.kind === 'user') return { agentWorking: true, workingSince: ev.ts }
    }
    return { agentWorking: false, workingSince: 0 }
  })()

  // Newest event drives stall detection: any event at all — text chunk, tool
  // start, thinking — counts as the agent reporting in. Its seq keys the
  // stall so a fresh event always clears it, even on a same-millisecond ts.
  const lastEvent = events.length > 0 ? events[events.length - 1] : null
  const stalled = useStalled(
    agentWorking,
    lastEvent?.seq ?? 0,
    Math.max(lastEvent?.ts ?? 0, workingSince),
    STALL_MS,
  )
  const agentStatus = deriveAgentStatus(events)

  // Screen-reader announcements.
  //
  // `.chat-messages` used to carry `role="log" aria-live="polite"`, but it is
  // the virtualized scroller: rows mount and unmount as the user scrolls, so
  // a screen reader re-announced old messages on scroll and missed streamed
  // text that landed outside the rendered window. Announcements now come from
  // a dedicated, always-mounted region driven by turn boundaries and status
  // changes — never by the token stream, which must not be read out
  // character by character.
  const turnHasReply = useMemo(() => {
    // Bounded backwards scan: the reply is at or near the end, and this
    // recomputes on every token chunk.
    const stop = Math.max(0, displayItems.length - 50)
    for (let i = displayItems.length - 1; i >= stop; i--) {
      if (displayItems[i].type === 'assistant') return true
    }
    return false
  }, [displayItems])
  // Read inside the status effect without making it a dependency — otherwise
  // every streamed chunk would re-fire it.
  const turnHasReplyRef = useRef(turnHasReply)
  turnHasReplyRef.current = turnHasReply

  const [announcement, setAnnouncement] = useState('')
  const prevAnnounceKeyRef = useRef<AnnounceKey | null>(null)
  useEffect(() => {
    // Session switch: forget the previous conversation, so opening a session
    // never announces the state it happened to be left in.
    prevAnnounceKeyRef.current = null
    setAnnouncement('')
  }, [sessionId])
  const currentAnnounceKey = announceKey(agentStatus)
  useEffect(() => {
    const prev = prevAnnounceKeyRef.current
    prevAnnounceKeyRef.current = currentAnnounceKey
    // The first key seen for a session is its state on open, not a change.
    if (prev === null || prev === currentAnnounceKey) return
    setAnnouncement(announcementFor(currentAnnounceKey, turnHasReplyRef.current))
  }, [currentAnnounceKey, sessionId])

  // Always show the thinking indicator while the agent is working —
  // even when text or tool blocks are streaming above it. The indicator
  // is the user's only persistent signal that the session is still busy.
  const showThinking = agentWorking

  // Live tail of the streaming thought — shown beside the working dots so
  // the user sees progress without expanding the collapsed block.
  const liveThinkingLine = useMemo(() => {
    if (!agentWorking) return ''
    const last = displayItems[displayItems.length - 1]
    if (!last || last.type !== 'thinking') return ''
    const lines = last.text.split('\n')
    for (let i = lines.length - 1; i >= 0; i--) {
      const t = lines[i].trim()
      if (t) return t
    }
    return ''
  }, [agentWorking, displayItems])

  // Toolbar actions
  const handleRename = () => setRenameOpen(true)

  const submitRename = async (newName: string) => {
    await renameSession(sessionId, newName)
    setSessionDetail((prev) => (prev ? { ...prev, name: newName } : prev))
  }

  // Opening a dialog always starts from a clean slate — a stale error
  // from the previous action must never greet the next one.
  const openConfirm = (action: ConfirmActionState) => {
    setConfirmError(null)
    setConfirmBusy(false)
    setConfirmAction(action)
  }

  // Drives the confirm dialog's primary button: success closes it,
  // failure keeps it mounted with a readable reason and re-enables the
  // buttons so the same click retries.
  const runConfirm = async () => {
    if (!confirmAction || confirmBusy) return
    setConfirmBusy(true)
    setConfirmError(null)
    try {
      await confirmAction.run()
      setConfirmAction(null)
    } catch (e) {
      setConfirmError(describeActionError(e, confirmAction.failMessage))
    } finally {
      setConfirmBusy(false)
    }
  }

  const handleClear = () => {
    openConfirm({
      title: 'Clear session',
      message: 'Clear all messages in this session?',
      confirmLabel: 'Clear',
      testId: 'confirm-clear',
      failMessage: "Couldn't clear this session. Please try again.",
      run: async () => {
        await clearSession(sessionId)
        fetchEvents(sessionId)
      },
    })
  }

  const handleTerminateAgent = () => {
    openConfirm({
      title: 'Terminate agent',
      message:
        'Terminate the agent process? Any in-flight turn will be interrupted. The next message will start a fresh process (picking up any new skills or config).',
      confirmLabel: 'Terminate',
      testId: 'confirm-terminate',
      failMessage: "Couldn't terminate the agent. Please try again.",
      run: () => terminateAgent(sessionId),
    })
  }

  // The model that continues after a compaction. The current model always
  // writes the summary (only it holds the context); the user may hand the
  // fresh conversation to another model under the same provider + account.
  // Mirrored in a ref because the confirm's `run` closure is built once.
  const [compactTarget, setCompactTarget] = useState('')
  const compactTargetRef = useRef('')
  const pickCompactTarget = (id: string) => {
    compactTargetRef.current = id
    setCompactTarget(id)
  }
  const handleCompact = () => {
    const current = sessionDetail?.model || appDefaultModel || ''
    pickCompactTarget(current)
    openConfirm({
      title: 'Compact context',
      message:
        'Summarize the conversation and drop earlier history from the context window? The transcript stays intact.',
      confirmLabel: 'Compact',
      testId: 'confirm-compact',
      failMessage: "Couldn't compact the context. Please try again.",
      compactModelPicker: true,
      run: async () => {
        const target = compactTargetRef.current
        const body =
          target && target !== current
            ? JSON.stringify(sessionModelPatch(target, sessionDetail?.effort, availableProviders))
            : undefined
        const res = await authedFetch(`/api/sessions/${sessionId}/compact`, {
          method: 'POST',
          ...(body ? { headers: { 'Content-Type': 'application/json' }, body } : {}),
        })
        if (!res.ok) {
          const err = (await res.json().catch(() => null)) as { error?: string } | null
          throw new Error(err?.error ?? `Compaction failed (${res.status}).`)
        }
      },
    })
  }
  // Same-provider/account models only — anything else would be a handover.
  const renderCompactModelPicker = () => {
    const current = sessionDetail?.model || appDefaultModel || ''
    const key = continuityKey(current)
    const options = availableModels.filter((m) => continuityKey(m.id) === key)
    if (current && !options.some((m) => m.id === current)) {
      options.unshift({ id: current, display_name: modelDisplayName(current) } as ModelInfo)
    }
    return (
      <label className="confirm-dialog-field">
        <span>Continue with</span>
        <select
          value={compactTarget}
          disabled={confirmBusy}
          onChange={(e) => pickCompactTarget(e.target.value)}
          data-testid="compact-model-select"
        >
          {options.map((m) => (
            <option key={m.id} value={m.id} disabled={m.availability?.available === false}>
              {m.display_name}
              {m.id === current ? ' (current)' : ''}
            </option>
          ))}
        </select>
      </label>
    )
  }

  // "Plugin evals → Init eval suite": the in-session equivalent of the
  // interactive `claude plugin eval init` interview, which can't run
  // headless. Sends a canned authoring prompt through the normal message
  // path; the agent posts the plugin breakdown and writes the suite.
  const handlePluginEvalInit = () => {
    openConfirm({
      title: 'Init plugin eval suite',
      message:
        "Send a prompt asking the agent to inspect this project's Claude Code plugins, post a breakdown of each, interview you, and write an eval suite under evals/? This runs a normal turn on the session's model.",
      confirmLabel: 'Send',
      testId: 'confirm-plugin-eval-init',
      failMessage: "Couldn't send the eval-init prompt. Please try again.",
      run: async () => {
        const res = await authedFetch(`/api/sessions/${sessionId}/message`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ text: PLUGIN_EVAL_INIT_PROMPT }),
        })
        if (!res.ok) {
          const err = (await res.json().catch(() => null)) as { error?: string } | null
          throw new Error(err?.error ?? `Send failed (${res.status}).`)
        }
      },
    })
  }
  const handleDelete = () => {
    openConfirm({
      title: 'Delete session',
      message: 'Delete this session and all its events?',
      confirmLabel: 'Delete',
      testId: 'confirm-delete',
      failMessage: "Couldn't delete this session. Please try again.",
      run: () => deleteSession(sessionId),
    })
  }

  // Inline interrupt: the store throws on a non-2xx, which used to be an
  // unhandled rejection — the agent kept running with no sign anything
  // had failed. Surface it in the existing error banner instead.
  const handleInterrupt = async () => {
    if (interrupting) return
    setInterrupting(true)
    try {
      await interruptSession(sessionId)
      setPatchError(null)
    } catch (e) {
      setPatchError(
        describeActionError(e, `Couldn't ${interruptAffordance.label.toLowerCase()} the agent.`),
      )
    } finally {
      setInterrupting(false)
    }
  }

  const patchSession = async (patch: Record<string, unknown>) => {
    try {
      const res = await authedFetch(`/api/sessions/${sessionId}`, {
        method: 'PATCH',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(patch),
      })
      if (res.ok) {
        const updated: Session = await res.json()
        setSessionDetail(updated)
        setPatchError(null)
      } else {
        // Surface refusals — the backend 409s a provider/account switch
        // while the agent is mid-turn or a handover is already running.
        // Silently ignoring those made the model picker look broken.
        const err = (await res.json().catch(() => null)) as { error?: string } | null
        setPatchError(err?.error ?? `update failed (${res.status})`)
      }
    } catch {
      /* ignore */
    }
  }

  // Effort options for the current session's model, loaded from that
  // model's provider (Claude/Grok expose the full ladder; Cursor/Ollama
  // only "Default"). Includes the Default entry (value '') which clears
  // any override.
  const effortOptions = effortOptionsForModel(sessionDetail?.model, availableProviders)

  // Capability-driven affordances for the session's provider: whether
  // image attachments would actually reach the model, how the interrupt
  // affordance should read (soft interrupt vs kill), and whether the
  // working indicator may say "Thinking…". Providers without flags fall
  // back to today's Claude-shaped assumptions.
  const sessionModel = sessionDetail?.model
  // An empty list means the catalogue hasn't loaded yet (a cold `/api/models` can take
  // seconds) — not that the provider vanished — so don't reject an attach on the
  // conservative fallback during that window.
  const attachDisabledReason =
    availableProviders.length === 0 || imagesAllowedForModel(sessionModel, availableProviders)
      ? null
      : `${providerForModel(sessionModel, availableProviders)?.display_name ?? 'This provider'} doesn't accept image attachments — they would be dropped`
  const interruptAffordance = interruptAffordanceForModel(sessionModel, availableProviders)
  const workingLabel = modelThinks(sessionModel, availableProviders) ? 'Thinking...' : 'Working...'

  const modelDisplayName = (id: string | null | undefined): string => {
    // An unpinned session dispatches on the app-wide default model.
    const effective = id || appDefaultModel
    if (!effective) return 'Default'
    const m = availableModels.find((x) => x.id === effective)
    return m?.display_name ?? effective
  }

  // Three-dot menu. Order is shared with the TabBar context menu (see
  // TabBar.tsx) so a session's controls read the same wherever they
  // surface — that's the rule in CLAUDE.md "Component Reuse".
  //   rename, divider, clear session, terminate agent, delete
  // Plus chat-only entries the TabBar menu doesn't carry: Tasks and
  // plugin pages (moved here from the toolbar), Model and Effort
  // submenus, and a manual "Compact context" action.
  // Mirror of the backend continuity key (provider + account). Switching
  // across it means the incoming model starts cold, so confirm with the
  // user before the PATCH: hand over a summary, or clear & switch fresh.
  // The `@` suffix is an account only for providers with stored accounts —
  // ollama reuses it for named servers, where the implicit-default and
  // explicit forms of the same target would fake a boundary. The backend
  // still parks a real handover on the PATCH either way; this only decides
  // whether to ask first.
  const ACCOUNT_PROVIDERS = new Set(['claude', 'grok', 'kimi', 'mock'])
  const continuityKey = (id: string | null | undefined): string => {
    const m = id || appDefaultModel || ''
    const provider = m.includes(':') ? m.slice(0, m.indexOf(':')) : 'claude'
    const at = ACCOUNT_PROVIDERS.has(provider) ? m.lastIndexOf('@') : -1
    return `${provider}@${at >= 0 ? m.slice(at + 1) : ''}`
  }
  const requestModelChange = (id: string) => {
    const crosses = continuityKey(sessionDetail?.model) !== continuityKey(id)
    // Workers skip this dialog today and PATCH straight into a 409. Always
    // confirm a cross-boundary worker switch; force is the only path that
    // works (handover/recovery are refused).
    if (crosses && (events.length > 0 || sessionDetail?.is_worker)) {
      setSwitchMode(sessionDetail?.is_worker ? 'force' : 'handover')
      setSwitchError(null)
      setPendingModelSwitch(id)
    } else {
      // Clears effort in the same PATCH when the target provider has no
      // matching level — the modals do this via their on-change guard; the
      // chat switch was the odd one out and kept sending a stale effort.
      patchSession(sessionModelPatch(id, sessionDetail?.effort, availableProviders))
    }
  }

  const closeSwitchDialog = () => {
    if (switchBusy) return
    setPendingModelSwitch(null)
    setSwitchMode('handover')
    setSwitchError(null)
    setRecoveryPreview(null)
    setRecoveryPreviewError(null)
  }

  const runModelSwitch = async () => {
    const target = pendingModelSwitch
    if (!target || switchBusy) return
    setSwitchBusy(true)
    setSwitchError(null)
    const patch = sessionModelPatch(target, sessionDetail?.effort, availableProviders)
    try {
      if (switchMode === 'clear') {
        await clearSession(sessionId)
        await patchSession({ ...patch, force: true })
      } else if (switchMode === 'force') {
        await patchSession({ ...patch, force: true })
      } else {
        const url =
          switchMode === 'recovery'
            ? `/api/sessions/${sessionId}/recover`
            : `/api/sessions/${sessionId}`
        const res = await authedFetch(url, {
          method: switchMode === 'recovery' ? 'POST' : 'PATCH',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(patch),
        })
        if (!res.ok) {
          const err = (await res.json().catch(() => null)) as { error?: string } | null
          throw new Error(
            err?.error ??
              (switchMode === 'recovery'
                ? `Recovery failed (${res.status}).`
                : `update failed (${res.status})`),
          )
        }
        const updated: Session = await res.json()
        setSessionDetail(updated)
        setPatchError(null)
      }
      setPendingModelSwitch(null)
      setSwitchMode('handover')
      setRecoveryPreview(null)
      setRecoveryPreviewError(null)
    } catch (e) {
      setSwitchError(
        describeActionError(
          e,
          switchMode === 'recovery'
            ? "Couldn't send the transcript. Please try again."
            : switchMode === 'clear'
              ? "Couldn't clear this session. Please try again."
              : "Couldn't switch models. Please try again.",
        ),
      )
    } finally {
      setSwitchBusy(false)
    }
  }
  // Claude-only affordance gate for "Plugin evals". Bare model ids default
  // to claude, matching the backend's parse_model_id.
  const pluginEvalModel = sessionDetail?.model || appDefaultModel || ''
  const isClaudeSession = pluginEvalModel.includes(':')
    ? pluginEvalModel.startsWith('claude:')
    : true
  const autoswitchOn = sessionDetail?.model_autoswitch ?? !!sessionDetail?.is_worker
  const sessionMenuItems: MenuItem[] = [
    { label: 'Rename', onSelect: handleRename, testId: 'chat-menu-rename' },
    { divider: true },
    {
      label: 'Tasks',
      hint:
        todos.length > 0
          ? `${todos.filter((t) => t.status === 'done').length}/${todos.length}`
          : undefined,
      onSelect: onOpenTodos,
      hidden: !onOpenTodos,
      testId: 'chat-menu-tasks',
    },
    {
      label: 'Plan',
      onSelect: () => planId && openPlan(planId),
      disabled: !planId,
      testId: 'chat-menu-plan',
    },
    {
      label: 'Memory',
      onSelect: () => setMemoryOpen(true),
      testId: 'chat-menu-memory',
    },
    {
      label: 'Export transcript',
      submenu: [
        {
          label: 'Markdown (.md)',
          onSelect: () =>
            void downloadTranscript(sessionId, sessionDetail?.name ?? sessionId, 'markdown'),
        },
        {
          label: 'JSON (.json)',
          onSelect: () =>
            void downloadTranscript(sessionId, sessionDetail?.name ?? sessionId, 'json'),
        },
      ],
      testId: 'chat-menu-export',
    },
    ...(onOpenPlugin
      ? (pluginItems ?? []).map((item) => ({
          label: item.label,
          onSelect: () => onOpenPlugin(item.id),
          testId: `chat-menu-plugin-${item.id}`,
        }))
      : []),
    {
      label: 'Plugin evals',
      hidden: !isClaudeSession,
      submenu: [
        {
          label: 'Init eval suite',
          onSelect: handlePluginEvalInit,
          testId: 'chat-menu-plugin-evals-init',
        },
      ],
      testId: 'chat-menu-plugin-evals',
    },
    // The agent-control groups below are hidden on a sealed session; drop
    // their dividers too so the menu doesn't end in stacked rules.
    { divider: true, hidden: sealed },
    {
      label: 'Model',
      hidden: sealed,
      hint: modelDisplayName(sessionDetail?.model),
      // Long catalogue (Cursor alone exposes 100+ models) — filter by
      // display name or id, whose provider:model@account shape lets the
      // user narrow by account too.
      searchable: true,
      searchPlaceholder: 'Search models…',
      submenu:
        availableModels.length > 0
          ? availableModels.map((m) => ({
              label: m.display_name,
              disabled: m.availability?.available === false,
              hidden: m.availability?.reason === 'hidden_model',
              description: m.availability?.message ?? undefined,
              searchText: m.id,
              active: m.id === sessionDetail?.model,
              onSelect: () => requestModelChange(m.id),
            }))
          : [
              {
                label: modelsError ? 'Failed to load models — reopen to retry' : 'Loading models…',
                disabled: true,
              },
            ],
    },
    {
      label: 'System prompt',
      hidden: sealed,
      hint: sessionDetail?.system_prompt_name || '(none)',
      searchable: true,
      searchPlaceholder: 'Search system prompts…',
      submenu: [
        {
          label: '(none)',
          active: !sessionDetail?.system_prompt_name,
          onSelect: () => patchSession({ system_prompt_name: '' }),
        },
        ...systemPrompts.map((p) => ({
          label: p.name,
          active: p.name === sessionDetail?.system_prompt_name,
          onSelect: () => patchSession({ system_prompt_name: p.name }),
        })),
      ],
    },
    {
      label: 'Effort',
      hidden: sealed,
      hint: sessionDetail?.effort ?? 'default',
      // A stored effort the current provider doesn't offer (provider
      // switched or removed) shows as an explicit disabled "(unavailable)"
      // row instead of a hint with no matching entry; picking Default (or
      // any level) clears it.
      submenu: effortSelectOptions(effortOptions, sessionDetail?.effort ?? '').map((o) => ({
        label: o.label,
        active: (sessionDetail?.effort ?? '') === o.value,
        disabled: !effortOptions.some((x) => x.value === o.value),
        onSelect: () => patchSession({ effort: o.value || null }),
      })),
    },
    {
      label: 'Auto-switch model',
      hidden: sealed,
      hint: autoswitchOn ? 'On' : 'Off',
      onSelect: () => patchSession({ model_autoswitch: !autoswitchOn }),
      testId: 'chat-menu-autoswitch',
    },
    {
      label: 'Skills',
      hidden: sealed,
      onSelect: () => setSkillsOpen(true),
      testId: 'chat-menu-skills',
    },
    { divider: true, hidden: sealed && !!sessionDetail?.is_worker && !sessionDetail?.is_temp },
    {
      label: 'Compact context',
      hidden: sealed,
      onSelect: handleCompact,
      testId: 'chat-menu-compact',
    },
    {
      label: 'Clear session',
      onSelect: handleClear,
      testId: 'chat-menu-clear',
      // Worker sessions are owned by their card; repeating-task
      // sessions are a schedule's run history. Both have their
      // transcript guarded server-side (POST /clear → 409). Hide
      // rather than render an always-erroring control.
      hidden: sealed || !!sessionDetail?.is_worker || !!sessionDetail?.repeating_task_id,
    },
    {
      label: 'Terminate agent',
      hidden: sealed,
      onSelect: handleTerminateAgent,
      testId: 'chat-toolbar-terminate',
    },
    {
      label: 'Keep session',
      // Temp sessions delete themselves when their last tab closes;
      // keeping clears the flag. The store action also syncs the
      // sessions list row and the tab chip's temp marker.
      hidden: !sessionDetail?.is_temp,
      testId: 'chat-menu-keep',
      onSelect: () => {
        void useSessionsStore
          .getState()
          .keepSession(sessionId)
          .then(() => setSessionDetail((d) => (d ? { ...d, is_temp: false } : d)))
          .catch(() => setPatchError('Failed to keep session'))
      },
    },
    {
      label: 'Delete',
      danger: true,
      // Worker sessions are owned by their card; the backend refuses
      // DELETE /api/sessions/:id for them. Hide rather than render an
      // always-409 control. Repeating-task sessions delete fine — the
      // run is removed from the task's history, the schedule keeps
      // firing — so the entry stays for them.
      hidden: !!sessionDetail?.is_worker,
      onSelect: handleDelete,
      testId: 'chat-menu-delete',
    },
  ]

  // Cached transcripts render immediately on a revisit; the full-screen
  // states are reserved for a cold open with nothing to show.
  if (loading && events.length === 0) {
    return (
      <div className="chat-container">
        <div className="chat-loading">Loading events...</div>
      </div>
    )
  }

  if (eventsError && events.length === 0) {
    return (
      <div className="chat-container">
        <div className="fetch-error-pane" role="alert" data-testid="chat-events-error">
          <p>Couldn’t load this conversation.</p>
          <button type="button" onClick={() => fetchEvents(sessionId)}>
            Retry
          </button>
        </div>
      </div>
    )
  }

  return (
    <div className={`chat-container${compact ? ' chat-container-compact' : ''}`}>
      {/* Conversation live region: always mounted and initially empty, so a
          screen reader is already observing it when the first announcement
          lands. Fed by the turn-boundary effect above. */}
      <div className="sr-only" role="status" aria-live="polite" data-testid="chat-live-region">
        {announcement}
      </div>

      {/* Toolbar */}
      <div className="chat-toolbar">
        {/* The session name is this view's `h1` — one per view. A compact
            (split) pane shows it in the pane header instead. */}
        {!compact && <h1 className="chat-toolbar-name">{sessionDetail?.name ?? 'Session'}</h1>}
        {/* The chips (model, status, context, background tasks, workspace
            extras). Desktop: `display: contents`, so they sit in the toolbar
            row as before. Phones: one strip that scrolls sideways, with an
            edge fade while more is hidden, so search + menu stay pinned. */}
        <div className="chat-toolbar-chips" ref={chipsRef} data-testid="chat-toolbar-chips">
          {sealed ? (
            <span className="chat-toolbar-model" data-testid="chat-toolbar-model">
              {modelDisplayName(sessionDetail?.model)}
            </span>
          ) : (
            <ModelPicker
              value={sessionDetail?.model ?? ''}
              onChange={(id) => requestModelChange(id)}
              models={availableModels}
              valueLabel={modelDisplayName(sessionDetail?.model)}
              triggerClassName="chat-toolbar-model"
              showChevron={false}
              align="left"
              ariaLabel="Change model"
              emptyHint={
                modelsError ? 'Failed to load models — reopen to retry' : 'Loading models…'
              }
              onOpen={() => {
                // Reopening after a failed fetch clears the error flag, which
                // re-arms the load effect (it bails while `modelsError` is set).
                if (modelsError) setModelsError(false)
              }}
              testId="chat-toolbar-model"
            />
          )}
          <span className="chat-toolbar-status" data-testid="chat-toolbar-status">
            <span className={getStatusDotClass(agentStatus)} aria-hidden="true" />
            {getStatusLabel(agentStatus)}
          </span>
          {contextTokens > 0 && (
            <span
              className={`chat-toolbar-context${
                contextTokens >= 150_000 ? ' over' : contextTokens >= 120_000 ? ' warn' : ''
              }`}
              title={`Context size: ${contextTokens.toLocaleString()} tokens${
                sessionDetail?.is_worker
                  ? ' (auto-compacts at 200k)'
                  : " — you'll be prompted to compact past 150k"
              }`}
              data-testid="chat-toolbar-context"
            >
              {Math.round(contextTokens / 1000)}k ctx
            </span>
          )}
          <BackgroundTasksButton
            total={bgPanel.tasks.length}
            running={bgPanel.running}
            open={bgPanel.open}
            onToggle={() => bgPanel.setOpen(!bgPanel.open)}
          />
          {toolbarExtras}
        </div>
        <button
          type="button"
          className="chat-toolbar-search"
          aria-label="Search transcript"
          aria-expanded={searchOpen}
          title="Search transcript (Ctrl+F)"
          data-testid="chat-search-toggle"
          onClick={() => (searchOpen ? closeSearch() : openSearch())}
        >
          <svg
            width="15"
            height="15"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.2"
            strokeLinecap="round"
            aria-hidden="true"
          >
            <circle cx="11" cy="11" r="7" />
            <line x1="16.5" y1="16.5" x2="21" y2="21" />
          </svg>
        </button>
        <MenuButton
          ariaLabel="Session menu"
          triggerClassName="chat-toolbar-menu"
          items={sessionMenuItems}
          testId="chat-toolbar-menu"
          onOpen={() => {
            // Same re-arm as the toolbar picker: clearing the flag lets the
            // catalogue load effect retry, so the Model submenu isn't stuck
            // on a dead "Loading models…" row after a failed fetch.
            if (modelsError) setModelsError(false)
          }}
        />
      </div>
      {searchOpen && (
        <div className="chat-search-bar" role="search" data-testid="chat-search-bar">
          <input
            ref={searchInputRef}
            className="chat-search-input"
            type="search"
            placeholder="Search transcript…"
            aria-label="Search transcript"
            data-testid="chat-search-input"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                gotoMatch(activeMatch + (e.shiftKey ? -1 : 1))
              } else if (e.key === 'Escape') {
                e.preventDefault()
                closeSearch()
              }
            }}
          />
          <span className="chat-search-count" aria-live="polite" data-testid="chat-search-count">
            {searchQuery.trim() === ''
              ? ''
              : searchMatches.length === 0
                ? 'No matches'
                : `${activeMatch + 1}/${searchMatches.length}`}
          </span>
          <button
            type="button"
            className="chat-search-nav"
            aria-label="Previous match"
            title="Previous match (Shift+Enter)"
            data-testid="chat-search-prev"
            onClick={() => gotoMatch(activeMatch - 1)}
            disabled={searchMatches.length === 0}
          >
            ↑
          </button>
          <button
            type="button"
            className="chat-search-nav"
            aria-label="Next match"
            title="Next match (Enter)"
            data-testid="chat-search-next"
            onClick={() => gotoMatch(activeMatch + 1)}
            disabled={searchMatches.length === 0}
          >
            ↓
          </button>
          {hasMoreOlderEvents && (
            <span className="chat-search-scope" data-testid="chat-search-scope">
              Searching loaded messages only.
              <button
                type="button"
                className="chat-search-load-all"
                data-testid="chat-search-load-all"
                onClick={() => void loadAllHistory()}
                disabled={loadingAllHistory}
              >
                {loadingAllHistory ? 'Loading full history…' : 'Load full history'}
              </button>
            </span>
          )}
          <button
            type="button"
            className="chat-search-close"
            aria-label="Close search"
            data-testid="chat-search-close"
            onClick={closeSearch}
          >
            ×
          </button>
        </div>
      )}

      {metaError && (
        <div className="fetch-error-banner" role="alert" data-testid="chat-meta-error">
          <span>Some session details failed to load.</span>
          <button type="button" onClick={() => setMetaRetryNonce((n) => n + 1)}>
            Retry
          </button>
        </div>
      )}

      {patchError && (
        <div className="fetch-error-banner" role="alert" data-testid="chat-patch-error">
          <span>{patchError}</span>
          <button type="button" onClick={() => setPatchError(null)}>
            Dismiss
          </button>
        </div>
      )}

      {!sessionDetail?.is_worker &&
        !sessionDetail?.repeating_task_id &&
        contextTokens >= ctxPromptDismissedUntil && (
          <div className="chat-context-banner" role="status" data-testid="chat-context-prompt">
            <span className="chat-context-banner-text">
              This conversation is using {Math.round(contextTokens / 1000)}k tokens of context.
              Compact it, clear it, or keep going at higher cost.
            </span>
            <div className="chat-context-banner-actions">
              <button
                type="button"
                className="btn-primary btn-sm"
                data-testid="chat-context-compact"
                onClick={() => {
                  dismissCtxPrompt()
                  handleCompact()
                }}
              >
                Compact
              </button>
              <button
                type="button"
                className="btn-secondary btn-sm"
                data-testid="chat-context-clear"
                onClick={() => {
                  dismissCtxPrompt()
                  handleClear()
                }}
              >
                Clear
              </button>
              <button
                type="button"
                className="btn-secondary btn-sm"
                data-testid="chat-context-continue"
                onClick={dismissCtxPrompt}
              >
                Continue
              </button>
            </div>
          </div>
        )}

      <TodoPanel todos={todos} />

      {bgPanel.open && bgPanel.tasks.length > 0 && (
        <BackgroundTasksPanel
          tasks={bgPanel.tasks}
          selectedId={bgPanel.selectedId}
          onSelect={bgPanel.setSelectedId}
          onClose={() => bgPanel.setOpen(false)}
        />
      )}

      <div
        className="chat-messages"
        ref={scrollRef}
        onScroll={handleScroll}
        role="region"
        aria-label="Conversation"
      >
        {/* "Load older" button: shown at the top once the initial
            fetch returned a full page (more history likely exists)
            and hidden once a short page proves the user has reached
            the start of the conversation. The store debounces with
            `loadingOlderEvents` so a rapid double-click loads at most
            one extra page. */}
        {displayItems.length > 0 && (
          <div className="chat-load-older">
            {/* The bar stays mounted (same height) once history is
                exhausted: removing it would shift every row up and the
                virtualizer's scroll margin would lag one render. */}
            {!hasMoreOlderEvents ? (
              <span className="chat-load-older-start" data-testid="chat-history-start">
                Start of conversation
              </span>
            ) : olderEventsError ? (
              <span
                className="chat-load-older-error"
                role="alert"
                data-testid="chat-load-older-error"
              >
                Couldn’t load older messages.
                <button
                  className="chat-load-older-btn"
                  data-testid="chat-load-older-retry"
                  onClick={handleLoadOlder}
                  disabled={loadingOlderEvents}
                >
                  Retry
                </button>
              </span>
            ) : (
              <button
                className="chat-load-older-btn"
                data-testid="chat-load-older"
                onClick={handleLoadOlder}
                disabled={loadingOlderEvents}
              >
                {loadingOlderEvents ? 'Loading…' : 'Load older messages'}
              </button>
            )}
          </div>
        )}
        {streamDeniedReason && (
          <div className="chat-stream-denied" data-testid="chat-stream-denied" role="alert">
            <span className="chat-stream-denied-title">Live updates unavailable</span>
            <span className="chat-stream-denied-reason">{streamDeniedReason}</span>
            <span className="chat-stream-denied-hint">
              Messages you send still run — reload to see the replies.
            </span>
            <button
              type="button"
              className="chat-stream-denied-reload"
              onClick={() => window.location.reload()}
            >
              Reload
            </button>
          </div>
        )}
        {/* Starter prompts only while nothing has been sent: an optimistic
            bubble already counts as a message. A sealed run has no composer. */}
        {displayItems.length === 0 && pendingUserMessages.length === 0 && (
          <div className="chat-empty">
            {sealed ? (
              'No messages yet.'
            ) : (
              <StarterPrompts onPick={(prompt) => composerRef.current?.fill(prompt)} />
            )}
          </div>
        )}
        <div
          ref={listWrapRef}
          className="chat-virtual"
          style={{ height: virtualTotal }}
          data-testid="chat-virtual"
        >
          {rowVirtualizer.getVirtualItems().map((vi) => {
            const item = displayItems[vi.index]
            return (
              <div
                key={item.key}
                data-index={vi.index}
                ref={rowVirtualizer.measureElement}
                className={`chat-vrow${
                  searchOpen && searchMatches[activeMatch] === vi.index ? ' chat-vrow-match' : ''
                }`}
                style={{
                  transform: `translateY(${vi.start - rowVirtualizer.options.scrollMargin}px)`,
                }}
              >
                <ChatRow
                  item={item}
                  sessionId={sessionId}
                  costTable={costTable}
                  onAnswerQuestion={answerQuestion}
                />
              </div>
            )
          })}
        </div>
        {/* Optimistic user bubbles — rendered immediately on Send so the
            chat doesn't appear to swallow the message during the WS
            round-trip (especially noticeable for queued turns). The
            matching real `user` event clears the pending entry on
            arrival; see `clearMatchingPending` in store/sessions.ts.
            With the stream refused no such event will ever arrive, so the
            bubble says that instead of animating "Sending..." forever. */}
        {pendingUserMessages.map((p) => (
          <div key={p.tempId} className="chat-row chat-row-user">
            <div
              className={`chat-bubble chat-bubble-user ${
                streamDeniedReason ? 'chat-bubble-undelivered' : 'chat-bubble-pending'
              }`}
            >
              {p.text}
              <MessageAttachments sessionId={sessionId} attachments={p.attachments} />
              <div className="chat-time chat-time-user" data-testid="chat-pending-status">
                {streamDeniedReason
                  ? 'Sent — reply not shown live'
                  : queuedTexts.has(p.text)
                    ? 'Queued'
                    : 'Sending...'}
              </div>
            </div>
          </div>
        ))}
        {queuedMessages.map((q) => (
          <div key={q.id} className="chat-row chat-row-system">
            <div className="chat-queued-chip" data-testid="chat-queued-chip" title={q.text}>
              <span className="chat-queued-dot" aria-hidden="true" />
              <span className="chat-queued-text">{q.text}</span>
              <span className="chat-queued-hint">
                {limitParked
                  ? 'Queued — sends when the usage limit resets'
                  : 'Queued — sends when the agent finishes'}
              </span>
              {!limitParked && (
                <button
                  type="button"
                  className="chat-queued-send"
                  data-testid="chat-queued-force"
                  title="Send now — interrupts what the agent is working on"
                  onClick={() => forceQueuedMessage(q.id)}
                >
                  Send now
                </button>
              )}
              <button
                type="button"
                className="chat-queued-remove"
                data-testid="chat-queued-remove"
                aria-label="Remove queued message"
                title="Remove from queue"
                onClick={() => removeQueuedMessage(q.id)}
              >
                ×
              </button>
            </div>
          </div>
        ))}
        {heldItems.length > 0 && (
          <div className="chat-row chat-row-system">
            <div
              className="chat-queued-chip chat-held-chip"
              data-testid="chat-held-chip"
              title={heldItems.map((h) => `${h.source_name}: ${h.text}`).join('\n\n')}
            >
              <span className="chat-queued-dot" aria-hidden="true" />
              <span className="chat-queued-text">
                {heldItems.length === 1
                  ? `1 message held from ${heldItems[0].source_name}`
                  : `${heldItems.length} messages held from ${heldSources}`}
              </span>
              <span className="chat-queued-hint">
                Focus mode — delivered when you pause, so they don&apos;t interrupt this
                conversation
              </span>
              <button
                type="button"
                className="chat-queued-send"
                data-testid="chat-held-release"
                title="Deliver the held messages now, as their own turn"
                onClick={releaseHeld}
              >
                Show now
              </button>
            </div>
          </div>
        )}
        {/* Thinking indicator + inline Interrupt — shown at the end of the
            message log when the agent is working. Combining them keeps the
            "stop the agent" affordance attached to the activity it's
            stopping, instead of a floating toolbar pinned above the input. */}
        {showThinking && (
          <div className="chat-row chat-row-system">
            {stalled ? (
              // Nothing has arrived for STALL_MS. Say so instead of animating
              // dots forever, and give the two moves that actually help:
              // re-fetch (a dropped WS frame) or terminate the dead process.
              <div
                className="chat-thinking chat-thinking-stalled"
                role="status"
                data-testid="chat-stall"
              >
                <span className="chat-stall-dot" aria-hidden="true" />
                <span>No response — the agent may have stopped</span>
                {workingSince > 0 && <ElapsedSince since={workingSince} />}
                <button
                  className="chat-thinking-interrupt"
                  type="button"
                  onClick={() => void fetchEvents(sessionId)}
                  title="Re-fetch this session's events in case an update was missed"
                  data-testid="chat-stall-retry"
                >
                  Retry
                </button>
                <button
                  className="chat-thinking-interrupt"
                  type="button"
                  onClick={handleTerminateAgent}
                  title="Kill the agent process; the next message starts a fresh one"
                  data-testid="chat-stall-terminate"
                >
                  Terminate
                </button>
              </div>
            ) : (
              <div className="chat-thinking">
                <div className="chat-thinking-dots">
                  <span />
                  <span />
                  <span />
                </div>
                <span>{workingLabel}</span>
                {liveThinkingLine && (
                  <span className="chat-thinking-live" title={liveThinkingLine}>
                    {liveThinkingLine}
                  </span>
                )}
                {workingSince > 0 && <ElapsedSince since={workingSince} />}
                <button
                  className="chat-thinking-interrupt"
                  onClick={() => void handleInterrupt()}
                  type="button"
                  disabled={interrupting}
                  aria-busy={interrupting || undefined}
                  aria-label={`${interruptAffordance.label} agent`}
                  title={interruptAffordance.title}
                >
                  {interrupting ? 'Stopping…' : interruptAffordance.label}
                </button>
              </div>
            )}
          </div>
        )}
        {/* Jump-to-latest: sticky inside the scroller so it rides the
            bottom edge of the viewport while the user reads older rows.
            Rendered only when new content actually arrived below, so it
            never occupies space when the view is following the stream. */}
        {scrolledUp && newBelow && (
          <button
            type="button"
            className="chat-jump-latest"
            data-testid="chat-jump-latest"
            onClick={jumpToLatest}
          >
            <span aria-hidden="true">↓</span> New messages
          </button>
        )}
      </div>

      {/* `key` forces a fresh InputBar per session — drafts and any
          pending attachments belong to the session that started them
          and shouldn't bleed across switches. */}
      {sealed ? (
        <div className="chat-sealed-banner" role="status" data-testid="chat-sealed-banner">
          <strong>Sealed</strong> — this run is finished. Start a new session to continue.
          {sessionDetail?.sealed_reason && (
            <span className="chat-sealed-reason">
              {SEALED_REASONS[sessionDetail.sealed_reason] ?? sessionDetail.sealed_reason}
            </span>
          )}
        </div>
      ) : (
        <InputBar
          key={sessionId}
          sessionId={sessionId}
          composerRef={composerRef}
          agentWorking={agentWorking}
          handoverActive={!!sessionDetail?.handover_to_model}
          attachDisabledReason={attachDisabledReason}
          onSealed={() => setMetaRetryNonce((n) => n + 1)}
        />
      )}
      {showQuestionModal && openQuestion && (
        <QuestionModal
          sessionId={sessionId}
          questionId={openQuestion.questionId}
          requestId={openQuestion.requestId}
          questions={openQuestion.questions}
          onHide={hideQuestionModal}
        />
      )}
      {pendingModelSwitch !== null && (
        <ModelSwitchDialog
          targetLabel={modelDisplayName(pendingModelSwitch)}
          switchMode={switchMode}
          setSwitchMode={setSwitchMode}
          switchBusy={switchBusy}
          switchError={switchError}
          isWorker={!!sessionDetail?.is_worker}
          recoveryPreview={recoveryPreview}
          recoveryPreviewError={recoveryPreviewError}
          onConfirm={() => void runModelSwitch()}
          onCancel={closeSwitchDialog}
        />
      )}
      {confirmAction && (
        <ConfirmDialog
          title={confirmAction.title}
          message={confirmAction.message}
          confirmLabel={confirmAction.confirmLabel ?? 'Confirm'}
          cancelLabel="Cancel"
          danger
          testId={confirmAction.testId}
          error={confirmError}
          busy={confirmBusy}
          onConfirm={() => void runConfirm()}
          onCancel={() => {
            if (confirmBusy) return
            setConfirmAction(null)
            setConfirmError(null)
          }}
        >
          {confirmAction.compactModelPicker && renderCompactModelPicker()}
        </ConfirmDialog>
      )}
      {renameOpen && (
        <RenameModal
          title="Rename session"
          label="Session name"
          initialValue={sessionDetail?.name ?? ''}
          onSubmit={submitRename}
          onClose={() => setRenameOpen(false)}
        />
      )}
      {memoryOpen && (
        <SessionMemoryModal sessionId={sessionId} onClose={() => setMemoryOpen(false)} />
      )}
      {skillsOpen && (
        <SessionSkillsModal sessionId={sessionId} onClose={() => setSkillsOpen(false)} />
      )}
    </div>
  )
}

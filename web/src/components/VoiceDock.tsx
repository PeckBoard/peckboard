import { useEffect, useMemo, useRef, useState } from 'react'
import { authedFetch } from '../store/auth'
import { useVoiceStore } from '../store/voice'
import { foldVoiceTranscript, type RelayQuestionRef, type VoiceTranscriptItem } from '../voice/text'
import { VOICE_STATUS_LABEL } from '../voice/statusLabel'
import { MenuButton, type MenuItem } from './Dropdown'
import VoiceActionCard from './VoiceActionCard'
import LinkPreviews from './LinkPreview'
import KokoroStatusNotice from './KokoroStatusNotice'
import { SNOOZE_CHOICES, snoozeQuestion } from './assistant/snooze'

/** Shown wherever the mic can't be used, as text: a touch screen has no
 *  hover to read a tooltip with. */
export const NO_VOICE_INPUT = "Voice input isn't available in this browser — you can still type."

function MicIcon({ size = 18 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
    >
      <rect x="9" y="3" width="6" height="11" rx="3" />
      <path d="M5 11a7 7 0 0 0 14 0M12 18v3M8 21h8" />
    </svg>
  )
}

/**
 * The "Listen" trigger: a rail button (rendered inside the navigation
 * rail's bottom cluster, next to the connection dot and the user avatar).
 * It lives in the rail rather than floating over the page so it can never
 * sit on top of the composer's Send button, a queued-message chip, or a
 * failed-send Retry — anything fixed to the bottom-right corner collides
 * with those. Away from the Assistant page it starts the conversation
 * (inside the click, which unlocks the mic and speech) and opens the page;
 * on the page it starts / ends the conversation.
 */
export function VoiceListenButton({
  onAssistantPage,
  onOpenAssistant,
}: {
  onAssistantPage: boolean
  onOpenAssistant: () => void
}) {
  const supported = useVoiceStore((s) => s.recognitionSupported)
  const panelOpen = useVoiceStore((s) => s.panelOpen)
  const status = useVoiceStore((s) => s.status)
  const openPanel = useVoiceStore((s) => s.openPanel)
  const closePanel = useVoiceStore((s) => s.closePanel)

  const title = supported
    ? onAssistantPage && panelOpen
      ? 'End the conversation'
      : 'Assistant'
    : `Assistant. ${NO_VOICE_INPUT}`

  return (
    <button
      type="button"
      className={`rail-btn voice-rail-btn${onAssistantPage ? ' active' : ''}`}
      data-testid="voice-fab"
      data-status={status}
      title={title}
      aria-label="Listen"
      aria-pressed={panelOpen}
      onClick={() => {
        if (!onAssistantPage) {
          if (!panelOpen) void openPanel()
          onOpenAssistant()
        } else if (panelOpen) closePanel()
        else void openPanel()
      }}
    >
      <MicIcon />
      {status !== 'idle' && <span className="rail-btn-dot voice-rail-dot" aria-hidden />}
    </button>
  )
}
/** "Ask me later" on a relayed question: the Assistant raises it again
 *  after the chosen delay (a one-off Assistant task), and it leaves the
 *  held queue if it is still waiting there. */
function AskLaterButton({ questions }: { questions: RelayQuestionRef[] }) {
  const [note, setNote] = useState<string | null>(null)
  const choices = (q: RelayQuestionRef): MenuItem[] =>
    SNOOZE_CHOICES.map((c) => ({
      label: c.label,
      testId: `voice-ask-later-${c.minutes}`,
      onSelect: () =>
        void snoozeQuestion(q.sessionId, q.questionId, c.minutes).then((err) =>
          setNote(
            err ??
              `Okay — I'll ask again ${c.minutes < 60 ? `in ${c.minutes} minutes` : 'in an hour'}.`,
          ),
        ),
    }))
  const items: MenuItem[] =
    questions.length === 1
      ? choices(questions[0])
      : questions.map((q, i) => ({ label: `Question ${i + 1}`, submenu: choices(q) }))
  return (
    <span className="voice-ask-later">
      <MenuButton
        items={items}
        ariaLabel="Ask me later"
        triggerClassName="voice-ask-later-button"
        testId="voice-ask-later"
        align="left"
      >
        Ask me later
      </MenuButton>
      {note && (
        <span className="voice-ask-later-note" role="status">
          {note}
        </span>
      )}
    </span>
  )
}
/** "Retry now" on a turn waiting for a usage limit to reset — for a limit
 *  the user knows is over already. A 409 only means nothing waits any more. */
function LimitRetryButton({ sessionId }: { sessionId: string }) {
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const retry = async () => {
    setBusy(true)
    setError(null)
    try {
      const res = await authedFetch(`/api/sessions/${sessionId}/retry-limit`, { method: 'POST' })
      if (!res.ok && res.status !== 409) {
        const body = (await res.json().catch(() => null)) as { error?: string } | null
        setError(body?.error ?? `Couldn't retry (${res.status}).`)
      }
    } catch {
      setError("Couldn't reach the server to retry.")
    } finally {
      setBusy(false)
    }
  }
  return (
    <span className="voice-ask-later">
      <button
        type="button"
        className="voice-ask-later-button"
        data-testid="voice-limit-retry"
        disabled={busy}
        onClick={() => void retry()}
      >
        {busy ? 'Retrying…' : 'Retry now'}
      </button>
      {error && (
        <span className="voice-ask-later-note" role="alert">
          {error}
        </span>
      )}
    </span>
  )
}

/**
 * Assistant panel: the voice session's transcript, a status indicator, the
 * mic toggle, and a typed fallback. The speech loop itself lives in
 * `store/voice.ts`; this component only renders it. It is the Assistant
 * page's transcript drawer, and — with `onExpand` — the compact view of a
 * conversation still running after the user left that page. Unmounting it
 * never ends the conversation (App does, on sign-out).
 */
export default function VoiceDock({
  onExpand,
  inputTestId = 'voice-type-input',
}: { onExpand?: () => void; inputTestId?: string } = {}) {
  const supported = useVoiceStore((s) => s.recognitionSupported)
  const panelOpen = useVoiceStore((s) => s.panelOpen)
  const status = useVoiceStore((s) => s.status)
  // Who is being talked to; "Assistant" until the list has loaded.
  const assistantName = useVoiceStore(
    (s) => s.assistants.find((a) => a.id === s.assistantId)?.name ?? 'Assistant',
  )
  const micOn = useVoiceStore((s) => s.micOn)
  const interim = useVoiceStore((s) => s.interim)
  const heard = useVoiceStore((s) => s.heard)
  const turnUnfinished = useVoiceStore((s) => s.turnUnfinished)
  const events = useVoiceStore((s) => s.events)
  const pending = useVoiceStore((s) => s.pending)
  const error = useVoiceStore((s) => s.error)
  const notice = useVoiceStore((s) => s.notice)
  const sessionId = useVoiceStore((s) => s.sessionId)
  const actions = useVoiceStore((s) => s.actions)
  const closePanel = useVoiceStore((s) => s.closePanel)
  const toggleMic = useVoiceStore((s) => s.toggleMic)
  const stopSpeaking = useVoiceStore((s) => s.stopSpeaking)
  const sendText = useVoiceStore((s) => s.sendText)
  const clearError = useVoiceStore((s) => s.clearError)
  const unlockSpeech = useVoiceStore((s) => s.unlockSpeech)

  const [draft, setDraft] = useState('')
  const listRef = useRef<HTMLDivElement>(null)

  const transcript = useMemo<VoiceTranscriptItem[]>(() => {
    const folded = foldVoiceTranscript(events, assistantName)
    const extras: VoiceTranscriptItem[] = pending.map((p) => ({
      kind: 'user',
      key: p.tempId,
      text: p.text,
      ts: p.ts,
      pending: true,
    }))
    return [...folded, ...extras]
  }, [events, pending, assistantName])

  useEffect(() => {
    const el = listRef.current
    if (el) el.scrollTop = el.scrollHeight
  }, [transcript, interim, heard])

  const submitDraft = () => {
    const text = draft.trim()
    if (!text) return
    setDraft('')
    void sendText(text)
  }

  if (!panelOpen) return null

  return (
    <section
      className="voice-panel"
      data-testid="voice-panel"
      data-status={status}
      aria-label="Assistant"
      // Any click in the panel counts as the user gesture some browsers
      // need before they allow speech output.
      onPointerDown={unlockSpeech}
    >
      <header className="voice-panel-header">
        <h2 className="voice-panel-title" data-testid="voice-panel-title">
          {assistantName}
        </h2>
        <span
          className={`voice-status voice-status-${status}`}
          data-testid="voice-status"
          role="status"
        >
          <span className="voice-status-dot" aria-hidden />
          {VOICE_STATUS_LABEL[status]}
        </span>
        {onExpand && (
          <button
            type="button"
            className="voice-panel-close"
            data-testid="voice-expand"
            aria-label="Open the Assistant page"
            title="Open the Assistant page"
            onClick={onExpand}
          >
            ⤢
          </button>
        )}
        <button
          type="button"
          className="voice-panel-close"
          data-testid="voice-close"
          aria-label="Close Assistant"
          onClick={closePanel}
        >
          ×
        </button>
      </header>

      <div className="voice-transcript" ref={listRef} data-testid="voice-transcript">
        {transcript.length === 0 && !interim && !heard && (
          <p className="voice-transcript-empty">
            Just talk — the microphone stays on, and you can cut in while a reply is being read
            aloud. Updates from other sessions show up here as they arrive.
          </p>
        )}
        {transcript.map((it) => {
          if (it.kind === 'limit') {
            return (
              <div
                key={it.key}
                className="voice-line voice-line-status"
                data-testid="voice-line-limit"
                role="status"
              >
                {it.text}
                {it.active && sessionId && <LimitRetryButton sessionId={sessionId} />}
              </div>
            )
          }
          if (it.kind === 'status') {
            return (
              <div
                key={it.key}
                className="voice-line voice-line-status"
                data-testid="voice-line-status"
                role="status"
              >
                {it.text}
              </div>
            )
          }
          if (it.kind === 'relay') {
            return (
              <div
                key={it.key}
                className="voice-line voice-line-relay"
                data-testid="voice-line-relay"
              >
                {it.text}
                {it.questions.length > 0 && <AskLaterButton questions={it.questions} />}
                <LinkPreviews text={it.text} />
              </div>
            )
          }
          if (it.kind === 'assistant') {
            return (
              <div
                key={it.key}
                className={`voice-line voice-line-assistant${it.streaming ? ' streaming' : ''}`}
                data-testid="voice-line-assistant"
              >
                {it.text}
                <LinkPreviews text={it.text} />
              </div>
            )
          }
          return (
            <div
              key={it.key}
              className={`voice-line voice-line-user${it.pending ? ' pending' : ''}`}
              data-testid="voice-line-user"
            >
              {it.text}
              <LinkPreviews text={it.text} />
            </div>
          )
        })}
        {(heard || interim) && (
          <div
            className={`voice-line voice-line-user interim${turnUnfinished ? ' unfinished' : ''}`}
            data-testid="voice-interim"
            data-unfinished={turnUnfinished ? 'true' : undefined}
            title={turnUnfinished ? 'Waiting for you to finish the sentence' : undefined}
          >
            {[heard, interim].filter(Boolean).join(' ')}…
          </div>
        )}
      </div>

      {actions.map((a) => (
        <VoiceActionCard key={a.id} action={a} />
      ))}
      {error && (
        <div className="voice-error" role="alert" data-testid="voice-error">
          <span>{error}</span>
          <button type="button" className="voice-error-dismiss" onClick={clearError}>
            Dismiss
          </button>
        </div>
      )}
      {notice && (
        <div className="voice-notice" role="status" data-testid="voice-notice">
          {notice}
        </div>
      )}
      <KokoroStatusNotice />

      <div className="voice-controls">
        <button
          type="button"
          className={`voice-mic${micOn ? ' active' : ''}`}
          data-testid="voice-mic"
          aria-pressed={micOn}
          aria-label={micOn ? 'Mute microphone' : 'Start listening'}
          title={micOn ? 'Listening — just talk. Click to mute the microphone.' : 'Start listening'}
          disabled={!supported}
          onClick={toggleMic}
        >
          <MicIcon size={26} />
        </button>
        {!supported && (
          <span className="voice-mic-reason" data-testid="voice-mic-reason">
            {NO_VOICE_INPUT}
          </span>
        )}
        {(status === 'speaking' || status === 'thinking') && (
          <button
            type="button"
            className="voice-stop"
            data-testid="voice-stop"
            onClick={stopSpeaking}
          >
            Stop speaking
          </button>
        )}
      </div>

      <form
        className="voice-type-row"
        onSubmit={(e) => {
          e.preventDefault()
          submitDraft()
        }}
      >
        <input
          type="text"
          className="form-input voice-type-input"
          data-testid={inputTestId}
          placeholder="Or type instead…"
          aria-label="Type a message to the Assistant"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
        />
        <button
          type="submit"
          className="voice-type-send"
          data-testid="voice-type-send"
          disabled={draft.trim() === ''}
        >
          Send
        </button>
      </form>
    </section>
  )
}

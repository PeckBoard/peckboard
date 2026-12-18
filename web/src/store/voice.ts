import { create } from 'zustand'
import type { Event } from '../types/api'
import { authedFetch } from './auth'
import type { AssistantPreset } from './assistantPresets'
import type { DeleteOptions } from './assistantVersions'
import { useWsStore } from './ws'
import { useSessionsStore } from './sessions'
import {
  getSpeechEngine,
  isMacWebView,
  MIN_FINAL_CONFIDENCE,
  NO_RESPONSE,
  requestMicOnce,
  voiceLog,
  type HeardMeta,
} from '../voice/engine'
import {
  DEFAULT_KOKORO_VOICE,
  installKokoroEngine,
  isStudioVoice,
  isServerVoice,
  MAX_STUDIO_TEXT_CHARS,
  useKokoroDevicePrefs,
} from '../voice/kokoro'
import {
  serverMicVoicedWithin,
  serverSttProblem,
  wantsServerRecognition,
  STALLED,
  STT_UNAVAILABLE,
  useSpeechRecognitionPrefs,
} from '../voice/serverStt'
import {
  closeOpenHint,
  echoOverlap,
  endOfTurnDelay,
  END_OF_TURN_MS,
  END_OF_TURN_MIN_MS,
  END_OF_TURN_MAX_MS,
  hasOpenHint,
  INTERRUPT_MARKER,
  isRelayText,
  looksUnfinished,
  speechWords,
  spokenDecision,
  stripForSpeech,
  stripInterruptMarker,
  stripPronunciationHints,
  takeSpeakable,
  limitParkedText,
  turnFailure,
  turnFailureText,
  type TurnFailure,
} from '../voice/text'
import { spokenLimitReset } from '../utils/limitReset'
import {
  FILLER_DELAY_MS,
  pickFiller,
  playFiller,
  prepareFillers,
  startThinkingCue,
  stopThinkingCue,
  synthesizeClip,
  thinkingOutputReady,
  type FillerPlayback,
  type ThinkingOutput,
} from '../voice/thinking'
import { activityLine, type ActivityLine } from '../voice/activity'
import { mediaAudible, pauseAllMedia } from '../media/playback'
import { setActiveAssistantId } from '../voice/activeAssistant'
import { addressedAssistant, addressedEveryone } from '../voice/assistantName'
import {
  claimSpeakerFallback,
  speakerClipCount,
  speakerNotice,
  type SpeakerResult,
} from '../voice/speakerOutput'

/** How long a stream stalled inside a pronunciation hint is waited on
 *  before the tail is spoken anyway (with the hint's bare word). */
const OPEN_HINT_HOLD_MS = 6000
/** How often the always-on mic checks that something is actually listening. */
const RECOGNITION_SELF_HEAL_MS = 4000
/** Recognition sessions that fail in a row before the mic gives up and
 *  says why (each retry backs off), instead of flapping on and off. */
const MAX_RECOGNITION_FAILURES = 6

/** Per-browser voice preferences. localStorage, not the DB — they describe
 *  this browser's speech engine (its voices, its microphone language). */
export interface VoicePrefs {
  /** `SpeechSynthesisVoice.voiceURI`; `''` = browser default. */
  voiceURI: string
  rate: number
  pitch: number
  /** Recognition language (BCP-47); `''` = browser default. */
  lang: string
  /** Open the always-on microphone as soon as the voice panel opens. */
  autoListen: boolean
  /** Silence (ms) after a finished-sounding sentence before it is sent. */
  endOfTurnMs: number
  /** Longest pause (ms) waited out when the user stops mid-sentence. */
  maxPauseMs: number
  /** A soft looping cue plays while the reply is awaited. */
  thinkingCue: boolean
  /** A short spoken filler ("One sec.") when the reply is slow to start. */
  thinkingFiller: boolean
  /** During a long turn, say what the assistant is working on (from its
   *  tool calls: "Searching for …"). */
  thinkingUpdates: boolean
  /** Live captions under the Assistant page's orb. */
  captions: boolean
}

export const VOICE_PREFS_KEY = 'peckboard_voice_prefs'

const DEFAULT_PREFS: VoicePrefs = {
  voiceURI: DEFAULT_KOKORO_VOICE,
  rate: 1,
  pitch: 1,
  lang: '',
  autoListen: true,
  endOfTurnMs: END_OF_TURN_MS,
  maxPauseMs: 5000,
  thinkingCue: true,
  thinkingFiller: true,
  thinkingUpdates: true,
  captions: true,
}

function loadPrefs(): VoicePrefs {
  try {
    const raw = localStorage.getItem(VOICE_PREFS_KEY)
    if (!raw) return DEFAULT_PREFS
    const parsed = JSON.parse(raw) as Partial<VoicePrefs>
    return {
      voiceURI: typeof parsed.voiceURI === 'string' ? parsed.voiceURI : DEFAULT_PREFS.voiceURI,
      rate: clamp(Number(parsed.rate), 0.5, 2, DEFAULT_PREFS.rate),
      pitch: clamp(Number(parsed.pitch), 0, 2, DEFAULT_PREFS.pitch),
      lang: typeof parsed.lang === 'string' ? parsed.lang : DEFAULT_PREFS.lang,
      autoListen:
        typeof parsed.autoListen === 'boolean' ? parsed.autoListen : DEFAULT_PREFS.autoListen,
      endOfTurnMs: clamp(
        Number(parsed.endOfTurnMs),
        END_OF_TURN_MIN_MS,
        END_OF_TURN_MAX_MS,
        DEFAULT_PREFS.endOfTurnMs,
      ),
      maxPauseMs: clamp(Number(parsed.maxPauseMs), 2000, 10000, DEFAULT_PREFS.maxPauseMs),
      thinkingCue:
        typeof parsed.thinkingCue === 'boolean' ? parsed.thinkingCue : DEFAULT_PREFS.thinkingCue,
      thinkingFiller:
        typeof parsed.thinkingFiller === 'boolean'
          ? parsed.thinkingFiller
          : DEFAULT_PREFS.thinkingFiller,
      thinkingUpdates:
        typeof parsed.thinkingUpdates === 'boolean'
          ? parsed.thinkingUpdates
          : DEFAULT_PREFS.thinkingUpdates,
      captions: typeof parsed.captions === 'boolean' ? parsed.captions : DEFAULT_PREFS.captions,
    }
  } catch {
    return DEFAULT_PREFS
  }
}

function clamp(n: number, lo: number, hi: number, fallback: number): number {
  if (!Number.isFinite(n)) return fallback
  return Math.min(hi, Math.max(lo, n))
}

function savePrefs(prefs: VoicePrefs) {
  try {
    localStorage.setItem(VOICE_PREFS_KEY, JSON.stringify(prefs))
  } catch {
    /* storage unavailable — in-memory only */
  }
}

export type VoiceStatus = 'idle' | 'listening' | 'thinking' | 'speaking'

export interface PendingUtterance {
  tempId: string
  text: string
  ts: number
}

interface VoiceSessionInfo {
  session_id: string
  model: string
  assistant_id: string
}

/** One named assistant (`GET /api/assistants`). */
export interface AssistantInfo {
  id: string
  name: string
  /** Its role and instructions; may be empty. */
  job: string
  /** TTS voice id; `null` = this browser's chosen voice. */
  voice: string | null
  /** Durable assistant rate; absent only when connected to an older server. */
  speech_rate?: number
  color: string | null
  icon: string | null
  template: string | null
  /** Said near a network speaker with its microphone on, wakes this
   *  assistant there; `null`/absent = speakers never wake it. */
  wake_phrase?: string | null
  /** `null` until the assistant was first opened. */
  session_id: string | null
  is_default: boolean
  position: number
  model: string | null
  /** Updates held for it: a scheduled task that came due, a hand-off,
   *  news from a session it started. */
  waiting: number
  /** The first few of them, in queue order: what each is, and who it is
   *  from (`null` for a scheduled task). Absent on an older server. */
  waiting_items?: { summary: string; from: string | null }[]
  /** Scheduled tasks that belong to it (absent on an older server). */
  scheduled_tasks?: number
  /** Its agent is running a turn right now. */
  working: boolean
  /** A newer version of the preset it came from, as last seen. */
  update_available?: string | null
}

/** A ready-made assistant in the "Add assistant" gallery: the built-ins
 *  first, then this install's presets (`store/assistantPresets.ts`). Every
 *  gallery entry is installed, so its job is always there. The preset fields
 *  are optional: an older server sends built-ins without them. */
export interface AssistantTemplate extends Partial<
  Omit<AssistantPreset, 'id' | 'title' | 'summary' | 'name' | 'job' | 'icon' | 'color'>
> {
  id: string
  title: string
  summary: string
  name: string
  job: string
  icon: string
  color: string
}

/** What the add / edit dialog sends. */
export interface AssistantDraft {
  name: string
  job: string
  voice: string | null
  speech_rate: number
  color: string | null
  template?: string | null
  /** The preset the form was filled from, so later versions are offered. */
  /** `null` clears it. Sent only when it changed. */
  wake_phrase?: string | null
  from_preset?: { source_id: string | null; name: string; version: string | null }
  is_default?: boolean
}

/** Why an assistant could not be saved. `code` is the server's reason
 *  (`name_taken`, `reserved_name`, `invalid`, `limit_reached`, `is_default`),
 *  `null` when it gave none or could not be reached. */
export interface AssistantSaveError {
  message: string
  code: string | null
}
/** A gated tool call parked server-side until the user confirms it. */
export interface VoiceAction {
  id: string
  session_id: string
  tool: string
  summary: string
  created_at: string
  expires_at: string
}

interface VoiceState {
  prefs: VoicePrefs
  setPrefs: (patch: Partial<VoicePrefs>) => void
  /** Whether this browser can do speech recognition at all. */
  recognitionSupported: boolean
  panelOpen: boolean
  sessionId: string | null
  model: string | null
  /** Every assistant, in display order; empty until `loadAssistants`. */
  assistants: AssistantInfo[]
  assistantTemplates: AssistantTemplate[]
  maxAssistants: number
  /** The assistant being talked to; `null` until the first session call
   *  says which one is the default. */
  assistantId: string | null
  loadAssistants: () => Promise<void>
  /** Talk to another assistant: its own conversation, voice and model.
   *  Resolves to `false` when that did not happen — the switch failed (the
   *  page is back on the previous assistant and `error` says why) or a
   *  newer switch replaced it. A caller that sends right after must not
   *  send on `false`. */
  switchAssistant: (id: string, opts?: { speakFromSeq?: number }) => Promise<boolean>
  /** Create (`id` null) or change an assistant. Resolves to what went
   *  wrong, or `null`. An assistant that was created but whose conversation
   *  could not be opened yet resolves to `null` and says so in `notice`. */
  saveAssistant: (id: string | null, draft: AssistantDraft) => Promise<AssistantSaveError | null>
  /** Delete an assistant and its conversation. Error message, or `null`.
   *  On success `notice` says which scheduled tasks and waiting updates moved
   *  to the default assistant, when any did. */
  deleteAssistant: (id: string, options?: DeleteOptions) => Promise<string | null>
  /** Room mode: every assistant is in the conversation. Whoever starts to
   *  answer (a scheduled task, a hand-off) takes the floor once it is free,
   *  and "everyone, …" asks each assistant in turn. Per browser. */
  roomMode: boolean
  setRoomMode: (on: boolean) => void
  /** What the assistant is doing. `listening` = mic open and nothing else
   *  going on; the mic also stays open while thinking / speaking (see
   *  `micOn`), so the user can barge in. */
  status: VoiceStatus
  /** The always-on microphone is enabled (the user hasn't muted it). */
  micOn: boolean
  /** Partial hypothesis while the user is still talking. */
  interim: string
  /** The chunk being read aloud right now (hints stripped), set when its
   *  audio starts and cleared when it ends — the Assistant page's live
   *  captions. */
  speakingText: string
  /** Final phrases heard but not yet sent (the utterance in progress). */
  heard: string
  /** `heard` looks cut off mid-sentence: waiting longer for the rest. */
  turnUnfinished: boolean
  /** Raw events of the voice session, sorted by seq. The panel folds them
   *  into transcript lines (see `foldVoiceTranscript`). */
  events: Event[]
  pending: PendingUtterance[]
  /** Something went wrong. Stays until dismissed or replaced. */
  error: string | null
  /** Information, not a failure ("Now talking to Nova."). Clears itself
   *  after a few seconds, or on the next send. */
  notice: string | null
  /** The "everyone" round in progress: who is being asked right now. */
  round: { index: number; total: number; name: string } | null
  /** The conversation could not be opened: there is no model to show. */
  sessionFailed: boolean
  openPanel: () => Promise<void>
  closePanel: () => void
  /** Get-or-create the user's voice session; with `model`, also switch it. */
  ensureSession: (model?: string) => Promise<VoiceSessionInfo | null>
  setModel: (model: string) => Promise<void>
  /** Mic button: mute / unmute the always-on microphone. */
  toggleMic: () => void
  /** Silence the rest of the current reply (the turn keeps running). */
  stopSpeaking: () => void
  /** Send an utterance (spoken or typed) to the voice session. */
  /** `source` is stored on the user event: `voice-mic` for recognized
   *  speech, `voice-typed` for the typed fallback. */
  sendText: (text: string, source?: 'voice-mic' | 'voice-typed') => Promise<void>
  /** Speak a sample sentence with the current prefs. */
  testVoice: () => void
  clearError: () => void
  clearNotice: () => void
  /** Gated tool calls the assistant parked for this user's confirmation
   *  (`/api/voice/actions`), oldest first. */
  actions: VoiceAction[]
  refreshActions: () => Promise<void>
  /** Press Confirm / Cancel; resolves to an error message, or `null`. */
  confirmAction: (id: string) => Promise<string | null>
  cancelAction: (id: string) => Promise<string | null>
  /** Call from a user gesture: lets browsers that gate audio play replies. */
  unlockSpeech: () => void
}

// ── Room mode ─────────────────────────────────────────────────────────────
/** Whether room mode is on, per browser (it is about this device's
 *  speakers and microphone, like the other voice prefs). */
const ROOM_MODE_KEY = 'peckboard_voice_room'
function loadRoomMode(): boolean {
  try {
    return localStorage.getItem(ROOM_MODE_KEY) === '1'
  } catch {
    return false
  }
}
/** Most assistants asked in one "everyone" round: each is a model call. */
const MAX_ROOM_ASSISTANTS = 4
// ── Loop internals (module-level; not reactive state) ──────────────────────
installKokoroEngine()
const engine = () => getSpeechEngine()

// Speech output.
/** Chunks waiting to be spoken. */
let speakQueue: string[] = []
let speakQueueHead = 0
const queuedSpeechCount = () => speakQueue.length - speakQueueHead
const takeNextSpeech = () => {
  const next = speakQueue[speakQueueHead]
  if (next === undefined) {
    speakQueue = []
    speakQueueHead = 0
  } else {
    speakQueueHead += 1
  }
  return next
}
/** Streamed text not yet cut into a speakable chunk. */
let speakBuffer = ''
/** Speech-server voices speak a reply as two clips: its first sentence at
 *  once, then everything after it merged into one clip (sent at the turn's
 *  end, before a tool call, or when the speech server's per-request cap
 *  `MAX_STUDIO_TEXT_CHARS` would be exceeded) — one
 *  continuous take instead of a seam per sentence. */
let mergeBuffer = ''
/** This turn's first sentence has been queued. */
let turnFirstQueued = false
let speakingNow = false
/** Text of the utterance being spoken right now. */
let currentUtterance: string | null = null
/** Bumped by cancel so an in-flight utterance's onEnd is ignored. */
let speakGen = 0
/** Speaks a stalled tail of `speakBuffer` once the stream pauses. */
let flushTimer: ReturnType<typeof setTimeout> | null = null
/** A speech-output failure was already reported this panel session. */
let speakErrorShown = false
/** Recently spoken text, kept briefly so the mic hearing our own voice
 *  (speaker → microphone) isn't taken for the user talking. */
let echoPool: { text: string; until: number }[] = []

// The voice session's turn.
let agentRunning = false
/** The user sent something and no reply has finished yet. */
let awaitingReply = false
/** Barge-in / Stop speaking: say nothing more of the current turn. */
let muteTurn = false
/** Pending interrupt of the running turn; a send waits for it. */
let interruptInFlight: Promise<void> | null = null
/** The user talked over audible speech during the utterance being captured:
 *  its final result is a barge-in even if the rest of the reply is held. */
let userOverSpeech = false
/** The next utterance sent interrupted the assistant (barge-in / Stop). */
let interruptPending = false
/** Fires when a sent utterance never got an `agent-start`. */
let noAnswerTimer: ReturnType<typeof setTimeout> | null = null
/** Why the last sent utterance got no answer; `null` while it still may. */
let turnFailed: string | null = null
/** A usage-limit stop waiting briefly for its `limit-parked` event, which
 *  knows the reset time, before it is said aloud without one. */
let limitStopTimer: ReturnType<typeof setTimeout> | null = null
/** The usage limit of the current stop was already said aloud. */
let limitSpoken = false
/** The usage-limit message on screen, so `limit-resumed` can take it down. */
let limitErrorShown: string | null = null
/** Clears `notice`. */
let noticeTimer: ReturnType<typeof setTimeout> | null = null
/** A sent utterance with no `agent-start` after this long has no answer
 *  coming: the status leaves "Thinking" and the page says so. */
const NO_ANSWER_MS = 30_000
/** How long a notice stays up. */
const NOTICE_MS = 8000
/** How long a usage-limit stop waits for its `limit-parked` event. */
const LIMIT_PARKED_WAIT_MS = 2000

// Always-on recognition.
let micWanted = false
let recActive = false
let recStartedAt = 0
let restartFailures = 0
let restartTimer: ReturnType<typeof setTimeout> | null = null

// The user's utterance being captured.
/** Final phrases heard since the last send, waiting for end of speech. */
let utteranceParts: string[] = []
/** Sends `utteranceParts` once the end-of-turn silence elapses. */
let sendTimer: ReturnType<typeof setTimeout> | null = null
/** Re-reports "speaking" while a paused utterance waits to be sent. */
let keepaliveTimer: ReturnType<typeof setInterval> | null = null
/** Last time the user (not our echo) was heard. */
let lastHeardAt = 0
let lastSpeakingReport = 0
/** A lone word heard over the assistant, held until more speech shows it
 *  was the user starting to talk (see `LONE_ATTACH_MS`). */
let heldLone: { text: string; at: number } | null = null
/** Re-checks speech held back while the user talks. */
let holdTimer: ReturnType<typeof setTimeout> | null = null
/** The server was told the assistant is being read aloud. */
let ttsReported = false

// Thinking feedback (see `voice/thinking.ts`).
/** Says a filler if no reply audio has started by then. */
let fillerTimer: ReturnType<typeof setTimeout> | null = null
/** The filler playing right now. */
let fillerNow: FillerPlayback | null = null
/** This turn already had its filler. */
let fillerUsed = false

// Activity updates (see `voice/activity.ts`).
/** No line sooner than this after the send. */
const ACTIVITY_MIN_WAIT_MS = FILLER_DELAY_MS
/** Quiet time needed after any of the assistant's audio before a line. */
const ACTIVITY_GAP_MS = 8000
/** Re-check while something is audible. */
const ACTIVITY_RECHECK_MS = 1000
const ACTIVITY_MAX_PER_TURN = 3
/** The newest line not said yet (a later tool call replaces it). */
let activityPending: ActivityLine | null = null
let activityTimer: ReturnType<typeof setTimeout> | null = null
/** A line is being synthesized: the filler stands aside for it. */
let activitySynthesizing = false
/** Bumped when the turn's updates stop: drops a line still synthesizing. */
let activityGen = 0
let activityCount = 0
/** Kinds already said this turn ("web", "files", …): each once. */
let activityKinds = new Set<string>()
let turnSentAt = 0
/** When the assistant's audio (reply, filler, line) last ended this turn. */
let lastAudibleAt = 0

// Live stream plumbing.
let liveListener: ((ev: Event) => void) | null = null
let historyRequestId = 0
/** History has loaded; until then live events are held in `heldEvents`. */
let historyReady = false
let heldEvents: Event[] = []

// Which assistant is being talked to.
/** Bumped by every assistant switch, and again when a failed one is undone:
 *  a session answer that was asked for under an older number is dropped. */
let switchGen = 0
/** The switch in flight. While it is set there is no conversation to post
 *  to (`sessionId` is null) and the floor is not free. */
let switchPromise: Promise<boolean> | null = null
/** The session the panel's live-stream subscription is on — at most one. */
let activeSub: string | null = null
/** The last roster load failed (so the error is shown once, not per poll). */
let rosterLoadFailed = false
const ROSTER_ERROR = "Couldn't load your assistants."
/** Events at or below this seq were already there when the panel opened
 *  (history, or a WS resume replaying them) — shown, never spoken. */
let speakAfterSeq = Number.MAX_SAFE_INTEGER
/** Seqs of events that already drove the speech loop this panel session. */
let spokenSeqs = new Set<number>()

/** How long after an utterance ends the mic may still deliver it back. */
const ECHO_TAIL_MS = 1500
/** Words the user must say over the assistant before it yields. */
const BARGE_IN_WORDS = 2
/** Share of heard words found in what we just said that marks it as echo. */
const ECHO_OVERLAP = 0.6
/** A partial hypothesis only interrupts the assistant with this many words
 *  and at most this echo overlap; anything weaker waits for the final. */
const INTERIM_BARGE_IN_WORDS = 3
const INTERIM_BARGE_IN_OVERLAP = 0.34
/** While a paused utterance waits to be sent, re-report "speaking" this
 *  often so the server's relay hold (6s TTL) doesn't lapse. */
const SPEAKING_KEEPALIVE_MS = 3000
/** Minimum gap between "speaking" activity reports to the server. */
const SPEAKING_REPORT_MS = 1000
/** A hypothesis with no update for this long no longer holds speech. */
const STALE_INTERIM_MS = 8000
/** Speech-level mic sound this recent means the user is still talking. */
const VOICE_HOLD_MS = 600
/** How often a held end of turn checks the microphone again. */
const VOICE_HOLD_RECHECK_MS = 300
/** Longest an end of turn waits on mic sound alone (noisy rooms). */
const VOICE_HOLD_MAX_MS = 8000
/** "Panel visible" heartbeat period; the server's watched window is 75s. */
const PRESENCE_INTERVAL_MS = 30_000
/** A lone word held over the assistant's voice joins the utterance if more
 *  speech follows within this long; otherwise it was noise. */
const LONE_ATTACH_MS = 4000
/** After playback, a hypothesis with this many words we didn't just say is
 *  the user, however many of our words it shares. */
const TAIL_NOVEL_WORDS = 2

function mergeEvents(existing: Event[], incoming: Event[]): Event[] {
  const bySeq = new Map<number, Event>()
  for (const e of existing) bySeq.set(e.seq, e)
  for (const e of incoming) if (!bySeq.has(e.seq)) bySeq.set(e.seq, e)
  return [...bySeq.values()].sort((a, b) => a.seq - b.seq)
}

function speakErrorMessage(code: string): string {
  if (code === 'not-allowed') {
    return 'The browser blocked spoken replies. Click anywhere in the Assistant panel to allow sound.'
  }
  if (engine().getVoices().length === 0) {
    return (
      "This browser has no text-to-speech voices, so replies can't be read aloud. " +
      'On Linux, install speech-dispatcher (with espeak-ng) and restart the browser.'
    )
  }
  return `Spoken replies failed (${code}).`
}

/** "2 scheduled tasks and 1 waiting update": what a deleted assistant hands
 *  to the default one. Empty when there is nothing to move. */
export function describeMoved(tasks: number, updates: number): string {
  const parts: string[] = []
  if (tasks > 0) parts.push(`${tasks} scheduled ${tasks === 1 ? 'task' : 'tasks'}`)
  if (updates > 0) parts.push(`${updates} waiting ${updates === 1 ? 'update' : 'updates'}`)
  return parts.join(' and ')
}

export const useVoiceStore = create<VoiceState>((set, get) => {
  let speakerReply: string | null = null
  const pendingSpeakerReplies = new Map<string, number>()
  const ignoredSpeakerReplies = new Set<string>()
  let browserFallback = false
  let speakerRequest: AbortController | null = null
  /** The voice replies are spoken in: the active assistant's own voice,
   *  else this browser's chosen one. */
  const activeVoice = () => {
    const { assistants, assistantId, prefs } = get()
    if (browserFallback) return isServerVoice(prefs.voiceURI) ? '' : prefs.voiceURI
    return assistants.find((a) => a.id === assistantId)?.voice || prefs.voiceURI
  }
  const activeSpeechRate = () => {
    const { assistants, assistantId, prefs } = get()
    return assistants.find((a) => a.id === assistantId)?.speech_rate ?? prefs.rate
  }
  const refreshStatus = () => {
    const status: VoiceStatus = speakingNow
      ? 'speaking'
      : awaitingReply || agentRunning
        ? 'thinking'
        : micWanted
          ? 'listening'
          : 'idle'
    if (get().status !== status) set({ status })
  }

  /** The name of the assistant being talked to, for messages. */
  const activeName = () => {
    const { assistants, assistantId } = get()
    return assistants.find((a) => a.id === assistantId)?.name ?? 'Assistant'
  }

  /** Show information that is not a failure; it clears itself. */
  const showNotice = (text: string | null) => {
    if (noticeTimer) clearTimeout(noticeTimer)
    noticeTimer = null
    if (get().notice !== text) set({ notice: text })
    if (!text) return
    noticeTimer = setTimeout(() => {
      noticeTimer = null
      if (get().notice === text) set({ notice: null })
    }, NOTICE_MS)
  }

  const clearNoAnswer = () => {
    if (noAnswerTimer) clearTimeout(noAnswerTimer)
    noAnswerTimer = null
  }
  const clearLimitStop = () => {
    if (limitStopTimer) clearTimeout(limitStopTimer)
    limitStopTimer = null
  }

  /** Say one short line of Peckboard's own (not the model's) through the
   *  normal speech path — only while the voice loop is on. */
  const sayAside = (text: string) => {
    if (!micWanted || !get().panelOpen) return
    const spoken = stripForSpeech(text)
    if (!spoken) return
    speakQueue.push(spoken)
    pump()
  }

  /** The turn ended without an answer: say so on the page, and aloud once.
   *  Only ever called for a live event, never for history. */
  const reportTurnFailure = (failure: TurnFailure) => {
    turnFailed = failure.reason
    const text = turnFailureText(failure, activeName())
    if (failure.kind !== 'limit') {
      set({ error: text })
      sayAside("Something went wrong, I couldn't answer.")
      return
    }
    // The `limit-parked` event right behind knows the reset time: it
    // completes the message and says it. Without one, say it plainly.
    limitErrorShown = text
    set({ error: text })
    clearLimitStop()
    limitStopTimer = setTimeout(() => {
      limitStopTimer = null
      if (limitSpoken) return
      limitSpoken = true
      sayAside("I've hit my usage limit.")
    }, LIMIT_PARKED_WAIT_MS)
  }

  // ── Speech output ──
  const rememberSpoken = (text: string) => {
    const now = Date.now()
    echoPool = echoPool.filter((e) => e.until > now)
    echoPool.push({ text, until: now + ECHO_TAIL_MS })
  }

  const echoTexts = (): string[] => {
    const now = Date.now()
    echoPool = echoPool.filter((e) => e.until > now)
    const texts = echoPool.map((e) => e.text)
    if (currentUtterance) texts.push(currentUtterance)
    if (fillerNow) texts.push(fillerNow.filler.text)
    return texts
  }

  const reportSpeakError = (code: string) => {
    if (speakErrorShown) return
    // Never over a failure already showing: "couldn't answer" matters more
    // than not being able to say it aloud. It is reported the next time.
    if (get().error) return
    speakErrorShown = true
    set({ error: speakErrorMessage(code) })
  }

  /** Tell the server's relay gate what the conversation is doing, so it
   *  never injects a relay turn while the user talks. Fire-and-forget. */
  const reportActivity = (
    state: 'speaking' | 'idle' | 'sent' | 'tts_start' | 'tts_end' | 'panel_visible',
  ) => {
    const { sessionId } = get()
    if (!sessionId) return
    if (state !== 'speaking' && state !== 'panel_visible') voiceLog('activity ->', state)
    if (state === 'tts_start') ttsReported = true
    if (state === 'tts_end') ttsReported = false
    void authedFetch('/api/voice/activity', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session_id: sessionId, state }),
    }).catch(() => undefined)
  }

  /** "Watched" heartbeat for the Assistant mirror: while the panel is open
   *  and the tab visible, the server sends no email digest. Sent on open,
   *  on becoming visible, and every PRESENCE_INTERVAL_MS. */
  let presenceTimer: ReturnType<typeof setInterval> | null = null
  const sendPresence = () => {
    if (get().panelOpen && document.visibilityState === 'visible') reportActivity('panel_visible')
  }
  const startPresence = () => {
    stopPresence()
    sendPresence()
    presenceTimer = setInterval(sendPresence, PRESENCE_INTERVAL_MS)
    document.addEventListener('visibilitychange', sendPresence)
  }
  const stopPresence = () => {
    if (presenceTimer) clearInterval(presenceTimer)
    presenceTimer = null
    document.removeEventListener('visibilitychange', sendPresence)
  }

  /** The user is mid-utterance: a live (non-echo) hypothesis, or finished
   *  phrases waiting for the end-of-speech silence before they are sent. */
  const userCapturing = () =>
    utteranceParts.length > 0 ||
    (get().interim !== '' && Date.now() - lastHeardAt < STALE_INTERIM_MS)

  const clearSendTimer = () => {
    if (sendTimer) clearTimeout(sendTimer)
    sendTimer = null
  }

  const clearHoldTimer = () => {
    if (holdTimer) clearTimeout(holdTimer)
    holdTimer = null
  }

  const pump = () => {
    clearHoldTimer()
    if (speakingNow || fillerNow) return
    if (queuedSpeechCount() > 0 && userCapturing()) {
      // Never start speaking over the user; resume once they're done (or
      // their hypothesis goes stale without a final result).
      voiceLog(`holding ${queuedSpeechCount()} chunk(s) of speech: the user is talking`)
      holdTimer = setTimeout(pump, STALE_INTERIM_MS)
      refreshStatus()
      return
    }
    const next = takeNextSpeech()
    if (next === undefined) {
      browserFallback = false
      if (ttsReported) reportActivity('tts_end')
      refreshStatus()
      return
    }
    if (!ttsReported) reportActivity('tts_start')
    const gen = speakGen
    speakingNow = true
    currentUtterance = next
    refreshStatus()
    const { prefs } = get()
    voiceLog('dequeue for speech:', JSON.stringify(next), `(${queuedSpeechCount()} more queued)`)
    pauseAllMedia()
    engine().speak(next, {
      voiceURI: activeVoice(),
      rate: activeSpeechRate(),
      serverRate: activeSpeechRate(),
      pitch: prefs.pitch,
      onStart: () => {
        if (gen !== speakGen) return
        stopThinking('reply audio started', false)
        // Live captions follow the audio, not the queue.
        set({ speakingText: stripPronunciationHints(next) })
      },
      onError: reportSpeakError,
      onEnd: () => {
        if (gen !== speakGen) return
        lastAudibleAt = Date.now()
        stopThinking('reply utterance ended', false)
        speakingNow = false
        currentUtterance = null
        set({ speakingText: '' })
        rememberSpoken(next)
        pump()
      },
    })
    prefetchNext()
  }

  /** Let a fetching engine (Kokoro) start on the next chunk early. */
  const prefetchNext = () => {
    const head = speakQueue[speakQueueHead]
    if (!(speakingNow || fillerNow) || head === undefined) return
    const { prefs } = get()
    engine().prefetch?.(head, {
      voiceURI: activeVoice(),
      rate: activeSpeechRate(),
      serverRate: activeSpeechRate(),
      pitch: prefs.pitch,
      onEnd: () => {},
    })
  }

  const finishSpeakerReply = (result: SpeakerResult) => {
    if (ignoredSpeakerReplies.has(result.reply_id)) return
    // A client may join while synthesis is running, after streamed text.
    // A fresh live outcome still permits it to compete for fallback.
    const gen = pendingSpeakerReplies.get(result.reply_id) ?? speakGen
    pendingSpeakerReplies.delete(result.reply_id)
    if (gen !== speakGen || !get().panelOpen) return
    speakingNow = false
    currentUtterance = null
    set({ speakingText: '' })
    if (!result.clips && result.spoken_text) rememberSpoken(result.spoken_text)
    for (const clip of (result.clips ?? []).slice(
      0,
      result.played_clips + (result.ambiguous_clips ?? 0),
    ))
      rememberSpoken(clip)
    const notice = speakerNotice(result)
    if (result.played) {
      stopThinking('speaker reply delivered', false)
      pump()
      return
    }
    const fallbackFrom = result.played_clips + (result.ambiguous_clips ?? 0)
    if (fallbackFrom >= speakerClipCount(result)) {
      if (notice) showNotice(notice)
      pump()
      return
    }
    const controller = new AbortController()
    speakerRequest = controller
    void claimSpeakerFallback(result, controller.signal)
      .then(({ granted, remaining }) => {
        if (gen !== speakGen) return
        if (granted && notice) showNotice(notice)
        browserFallback = granted && remaining.length > 0
        if (granted) for (const clip of remaining) speakQueue.push(clip)
        pump()
      })
      .catch(() => {
        if (gen === speakGen && !controller.signal.aborted)
          showNotice('Speaker unavailable — browser fallback could not be claimed')
      })
      .finally(() => {
        if (speakerRequest === controller) speakerRequest = null
      })
  }

  const enqueue = (chunks: string[]) => {
    const merge = isStudioVoice(activeVoice())
    for (const c of chunks) {
      const spoken = stripForSpeech(c)
      if (!spoken) continue
      if (!merge || !turnFirstQueued) {
        turnFirstQueued = true
        speakQueue.push(spoken)
        continue
      }
      // Never let one more sentence push the clip past the server's cap.
      if (mergeBuffer && mergeBuffer.length + 1 + spoken.length > MAX_STUDIO_TEXT_CHARS) {
        speakQueue.push(mergeBuffer)
        mergeBuffer = ''
      }
      mergeBuffer = mergeBuffer ? `${mergeBuffer} ${spoken}` : spoken
    }
    pump()
    prefetchNext()
  }

  /** Queue the merged rest of the reply (turn end, or a tool call ahead). */
  const flushMerged = () => {
    if (!mergeBuffer) return
    speakQueue.push(mergeBuffer)
    mergeBuffer = ''
    pump()
    prefetchNext()
  }

  const clearFlushTimer = () => {
    if (flushTimer) clearTimeout(flushTimer)
    flushTimer = null
  }

  /** Speak whatever is buffered, finished sentence or not. A pronunciation
   *  hint cut off mid-markup is spoken as its bare word. */
  const flushBuffer = () => {
    clearFlushTimer()
    const rest = closeOpenHint(speakBuffer)
    speakBuffer = ''
    if (rest.trim()) enqueue([rest])
  }

  /** The stream paused mid-sentence: speak the tail if it stays quiet —
   *  soon when it already ends in punctuation, later when mid-clause, and
   *  only after a long hold while a pronunciation hint is still open. */
  const scheduleFlush = () => {
    clearFlushTimer()
    if (!speakBuffer.trim()) return
    const delay = hasOpenHint(speakBuffer)
      ? OPEN_HINT_HOLD_MS
      : /[.!?…:;,]["')\]]*\s*$/.test(speakBuffer)
        ? 300
        : 1500
    flushTimer = setTimeout(flushBuffer, delay)
  }

  // ── Thinking feedback (cue + filler while the reply is awaited) ──
  /** The engine's unlocked output for the cue and filler: its AudioContext
   *  (desktop) or its thinking `<audio>` element (iOS). */
  const thinkingOut = (): ThinkingOutput | null =>
    engine().audioContext?.() ?? engine().thinkingElement?.() ?? null

  const clearFillerTimer = () => {
    if (fillerTimer) clearTimeout(fillerTimer)
    fillerTimer = null
  }

  /** Stop the cue and a pending filler; `withFiller` also cuts one that
   *  is playing (a reply that just started waits for it instead). */
  const stopThinking = (reason: string, withFiller = true) => {
    clearFillerTimer()
    stopThinkingCue(reason)
    if (withFiller) {
      fillerNow?.stop()
      stopActivity()
    }
  }

  /** An utterance was sent: cue now, a filler if the reply is slow. */
  const startThinking = () => {
    stopThinking('new utterance')
    fillerUsed = false
    resetActivity()
    // Still speaking the last reply: that is feedback enough.
    if (speakingNow || queuedSpeechCount() > 0) return
    const { prefs } = get()
    const out = thinkingOut()
    if (prefs.thinkingCue && out) startThinkingCue(out)
    if (prefs.thinkingFiller) {
      prepareFillers(activeVoice(), out)
      fillerTimer = setTimeout(sayFiller, FILLER_DELAY_MS)
    }
  }

  /** No reply audio yet: say one short filler (at most one per turn). Only
   *  while nothing is handed to the engine — a clip already fetching would
   *  otherwise start over it. */
  const sayFiller = () => {
    fillerTimer = null
    if (!get().panelOpen || !awaitingReply || fillerUsed || fillerNow) return
    // A specific activity line is about to play: it says more than "One sec."
    if (activityPending || activitySynthesizing) {
      fillerUsed = true
      return
    }
    if (speakingNow || queuedSpeechCount() > 0 || userCapturing()) return
    const out = thinkingOut()
    const pick = thinkingOutputReady(out) ? pickFiller(activeVoice()) : null
    if (!out || !pick) {
      voiceLog('thinking filler: none ready (needs a Kokoro voice with audio unlocked)')
      return
    }
    fillerUsed = true
    // The filler is audible feedback already: the cue is done for this turn.
    stopThinkingCue('filler started')
    const { filler } = pick
    pauseAllMedia()
    fillerNow = playFiller(out, filler, pick.clip, () => {
      fillerNow = null
      lastAudibleAt = Date.now()
      rememberSpoken(filler.text)
      // A reply that arrived meanwhile starts now, never over the filler.
      pump()
    })
    refreshStatus()
  }

  // ── Activity updates (what the assistant is working on) ──
  const clearActivityTimer = () => {
    if (activityTimer) clearTimeout(activityTimer)
    activityTimer = null
  }

  /** The turn's updates are over: drop the pending line and any in flight. */
  const stopActivity = () => {
    clearActivityTimer()
    activityPending = null
    activitySynthesizing = false
    activityGen++
  }

  /** A new utterance was sent: a fresh budget of lines. */
  const resetActivity = () => {
    stopActivity()
    activityCount = 0
    activityKinds = new Set()
    turnSentAt = Date.now()
    lastAudibleAt = 0
  }

  /** The turn may still have lines: the panel is open, updates are on, and
   *  the reply is awaited and not muted. */
  const activityAllowedNow = () =>
    get().panelOpen && get().prefs.thinkingUpdates && awaitingReply && !muteTurn

  /** `activityAllowedNow`, and this turn still has a line left. */
  const activityAllowed = () => activityAllowedNow() && activityCount < ACTIVITY_MAX_PER_TURN

  /** Ms until a line may play: after the send's short wait, and a quiet
   *  gap after the assistant's last audio. */
  const activityWaitMs = () => {
    if (assistantAudible() || userCapturing()) return ACTIVITY_RECHECK_MS
    const now = Date.now()
    return Math.max(
      0,
      turnSentAt + ACTIVITY_MIN_WAIT_MS - now,
      lastAudibleAt ? lastAudibleAt + ACTIVITY_GAP_MS - now : 0,
    )
  }

  const scheduleActivity = () => {
    clearActivityTimer()
    if (activityPending) activityTimer = setTimeout(() => void sayActivity(), activityWaitMs())
  }

  const sessionName = (id: string) =>
    useSessionsStore.getState().sessions.find((s) => s.id === id)?.name

  /** A top-level tool call started: remember what it is doing. */
  const noteActivity = (data: Record<string, unknown>) => {
    if (!activityAllowed()) return
    const name = typeof data.name === 'string' ? data.name : ''
    const line = activityLine(name, data.input, sessionName)
    if (!line || activityKinds.has(line.kind)) return
    activityPending = line
    if (!activitySynthesizing) scheduleActivity()
  }

  /** Say the pending line when the gap allows; never over anyone. */
  const sayActivity = async () => {
    activityTimer = null
    const line = activityPending
    if (!line) return
    if (!activityAllowed() || activityKinds.has(line.kind)) {
      activityPending = null
      return
    }
    if (fillerNow || activityWaitMs() > 0) {
      scheduleActivity()
      return
    }
    const voice = activeVoice()
    const out = thinkingOut()
    activityPending = null
    if (!isServerVoice(voice) || !thinkingOutputReady(out)) {
      voiceLog('activity line: none (needs a Kokoro voice with audio unlocked)')
      return
    }
    activityKinds.add(line.kind)
    activityCount++
    activitySynthesizing = true
    const gen = activityGen
    const clip = await synthesizeClip(voice, out, line.text)
    if (gen !== activityGen) return
    activitySynthesizing = false
    // The reply or the user may have started while it was synthesized.
    if (!clip || !activityAllowedNow() || fillerNow || assistantAudible() || userCapturing()) {
      if (activityPending) scheduleActivity()
      return
    }
    stopThinkingCue('activity line started')
    pauseAllMedia()
    fillerNow = playFiller(out, { text: line.text, spoken: line.text }, clip, () => {
      fillerNow = null
      lastAudibleAt = Date.now()
      rememberSpoken(line.text)
      pump()
      if (activityPending) scheduleActivity()
    })
    refreshStatus()
  }

  const cancelSpeech = (reason: string) => {
    speakGen++
    if (currentUtterance) rememberSpoken(currentUtterance)
    speakerReply = null
    for (const replyId of pendingSpeakerReplies.keys()) ignoredSpeakerReplies.add(replyId)
    pendingSpeakerReplies.clear()
    browserFallback = false
    speakerRequest?.abort()
    speakerRequest = null
    speakQueue = []
    speakQueueHead = 0
    speakBuffer = ''
    mergeBuffer = ''
    speakingNow = false
    currentUtterance = null
    if (get().speakingText) set({ speakingText: '' })
    clearFlushTimer()
    clearHoldTimer()
    engine().cancelSpeech(reason)
    if (ttsReported) reportActivity('tts_end')
    stopThinking(reason)
  }

  // ── Always-on recognition ──
  const clearRestart = () => {
    if (restartTimer) clearTimeout(restartTimer)
    restartTimer = null
  }

  /** Speech is audible, or queued and not held for the user. */
  const assistantAudible = () =>
    speakingNow || fillerNow !== null || (queuedSpeechCount() > 0 && !userCapturing())

  /** Barge-in: the user talks over the assistant — stop speaking and
   *  interrupt its running turn so the new utterance is answered next. */
  const bargeIn = (heard: string) => {
    // Only the thinking filler was audible: it's Peckboard's, not the
    // reply — silence it, but the user hasn't cut the turn off.
    if (fillerNow && !speakingNow && queuedSpeechCount() === 0) {
      voiceLog('user talked over the thinking filler:', JSON.stringify(heard))
      stopThinking('user talked over the filler')
      userOverSpeech = false
      refreshStatus()
      return
    }
    voiceLog('barge-in: user talked over the assistant:', JSON.stringify(heard))
    cancelSpeech(`barge-in: "${heard}"`)
    const { sessionId } = get()
    interruptPending = true
    userOverSpeech = false
    // Nothing more of the interrupted turn is spoken, whatever still streams.
    if (agentRunning) muteTurn = true
    if (agentRunning && sessionId && !interruptInFlight) {
      interruptInFlight = authedFetch(`/api/sessions/${sessionId}/interrupt`, { method: 'POST' })
        .then(
          () => undefined,
          () => undefined,
        )
        .finally(() => {
          interruptInFlight = null
        })
    }
    refreshStatus()
  }

  /** The user stopped talking without an utterance to send: tell the
   *  server, and speak whatever was held back for them. */
  const userWentQuiet = (why: string) => {
    if (utteranceParts.length > 0) return
    userOverSpeech = false
    voiceLog(`user quiet (${why})`)
    reportActivity('idle')
    pump()
  }

  /** End of speech: send everything heard since the last send as ONE
   *  utterance, then speak anything held back while the user talked. */
  /** When the end-of-turn timer started waiting out live mic sound. */
  let voiceHoldSince: number | null = null

  const flushUtterance = () => {
    voiceHoldSince = null
    clearSendTimer()
    clearKeepalive()
    const text = utteranceParts.join(' ').trim()
    utteranceParts = []
    heldLone = null
    set({ heard: '', turnUnfinished: false })
    userOverSpeech = false
    if (text && !pressBySpeech(text)) {
      voiceLog('end of speech; sending utterance:', JSON.stringify(text))
      void get().sendText(text, 'voice-mic')
    }
    pump()
  }

  const clearKeepalive = () => {
    if (keepaliveTimer) clearInterval(keepaliveTimer)
    keepaliveTimer = null
  }

  /** (Re)start the end-of-turn countdown on what the user said so far: a
   *  finished-looking sentence is sent after a short silence, one that
   *  looks cut off waits up to the `maxPauseMs` pref. */
  const armEndOfTurn = () => {
    clearSendTimer()
    const heard = utteranceParts.join(' ')
    const text = [heard, get().interim].join(' ').trim()
    if (!text) return
    set({ heard, turnUnfinished: looksUnfinished(text) })
    const { maxPauseMs, endOfTurnMs } = get().prefs
    sendTimer = setTimeout(endOfTurn, endOfTurnDelay(text, maxPauseMs, endOfTurnMs))
    // Pausing, the user still holds the floor: keep the server's relay
    // gate held (a "speaking" report lapses on its own after a few seconds).
    if (!keepaliveTimer) {
      keepaliveTimer = setInterval(() => {
        if (utteranceParts.length === 0) {
          clearKeepalive()
          return
        }
        lastSpeakingReport = Date.now()
        reportActivity('speaking')
      }, SPEAKING_KEEPALIVE_MS)
    }
  }

  /** The end-of-turn silence elapsed. A hypothesis still pending means its
   *  final result is on the way: wait for it, unless it has gone stale. */
  const endOfTurn = () => {
    sendTimer = null
    const { interim } = get()
    const age = Date.now() - lastHeardAt
    if (interim && age < STALE_INTERIM_MS) {
      sendTimer = setTimeout(endOfTurn, STALE_INTERIM_MS - age)
      return
    }
    // Server recognition hears words only after it transcribes them (and
    // restarts between phrases): if the microphone still hears the user,
    // they are talking — wait, for at most VOICE_HOLD_MAX_MS so a noisy
    // room can't hold the turn forever.
    if (wantsServerRecognition() && serverMicVoicedWithin(VOICE_HOLD_MS)) {
      voiceHoldSince ??= Date.now()
      if (Date.now() - voiceHoldSince < VOICE_HOLD_MAX_MS) {
        sendTimer = setTimeout(endOfTurn, VOICE_HOLD_RECHECK_MS)
        return
      }
      voiceLog('sending although the microphone still hears sound (held too long)')
    }
    voiceHoldSince = null
    if (interim) {
      utteranceParts.push(interim)
      set({ interim: '' })
    }
    flushUtterance()
  }

  /** A lone word held back over the assistant's voice was the start of
   *  the user's speech after all: it heads the utterance. */
  const adoptHeldLone = () => {
    if (!heldLone) return
    if (Date.now() - heldLone.at < LONE_ATTACH_MS) {
      voiceLog('kept a held lone word: more speech followed:', JSON.stringify(heldLone.text))
      utteranceParts.push(heldLone.text)
    }
    heldLone = null
  }
  const onHeard = (text: string, isFinal: boolean, meta?: HeardMeta) => {
    // Inline media (a shared clip) is playing: the mic hears the speakers,
    // not the user.
    if (mediaAudible()) {
      if (isFinal) voiceLog('ignored speech heard while inline media plays:', JSON.stringify(text))
      if (get().interim) set({ interim: '' })
      return
    }
    const words = speechWords(text)
    const audible = assistantAudible()
    // The echo check runs first, so the assistant's own voice never counts
    // as the user speaking — neither here nor in the server's relay gate.
    const overlap = echoOverlap(text, echoTexts())
    // Once playback has stopped only the echo tail of the last sentence can
    // reach the mic, so speech from a user who already holds the floor, or
    // with clearly new words, is the user even if it shares our words.
    const novelWords = Math.round(words.length * (1 - overlap))
    const userHoldsFloor = userCapturing()
    const userSpeech =
      !(speakingNow || fillerNow) && (userHoldsFloor || novelWords >= TAIL_NOVEL_WORDS)
    if (words.length > 0 && overlap >= ECHO_OVERLAP && userSpeech) {
      voiceLog(
        `kept speech overlapping our last words (${userHoldsFloor ? 'user holds the floor' : `${novelWords} new words`}):`,
        JSON.stringify(text),
      )
    }
    // Our own voice coming back through the mic: not the user.
    if (words.length === 0 || (overlap >= ECHO_OVERLAP && !userSpeech)) {
      if (words.length > 0) {
        voiceLog(`ignored as echo of our own voice (${isFinal ? 'final' : 'interim'}):`, text)
      }
      if (isFinal || get().interim) {
        set({ interim: '' })
        userWentQuiet('echo')
      }
      return
    }
    lastHeardAt = Date.now()
    // Talking over audible speech makes this utterance a barge-in, even if
    // that speech is held back (silent) by the time its final result lands
    // — otherwise the held rest of the reply would play once they finish.
    if (speakingNow || fillerNow) userOverSpeech = true
    const interrupting = audible || userOverSpeech
    // Still talking: never send (or speak) mid-utterance.
    clearSendTimer()
    voiceHoldSince = null
    if (lastHeardAt - lastSpeakingReport >= SPEAKING_REPORT_MS) {
      lastSpeakingReport = lastHeardAt
      reportActivity('speaking')
    }
    if (!isFinal) {
      set({ interim: text })
      adoptHeldLone()
      // A partial hypothesis over the assistant's voice is often the
      // speaker bleeding into the mic, misheard enough to slip past the
      // echo check — and a barge-in on it silences the reply at once.
      // Only yield early on clearly different words; otherwise wait for
      // the final result.
      const lowConfidence =
        meta !== undefined && meta.confidence > 0 && meta.confidence < MIN_FINAL_CONFIDENCE
      if (
        interrupting &&
        !lowConfidence &&
        words.length >= INTERIM_BARGE_IN_WORDS &&
        overlap < INTERIM_BARGE_IN_OVERLAP
      ) {
        bargeIn(text)
      } else if (interrupting && lowConfidence) {
        voiceLog('no barge-in on a low-confidence interim:', JSON.stringify(text), meta)
      }
      // Mid-utterance: new speech restarts the end-of-turn countdown.
      if (utteranceParts.length > 0) armEndOfTurn()
      return
    }
    set({ interim: '' })
    // Over the assistant's voice, a final with no interim buildup is the
    // recognizer inventing words from headset bleed or noise, not the user.
    if (interrupting && meta && !meta.hadInterim && utteranceParts.length === 0) {
      voiceLog(
        'dropped utterance (final over the assistant with no interim buildup):',
        JSON.stringify(text),
      )
      userWentQuiet('no interim buildup')
      return
    }
    adoptHeldLone()
    // A lone word over the assistant's voice is more likely noise or a
    // misheard echo than the user taking the floor — unless more speech
    // follows: hold it, and it heads the utterance if the user goes on.
    if (interrupting && words.length < BARGE_IN_WORDS && utteranceParts.length === 0) {
      voiceLog('held a lone word heard over the assistant (kept if more speech follows):', text)
      heldLone = { text, at: Date.now() }
      userWentQuiet('lone word')
      return
    }
    if (interrupting) bargeIn(text)
    // A final result is only the end of one phrase: the end-of-turn timer
    // sends the utterance once the user has actually finished.
    utteranceParts.push(text)
    armEndOfTurn()
  }

  /** Mac web view only: 'done' once the OS has been asked for the mic. */
  let micPreflight: 'pending' | 'running' | 'done' = 'pending'

  const startRecognition = () => {
    clearRestart()
    if (!micWanted || !get().panelOpen || recActive) return
    if (micPreflight !== 'done' && isMacWebView() && !wantsServerRecognition()) {
      if (micPreflight === 'running') return
      micPreflight = 'running'
      void requestMicOnce().then((failure) => {
        micPreflight = 'done'
        if (failure === 'NotAllowedError') {
          micWanted = false
          set({
            micOn: false,
            interim: '',
            error:
              'macOS refused the microphone. Allow PeckBoard in System Settings → Privacy & Security → Microphone, then turn the mic back on.',
          })
          refreshStatus()
          return
        }
        if (failure) voiceLog('microphone request failed:', failure)
        startRecognition()
      })
      return
    }
    recActive = true
    recStartedAt = Date.now()
    let heard = false
    let lastError = ''
    engine().startListening(
      { lang: get().prefs.lang, continuous: true },
      {
        onInterim: (text, meta) => {
          heard = true
          onHeard(text, false, meta)
        },
        onFinal: (text, meta) => {
          heard = true
          onHeard(text, true, meta)
        },
        onEnd: () => {
          recActive = false
          if (get().interim) {
            // Engines end sessions on silence mid-hypothesis: keep what was
            // heard — only the end-of-turn timer sends, never a restart.
            utteranceParts.push(get().interim)
            set({ interim: '' })
            armEndOfTurn()
          }
          if (!micWanted || !get().panelOpen) return
          // Engines end sessions on their own (silence, a finished
          // utterance, network hiccups): reopen right away. A session that
          // died at once, or errored before hearing anything, is a failure:
          // back off, and stop after a run of them rather than flap the mic
          // on and off forever.
          const failed = Date.now() - recStartedAt < 1000 || (lastError !== '' && !heard)
          restartFailures = failed ? restartFailures + 1 : 0
          if (restartFailures >= MAX_RECOGNITION_FAILURES) {
            voiceLog(`recognition keeps failing (${lastError || 'ends at once'}): stopping the mic`)
            micWanted = false
            set({
              micOn: false,
              interim: '',
              error: `Speech recognition keeps failing${lastError ? ` (${lastError})` : ''}. Turn the mic back on to try again.`,
            })
            refreshStatus()
            return
          }
          const delay = failed ? Math.min(30_000, 250 * 2 ** restartFailures) : 100
          if (failed)
            voiceLog(`recognition failed (${restartFailures} in a row): retrying in ${delay} ms`)
          restartTimer = setTimeout(startRecognition, delay)
        },
        onError: (code) => {
          // Benign ends: silence, a caller abort, or the server-recognizer
          // stall watchdog reconnecting (never a failure — see STALLED).
          if (code === 'no-speech' || code === 'aborted' || code === STALLED) return
          lastError = code
          if (
            code === 'not-allowed' ||
            code === 'service-not-allowed' ||
            code === 'audio-capture' ||
            code === 'unsupported' ||
            code === NO_RESPONSE ||
            code === STT_UNAVAILABLE
          ) {
            micWanted = false
            set({
              micOn: false,
              interim: '',
              error:
                code === STT_UNAVAILABLE
                  ? `Speech-server recognition isn't available: ${serverSttProblem()}. Choose Browser under Speech recognition in Settings → Assistant, or fix the speech server.`
                  : code === 'audio-capture'
                    ? 'No microphone was found. Connect one and turn the mic back on.'
                    : code === 'unsupported'
                      ? 'Speech recognition is not available in this browser.'
                      : code === NO_RESPONSE
                        ? 'Speech recognition never responded, so the mic is off. Run Test microphone in Settings → Assistant to see why.'
                        : code === 'service-not-allowed'
                          ? 'Speech recognition is blocked or off. On a Mac, check Speech Recognition and Microphone in System Settings → Privacy & Security, and that Dictation is on. Then turn the mic back on.'
                          : 'Microphone access was denied. Allow the microphone for this site and try again.',
            })
            refreshStatus()
            return
          }
          console.warn('[voice] speech recognition error:', code)
        },
      },
    )
  }

  const stopRecognition = () => {
    clearRestart()
    recActive = false
    engine().stopListening()
    if (get().interim) set({ interim: '' })
  }

  // Self-heal: the mic is wanted and the panel open, yet no recognition
  // session is live and no restart is scheduled — an engine ended down a
  // path that skipped the restart. Reopen it rather than leave a dead mic
  // that only a manual mic toggle would revive.
  setInterval(() => {
    if (!micWanted || !get().panelOpen || recActive || restartTimer) return
    voiceLog('recognition self-heal: the mic is on but nothing is listening — restarting')
    restartFailures = 0
    startRecognition()
  }, RECOGNITION_SELF_HEAL_MS)
  const setMic = (on: boolean) => {
    micWanted = on
    set({ micOn: on })
    if (on) {
      restartFailures = 0
      startRecognition()
    } else {
      stopRecognition()
    }
    refreshStatus()
  }

  // ── Live events ──
  /** Drive the speech loop from one of the voice session's events. */
  const speakEvent = (ev: Event) => {
    // Each event drives speech at most once: a replay (WS resume/resync,
    // a reconnect) must never read an already-spoken sentence again.
    if (spokenSeqs.has(ev.seq)) {
      if (ev.kind === 'agent-text') voiceLog(`not speaking replayed text (seq ${ev.seq})`)
      return
    }
    spokenSeqs.add(ev.seq)
    switch (ev.kind) {
      case 'agent-start': {
        agentRunning = true
        clearNoAnswer()
        clearLimitStop()
        limitSpoken = false
        muteTurn = false
        speakBuffer = ''
        mergeBuffer = ''
        turnFirstQueued = false
        speakerReply = null
        refreshStatus()
        break
      }
      case 'agent-text': {
        // A built-in subagent's narration isn't the assistant talking.
        if (ev.data.parent_tool_use_id || ev.data.parentToolUseId) break
        const chunk = typeof ev.data.text === 'string' ? ev.data.text : ''
        // The server stamps the speaker a turn's reply plays on (a turn
        // spoken at a network speaker); null or absent plays here.
        const routed = Boolean(ev.data.audio_output_id)
        if (routed) {
          speakerReply ??= ev.id
          if (muteTurn) ignoredSpeakerReplies.add(speakerReply)
          else pendingSpeakerReplies.set(speakerReply, speakGen)
          break
        }
        if (muteTurn) {
          voiceLog('not speaking: this turn was muted by a barge-in or Stop')
          break
        }
        speakBuffer += chunk
        const { chunks, rest } = takeSpeakable(speakBuffer)
        speakBuffer = rest
        enqueue(chunks)
        scheduleFlush()
        break
      }
      case 'agent-tool-start':
      case 'question': {
        // Text before a tool call is complete — say it now rather than
        // after the tool returns.
        if (!muteTurn) {
          flushBuffer()
          flushMerged()
        }
        // What the agent says after the tool starts a fresh first sentence.
        turnFirstQueued = false
        // A long turn says what it is working on (a subagent's tools aside).
        if (
          ev.kind === 'agent-tool-start' &&
          !(ev.data.parent_tool_use_id || ev.data.parentToolUseId)
        )
          noteActivity(ev.data)
        break
      }
      case 'agent-end': {
        // Playback starts in the server lifecycle; await audio-output-result.
        speakerReply = null
        if (!muteTurn) {
          flushBuffer()
          flushMerged()
        } else {
          speakBuffer = ''
          mergeBuffer = ''
        }
        stopActivity()
        agentRunning = false
        awaitingReply = false
        muteTurn = false
        const failure = turnFailure(ev.data)
        if (failure) reportTurnFailure(failure)
        pump()
        // Nothing to say: the thinking cue has nothing left to wait for.
        if (!speakingNow && queuedSpeechCount() === 0)
          stopThinking('turn ended with no speech', false)
        refreshStatus()
        break
      }
      case 'audio-output-start': {
        const replyId = String(ev.data.reply_id)
        if (ignoredSpeakerReplies.has(replyId) || muteTurn) break
        pendingSpeakerReplies.set(replyId, speakGen)
        const clips = Array.isArray(ev.data.clips) ? (ev.data.clips as string[]) : []
        speakingNow = true
        currentUtterance =
          clips.length > 0
            ? clips.join(' ')
            : typeof ev.data.preview === 'string'
              ? ev.data.preview
              : ''
        pauseAllMedia()
        stopThinking('server sending reply to speaker')
        set({ speakingText: stripPronunciationHints(currentUtterance) })
        refreshStatus()
        break
      }
      case 'audio-output-result': {
        finishSpeakerReply(ev.data as unknown as SpeakerResult)
        break
      }
      case 'limit-parked': {
        // The turn stopped on a usage limit and waits for the reset: nothing
        // is thinking any more, and the floor is free.
        clearLimitStop()
        clearNoAnswer()
        agentRunning = false
        awaitingReply = false
        muteTurn = false
        stopThinking('turn parked on a usage limit', false)
        stopActivity()
        const until = typeof ev.data.until === 'string' ? ev.data.until : ''
        turnFailed = turnFailed ?? 'usage limit'
        limitErrorShown = `${turnFailureText({ kind: 'limit', reason: '' }, activeName(), until)} ${limitParkedText(ev.data)}`
        set({ error: limitErrorShown })
        if (!limitSpoken) {
          limitSpoken = true
          const when = spokenLimitReset(until)
          sayAside(when ? `I've hit my usage limit until ${when}.` : "I've hit my usage limit.")
        }
        refreshStatus()
        break
      }
      case 'limit-resumed': {
        clearLimitStop()
        limitSpoken = false
        if (limitErrorShown && get().error === limitErrorShown) set({ error: null })
        limitErrorShown = null
        break
      }
      default:
        break
    }
  }

  const onLiveEvent = (ev: Event) => {
    const { sessionId, pending } = get()
    if (!sessionId) return
    if (ev.session_id !== sessionId) {
      // Room mode: another assistant started to answer. It gets the floor
      // as soon as nobody else has it.
      if (get().roomMode && ev.kind === 'agent-start') noteRoomSpeaker(ev.session_id, ev.seq)
      return
    }
    set((s) => ({ events: mergeEvents(s.events, [ev]) }))
    if (ev.kind === 'user') {
      const text = typeof ev.data.text === 'string' ? ev.data.text : ''
      if (!isRelayText(text)) {
        const idx = pending.findIndex((p) => p.text === stripInterruptMarker(text))
        if (idx >= 0) set({ pending: pending.filter((_, i) => i !== idx) })
      }
    }
    if (!historyReady) {
      heldEvents.push(ev)
      return
    }
    if (ev.seq > speakAfterSeq) speakEvent(ev)
    else if (ev.kind === 'agent-text') {
      voiceLog(`not speaking replayed text (seq ${ev.seq} <= history ${speakAfterSeq})`)
    }
  }

  /** Load the transcript, then start speaking only what arrives after it. */
  const loadHistory = async (sessionId: string) => {
    const reqId = ++historyRequestId
    let maxSeq = -1
    let loaded: Event[] = []
    try {
      const res = await authedFetch(`/api/sessions/${sessionId}/events?limit=200`)
      if (res.ok) {
        const events = (await res.json()) as Event[]
        if (reqId !== historyRequestId || get().sessionId !== sessionId) return
        for (const e of events) maxSeq = Math.max(maxSeq, e.seq)
        loaded = events
        set((s) => ({ events: mergeEvents(s.events, events) }))
      }
    } catch {
      /* transcript history is best-effort; live events still flow */
    }
    if (reqId !== historyRequestId || !get().panelOpen) return
    // Following a speaker in room mode: the reply that made us switch began
    // just before this load, so it is spoken from its start.
    const from = speakFromSeq
    speakFromSeq = null
    speakAfterSeq = from === null ? maxSeq : Math.min(maxSeq, from)
    historyReady = true
    if (from !== null) {
      for (const ev of [...loaded].sort((a, b) => a.seq - b.seq)) {
        if (ev.seq > speakAfterSeq) speakEvent(ev)
      }
    }
    const held = heldEvents
    heldEvents = []
    for (const ev of held) if (ev.seq > speakAfterSeq) speakEvent(ev)
  }

  const resetLoop = () => {
    cancelSpeech('voice panel opened/closed')
    agentRunning = false
    awaitingReply = false
    muteTurn = false
    historyReady = false
    heldEvents = []
    speakAfterSeq = Number.MAX_SAFE_INTEGER
    spokenSeqs = new Set()
    speakErrorShown = false
    echoPool = []
    utteranceParts = []
    ttsReported = false
    userOverSpeech = false
    interruptPending = false
    clearNoAnswer()
    clearLimitStop()
    turnFailed = null
    limitSpoken = false
    limitErrorShown = null
    clearSendTimer()
    clearKeepalive()
    set({ heard: '', turnUnfinished: false })
  }

  // A new Kokoro speed makes the cached fillers stale: re-synthesize them.
  useKokoroDevicePrefs.subscribe(() => {
    const { panelOpen, prefs } = get()
    if (panelOpen && prefs.thinkingFiller) prepareFillers(activeVoice(), thinkingOut())
  })
  // The voice session was cleared (by hand, or automatically after a topic
  // ended): its events are gone and seqs start over at 1. Drop the old
  // transcript and speak everything that arrives from here on — otherwise
  // every post-clear reply would sit below the old speak cursor, unheard.
  if (typeof window !== 'undefined') {
    window.addEventListener('peckboard:session-cleared', (ev) => {
      const id = (ev as CustomEvent<{ sessionId?: string }>).detail?.sessionId
      if (!id || id !== get().sessionId) return
      voiceLog('voice session cleared: transcript reset')
      if (historyReady) speakAfterSeq = 0
      heldEvents = []
      spokenSeqs = new Set()
      set({ events: [] })
    })
    // An assistant was added, changed or deleted — here, in another tab, or
    // by an agent. The roster reload also moves off a deleted assistant.
    window.addEventListener('peckboard:assistants-changed', () => {
      void get().loadAssistants()
    })
  }
  // ── Room mode (every assistant in one conversation) ──
  /** Set by a room-mode switch: speak the new assistant's events after this
   *  seq even though they are already in its history. */
  let speakFromSeq: number | null = null
  /** Other assistants' sessions this browser listens to in room mode. */
  const roomSubs = new Set<string>()
  /** Assistants that started to answer and are waiting for the floor. */
  let roomQueue: { id: string; fromSeq: number }[] = []
  let roomTimer: ReturnType<typeof setInterval> | null = null
  /** Bumped by every new utterance: ends an "everyone" round in progress. */
  let everyoneRound = 0
  let roundActive = false

  /** Nobody is talking, thinking or being listened to. */
  const floorIsFree = () =>
    !switchPromise &&
    !speakingNow &&
    !awaitingReply &&
    !agentRunning &&
    queuedSpeechCount() === 0 &&
    !get().heard &&
    !get().interim

  /** Listen to every other assistant's session while room mode is on. */
  const syncRoomSubscriptions = () => {
    const ws = useWsStore.getState()
    const { roomMode, panelOpen, assistants, sessionId } = get()
    const want = new Set<string>()
    if (roomMode && panelOpen) {
      for (const a of assistants) {
        if (a.session_id && a.session_id !== sessionId) want.add(a.session_id)
      }
    }
    for (const s of [...roomSubs]) {
      if (!want.has(s)) {
        ws.unsubscribe(s)
        roomSubs.delete(s)
      }
    }
    for (const s of want) {
      if (!roomSubs.has(s)) {
        ws.subscribe(s)
        roomSubs.add(s)
      }
    }
  }

  /** Give the floor to the next assistant waiting for it, if it is free. */
  const pumpRoom = () => {
    if (!get().roomMode || roundActive || roomQueue.length === 0 || !floorIsFree()) return
    const next = roomQueue.shift()!
    const name = get().assistants.find((a) => a.id === next.id)?.name
    // Nobody clicked: say who has the floor now.
    void doSwitch(next.id, {
      speakFromSeq: next.fromSeq,
      notice: name ? `Now talking to ${name}.` : undefined,
    })
  }

  const noteRoomSpeaker = (speakerSessionId: string, seq: number) => {
    const speaker = get().assistants.find((a) => a.session_id === speakerSessionId)
    if (!speaker) return
    if (!roomQueue.some((q) => q.id === speaker.id)) {
      roomQueue.push({ id: speaker.id, fromSeq: seq - 1 })
    }
    pumpRoom()
  }

  const startRoomTimer = () => {
    if (roomTimer || !get().roomMode) return
    roomTimer = setInterval(pumpRoom, 700)
  }
  const stopRoomTimer = () => {
    if (roomTimer) clearInterval(roomTimer)
    roomTimer = null
    roomQueue = []
  }

  /** Send one utterance to the assistant being talked to. */
  const sendNow = async (
    text: string,
    source: 'voice-mic' | 'voice-typed',
    opts: { keepNotice?: boolean } = {},
  ) => {
    turnFailed = null
    // Mid-switch there is no conversation to post to: wait for the switch,
    // and send only if it ended on the assistant this was meant for.
    const meant = get().assistantId
    if (switchPromise) await switchPromise
    const movedOn = () => meant !== null && get().assistantId !== meant
    if (movedOn()) {
      turnFailed = 'not sent'
      if (!get().error) set({ error: 'The assistant changed — nothing was sent.' })
      return
    }
    let { sessionId } = get()
    if (!sessionId) {
      const info = await get().ensureSession()
      if (!info || movedOn()) {
        turnFailed = 'not sent'
        if (!get().error) set({ error: "Couldn't open the Assistant — nothing was sent." })
        return
      }
      sessionId = info.session_id
      if (get().panelOpen) {
        setActiveSub(sessionId)
        if (!historyReady) await loadHistory(sessionId)
      }
    }
    const tempId = `voice-${Date.now()}-${Math.random().toString(36).slice(2)}`
    // The utterance that talked over the assistant tells the model so:
    // it must not restate the part of its reply the user never heard.
    const interrupted = interruptPending
    interruptPending = false
    awaitingReply = true
    // Safety net: an utterance that never gets an `agent-start` must not
    // leave the status on "Thinking" (and the room floor taken) for good.
    clearNoAnswer()
    clearLimitStop()
    const sentTo = get().assistantId
    noAnswerTimer = setTimeout(() => {
      noAnswerTimer = null
      // A turn that is running will end by itself and free the status.
      if (!awaitingReply || agentRunning || get().assistantId !== sentTo) return
      awaitingReply = false
      turnFailed = 'no answer'
      stopThinking('no answer')
      set({ error: `No answer from ${activeName()} — try again.` })
      refreshStatus()
    }, NO_ANSWER_MS)
    startThinking()
    reportActivity('sent')
    if (!opts.keepNotice) showNotice(null)
    set((s) => ({
      pending: [...s.pending, { tempId, text, ts: Date.now() }],
      interim: '',
      error: null,
    }))
    refreshStatus()
    try {
      // After a barge-in, let the interrupt land first so this message
      // starts a fresh turn instead of queueing behind the old one.
      if (interruptInFlight) await interruptInFlight
      const res = await authedFetch(`/api/sessions/${sessionId}/message`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          text: interrupted ? INTERRUPT_MARKER + text : text,
          source,
        }),
      })
      if (!res.ok) {
        const err = (await res.json().catch(() => null)) as { error?: string } | null
        throw new Error(err?.error ?? `Send failed (${res.status}).`)
      }
    } catch (e) {
      awaitingReply = false
      clearNoAnswer()
      turnFailed = 'send failed'
      stopThinking('send failed')
      set((s) => ({
        pending: s.pending.filter((p) => p.tempId !== tempId),
        error: e instanceof Error ? e.message : "Couldn't send that. Please try again.",
      }))
      refreshStatus()
    }
  }

  /** Resolves once the assistant that was just asked has finished
   *  answering (or the round was cancelled, or two minutes passed). */
  const untilFloorFree = (round: number) =>
    new Promise<void>((resolve) => {
      const started = Date.now()
      const timer = setInterval(() => {
        const waited = Date.now() - started
        if (
          round !== everyoneRound ||
          !get().roomMode ||
          !get().panelOpen ||
          (waited > 600 && floorIsFree()) ||
          waited > 120_000
        ) {
          clearInterval(timer)
          resolve()
        }
      }, 300)
    })

  /** "Everyone, …": ask each assistant in turn, the one being talked to
   *  first, each answering in its own voice before the next is asked. Only
   *  assistants that already have a conversation take part. */
  const askEveryone = async (text: string, source: 'voice-mic' | 'voice-typed') => {
    const round = ++everyoneRound
    roundActive = true
    /** Not replaced by a newer utterance, and still in room mode. */
    const live = () => round === everyoneRound && get().roomMode && get().panelOpen
    const { assistants, assistantId: origin } = get()
    const ready = [
      ...assistants.filter((a) => a.id === origin),
      ...assistants.filter((a) => a.id !== origin && a.session_id),
    ]
    const order = ready.slice(0, MAX_ROOM_ASSISTANTS)
    // Who is left out, and why.
    const notes = assistants
      .filter((a) => a.id !== origin && !a.session_id)
      .map((a) => `Skipped ${a.name}: not ready.`)
    if (ready.length > order.length) {
      notes.push(`Only the first ${MAX_ROOM_ASSISTANTS} assistants are asked.`)
    }
    const failed: string[] = []
    try {
      for (const [i, a] of order.entries()) {
        if (!live()) return
        set({ round: { index: i + 1, total: order.length, name: a.name } })
        // A failed switch says why (in `error`) and leaves the page on the
        // previous assistant: nothing is sent there, the round goes on.
        if (get().assistantId !== a.id && !(await doSwitch(a.id))) {
          if (!live()) return
          failed.push(a.name)
          continue
        }
        if (!live() || get().assistantId !== a.id) return
        await sendNow(text, source)
        await untilFloorFree(round)
        if (round === everyoneRound && turnFailed) failed.push(a.name)
      }
      if (!live()) return
      set({ round: null })
      // Back to whoever the user was talking to before the round.
      let back = ''
      const home = origin ? get().assistants.find((a) => a.id === origin) : undefined
      if (home && get().assistantId !== home.id) {
        if (await doSwitch(home.id)) back = `Now talking to ${home.name}.`
        if (round !== everyoneRound) return
      }
      if (failed.length > 0) notes.push(`No answer from ${failed.join(', ')}.`)
      const summary = [...notes, back].filter(Boolean).join(' ')
      if (summary) showNotice(summary)
    } finally {
      if (round === everyoneRound) {
        roundActive = false
        if (get().round) set({ round: null })
      }
    }
  }
  // ── Which assistant is being talked to ──
  /** Keep the panel's live-stream subscription on exactly one session
   *  (`null` = none), so a switch can never leak one. */
  const setActiveSub = (sessionId: string | null) => {
    if (activeSub === sessionId) return
    const ws = useWsStore.getState()
    if (activeSub) ws.unsubscribe(activeSub)
    if (sessionId) ws.subscribe(sessionId)
    activeSub = sessionId
  }

  type SessionResult =
    | { ok: true; info: VoiceSessionInfo }
    | {
        ok: false
        /** The whole message, as shown when opening the Assistant fails. */
        message: string
        /** The cause alone, to put inside a longer sentence. */
        reason: string
        /** The server no longer has this assistant. */
        gone: boolean
      }

  /** Get-or-create `assistant`'s voice session (`null` = the default
   *  one). Changes no state: the caller decides whether the answer still
   *  counts. */
  const requestSession = async (
    assistant: string | null,
    model?: string,
  ): Promise<SessionResult> => {
    try {
      const res = await authedFetch('/api/voice/session', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          ...(model ? { model } : {}),
          ...(assistant ? { assistant } : {}),
        }),
      })
      if (!res.ok) {
        const err = (await res.json().catch(() => null)) as { error?: string } | null
        return {
          ok: false,
          message: err?.error ?? `Couldn't open the Assistant (${res.status}).`,
          reason: err?.error?.replace(/[.\s]+$/, '') || `the server answered ${res.status}`,
          gone:
            res.status === 404 && assistant !== null && /no such assistant/i.test(err?.error ?? ''),
        }
      }
      return { ok: true, info: (await res.json()) as VoiceSessionInfo }
    } catch {
      return {
        ok: false,
        message: "Couldn't reach the server to open the Assistant.",
        reason: "the server can't be reached",
        gone: false,
      }
    }
  }

  const applySession = (info: VoiceSessionInfo) => {
    setActiveAssistantId(info.assistant_id)
    set((s) => ({
      sessionId: info.session_id,
      model: info.model,
      assistantId: info.assistant_id,
      // A different session id means a fresh transcript.
      events: s.sessionId === info.session_id ? s.events : [],
      pending: s.sessionId === info.session_id ? s.pending : [],
      sessionFailed: false,
    }))
  }

  /** The open conversation, in the shape `ensureSession` answers with. */
  const currentSession = (): VoiceSessionInfo | null => {
    const { sessionId, model, assistantId } = get()
    if (!sessionId || !assistantId) return null
    return { session_id: sessionId, model: model ?? '', assistant_id: assistantId }
  }

  interface SwitchOptions {
    speakFromSeq?: number
    /** Shown while and after the switch ("Nova was deleted. Now …"). */
    notice?: string
    /** The previous assistant is gone: there is nothing to go back to. */
    noRevert?: boolean
  }

  /** Talk to assistant `id`. From its first line until it resolves, nothing
   *  can be posted to the previous assistant: `sessionId` is null and the
   *  old stream is dropped. `false` = the page is not on `id`. */
  const doSwitch = (id: string, opts: SwitchOptions = {}): Promise<boolean> => {
    const prev = get()
    if (id === prev.assistantId) {
      if (switchPromise) return switchPromise
      if (prev.sessionId) return Promise.resolve(true)
    }
    const gen = ++switchGen
    const nameOf = (assistant: string | null) =>
      prev.assistants.find((a) => a.id === assistant)?.name
    const target = nameOf(id) ?? 'that assistant'
    // The other assistant's reply must not keep talking over this one, and
    // its held events and running turn are not this one's.
    resetLoop()
    speakFromSeq = opts.speakFromSeq ?? null
    historyRequestId++
    setActiveSub(null)
    setActiveAssistantId(id)
    set({
      assistantId: id,
      sessionId: null,
      events: [],
      pending: [],
      interim: '',
      error: null,
      sessionFailed: false,
      actions: [],
    })
    showNotice(opts.notice ?? null)
    refreshStatus()

    const attempt = async (): Promise<boolean> => {
      const r = await requestSession(id)
      // A newer switch took over (A→B→C by fast clicks ends on C).
      if (gen !== switchGen) return false
      if (r.ok) {
        applySession(r.info)
        if (get().panelOpen) {
          setActiveSub(r.info.session_id)
          if (get().prefs.thinkingFiller) prepareFillers(activeVoice(), thinkingOut())
          void get().refreshActions()
          await loadHistory(r.info.session_id)
          if (gen !== switchGen) return false
        }
        syncRoomSubscriptions()
        void get().loadAssistants()
        return true
      }
      // Nothing to go back to (or this was a retry of the same assistant).
      if (opts.noRevert || !prev.assistantId || prev.assistantId === id) {
        showNotice(null)
        set({ error: `Couldn't open ${target}: ${r.reason}.`, sessionFailed: true })
        return false
      }
      // Back to the previous assistant: its id, session, stream, transcript.
      switchGen++
      const back = nameOf(prev.assistantId) ?? 'the previous assistant'
      setActiveAssistantId(prev.assistantId)
      set({
        assistantId: prev.assistantId,
        sessionId: prev.sessionId,
        model: prev.model,
        events: [],
        pending: [],
        actions: [],
        error: `Couldn't switch to ${target}: ${r.reason}. Still talking to ${back}.`,
      })
      showNotice(null)
      refreshStatus()
      if (prev.sessionId && get().panelOpen) {
        setActiveSub(prev.sessionId)
        void get().refreshActions()
        await loadHistory(prev.sessionId)
      }
      syncRoomSubscriptions()
      // The roster still listed an assistant the server no longer has.
      if (r.gone) void get().loadAssistants()
      return false
    }
    const run: Promise<boolean> = attempt().finally(() => {
      if (switchPromise === run) switchPromise = null
    })
    switchPromise = run
    return run
  }
  // ── Pending actions (gated tool calls waiting on the user) ──
  const onActionEvent = () => {
    void get().refreshActions()
  }

  /** Press Confirm / Cancel on the server. `null` on success, else the
   *  message to show on the card. */
  const resolveAction = async (id: string, verb: 'confirm' | 'cancel'): Promise<string | null> => {
    try {
      const res = await authedFetch(`/api/voice/actions/${encodeURIComponent(id)}/${verb}`, {
        method: 'POST',
      })
      if (!res.ok) {
        const err = (await res.json().catch(() => null)) as { error?: string } | null
        void get().refreshActions()
        return err?.error ?? `Couldn't ${verb} that (${res.status}).`
      }
      set((s) => ({ actions: s.actions.filter((a) => a.id !== id) }))
      return null
    } catch {
      return "Couldn't reach the server."
    }
  }

  /** A spoken "yes" / "no" while exactly one action waits presses its
   *  button — the recognizer is the user's own voice in this browser, unlike
   *  anything the model writes. `true` when the utterance was used up. */
  const pressBySpeech = (text: string): boolean => {
    const { actions } = get()
    if (actions.length !== 1) return false
    const decision = spokenDecision(text)
    if (!decision) return false
    voiceLog(`spoken ${decision} presses action ${actions[0].id}`)
    void resolveAction(actions[0].id, decision === 'yes' ? 'confirm' : 'cancel').then((err) => {
      if (err) set({ error: err })
    })
    return true
  }

  return {
    prefs: loadPrefs(),
    setPrefs: (patch) => {
      const prefs = { ...get().prefs, ...patch }
      savePrefs(prefs)
      set({ prefs })
      if (get().panelOpen && prefs.thinkingFiller) prepareFillers(activeVoice(), thinkingOut())
    },
    recognitionSupported: engine().supportsRecognition(),
    panelOpen: false,
    sessionId: null,
    model: null,
    assistants: [],
    assistantTemplates: [],
    maxAssistants: 8,
    assistantId: null,
    roomMode: loadRoomMode(),
    setRoomMode: (on) => {
      try {
        localStorage.setItem(ROOM_MODE_KEY, on ? '1' : '0')
      } catch {
        /* private mode: the choice lasts for this page */
      }
      set({ roomMode: on })
      syncRoomSubscriptions()
      if (on) {
        if (get().panelOpen) startRoomTimer()
      } else {
        stopRoomTimer()
        everyoneRound++
        roundActive = false
        if (get().round) set({ round: null })
      }
    },
    status: 'idle',
    micOn: false,
    interim: '',
    speakingText: '',
    heard: '',
    turnUnfinished: false,
    events: [],
    pending: [],
    error: null,
    notice: null,
    round: null,
    sessionFailed: false,
    actions: [],

    ensureSession: async (model) => {
      // A switch in flight opens the session itself.
      if (switchPromise) {
        await switchPromise
        if (!model) return currentSession()
      }
      const gen = switchGen
      const wanted = get().assistantId
      const r = await requestSession(wanted, model)
      if (gen !== switchGen) {
        // Asked for the assistant talked to before a switch: that answer
        // must not replace the new assistant's session.
        if (switchPromise) await switchPromise
        return currentSession()
      }
      if (r.ok) {
        applySession(r.info)
        return r.info
      }
      if (r.gone && wanted) {
        // Deleted elsewhere: the roster reload moves to the default one.
        await get().loadAssistants()
        if (get().assistantId !== wanted) return currentSession()
      }
      set({ error: r.message, sessionFailed: get().sessionId === null })
      return null
    },
    setModel: async (model) => {
      const info = await get().ensureSession(model)
      // The picker closed on the new choice: say that it did not take.
      if (!info) {
        const why = get().error
        set({
          error: why
            ? `Couldn't change the model. ${why}`
            : "Couldn't change the model — try again.",
        })
      }
    },

    loadAssistants: async () => {
      let body: { assistants: AssistantInfo[]; max: number; templates: AssistantTemplate[] }
      try {
        const res = await authedFetch('/api/assistants')
        if (!res.ok) throw new Error(`roster ${res.status}`)
        body = (await res.json()) as typeof body
      } catch {
        // Keep the roster already shown; say so once, not on every poll.
        if (!rosterLoadFailed && !get().error) set({ error: ROSTER_ERROR })
        rosterLoadFailed = true
        return
      }
      rosterLoadFailed = false
      const before = get().assistants
      set((s) => ({
        assistants: body.assistants,
        assistantTemplates: body.templates,
        maxAssistants: body.max,
        error: s.error === ROSTER_ERROR ? null : s.error,
      }))
      // The assistant being talked to was deleted elsewhere: move to the
      // default one and say so. (A switch in flight settles this itself.)
      const current = get().assistantId
      if (current && !switchPromise && !body.assistants.some((a) => a.id === current)) {
        const fallback = body.assistants.find((a) => a.is_default) ?? body.assistants[0]
        if (fallback) {
          const old = before.find((a) => a.id === current)?.name ?? 'That assistant'
          await doSwitch(fallback.id, {
            noRevert: true,
            notice: `${old} was deleted. Now talking to ${fallback.name}.`,
          })
          return
        }
      }
      syncRoomSubscriptions()
    },

    switchAssistant: (id, opts) => doSwitch(id, { speakFromSeq: opts?.speakFromSeq }),

    saveAssistant: async (id, draft) => {
      try {
        const res = await authedFetch(
          id ? `/api/assistants/${encodeURIComponent(id)}` : '/api/assistants',
          {
            method: id ? 'PATCH' : 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(draft),
          },
        )
        if (!res.ok) {
          const err = (await res.json().catch(() => null)) as {
            error?: string
            code?: string
          } | null
          return {
            message: err?.error ?? `Couldn't save the assistant (${res.status}).`,
            code: err?.code ?? null,
          }
        }
        const saved = (await res.json()) as AssistantInfo & { warning?: string }
        const before = id ? get().assistants.find((a) => a.id === id) : undefined
        await get().loadAssistants()
        // A new assistant is the one the user wants to talk to next.
        const opened = id ? true : await get().switchAssistant(saved.id)
        if (typeof saved.warning === 'string' && saved.warning) {
          // Created, but its conversation could not be opened yet. What the
          // failed switch itself reported stays in `error`.
          showNotice(saved.warning)
        } else if (!id) {
          if (opened) showNotice(`${saved.name} is ready.`)
        } else {
          const said: string[] = []
          if (before && before.name !== saved.name) {
            said.push(`${before.name} is now called ${saved.name}.`)
          }
          if (saved.is_default && before && !before.is_default) {
            said.push(
              `${saved.name} now answers when no name is said. Scheduled tasks with no assistant run with ${saved.name}.`,
            )
          }
          if (said.length > 0) showNotice(said.join(' '))
        }
        return null
      } catch {
        return { message: "Couldn't reach the server to save the assistant.", code: null }
      }
    },

    deleteAssistant: async (id, options) => {
      try {
        const name = get().assistants.find((a) => a.id === id)?.name ?? 'The assistant'
        const wasActive = get().assistantId === id
        if (get().assistantId === id) {
          const fallback = get().assistants.find((a) => a.is_default && a.id !== id)
          // Never delete the assistant the page is still talking to.
          if (fallback && !(await get().switchAssistant(fallback.id))) {
            return get().error ?? `Couldn't switch to ${fallback.name}, so nothing was deleted.`
          }
        }
        const url = `/api/assistants/${encodeURIComponent(id)}`
        const res = options
          ? await authedFetch(`${url}/delete`, {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify(options),
            })
          : await authedFetch(url, { method: 'DELETE' })
        if (!res.ok) {
          const err = (await res.json().catch(() => null)) as { error?: string } | null
          return err?.error ?? `Couldn't delete the assistant (${res.status}).`
        }
        // Older servers answer 204 with no body.
        const moved =
          res.status === 204
            ? null
            : ((await res.json().catch(() => null)) as {
                moved_tasks?: number
                moved_updates?: number
                moved_to?: string
                removed_skills?: string[]
                memory_item?: string | null
              } | null)
        await get().loadAssistants()
        const what = describeMoved(moved?.moved_tasks ?? 0, moved?.moved_updates ?? 0)
        const to =
          moved?.moved_to ||
          get().assistants.find((a) => a.is_default)?.name ||
          'the default assistant'
        const said = [
          what
            ? `${name} was deleted. Its ${what} moved to ${to}.`
            : wasActive
              ? `${name} was deleted. Now talking to ${activeName()}.`
              : `${name} was deleted.`,
        ]
        const removed = moved?.removed_skills ?? []
        if (removed.length > 0) said.push(`Removed ${removed.join(', ')}.`)
        if (moved?.memory_item) said.push(`Its memory is kept as “${moved.memory_item}”.`)
        showNotice(said.join(' '))
        return null
      } catch {
        return "Couldn't reach the server to delete the assistant."
      }
    },

    openPanel: async () => {
      if (get().panelOpen) return
      // Still inside the click that opened the panel: unlock speech output
      // and open the mic now — both are gated on a user gesture.
      resetLoop()
      engine().unlockSynthesis()
      set({ panelOpen: true, error: null })
      const { prefs, recognitionSupported } = get()
      if (prefs.thinkingFiller) prepareFillers(activeVoice(), thinkingOut())
      if (prefs.autoListen && recognitionSupported) setMic(true)
      else refreshStatus()
      const info = await get().ensureSession()
      if (!info || !get().panelOpen) return
      const ws = useWsStore.getState()
      if (!liveListener) {
        liveListener = onLiveEvent
        ws.addEventListener(liveListener)
      }
      setActiveSub(info.session_id)
      window.removeEventListener('peckboard:voice-action', onActionEvent)
      window.addEventListener('peckboard:voice-action', onActionEvent)
      startPresence()
      // Names to listen for (call by name), wherever the panel was opened.
      void get().loadAssistants()
      startRoomTimer()
      void get().refreshActions()
      await loadHistory(info.session_id)
    },

    closePanel: () => {
      const { panelOpen } = get()
      if (!panelOpen) return
      micWanted = false
      stopRecognition()
      resetLoop()
      historyRequestId++
      const ws = useWsStore.getState()
      if (liveListener) {
        ws.removeEventListener(liveListener)
        liveListener = null
      }
      window.removeEventListener('peckboard:voice-action', onActionEvent)
      stopPresence()
      setActiveSub(null)
      set({ panelOpen: false, micOn: false, status: 'idle', interim: '', round: null })
      syncRoomSubscriptions()
      stopRoomTimer()
    },

    toggleMic: () => {
      engine().unlockSynthesis()
      if (micWanted) {
        setMic(false)
        return
      }
      if (!get().recognitionSupported) {
        set({ error: 'Speech recognition is not available in this browser.' })
        return
      }
      set({ error: null })
      setMic(true)
    },

    stopSpeaking: () => {
      if (speakingNow || queuedSpeechCount() > 0 || agentRunning) interruptPending = true
      cancelSpeech('Stop speaking button')
      if (agentRunning) muteTurn = true
      refreshStatus()
    },

    sendText: async (raw, source = 'voice-typed') => {
      let text = raw.trim()
      if (!text) return
      // A new utterance ends an "everyone" round in progress.
      everyoneRound++
      roundActive = false
      if (get().round) set({ round: null })
      // Call by name: "Hey Nova, …" goes to Nova, in Nova's conversation.
      // Names are looked for before "everyone".
      const called = addressedAssistant(text, get().assistants)
      if (!called && get().roomMode) {
        const all = addressedEveryone(text)
        if (all?.rest) {
          await askEveryone(all.rest, source)
          return
        }
      }
      // Naming the assistant already being talked to changes nothing.
      if (called && called.id !== get().assistantId) {
        const name = get().assistants.find((a) => a.id === called.id)?.name ?? 'that assistant'
        // Nobody clicked: say who is being talked to now.
        await doSwitch(called.id, { notice: `Now talking to ${name}.` })
        if (get().assistantId !== called.id) {
          // Never fall through to whoever is being talked to instead. A
          // failed switch already said why; keep that.
          const why = get().error
          if (!why) set({ error: `Couldn't reach ${name} — nothing was sent.` })
          else if (called.rest) set({ error: `${why} Nothing was sent.` })
          return
        }
        // Only the name was said: that assistant is listening now.
        if (!called.rest) return
        text = called.rest
        // The switch was announced a moment ago: this send keeps it up.
        await sendNow(text, source, { keepNotice: true })
        return
      }
      await sendNow(text, source)
    },

    testVoice: () => {
      engine().unlockSynthesis()
      cancelSpeech('test voice')
      speakErrorShown = false
      const { prefs } = get()
      engine().speak('Hi, this is your Peckboard Assistant.', {
        voiceURI: prefs.voiceURI,
        rate: prefs.rate,
        pitch: prefs.pitch,
        onError: reportSpeakError,
        onEnd: () => {},
      })
    },

    refreshActions: async () => {
      try {
        const res = await authedFetch('/api/voice/actions')
        if (!res.ok) return
        const body = (await res.json()) as { actions: VoiceAction[] }
        const { sessionId } = get()
        // Only the open conversation's actions; none while there is none
        // (mid-switch), or a spoken "yes" could press another assistant's.
        set({ actions: sessionId ? body.actions.filter((a) => a.session_id === sessionId) : [] })
      } catch {
        /* best-effort; the next voice-action event refetches */
      }
    },

    confirmAction: (id) => resolveAction(id, 'confirm'),

    cancelAction: (id) => resolveAction(id, 'cancel'),

    clearError: () => set({ error: null }),

    clearNotice: () => showNotice(null),

    unlockSpeech: () => engine().unlockSynthesis(),
  }
})

// Choosing speech-server recognition (or learning that no server is saved)
// changes whether this browser can listen at all — e.g. an Android WebView
// with no webkitSpeechRecognition.
useSpeechRecognitionPrefs.subscribe(() => {
  const recognitionSupported = engine().supportsRecognition()
  if (useVoiceStore.getState().recognitionSupported !== recognitionSupported) {
    useVoiceStore.setState({ recognitionSupported })
  }
})

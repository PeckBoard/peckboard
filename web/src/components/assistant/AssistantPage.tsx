import { useEffect, useMemo, useState } from 'react'
import { useAssistantActivity } from '../../store/assistantActivity'
import { useAssistantMedia } from '../../store/assistantMedia'
import { useAssistantTopics } from '../../store/assistantTopics'
import { useRepeatingTasksStore } from '../../store/repeatingTasks'
import { useResourcesStore } from '../../store/resources'
import { useVoiceStore } from '../../store/voice'
import { audioLevels, useOrbState } from '../../voice/levels'
import { VOICE_STATUS_LABEL } from '../../voice/statusLabel'
import '../../styles/assistant.css'
import ModelPicker from '../ModelPicker'
import { NO_VOICE_INPUT } from '../VoiceDock'
import AssistantActivity from './AssistantActivity'
import AssistantSwitcher from './AssistantSwitcher'
import AssistantCaptions from './AssistantCaptions'
import AssistantOrb from './AssistantOrb'
import AssistantEmbedCard from './AssistantEmbedCard'
import AssistantMediaStage from './AssistantMediaStage'
import AssistantTranscriptDrawer from './AssistantTranscriptDrawer'
import AssistantUpcoming from './AssistantUpcoming'
import TopicRing from './TopicRing'
import { upcomingAssistantTasks } from './upcoming'
import { useActiveTaskOwner } from './useActiveTaskOwner'
import { useAbsorbAnimation } from './useAbsorbAnimation'

function MicIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden>
      <rect x="9" y="3" width="6" height="11" rx="3" />
      <path d="M5 11a7 7 0 0 0 14 0M12 18v3M8 21h8" />
    </svg>
  )
}

function TranscriptIcon() {
  return (
    <svg viewBox="0 0 24 24" aria-hidden>
      <path d="M4 5h16M4 10h16M4 15h10M4 20h7" />
    </svg>
  )
}

export default function AssistantPage() {
  const topics = useAssistantTopics((state) => state.topics)
  const currentId = useAssistantTopics((state) => state.currentId)
  const loading = useAssistantTopics((state) => state.loading)
  const error = useAssistantTopics((state) => state.error)
  const orbState = useOrbState()
  const mediaOpen = useAssistantMedia((state) => state.media !== null)

  const recognitionSupported = useVoiceStore((state) => state.recognitionSupported)
  const panelOpen = useVoiceStore((state) => state.panelOpen)
  const micOn = useVoiceStore((state) => state.micOn)
  const openPanel = useVoiceStore((state) => state.openPanel)
  const toggleMic = useVoiceStore((state) => state.toggleMic)
  const unlockSpeech = useVoiceStore((state) => state.unlockSpeech)
  const assistantId = useVoiceStore((state) => state.assistantId)
  const [transcriptOpen, setTranscriptOpen] = useState(false)
  const [upcomingOpen, setUpcomingOpen] = useState(false)
  const [micNoteDismissed, setMicNoteDismissed] = useState(false)
  const voiceError = useVoiceStore((state) => state.error)
  const voiceNotice = useVoiceStore((state) => state.notice)
  const round = useVoiceStore((state) => state.round)
  const sessionFailed = useVoiceStore((state) => state.sessionFailed)
  const clearError = useVoiceStore((state) => state.clearError)
  const clearNotice = useVoiceStore((state) => state.clearNotice)
  // With several assistants the status says whose it is.
  const activeName = useVoiceStore((state) =>
    state.assistants.length > 1
      ? (state.assistants.find((a) => a.id === state.assistantId)?.name ?? null)
      : null,
  )
  const model = useVoiceStore((state) => state.model)
  const setModel = useVoiceStore((state) => state.setModel)
  const models = useResourcesStore((state) => state.models)
  const fetchModels = useResourcesStore((state) => state.fetchModels)
  const tasks = useRepeatingTasksStore((state) => state.tasks)
  const owner = useActiveTaskOwner()
  const upcomingCount = useMemo(() => upcomingAssistantTasks(tasks, owner).length, [tasks, owner])

  const { absorbing, displayedId, durationMs } = useAbsorbAnimation(topics, currentId)
  const displayedTopic = useMemo(
    () => topics.find((topic) => topic.id === displayedId) ?? null,
    [displayedId, topics],
  )

  useEffect(() => {
    void useAssistantTopics.getState().load()
    void useVoiceStore.getState().openPanel()
    void useRepeatingTasksStore
      .getState()
      .fetchTasks()
      .catch(() => undefined)
    return useAssistantActivity.getState().start()
  }, [])

  // Talking to another assistant: its own topics, held updates and linked
  // sessions replace the previous one's.
  useEffect(() => {
    if (!assistantId) return
    void useAssistantTopics.getState().load()
    void useAssistantActivity.getState().loadQueue()
    void useAssistantActivity.getState().loadLinked()
  }, [assistantId])

  useEffect(() => {
    if (models.length === 0) void fetchModels()
  }, [models.length, fetchModels])

  const handleListen = () => {
    if (!panelOpen) {
      void openPanel()
      return
    }
    toggleMic()
  }

  return (
    <main
      className="assistant-page"
      data-testid="assistant-page"
      data-state={orbState}
      data-transcript-open={transcriptOpen ? 'true' : 'false'}
      data-upcoming-open={upcomingOpen ? 'true' : 'false'}
      data-media-open={mediaOpen ? 'true' : 'false'}
      onPointerDown={unlockSpeech}
    >
      <div className="assistant-ambient assistant-ambient-one" aria-hidden />
      <div className="assistant-ambient assistant-ambient-two" aria-hidden />

      <div
        className="assistant-status"
        data-testid="assistant-status"
        role="status"
        aria-live="polite"
      >
        <span
          className="assistant-status-dot"
          data-testid="assistant-status-dot"
          data-state={orbState}
          aria-hidden
        />
        <span className="assistant-status-label" data-testid="assistant-status-label">
          {activeName && <span className="assistant-status-name">{activeName}</span>}
          {activeName && <span className="assistant-status-sep"> · </span>}
          <span>{VOICE_STATUS_LABEL[orbState]}</span>
        </span>
      </div>

      <AssistantActivity />

      <div className="assistant-toolbar">
        <AssistantSwitcher />
        <ModelPicker
          value={model ?? ''}
          onChange={(id) => {
            if (id && id !== model) void setModel(id)
          }}
          models={models}
          ariaLabel="Assistant model"
          testId="assistant-model"
          triggerClassName="assistant-chip assistant-chip-button assistant-model-trigger"
          align="right"
          emptyHint="Loading models…"
          onOpen={fetchModels}
          valueLabel={model === null ? (sessionFailed ? 'No model' : 'Loading…') : undefined}
        />
        <button
          type="button"
          className="assistant-chip assistant-chip-button"
          data-testid="assistant-upcoming-toggle"
          aria-expanded={upcomingOpen}
          onClick={() => setUpcomingOpen((o) => !o)}
        >
          Upcoming
          {upcomingCount > 0 && <span className="assistant-chip-count">{upcomingCount}</span>}
        </button>
      </div>

      <AssistantMediaStage />

      <TopicRing
        topics={topics}
        currentId={currentId}
        absorbing={absorbing}
        absorbDurationMs={durationMs}
        compact={mediaOpen}
        onFocus={(id) => void useAssistantTopics.getState().focus(id)}
      >
        <AssistantOrb
          state={orbState}
          audioLevels={audioLevels}
          currentTopic={displayedTopic}
          expanded={currentId !== null}
          absorbing={absorbing !== null}
        />
      </TopicRing>

      {/* Everything the page has to say, in one stack so two messages never
          sit on top of each other: failures stay until dismissed, the rest
          comes and goes. */}
      <div className="assistant-page-notices" data-testid="assistant-page-notices">
        {loading && topics.length === 0 && (
          <div className="assistant-page-notice" role="status">
            Gathering topics…
          </div>
        )}
        {error && (
          <div className="assistant-page-notice assistant-page-error" role="alert">
            {error}
          </div>
        )}
        {/* With the transcript open, the voice panel in it shows these: the
            same message is never on screen twice. */}
        {voiceError && !transcriptOpen && (
          <div
            className="assistant-page-notice assistant-page-error"
            role="alert"
            data-testid="assistant-page-error"
          >
            <span>{voiceError}</span>
            <button
              type="button"
              className="assistant-chip-dismiss"
              aria-label="Dismiss this error"
              data-testid="assistant-page-error-dismiss"
              onClick={clearError}
            >
              ×
            </button>
          </div>
        )}
        {round && (
          <div
            className="assistant-page-notice"
            role="status"
            aria-live="polite"
            data-testid="assistant-page-round"
          >
            Asking everyone — {round.name} ({round.index} of {round.total})
          </div>
        )}
        {voiceNotice && !transcriptOpen && (
          <div
            className="assistant-page-notice"
            role="status"
            aria-live="polite"
            data-testid="assistant-page-notice-voice"
          >
            <span>{voiceNotice}</span>
            <button
              type="button"
              className="assistant-chip-dismiss"
              aria-label="Dismiss this message"
              data-testid="assistant-page-notice-dismiss"
              onClick={clearNotice}
            >
              ×
            </button>
          </div>
        )}
        {!recognitionSupported && !micNoteDismissed && (
          <div
            className="assistant-page-notice"
            id="assistant-mic-reason"
            data-testid="assistant-mic-reason"
          >
            <span>
              {NO_VOICE_INPUT} <a href="/settings/assistant">Speech settings</a>
            </span>
            <button
              type="button"
              className="assistant-chip-dismiss"
              aria-label="Dismiss this message"
              onClick={() => setMicNoteDismissed(true)}
            >
              ×
            </button>
          </div>
        )}
      </div>
      <AssistantCaptions />
      <AssistantEmbedCard />
      <button
        type="button"
        className="assistant-corner-button assistant-listen"
        data-testid="assistant-listen"
        data-active={micOn ? 'true' : 'false'}
        aria-label={micOn ? 'Mute microphone' : 'Start listening'}
        aria-pressed={micOn}
        disabled={!recognitionSupported}
        aria-describedby={
          !recognitionSupported && !micNoteDismissed ? 'assistant-mic-reason' : undefined
        }
        title={
          recognitionSupported ? (micOn ? 'Mute microphone' : 'Start listening') : NO_VOICE_INPUT
        }
        onClick={handleListen}
      >
        <MicIcon />
        <span>{micOn ? 'Listening' : 'Listen'}</span>
      </button>

      <button
        type="button"
        className="assistant-corner-button assistant-transcript-toggle"
        data-testid="assistant-transcript-toggle"
        aria-label={transcriptOpen ? 'Close transcript' : 'Open transcript'}
        aria-expanded={transcriptOpen}
        onClick={() => setTranscriptOpen((open) => !open)}
      >
        <TranscriptIcon />
        <span>Transcript</span>
      </button>

      <AssistantTranscriptDrawer open={transcriptOpen} />
      <AssistantUpcoming open={upcomingOpen} onClose={() => setUpcomingOpen(false)} />
    </main>
  )
}

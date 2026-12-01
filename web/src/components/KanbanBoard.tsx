import { useCallback, useEffect, useRef, useState } from 'react'
import { useProjectsStore, type PendingQuestion } from '../store/projects'
import { useResourcesStore } from '../store/resources'
import { useWsStore } from '../store/ws'
import { useUiStore } from '../store/ui'
import { authedFetch } from '../store/auth'
import { useMentions, filterMentions } from '../hooks/useMentions'
import type { Card, Event, LimitWait, Project, ReviewVerdict } from '../types/api'
import CardFormModal from './CardFormModal'
import CardSessionsModal from './CardSessionsModal'
import { formatRelativeTime } from '../lib/review'
import EditProjectModal from './EditProjectModal'
import Dropdown, { MenuButton, type MenuItem } from './Dropdown'
import ConfirmDialog from './ConfirmDialog'
import Modal from './Modal'
import WorkerComms from './WorkerComms'
import ProjectTodoSummary from './ProjectTodoSummary'
import SafeMarkdown from './SafeMarkdown'
import { chatMarkdownComponents } from './chat/markdown'
import { highlightPlugins } from './markdownHighlight'
import { fetchPlanId, openPlan } from '../lib/plan'
import { openReport } from '../lib/reports'
import { describeActionError } from '../utils/actionError'
import { type AnswerValue, answerText, selectedOptions, toggleOption } from '../lib/questionAnswers'
import { useProjectTodos } from '../hooks/useProjectTodos'
import {
  EMPTY_QUESTIONS,
  EMPTY_REPORTS,
  STEPS,
  THOUGHT_BUBBLE_MS,
  type PriorityInfo,
  type ThoughtBubble,
  priorityAtInsertIdx,
  priorityBadge,
  summarizeEvent,
} from './kanban/utils'
import { formatLimitReset } from './chat/events'
import { useVoiceNavStore } from '../voice/navigation'
import PriorityChevron from './kanban/PriorityChevron'
import ProjectPausedBanner from './kanban/ProjectPausedBanner'

const verdictLabel = (v: ReviewVerdict) => (v === 'pass' ? 'Passed' : 'Changes requested')
interface KanbanBoardProps {
  projectId: string
  /** Navigate to the dedicated project-todos view. */
  onOpenTodos?: () => void
  /** Plugin project-page entries to surface as toolbar buttons. */
  pluginItems?: { plugin: string; id: string; label: string }[]
  /** Open a plugin entry's full-page view by its item id. */
  onOpenPlugin?: (itemId: string) => void
}

export default function KanbanBoard({
  projectId,
  onOpenTodos,
  pluginItems,
  onOpenPlugin,
}: KanbanBoardProps) {
  // The board renders the same classic vertical-columns kanban on every
  // viewport: columns side by side, cards stacked top-to-bottom inside
  // each column. On a narrow phone the columns get narrow but the
  // shape stays consistent. DnD reorder uses a vertical midpoint test
  // against the dragged-over card.

  const projects = useProjectsStore((s) => s.projects)
  const updateProject = useProjectsStore((s) => s.updateProject)
  const cards = useProjectsStore((s) => s.cards)
  const fetchCards = useProjectsStore((s) => s.fetchCards)
  const cardsError = useProjectsStore((s) => s.cardsError)
  const cardsLoadedProjectId = useProjectsStore((s) => s.cardsLoadedProjectId)
  const updateCard = useProjectsStore((s) => s.updateCard)
  const deleteCard = useProjectsStore((s) => s.deleteCard)

  const project = projects.find((p) => p.id === projectId)
  // Spend chip: fetched once on mount + refreshed on project-update events.
  const [spendInfo, setSpendInfo] = useState<{
    spend_usd_cents: number | null
    budget_usd_cents: number | null
    budget_period: string | null
    window_reset: string | null
  } | null>(null)
  const fetchSpend = useCallback(() => {
    authedFetch(`/api/projects/${projectId}/spend`)
      .then((r) => (r.ok ? r.json() : null))
      .then((d) => {
        if (d) setSpendInfo(d)
      })
      .catch(() => {})
  }, [projectId])
  useEffect(() => {
    fetchSpend()
  }, [fetchSpend])
  const [cardFilter, setCardFilter] = useState('')
  const todosByCard = useProjectTodos(cards)
  const [selectedCard, setSelectedCard] = useState<Card | null>(null)
  // The card whose run history (CardSessionsModal) is open, stacked over
  // the card detail.
  const [sessionsCard, setSessionsCard] = useState<Card | null>(null)
  // A card the voice assistant asked to show (voice/navigation.ts): open it
  // once this board's cards are loaded. Via a timer so the effect body never
  // setStates synchronously (react-hooks/set-state-in-effect).
  const pendingVoiceCard = useVoiceNavStore((s) => s.pendingCard)
  useEffect(() => {
    if (cardsLoadedProjectId !== projectId || pendingVoiceCard?.projectId !== projectId) return
    const timer = setTimeout(() => {
      const cardId = useVoiceNavStore.getState().takePendingCard(projectId)
      const card = cards.find((c) => c.id === cardId)
      if (card) setSelectedCard(card)
    }, 0)
    return () => clearTimeout(timer)
  }, [cards, cardsLoadedProjectId, projectId, pendingVoiceCard])
  const [showAddForm, setShowAddForm] = useState(false)
  const [editingProject, setEditingProject] = useState(false)
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null)
  // Last card-delete failure, shown inside the confirm modal so a failed
  // DELETE cannot look like a silent success.
  const [deleteError, setDeleteError] = useState<string | null>(null)
  // A card awaiting "Cancel as Won't Do" confirmation. The move stops the
  // worker and lands the card in a terminal, read-only step, so it is gated
  // the same way Delete is.
  const [confirmWontDo, setConfirmWontDo] = useState<Card | null>(null)
  const [wontDoError, setWontDoError] = useState<string | null>(null)
  const [wontDoBusy, setWontDoBusy] = useState(false)
  // A pending backlog → work move awaiting confirmation, and the state of
  // that dialog's "don't ask again" tick.
  const [pendingMove, setPendingMove] = useState<{ cardId: string; targetStep: string } | null>(
    null,
  )
  const [dontAskAgain, setDontAskAgain] = useState(false)
  const skipBacklogConfirm = useUiStore((s) => s.skipBacklogConfirm)
  const setSkipBacklogConfirm = useUiStore((s) => s.setSkipBacklogConfirm)
  const [draggingCardId, setDraggingCardId] = useState<string | null>(null)
  // Active drop target. `insertIdx` is set only for an in-row reorder hover
  // (mouse is over a sibling card in the same row); a null `insertIdx` means
  // a cross-row step-move hover (the destination row shows an accept band).
  const [dragOver, setDragOver] = useState<{ step: string; insertIdx: number | null } | null>(null)
  const [cardMenuId, setCardMenuId] = useState<string | null>(null)
  // Trigger-button rect captured when the "..." menu opens, used to
  // position the fixed dropdown so it can escape any clipping ancestor
  // (modal, scroll container) and align under the trigger.
  const [cardMenuRect, setCardMenuRect] = useState<DOMRect | null>(null)
  const [cardMenuPlanId, setCardMenuPlanId] = useState<string | null>(null)
  const closeCardMenu = () => {
    setCardMenuId(null)
    setCardMenuRect(null)
    setCardMenuPlanId(null)
  }
  const openCardMenu = (cardId: string, btn: HTMLElement) => {
    if (cardMenuId === cardId) {
      closeCardMenu()
    } else {
      setCardMenuId(cardId)
      setCardMenuRect(btn.getBoundingClientRect())
      setCardMenuPlanId(null)
      void fetchPlanId({ cardId }).then(setCardMenuPlanId)
    }
  }
  const [editingCard, setEditingCard] = useState<Card | null>(null)
  const [showComms, setShowComms] = useState(false)
  // Card whose "Move" bottom sheet is open — the touch-first replacement
  // for drag. Rendered through the shared portal Modal so iOS WebKit can't
  // clip it inside the board scroller.
  const [moveSheetCard, setMoveSheetCard] = useState<Card | null>(null)
  // Cards are collapsed by default — header only. Tapping the card toggles
  // its entry in this set. Independent per card so opening one doesn't
  // collapse the others.
  const [expandedCardIds, setExpandedCardIds] = useState<Set<string>>(new Set())
  const toggleCardExpanded = (cardId: string) => {
    setExpandedCardIds((prev) => {
      const next = new Set(prev)
      if (next.has(cardId)) next.delete(cardId)
      else next.add(cardId)
      return next
    })
  }
  // One transient thought bubble per card, keyed by card id.
  const [bubbles, setBubbles] = useState<Record<string, ThoughtBubble>>({})
  const bubbleTimers = useRef<Record<string, ReturnType<typeof setTimeout>>>({})
  // Latest session→card map, read inside the (stable) event listener.
  const sessionToCardRef = useRef<Record<string, string>>({})
  // cardId -> latest worker context-window occupancy, live from streamed
  // `agent-usage` events; seeded per card by `context_tokens` on the cards
  // fetch (the badge falls back to the seed until a live event arrives).
  const [ctxByCard, setCtxByCard] = useState<Record<string, number>>({})
  // Same session→card idea as sessionToCardRef, but including
  // `last_worker_session_id` so the badge keeps updating between chunk
  // dispatches (e.g. during an auto-compaction doc turn).
  const ctxSessionToCardRef = useRef<Record<string, string>>({})
  // cardId -> error text of the worker's latest failed turn, live from
  // streamed `agent-end` events (null = a live event cleared the seed).
  // Seeded per card by `last_worker_error` on the cards fetch.
  const [errByCard, setErrByCard] = useState<Record<string, string | null>>({})
  const cardReports = useProjectsStore((s) =>
    selectedCard ? (s.cardReportsByCard[selectedCard.id] ?? EMPTY_REPORTS) : EMPTY_REPORTS,
  )
  const fetchCardReports = useProjectsStore((s) => s.fetchCardReports)

  // Fetch reports when card detail is opened
  useEffect(() => {
    if (!selectedCard) return
    fetchCardReports(projectId, selectedCard.id)
  }, [selectedCard, projectId, fetchCardReports])

  const allMentions = useMentions()
  const [mentionAutocomplete, setMentionAutocomplete] = useState<{
    eventId: string
    idx: number
    suggestions: ReturnType<typeof filterMentions>
  } | null>(null)
  const [priorities, setPriorities] = useState<PriorityInfo[]>([
    { label: 'Critical', value: 0, description: 'Blocks everything' },
    { label: 'High', value: 1, description: 'Important' },
    { label: 'Medium', value: 2, description: 'Normal' },
    { label: 'Low', value: 3, description: 'Nice to have' },
  ])
  const pendingQuestions = useProjectsStore(
    (s) => s.pendingQuestionsByProject[projectId] ?? EMPTY_QUESTIONS,
  )
  const fetchPendingQuestions = useProjectsStore((s) => s.fetchPendingQuestions)
  const [questionAnswers, setQuestionAnswers] = useState<
    Record<string, Record<number, AnswerValue>>
  >({})
  const [submittingQuestion, setSubmittingQuestion] = useState<string | null>(null)
  const [questionError, setQuestionError] = useState<string | null>(null)
  const [questionDialogOpen, setQuestionDialogOpen] = useState(false)

  const addEventListener = useWsStore((s) => s.addEventListener)
  const removeEventListener = useWsStore((s) => s.removeEventListener)
  const subscribe = useWsStore((s) => s.subscribe)
  const unsubscribe = useWsStore((s) => s.unsubscribe)

  // Fetch pending questions on mount and when events arrive
  useEffect(() => {
    fetchPendingQuestions(projectId)
  }, [fetchPendingQuestions, projectId])

  // Listen for WebSocket events to refresh pending questions
  useEffect(() => {
    const listener = (event: Event) => {
      if (event.kind === 'question' || event.kind === 'question-resolved') {
        fetchPendingQuestions(projectId)
      }
    }
    addEventListener(listener)
    return () => removeEventListener(listener)
  }, [addEventListener, removeEventListener, fetchPendingQuestions, projectId])

  // Listen for worker-question events to refresh pending questions live
  useEffect(() => {
    const handler = (e: globalThis.Event) => {
      const detail = (e as CustomEvent).detail
      const pid = detail?.data?.projectId as string | undefined
      if (pid === projectId) {
        fetchPendingQuestions(projectId)
      }
    }
    window.addEventListener('peckboard:worker-question', handler)
    return () => window.removeEventListener('peckboard:worker-question', handler)
  }, [projectId, fetchPendingQuestions])

  // Listen for card-update WebSocket events for live kanban updates
  useEffect(() => {
    const handler = (e: globalThis.Event) => {
      const detail = (e as CustomEvent).detail
      const card = detail?.data?.card as Card | undefined
      if (!card || card.project_id !== projectId) return
      // Update the card in place in the store
      useProjectsStore.setState((s) => {
        const exists = s.cards.some((c) => c.id === card.id)
        if (exists) {
          return { cards: s.cards.map((c) => (c.id === card.id ? card : c)) }
        } else {
          return { cards: [...s.cards, card] }
        }
      })
    }
    window.addEventListener('peckboard:card-update', handler)
    return () => window.removeEventListener('peckboard:card-update', handler)
  }, [projectId])

  // Listen for project-update broadcasts (pause/resume, and the
  // orchestrator flipping `budget_exhausted`) so the pause-reason and
  // budget-reached banners track the server without a refresh.
  useEffect(() => {
    const handler = (e: globalThis.Event) => {
      const detail = (e as CustomEvent).detail
      const project = detail?.data?.project as Project | undefined
      if (!project || project.id !== projectId) return
      useProjectsStore.setState((s) => ({
        projects: s.projects.map((p) => (p.id === project.id ? project : p)),
      }))
      fetchSpend()
    }
    window.addEventListener('peckboard:project-update', handler)
    return () => window.removeEventListener('peckboard:project-update', handler)
  }, [projectId, fetchSpend])

  // Listen for card-delete WebSocket events
  useEffect(() => {
    const handler = (e: globalThis.Event) => {
      const detail = (e as CustomEvent).detail
      const cardId = detail?.data?.cardId as string | undefined
      const pid = detail?.data?.projectId as string | undefined
      if (!cardId || pid !== projectId) return
      useProjectsStore.setState((s) => ({
        cards: s.cards.filter((c) => c.id !== cardId),
      }))
    }
    window.addEventListener('peckboard:card-delete', handler)
    return () => window.removeEventListener('peckboard:card-delete', handler)
  }, [projectId])

  // Keep a live session→card lookup for the thought-bubble listener, plus a
  // wider one (including resumable last-sessions) for the context badge.
  useEffect(() => {
    const map: Record<string, string> = {}
    const ctxMap: Record<string, string> = {}
    for (const c of cards) {
      if (c.worker_session_id) {
        map[c.worker_session_id] = c.id
        ctxMap[c.worker_session_id] = c.id
      }
      if (c.last_worker_session_id) ctxMap[c.last_worker_session_id] = c.id
    }
    sessionToCardRef.current = map
    ctxSessionToCardRef.current = ctxMap
  }, [cards])

  // Subscribe to every worker session so its events stream in even when no one
  // has the session's chat open. Include `last_worker_session_id` so the todo
  // aggregate keeps receiving live `todo` events after a worker finishes a
  // chunk (the orchestrator clears `worker_session_id` between dispatches). The
  // key is the sorted, deduped set of session ids, so this only re-runs when a
  // worker is added or removed.
  const workerSessionKey = [
    ...new Set(
      cards
        .flatMap((c) => [c.worker_session_id, c.last_worker_session_id])
        .filter((id): id is string => Boolean(id)),
    ),
  ]
    .sort()
    .join(',')
  useEffect(() => {
    const ids = workerSessionKey ? workerSessionKey.split(',') : []
    ids.forEach((id) => subscribe(id))
    return () => ids.forEach((id) => unsubscribe(id))
  }, [workerSessionKey, subscribe, unsubscribe])

  // Show a transient thought bubble on a card whenever its worker emits an
  // event. Only one bubble per card; a newer event replaces the current one
  // and resets the 5s dismissal timer.
  useEffect(() => {
    const timers = bubbleTimers.current
    const listener = (event: Event) => {
      // Context badge: any subscribed worker session's usage event updates
      // its card's occupancy, mirroring the chat toolbar's live badge.
      if (event.kind === 'agent-usage') {
        const ctxCard = ctxSessionToCardRef.current[event.session_id]
        const ctx = (event.data?.contextTokens as number) ?? 0
        if (ctxCard && ctx > 0) setCtxByCard((prev) => ({ ...prev, [ctxCard]: ctx }))
        return
      }
      // Error badge: a failed agent-end (crash, or a Completed turn carrying
      // an `error`, e.g. an expired login) marks the card; the next
      // agent-start (respawn / retry underway) clears it.
      if (event.kind === 'agent-end') {
        const errCard = ctxSessionToCardRef.current[event.session_id]
        if (errCard) {
          const crashed = (event.data?.status as string) === 'crashed'
          const errText = crashed
            ? ((event.data?.reason as string) ?? 'Agent crashed')
            : typeof event.data?.error === 'string' && event.data.error !== ''
              ? (event.data.error as string)
              : null
          setErrByCard((prev) => ({ ...prev, [errCard]: errText }))
        }
      }
      if (event.kind === 'agent-start') {
        const errCard = ctxSessionToCardRef.current[event.session_id]
        if (errCard) setErrByCard((prev) => ({ ...prev, [errCard]: null }))
      }
      // A `handover` event (worker auto-compaction) restarts the worker's
      // conversation — drop the card's live occupancy so the badge doesn't
      // keep showing the pre-compaction window until the next turn reports.
      if (event.kind === 'handover') {
        const ctxCard = ctxSessionToCardRef.current[event.session_id]
        if (ctxCard) setCtxByCard((prev) => ({ ...prev, [ctxCard]: 0 }))
      }
      const cardId = sessionToCardRef.current[event.session_id]
      if (!cardId) return
      const text = summarizeEvent(event)
      if (!text) return
      setBubbles((prev) => ({ ...prev, [cardId]: { text, key: event.seq } }))
      if (timers[cardId]) clearTimeout(timers[cardId])
      timers[cardId] = setTimeout(() => {
        delete timers[cardId]
        setBubbles((prev) => {
          if (!(cardId in prev)) return prev
          const next = { ...prev }
          delete next[cardId]
          return next
        })
      }, THOUGHT_BUBBLE_MS)
    }
    addEventListener(listener)
    return () => {
      removeEventListener(listener)
      Object.values(timers).forEach(clearTimeout)
      bubbleTimers.current = {}
    }
  }, [addEventListener, removeEventListener])

  const postQuestionResolved = async (pq: PendingQuestion, data: Record<string, unknown>) => {
    const res = await authedFetch(`/api/sessions/${pq.sessionId}/events`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ kind: 'question-resolved', data }),
    })
    if (!res.ok) {
      const body = (await res.json().catch(() => null)) as { error?: string } | null
      throw new Error(body?.error || `HTTP ${res.status}`)
    }
  }

  const handleAnswerQuestion = async (pq: PendingQuestion): Promise<boolean> => {
    const answers = questionAnswers[pq.eventId] ?? {}
    const hasAnswers = pq.questions.some((_, idx) => answerText(answers[idx]).length > 0)
    if (!hasAnswers || submittingQuestion) return false

    setSubmittingQuestion(pq.eventId)
    setQuestionError(null)
    try {
      const answerMap: Record<string, string> = {}
      pq.questions.forEach((_, idx) => {
        const val = answerText(answers[idx])
        if (val) answerMap[String(idx)] = val
      })
      await postQuestionResolved(pq, { question_id: pq.eventId, answers: answerMap })
      // Only discard the typed answers once the server accepted them.
      setQuestionAnswers((prev) => {
        const next = { ...prev }
        delete next[pq.eventId]
        return next
      })
      fetchPendingQuestions(projectId)
      return true
    } catch (e) {
      setQuestionError(describeActionError(e, "Couldn't send that answer."))
      return false
    } finally {
      setSubmittingQuestion(null)
    }
  }

  const handleDismissQuestion = async (pq: PendingQuestion): Promise<boolean> => {
    if (submittingQuestion) return false
    setSubmittingQuestion(pq.eventId)
    setQuestionError(null)
    try {
      await postQuestionResolved(pq, { question_id: pq.eventId, rejected: true })
      fetchPendingQuestions(projectId)
      return true
    } catch (e) {
      setQuestionError(describeActionError(e, "Couldn't dismiss that question."))
      return false
    } finally {
      setSubmittingQuestion(null)
    }
  }

  const setQuestionAnswer = (eventId: string, idx: number, value: string) => {
    setQuestionAnswers((prev) => ({
      ...prev,
      [eventId]: { ...(prev[eventId] ?? {}), [idx]: value },
    }))

    // Check for @ autocomplete trigger
    const atMatch = value.match(/@(\S*)$/)
    if (atMatch && allMentions.length > 0) {
      const filtered = filterMentions(allMentions, atMatch[1])
      if (filtered.length > 0) {
        setMentionAutocomplete({ eventId, idx, suggestions: filtered })
      } else {
        setMentionAutocomplete(null)
      }
    } else {
      setMentionAutocomplete(null)
    }
  }

  const insertMentionInAnswer = (eventId: string, idx: number, mention: { ref: string }) => {
    const raw = questionAnswers[eventId]?.[idx]
    const current = typeof raw === 'string' ? raw : ''
    const atIdx = current.lastIndexOf('@')
    const newVal = current.slice(0, atIdx) + mention.ref
    setQuestionAnswers((prev) => ({
      ...prev,
      [eventId]: { ...(prev[eventId] ?? {}), [idx]: newVal },
    }))
    setMentionAutocomplete(null)
  }

  const toggleQuestionMulti = (eventId: string, idx: number, option: string) =>
    setQuestionAnswers((prev) => ({
      ...prev,
      [eventId]: {
        ...(prev[eventId] ?? {}),
        [idx]: toggleOption((prev[eventId] ?? {})[idx], option),
      },
    }))

  useEffect(() => {
    fetchCards(projectId)
  }, [projectId, fetchCards])

  // Workflow definitions back the card menu's "Move to" step list.
  const workflows = useResourcesStore((s) => s.workflows)
  const fetchWorkflows = useResourcesStore((s) => s.fetchWorkflows)
  const fetchModels = useResourcesStore((s) => s.fetchModels)
  useEffect(() => {
    fetchWorkflows()
    fetchModels()
    authedFetch('/api/priorities')
      .then((res) => (res.ok ? res.json() : null))
      .then((data) => {
        if (data?.priorities) setPriorities(data.priorities)
      })
      .catch(() => {})
  }, [fetchWorkflows, fetchModels])

  // Cards the orchestrator holds back until a provider usage limit resets
  // (`limit_waits` on the project; refreshed by every `project-update`).
  const models = useResourcesStore((s) => s.models)
  const limitWaits: LimitWait[] = project?.limit_waits ?? []
  // One banner line per held model, soonest reset first.
  const limitHolds: LimitWait[] = []
  for (const w of [...limitWaits].sort((a, b) => Date.parse(a.until) - Date.parse(b.until))) {
    if (!limitHolds.some((h) => h.model === w.model)) limitHolds.push(w)
  }
  const modelLabel = (id: string) => models.find((m) => m.id === id)?.display_name ?? id
  const [limitRetrying, setLimitRetrying] = useState<string | null>(null)
  const [limitRetryError, setLimitRetryError] = useState<string | null>(null)
  // "Retry now": drop the hold on one model, then re-read the project so
  // the banner and chips follow even if no `project-update` frame arrives.
  const retryLimit = async (model: string) => {
    setLimitRetrying(model)
    setLimitRetryError(null)
    try {
      const res = await authedFetch('/api/provider-limits/clear', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ model }),
      })
      if (!res.ok) throw new Error(`HTTP ${res.status}`)
      const fresh = await authedFetch(`/api/projects/${projectId}`)
      const body = fresh.ok ? ((await fresh.json()) as { project?: Project }) : null
      const next = body?.project
      if (next) {
        useProjectsStore.setState((s) => ({
          projects: s.projects.map((p) => (p.id === next.id ? next : p)),
        }))
      }
    } catch (e) {
      setLimitRetryError(describeActionError(e, "Couldn't retry."))
    } finally {
      setLimitRetrying(null)
    }
  }

  // Map step aliases to canonical step names for display
  const normalizeStep = (step: string) => {
    switch (step) {
      case 'todo':
        return 'backlog'
      case 'in-progress':
        return 'in_progress'
      case 'wont-do':
        return 'wont_do'
      default:
        return step
    }
  }
  // Dependency ids resolve to titles/steps via this lookup so cards can
  // show which prerequisites are still outstanding.
  const cardById = new Map(cards.map((c) => [c.id, c]))
  // A dependency is satisfied only when the prerequisite card is `done`
  // (matches the backend gate). Deleted prerequisites resolve to undefined
  // and no longer block.
  const unmetDeps = (card: Card): Card[] =>
    (card.depends_on ?? [])
      .map((id) => cardById.get(id))
      .filter((c): c is Card => c != null && normalizeStep(c.step) !== 'done')

  const cardFilterQuery = cardFilter.trim().toLowerCase()
  const cardMatchesFilter = (card: Card): boolean => {
    if (!cardFilterQuery) return true
    if (card.title.toLowerCase().includes(cardFilterQuery)) return true
    return (card.description ?? '').toLowerCase().includes(cardFilterQuery)
  }

  const cardsByStep = (step: string) => {
    const rows = cards.filter((c) => normalizeStep(c.step) === step && cardMatchesFilter(c))
    // Done column shows most-recently-finished first so a freshly
    // completed card jumps to the top instead of being buried behind
    // older completions in priority order. Backend list is sorted by
    // priority ASC; we re-order Done client-side because it's the only
    // step with a non-priority rule and we want the live WS update
    // (which just patches the cards array) to re-order in place.
    if (step === 'done') {
      return [...rows].sort((a, b) => {
        const aTs = a.completed_at ?? ''
        const bTs = b.completed_at ?? ''
        if (aTs === bTs) return 0
        if (!aTs) return 1
        if (!bTs) return -1
        return bTs.localeCompare(aTs)
      })
    }
    // Other columns show pickup order: cards already in-flight first,
    // then ready-to-pick (deps met, unblocked), then waiting (blocked or
    // deps unmet). Within each group, priority ASC then created_at ASC
    // matches the orchestrator's pickup order — older same-priority
    // cards queue ahead of new ones.
    const pickupBucket = (c: Card): number => {
      if (c.worker_session_id) return 0
      if (c.blocked) return 2
      if (unmetDeps(c).length > 0) return 2
      return 1
    }
    return [...rows].sort((a, b) => {
      const ba = pickupBucket(a)
      const bb = pickupBucket(b)
      if (ba !== bb) return ba - bb
      if (a.priority !== b.priority) return a.priority - b.priority
      const aTs = a.created_at ?? ''
      const bTs = b.created_at ?? ''
      return aTs.localeCompare(bTs)
    })
  }

  const handleDeleteCard = async (cardId: string) => {
    setDeleteError(null)
    try {
      await deleteCard(projectId, cardId)
      setSelectedCard(null)
      setConfirmDeleteId(null)
      closeCardMenu()
    } catch (err) {
      // Keep the modal open with the Delete button enabled so the user can retry.
      setDeleteError(err instanceof Error ? err.message : 'Failed to delete card')
    }
  }

  const handleViewSession = (sessionId: string) => {
    closeCardMenu()
    setSelectedCard(null)
    // location.assign mutates via a method call (not a property write),
    // which the immutability lint accepts.
    window.location.assign(`/sessions/${sessionId}`)
  }

  const handleStopWorker = async (card: Card) => {
    closeCardMenu()
    await authedFetch(`/api/projects/${projectId}/cards/${card.id}/stop`, { method: 'POST' })
    fetchCards(projectId)
  }

  const handleRestartWorker = async (card: Card) => {
    closeCardMenu()
    await authedFetch(`/api/projects/${projectId}/cards/${card.id}/restart`, { method: 'POST' })
    fetchCards(projectId)
  }

  /* Clears the blocked flag and its reason — the recovery path for a card
     the money-loop defence auto-blocked. On failure we refetch so the card
     falls back to whatever the server actually holds. */
  const handleUnblock = async (card: Card) => {
    closeCardMenu()
    try {
      await updateCard(projectId, card.id, { blocked: false, block_reason: null })
    } catch {
      fetchCards(projectId)
    }
  }

  const handleCancelWontDo = async (card: Card) => {
    setWontDoError(null)
    setWontDoBusy(true)
    try {
      const res = await authedFetch(`/api/projects/${projectId}/cards/${card.id}/cancel-wont-do`, {
        method: 'POST',
      })
      if (!res.ok) {
        const data = await res.json().catch(() => ({}))
        throw new Error(data?.error || `HTTP ${res.status}`)
      }
      setConfirmWontDo(null)
      fetchCards(projectId)
    } catch (e) {
      setWontDoError(e instanceof Error ? e.message : 'Failed to cancel card')
    } finally {
      setWontDoBusy(false)
    }
  }
  // Single step-change path, shared by the drag-and-drop drop handler and
  // the card menu's "Move to" submenu. HTML5 drag-and-drop never fires on
  // touch and is unreachable by keyboard, so the menu is the only way a
  // phone or keyboard-only user can move a card — it must behave
  // identically to a drop, including the optimistic patch and the
  // refetch-on-failure rollback.
  const moveCardToStep = async (cardId: string, targetStep: string) => {
    useProjectsStore.setState((s) => ({
      cards: s.cards.map((c) => (c.id === cardId ? { ...c, step: targetStep } : c)),
    }))
    try {
      await updateCard(projectId, cardId, { step: targetStep })
    } catch {
      fetchCards(projectId)
    }
  }

  // Gate in front of `moveCardToStep` for the one transition that isn't
  // undoable: leaving Backlog spawns a paid worker straight away and
  // permanently freezes the card's description and workflow (enforced
  // server-side in `src/routes/projects/cards.rs`). Every step-change
  // affordance — the drop handler and the "Move to" submenu — goes
  // through here, so the warning can't be dodged by using the other one.
  const requestMoveCardToStep = async (cardId: string, targetStep: string) => {
    // Read the store, not this render's `cards`: "Add and start" calls in
    // right after creating the card, before the board has re-rendered.
    const card = useProjectsStore.getState().cards.find((c) => c.id === cardId)
    const leavingBacklog =
      card != null && normalizeStep(card.step) === 'backlog' && targetStep !== 'backlog'
    if (!leavingBacklog || skipBacklogConfirm) {
      await moveCardToStep(cardId, targetStep)
      return
    }
    setDontAskAgain(false)
    setPendingMove({ cardId, targetStep })
  }

  const confirmPendingMove = async () => {
    const pending = pendingMove
    if (!pending) return
    setPendingMove(null)
    if (dontAskAgain) setSkipBacklogConfirm(true)
    await moveCardToStep(pending.cardId, pending.targetStep)
  }

  // Steps the "Move to" submenu offers for a card. The board only renders
  // the STEPS columns, so a target outside them would make the card
  // vanish; every built-in workflow's steps are a subset of STEPS, so the
  // card's own workflow is the right list, with the board's columns as the
  // fallback for an unknown workflow id. `wont_do` is deliberately absent —
  // "Cancel as Won't Do" is the sanctioned path and hits its own endpoint.
  const moveTargetKeys = STEPS.filter((s) => s.key !== 'wont_do').map((s) => s.key as string)
  const moveTargetsFor = (card: Card): string[] => {
    const wf = workflows.find((w) => w.id === card.workflow)
    const steps = (wf?.steps ?? [])
      .map((s) => normalizeStep(typeof s === 'string' ? s : s.step))
      .filter((s) => moveTargetKeys.includes(s))
    return steps.length > 0 ? steps : moveTargetKeys
  }

  // The new-card form's "Add and start": send the just-created Backlog card
  // to its workflow's first work step through the same gate as a drag, so
  // it gets the same cost confirmation (or skips it per the user's choice).
  const startNewCard = (card: Card) => {
    const firstWorkStep = moveTargetsFor(card).find((s) => s !== 'backlog')
    if (firstWorkStep) void requestMoveCardToStep(card.id, firstWorkStep)
  }

  // Step the currently-dragged card originates from, or null when no drag
  // is active. Read during dragover (when dataTransfer is locked for
  // security) to tell an in-row reorder from a cross-row step move.
  const draggingFromStep = (() => {
    if (!draggingCardId) return null
    const c = cards.find((x) => x.id === draggingCardId)
    return c ? normalizeStep(c.step) : null
  })()

  const handleDragStart = (e: React.DragEvent, card: Card) => {
    e.dataTransfer.setData('cardId', card.id)
    e.dataTransfer.setData('fromStep', card.step)
    e.dataTransfer.effectAllowed = 'move'
    setDraggingCardId(card.id)
  }

  const handleDragEnd = () => {
    setDraggingCardId(null)
    setDragOver(null)
  }

  // Dragover on the row container (gaps + empty trailing space). Cross-row
  // hover → row accept band. Same-row hover with no card under the cursor →
  // drop at the end of the row.
  const handleColumnDragOver = (e: React.DragEvent, stepKey: string, cardCount: number) => {
    e.preventDefault()
    e.dataTransfer.dropEffect = 'move'
    if (draggingFromStep === stepKey) {
      // Same-row, between-cards: default to "insert at end" so a horizontal
      // drag past the last card still shows a meaningful indicator.
      setDragOver({ step: stepKey, insertIdx: cardCount })
    } else {
      setDragOver({ step: stepKey, insertIdx: null })
    }
  }

  // Dragover on a specific card. Insertion axis tracks the layout: leading
  // half of the card → insert before this card; trailing half → insert
  // after. On desktop (vertical columns) "leading" is the top half; on
  // mobile (horizontal rows) it's the left half. Cross-step hover still
  // falls through to the row accept band (no insert indicator) so the
  // gesture matches the layout.
  const handleCardDragOver = (
    e: React.DragEvent,
    stepKey: string,
    cardIndex: number,
    cardEl: HTMLElement,
  ) => {
    e.preventDefault()
    e.stopPropagation()
    e.dataTransfer.dropEffect = 'move'
    if (draggingFromStep !== stepKey) {
      setDragOver({ step: stepKey, insertIdx: null })
      return
    }
    const rect = cardEl.getBoundingClientRect()
    const insertIdx = e.clientY < rect.top + rect.height / 2 ? cardIndex : cardIndex + 1
    setDragOver({ step: stepKey, insertIdx })
  }

  const handleDragLeave = (e: React.DragEvent, stepKey: string) => {
    const related = e.relatedTarget as Node | null
    const current = e.currentTarget as Node
    if (!related || !current.contains(related)) {
      setDragOver((d) => (d?.step === stepKey ? null : d))
    }
  }

  const handleDrop = async (e: React.DragEvent, targetStep: string) => {
    e.preventDefault()
    const insertIdx = dragOver?.insertIdx ?? null
    setDragOver(null)
    const cardId = e.dataTransfer.getData('cardId')
    const fromStep = e.dataTransfer.getData('fromStep')
    if (!cardId) return

    // Cross-row drop → step change. Shared with the "Move to" menu.
    if (normalizeStep(fromStep) !== targetStep) {
      await requestMoveCardToStep(cardId, targetStep)
      return
    }

    // Same-row drop → reorder via priority bucket. No `priority` field on
    // the dragged card means no-op (rare; only if the row sort changed
    // mid-drag). Without an explicit insert position we can't infer intent,
    // so leave it alone.
    if (insertIdx === null) return

    const rowCards = cardsByStep(targetStep)
    const draggedCard = rowCards.find((c) => c.id === cardId)
    if (!draggedCard) return
    const targetPriority = priorityAtInsertIdx(rowCards, cardId, insertIdx, draggedCard.priority)
    if (targetPriority === draggedCard.priority) return

    useProjectsStore.setState((s) => ({
      cards: s.cards.map((c) => (c.id === cardId ? { ...c, priority: targetPriority } : c)),
    }))
    try {
      await updateCard(projectId, cardId, { priority: targetPriority })
    } catch {
      fetchCards(projectId)
    }
  }

  // Only show wont_do column if there are cards in it
  const visibleSteps = STEPS.filter((s) => s.key !== 'wont_do' || cardsByStep('wont_do').length > 0)

  if (showComms) {
    return <WorkerComms projectId={projectId} onClose={() => setShowComms(false)} />
  }

  return (
    <div className="kanban-board">
      <div className="kanban-board-header chat-toolbar">
        <h1 className="chat-toolbar-name">{project?.name ?? 'Project'}</h1>
        {project && project.status !== 'active' && (
          <span className={`status-badge status-${project.status}`}>{project.status}</span>
        )}
        {project?.budget_usd_cents != null &&
          spendInfo?.spend_usd_cents != null &&
          spendInfo.budget_usd_cents != null && (
            <span
              className="kanban-budget-chip"
              title={`Budget resets ${spendInfo.window_reset ?? ''}`}
            >
              ${(spendInfo.spend_usd_cents / 100).toFixed(2)} / $
              {(spendInfo.budget_usd_cents / 100).toFixed(2)} ({spendInfo.budget_period})
            </span>
          )}
        <input
          type="search"
          className="list-view-search kanban-filter"
          placeholder="Filter cards…"
          aria-label="Filter cards by title or description"
          data-testid="kanban-filter"
          value={cardFilter}
          onChange={(e) => setCardFilter(e.target.value)}
        />
        <button
          type="button"
          className="kanban-header-icon-btn"
          onClick={() => setShowComms(true)}
          title="Worker communications"
          aria-label="Worker communications"
        >
          <svg
            width="16"
            height="16"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
          </svg>
        </button>
        <button type="button" className="btn-primary btn-sm" onClick={() => setShowAddForm(true)}>
          Add Card
        </button>
        <MenuButton
          ariaLabel="Project menu"
          triggerClassName="chat-toolbar-menu"
          items={
            project
              ? ([
                  {
                    label: 'Edit project',
                    onSelect: () => setEditingProject(true),
                  },
                  { divider: true },
                  {
                    label: 'Tasks',
                    onSelect: onOpenTodos,
                    hidden: !onOpenTodos,
                    testId: 'project-menu-todos',
                  },
                  ...(onOpenPlugin
                    ? (pluginItems ?? []).map((item) => ({
                        label: item.label,
                        onSelect: () => onOpenPlugin(item.id),
                        testId: `project-menu-plugin-${item.id}`,
                      }))
                    : []),
                  { divider: true },
                  {
                    label: project.status === 'paused' ? 'Resume' : 'Pause',
                    onSelect: () =>
                      updateProject(projectId, {
                        status: project.status === 'paused' ? 'active' : 'paused',
                      } as Record<string, unknown>),
                  },
                ] as MenuItem[])
              : []
          }
        />
      </div>

      <div className="kanban-board-scroll">
        {project?.status === 'paused' && <ProjectPausedBanner project={project} />}
        {project?.budget_exhausted && (
          <div className="project-pause-banner" role="status" data-testid="project-budget-banner">
            <strong>Budget reached.</strong> No new workers start until the budget window resets or
            the budget is raised.
          </div>
        )}
        {limitHolds.length > 0 && (
          <div
            className="project-pause-banner project-limit-banner"
            role="status"
            data-testid="project-limit-banner"
          >
            <strong>
              {limitWaits.length === 1 ? '1 card is' : `${limitWaits.length} cards are`} waiting for
              a usage limit to reset:
            </strong>
            {limitHolds.map((h) => (
              <div key={h.model} className="project-limit-banner-row" title={h.reason || undefined}>
                <span>
                  {modelLabel(h.model)} — resets {formatLimitReset(h.until) || 'soon'}
                </span>
                <button
                  type="button"
                  className="btn-secondary btn-sm"
                  disabled={limitRetrying !== null}
                  onClick={() => void retryLimit(h.model)}
                  data-testid="project-limit-retry"
                >
                  {limitRetrying === h.model ? 'Retrying…' : 'Retry now'}
                </button>
              </div>
            ))}
            {limitRetryError && <div role="alert">{limitRetryError}</div>}
          </div>
        )}

        {/* Pending worker questions — trigger button */}
        {pendingQuestions.length > 0 && !questionDialogOpen && (
          <button className="worker-questions-trigger" onClick={() => setQuestionDialogOpen(true)}>
            <span className="worker-questions-icon">&#x2753;</span>
            <span>
              {pendingQuestions.length} worker question{pendingQuestions.length > 1 ? 's' : ''} need
              your answer
            </span>
          </button>
        )}

        {/* Question dialog — shows first pending question */}
        {questionDialogOpen &&
          pendingQuestions.length > 0 &&
          (() => {
            const pq = pendingQuestions[0]
            const answers = questionAnswers[pq.eventId] ?? {}
            const isSubmitting = submittingQuestion === pq.eventId
            const hasAnswers = pq.questions.some((_, idx) => answerText(answers[idx]).length > 0)
            const remaining = pendingQuestions.length - 1

            return (
              <Modal
                onClose={() => setQuestionDialogOpen(false)}
                maxWidth={520}
                className="question-dialog"
                backdropClassName="question-modal-backdrop"
              >
                {/* Header with context */}
                <div className="question-dialog-header">
                  <div className="question-dialog-counter">
                    {remaining > 0
                      ? `${pendingQuestions.length} questions remaining`
                      : 'Last question'}
                  </div>
                  {pq.cardTitle && (
                    <div className="question-dialog-context">
                      <span className="question-dialog-card-label">Card:</span>
                      <span className="question-dialog-card-title">{pq.cardTitle}</span>
                    </div>
                  )}
                  {pq.cardDescription && (
                    <div className="question-dialog-card-desc">{pq.cardDescription}</div>
                  )}
                </div>

                {/* Question content */}
                <div
                  className={`question-dialog-body question-scroll-body${
                    pq.questions.length === 1 ? ' question-scroll-single' : ''
                  }`}
                  data-testid="question-dialog-body"
                >
                  {pq.questions.map((q, idx) => (
                    <div key={idx} className="question-item">
                      {q.header && <div className="question-header">{q.header}</div>}
                      <div className="question-card-text">{q.question}</div>
                      {q.options && q.options.length > 0 ? (
                        <div className="question-options">
                          {q.options.map((opt, optIdx) => {
                            const optObj = q.optionObjects?.[optIdx]
                            return (
                              <label key={opt} className="question-option-label">
                                {q.multiSelect ? (
                                  <input
                                    type="checkbox"
                                    checked={selectedOptions(answers[idx]).includes(opt)}
                                    onChange={() => toggleQuestionMulti(pq.eventId, idx, opt)}
                                    disabled={isSubmitting}
                                  />
                                ) : (
                                  <input
                                    type="radio"
                                    name={`wq-${pq.eventId}-${idx}`}
                                    checked={answers[idx] === opt}
                                    onChange={() => setQuestionAnswer(pq.eventId, idx, opt)}
                                    disabled={isSubmitting}
                                  />
                                )}
                                <span className="question-option-text">
                                  <span>{opt}</span>
                                  {optObj?.description && (
                                    <span className="question-option-desc">
                                      {optObj.description}
                                    </span>
                                  )}
                                </span>
                              </label>
                            )
                          })}
                        </div>
                      ) : (
                        <div className="question-input-wrapper">
                          <input
                            className="question-input"
                            type="text"
                            placeholder="Type your answer... (@ to reference a report)"
                            value={typeof answers[idx] === 'string' ? answers[idx] : ''}
                            onChange={(e) => setQuestionAnswer(pq.eventId, idx, e.target.value)}
                            onKeyDown={(e) => {
                              if (
                                e.key === 'Enter' &&
                                pq.questions.length === 1 &&
                                hasAnswers &&
                                !mentionAutocomplete
                              )
                                handleAnswerQuestion(pq)
                            }}
                            onBlur={() => setTimeout(() => setMentionAutocomplete(null), 200)}
                            disabled={isSubmitting}
                            autoFocus
                          />
                          {mentionAutocomplete &&
                            mentionAutocomplete.eventId === pq.eventId &&
                            mentionAutocomplete.idx === idx && (
                              <div className="autocomplete-dropdown autocomplete-inline">
                                <div className="autocomplete-header">
                                  @ — reports &amp; sessions
                                </div>
                                {mentionAutocomplete.suggestions.map((m, i) => (
                                  <button
                                    key={`${m.type}-${m.detail}-${i}`}
                                    className="autocomplete-item"
                                    onMouseDown={(e) => {
                                      e.preventDefault()
                                      insertMentionInAnswer(pq.eventId, idx, m)
                                    }}
                                  >
                                    <span className="autocomplete-item-title">
                                      <span
                                        className={`autocomplete-type-badge autocomplete-type-${m.type}`}
                                      >
                                        {m.type}
                                      </span>
                                      {m.label}
                                    </span>
                                    <span className="autocomplete-item-path">{m.detail}</span>
                                  </button>
                                ))}
                              </div>
                            )}
                        </div>
                      )}
                    </div>
                  ))}
                </div>

                {questionError && (
                  <div
                    className="question-dialog-error"
                    role="alert"
                    data-testid="question-dialog-error"
                  >
                    {questionError}
                  </div>
                )}
                {/* Footer */}
                <div className="question-dialog-footer">
                  <div className="question-dialog-left-actions">
                    <button className="btn-secondary" onClick={() => setQuestionDialogOpen(false)}>
                      Answer Later
                    </button>
                    <button
                      className="btn-secondary btn-danger-text"
                      onClick={async () => {
                        const ok = await handleDismissQuestion(pq)
                        if (ok && pendingQuestions.length <= 1) setQuestionDialogOpen(false)
                      }}
                      disabled={isSubmitting}
                    >
                      Dismiss
                    </button>
                  </div>
                  <button
                    className="btn-primary"
                    onClick={async () => {
                      const ok = await handleAnswerQuestion(pq)
                      if (ok && pendingQuestions.length <= 1) setQuestionDialogOpen(false)
                    }}
                    disabled={!hasAnswers || isSubmitting}
                  >
                    {isSubmitting ? 'Submitting...' : 'Submit'}
                  </button>
                </div>
              </Modal>
            )
          })()}

        {showAddForm && (
          <CardFormModal
            mode="create"
            projectId={projectId}
            onClose={() => setShowAddForm(false)}
            onStart={startNewCard}
          />
        )}

        {cardsError && (
          <div className="fetch-error-banner" role="alert" data-testid="kanban-cards-error">
            <span>{cardsError}</span>
            <button type="button" onClick={() => fetchCards(projectId)}>
              Retry
            </button>
          </div>
        )}

        {/* A brand-new project gets one board-level next step instead of a
            placeholder repeated in every column. Only a finished fetch for
            THIS project may claim the board is empty. */}
        {cards.length === 0 && !cardsError && cardsLoadedProjectId === projectId ? (
          <div className="kanban-empty" data-testid="kanban-empty">
            <p className="kanban-empty-title">No cards yet</p>
            <p className="kanban-empty-hint">
              A card is one task. New cards wait in Backlog until you start them — then an AI worker
              picks them up and moves them across the board.
            </p>
            <button
              type="button"
              className="btn-primary"
              data-testid="kanban-empty-add"
              onClick={() => setShowAddForm(true)}
            >
              Add your first card
            </button>
          </div>
        ) : (
          <div className="kanban-columns">
            {visibleSteps.map((step) => {
              const rowCards = cardsByStep(step.key)
              const dragOverRow = dragOver?.step === step.key
              const showInsertIndicator = dragOverRow && dragOver?.insertIdx != null
              const showAcceptBand = dragOverRow && dragOver?.insertIdx == null
              return (
                <div
                  key={step.key}
                  className={`kanban-column${showAcceptBand ? ' drag-over' : ''}`}
                  onDragOver={(e) => handleColumnDragOver(e, step.key, rowCards.length)}
                  onDragLeave={(e) => handleDragLeave(e, step.key)}
                  onDrop={(e) => handleDrop(e, step.key)}
                >
                  <header className="kanban-column-header">
                    <h3>{step.label}</h3>
                    <span
                      className="kanban-count"
                      aria-label={
                        cardFilterQuery
                          ? `${rowCards.length} matching cards`
                          : `${rowCards.length} cards`
                      }
                    >
                      {rowCards.length}
                    </span>
                  </header>
                  <div className="kanban-cards">
                    {/* Only a fetch that succeeded may claim the step is empty;
                      a failed one shows the banner above instead. */}
                    {rowCards.length === 0 && !cardsError && (
                      <span className="kanban-cards-empty">
                        {cardFilterQuery ? 'No matching cards' : `No cards in ${step.label}`}
                      </span>
                    )}
                    {rowCards.map((card, cardIndex) => {
                      const todos = todosByCard[card.id]
                      const todoDone = todos ? todos.filter((t) => t.status === 'done').length : 0
                      const pendingDeps =
                        !card.worker_session_id && card.step !== 'done' && card.step !== 'wont_do'
                          ? unmetDeps(card)
                          : []
                      const description = (card.description ?? '').trim()
                      const sessionForCard = card.worker_session_id || card.last_worker_session_id
                      const sessionVisible =
                        !!sessionForCard && normalizeStep(card.step) !== 'backlog'
                      const dropBefore =
                        showInsertIndicator &&
                        dragOver?.insertIdx === cardIndex &&
                        draggingCardId !== card.id
                      // Last card carries the trailing indicator when the drop
                      // would land at the end of the row.
                      const dropAfter =
                        showInsertIndicator &&
                        cardIndex === rowCards.length - 1 &&
                        dragOver?.insertIdx === rowCards.length &&
                        draggingCardId !== card.id
                      const cardStep = normalizeStep(card.step)
                      const priorityLocked = cardStep === 'done' || cardStep === 'wont_do'
                      // Worker context badge: live value falls back to the
                      // fetch-time seed; hidden once the card is terminal.
                      const workerCtx = priorityLocked
                        ? 0
                        : (ctxByCard[card.id] ?? card.context_tokens ?? 0)
                      // Worker error badge: live agent-end verdict (null =
                      // cleared) falls back to the fetch-time seed; hidden
                      // once the card is terminal, and while the card waits
                      // for a usage limit (the wait chip says why it stopped).
                      const workerErr =
                        priorityLocked || limitWaits.some((w) => w.card_id === card.id)
                          ? null
                          : card.id in errByCard
                            ? errByCard[card.id]
                            : (card.last_worker_error ?? null)
                      const expanded = expandedCardIds.has(card.id)
                      return (
                        <div
                          key={`${card.id}-${card.step}`}
                          className={`kanban-card ${card.blocked ? 'blocked' : ''}${
                            draggingCardId === card.id ? ' dragging' : ''
                          }${expanded ? ' expanded' : ''}`}
                          data-drop-before={dropBefore ? 'true' : undefined}
                          data-drop-after={dropAfter ? 'true' : undefined}
                          data-expanded={expanded ? 'true' : 'false'}
                          draggable={true}
                          onDragStart={(e) => handleDragStart(e, card)}
                          onDragEnd={handleDragEnd}
                          onDragOver={(e) =>
                            handleCardDragOver(
                              e,
                              step.key,
                              cardIndex,
                              e.currentTarget as HTMLElement,
                            )
                          }
                          onClick={(e) => {
                            // Clicks bubbling up from interactive descendants
                            // (priority picker, action buttons, 3-dot menu)
                            // already call `stopPropagation`. Anything that
                            // reaches the card root is a "tap the card body"
                            // intent — toggle the expand state.
                            if ((e.target as HTMLElement).closest('[data-no-toggle]')) return
                            toggleCardExpanded(card.id)
                          }}
                        >
                          {bubbles[card.id] && (
                            <div
                              key={bubbles[card.id].key}
                              className="card-thought-bubble"
                              title={bubbles[card.id].text}
                            >
                              {bubbles[card.id].text}
                            </div>
                          )}
                          <div className="kanban-card-header">
                            <PriorityChevron
                              value={card.priority}
                              disabled={priorityLocked}
                              priorities={priorities}
                              onChange={(next) =>
                                updateCard(projectId, card.id, { priority: next })
                              }
                            />
                            <button
                              type="button"
                              className="kanban-card-title"
                              title={card.title}
                              data-no-toggle
                              onClick={(e) => {
                                e.stopPropagation()
                                setSelectedCard(card)
                              }}
                            >
                              {card.title}
                            </button>
                            {card.blocked && (
                              <span
                                className="kanban-card-blocked-chip"
                                data-testid="card-blocked-chip"
                                title={card.block_reason || 'Blocked'}
                              >
                                Blocked
                              </span>
                            )}
                            {card.review_verdict && (
                              <span
                                className={`card-verdict-chip card-verdict-chip--${card.review_verdict}`}
                                data-testid="card-verdict-badge"
                                title={`Review: ${verdictLabel(card.review_verdict)}`}
                              >
                                {card.review_verdict === 'pass' ? 'Passed' : 'Changes'}
                              </span>
                            )}
                            <div className="kanban-card-actions" data-no-toggle>
                              {workerErr && (
                                <span
                                  className="kanban-card-error-chip"
                                  data-testid="card-error-chip"
                                  title={workerErr}
                                >
                                  Error
                                </span>
                              )}
                              {workerCtx > 0 && (
                                <span
                                  className={`kanban-card-ctx${
                                    workerCtx >= 200_000
                                      ? ' over'
                                      : workerCtx >= 170_000
                                        ? ' warn'
                                        : ''
                                  }`}
                                  title={`Worker context: ${workerCtx.toLocaleString()} tokens (auto-compacts at 200k)`}
                                >
                                  {Math.round(workerCtx / 1000)}k
                                </span>
                              )}
                              <button
                                type="button"
                                className="kanban-card-move-btn"
                                data-testid="card-move-btn"
                                aria-label={`Move ${card.title}`}
                                title="Move to step"
                                onClick={(e) => {
                                  e.stopPropagation()
                                  setMoveSheetCard(card)
                                }}
                              >
                                <svg
                                  width="14"
                                  height="14"
                                  viewBox="0 0 24 24"
                                  fill="none"
                                  stroke="currentColor"
                                  strokeWidth="2"
                                  strokeLinecap="round"
                                  strokeLinejoin="round"
                                  aria-hidden="true"
                                >
                                  <path d="M5 9l-3 3 3 3" />
                                  <path d="M9 5l3-3 3 3" />
                                  <path d="M15 19l-3 3-3-3" />
                                  <path d="M19 9l3 3-3 3" />
                                  <path d="M2 12h20" />
                                  <path d="M12 2v20" />
                                </svg>
                              </button>
                              <button
                                type="button"
                                className="kanban-card-expand-btn"
                                data-testid="card-expand-toggle"
                                aria-expanded={expanded}
                                aria-label={expanded ? 'Collapse card' : 'Expand card'}
                                onClick={(e) => {
                                  e.stopPropagation()
                                  toggleCardExpanded(card.id)
                                }}
                              >
                                <svg
                                  width="12"
                                  height="12"
                                  viewBox="0 0 24 24"
                                  fill="none"
                                  stroke="currentColor"
                                  strokeWidth="2"
                                  strokeLinecap="round"
                                  strokeLinejoin="round"
                                  aria-hidden="true"
                                >
                                  <path d="M6 9l6 6 6-6" />
                                </svg>
                              </button>
                              <button
                                className="kanban-card-menu-btn"
                                aria-label="Card menu"
                                onClick={(e) => {
                                  e.stopPropagation()
                                  openCardMenu(card.id, e.currentTarget as HTMLElement)
                                }}
                              >
                                ...
                              </button>
                              {cardMenuId === card.id && cardMenuRect && (
                                <Dropdown
                                  anchor={{ x: cardMenuRect.right, y: cardMenuRect.bottom + 4 }}
                                  className="kanban-card-menu"
                                  onClose={closeCardMenu}
                                  items={[
                                    {
                                      label: 'View',
                                      onSelect: () => setSelectedCard(card),
                                    },
                                    {
                                      label: 'Plan',
                                      disabled: !cardMenuPlanId,
                                      testId: 'card-menu-plan',
                                      onSelect: () => {
                                        if (cardMenuPlanId) openPlan(cardMenuPlanId)
                                      },
                                    },
                                    {
                                      label: 'View Session',
                                      hidden: !sessionVisible,
                                      onSelect: () => handleViewSession(sessionForCard!),
                                    },
                                    {
                                      label: 'Edit',
                                      onSelect: () => setEditingCard(card),
                                    },
                                    {
                                      label: 'Unblock',
                                      // Terminal cards reject every field but
                                      // `step`, so unblocking them can only 400.
                                      hidden: !card.blocked || priorityLocked,
                                      testId: 'card-menu-unblock',
                                      onSelect: () => void handleUnblock(card),
                                    },
                                    {
                                      // The only step-change affordance that works
                                      // on touch or from the keyboard.
                                      label: 'Move to',
                                      testId: 'card-menu-move',
                                      submenu: moveTargetsFor(card).map((key) => ({
                                        label: STEPS.find((s) => s.key === key)?.label ?? key,
                                        active: cardStep === key,
                                        disabled: cardStep === key,
                                        hint: cardStep === key ? 'Current' : undefined,
                                        testId: `card-menu-move-${key}`,
                                        onSelect: () => requestMoveCardToStep(card.id, key),
                                      })),
                                    },
                                    {
                                      label: 'Stop Worker',
                                      hidden: !card.worker_session_id || cardStep === 'backlog',
                                      onSelect: () => handleStopWorker(card),
                                    },
                                    {
                                      label: 'Restart Worker',
                                      hidden:
                                        !!card.worker_session_id ||
                                        cardStep === 'backlog' ||
                                        cardStep === 'done' ||
                                        cardStep === 'wont_do',
                                      onSelect: () => handleRestartWorker(card),
                                    },
                                    {
                                      label: "Cancel as Won't Do",
                                      danger: true,
                                      hidden: card.step === 'done' || card.step === 'wont_do',
                                      testId: 'card-menu-wont-do',
                                      onSelect: () => {
                                        closeCardMenu()
                                        setWontDoError(null)
                                        setConfirmWontDo(card)
                                      },
                                    },
                                    {
                                      label: 'Delete',
                                      danger: true,
                                      onSelect: () => {
                                        setDeleteError(null)
                                        setConfirmDeleteId(card.id)
                                      },
                                    },
                                  ]}
                                />
                              )}
                            </div>
                          </div>
                          {(() => {
                            const wait = limitWaits.find((w) => w.card_id === card.id)
                            return wait ? (
                              <span
                                className="kanban-card-limit-chip"
                                data-testid="card-limit-wait"
                                title={wait.reason || 'Waiting for a usage limit to reset'}
                              >
                                Waiting for limit · resets {formatLimitReset(wait.until) || 'soon'}
                              </span>
                            ) : null
                          })()}
                          {expanded && (
                            <div className="kanban-card-body">
                              {description ? (
                                <div className="kanban-card-desc" data-testid="card-description">
                                  <SafeMarkdown
                                    className="kanban-card-desc-markdown"
                                    rehypePlugins={highlightPlugins}
                                    components={chatMarkdownComponents}
                                  >
                                    {description}
                                  </SafeMarkdown>
                                </div>
                              ) : (
                                <div className="kanban-card-desc kanban-card-desc-empty">
                                  No description
                                </div>
                              )}
                              {card.blocked && (
                                <div className="kanban-card-blocked">
                                  <strong>Blocked</strong>
                                  {card.block_reason ? `: ${card.block_reason}` : ''}
                                </div>
                              )}
                              <div className="kanban-card-meta">
                                {todos && todos.length > 0 && (
                                  <span
                                    className="card-todo-badge"
                                    data-testid="card-todo-badge"
                                    title={`${todoDone} of ${todos.length} tasks done`}
                                  >
                                    {todoDone}/{todos.length}
                                  </span>
                                )}
                                {card.worker_session_id && cardStep !== 'backlog' && (
                                  <span className="kanban-card-worker" title="Worker active">
                                    <span className="kanban-card-worker-dot" />
                                    Worker
                                  </span>
                                )}
                                {pendingDeps.length > 0 && (
                                  <span
                                    className="waiting-indicator"
                                    title={`Waiting on: ${pendingDeps
                                      .map((c) => c.title)
                                      .join(', ')}`}
                                  >
                                    Waiting on {pendingDeps.length}{' '}
                                    {pendingDeps.length === 1 ? 'dep' : 'deps'}
                                  </span>
                                )}
                              </div>
                              <div className="kanban-card-buttons" data-no-toggle>
                                {sessionVisible && (
                                  <button
                                    type="button"
                                    className="kanban-card-action-btn"
                                    data-testid="card-quick-session"
                                    title="Open session"
                                    aria-label="Open session"
                                    onClick={(e) => {
                                      e.stopPropagation()
                                      handleViewSession(sessionForCard!)
                                    }}
                                  >
                                    <svg
                                      width="14"
                                      height="14"
                                      viewBox="0 0 24 24"
                                      fill="none"
                                      stroke="currentColor"
                                      strokeWidth="2"
                                      strokeLinecap="round"
                                      strokeLinejoin="round"
                                      aria-hidden="true"
                                    >
                                      <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
                                    </svg>
                                    <span>Open</span>
                                  </button>
                                )}
                                <button
                                  type="button"
                                  className="kanban-card-action-btn"
                                  data-testid="card-quick-view"
                                  title="View details"
                                  aria-label="View details"
                                  onClick={(e) => {
                                    e.stopPropagation()
                                    setSelectedCard(card)
                                  }}
                                >
                                  <svg
                                    width="14"
                                    height="14"
                                    viewBox="0 0 24 24"
                                    fill="none"
                                    stroke="currentColor"
                                    strokeWidth="2"
                                    strokeLinecap="round"
                                    strokeLinejoin="round"
                                    aria-hidden="true"
                                  >
                                    <path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z" />
                                    <circle cx="12" cy="12" r="3" />
                                  </svg>
                                  <span>View</span>
                                </button>
                                <button
                                  type="button"
                                  className="kanban-card-action-btn"
                                  data-testid="card-quick-edit"
                                  title="Edit card"
                                  aria-label="Edit card"
                                  onClick={(e) => {
                                    e.stopPropagation()
                                    setEditingCard(card)
                                  }}
                                >
                                  <svg
                                    width="14"
                                    height="14"
                                    viewBox="0 0 24 24"
                                    fill="none"
                                    stroke="currentColor"
                                    strokeWidth="2"
                                    strokeLinecap="round"
                                    strokeLinejoin="round"
                                    aria-hidden="true"
                                  >
                                    <path d="M12 20h9" />
                                    <path d="M16.5 3.5a2.121 2.121 0 0 1 3 3L7 19l-4 1 1-4 12.5-12.5z" />
                                  </svg>
                                  <span>Edit</span>
                                </button>
                              </div>
                            </div>
                          )}
                        </div>
                      )
                    })}
                  </div>
                </div>
              )
            })}
          </div>
        )}
      </div>

      {/* Project-level todo roll-up across every card's worker session.
          Docked at the bottom of the board, outside the scroll area —
          same pattern as the chat-side TodoPanel. */}
      <ProjectTodoSummary cards={cards} todosByCard={todosByCard} />

      {confirmWontDo && (
        <ConfirmDialog
          testId="card-wont-do-confirm"
          danger
          title={`Cancel "${confirmWontDo.title}" as Won't Do?`}
          message={`Any worker on this card is stopped and the card moves to Won't Do, a terminal step: it can no longer be worked, and the only way back is to recreate it. Cards that depend on it keep waiting — Won't Do never satisfies a dependency.`}
          confirmLabel="Cancel as Won't Do"
          cancelLabel="Keep the card"
          error={wontDoError}
          busy={wontDoBusy}
          busyLabel="Cancelling…"
          onConfirm={() => void handleCancelWontDo(confirmWontDo)}
          onCancel={() => {
            setConfirmWontDo(null)
            setWontDoError(null)
          }}
        />
      )}

      {pendingMove && (
        <ConfirmDialog
          testId="backlog-start-confirm"
          title="Start work on this card?"
          message={`Moving it to ${
            STEPS.find((s) => s.key === pendingMove.targetStep)?.label ?? pendingMove.targetStep
          } starts a worker now, which runs an agent and costs money. Once that worker picks the card up, its description and workflow lock and can no longer be edited.`}
          confirmLabel="Start work"
          cancelLabel="Keep in Backlog"
          checkboxLabel="Don't ask again on this device"
          checked={dontAskAgain}
          onCheckedChange={setDontAskAgain}
          onConfirm={confirmPendingMove}
          onCancel={() => setPendingMove(null)}
        />
      )}

      {confirmDeleteId && (
        <Modal
          onClose={() => {
            setConfirmDeleteId(null)
            setDeleteError(null)
          }}
          maxWidth={360}
        >
          <h2>Delete card?</h2>
          <p style={{ fontSize: 'var(--text-sm)', color: 'var(--text2)' }}>
            This will stop any active worker and permanently delete the card.
          </p>
          {deleteError && (
            <p className="form-error" role="alert" data-testid="card-delete-error">
              {deleteError}
            </p>
          )}
          <div className="form-actions" style={{ marginTop: 16 }}>
            <button
              className="btn-secondary"
              onClick={() => {
                setConfirmDeleteId(null)
                setDeleteError(null)
              }}
            >
              Cancel
            </button>
            <button className="btn-danger" onClick={() => handleDeleteCard(confirmDeleteId)}>
              Delete
            </button>
          </div>
        </Modal>
      )}

      {moveSheetCard && (
        <Modal
          onClose={() => setMoveSheetCard(null)}
          className="kanban-move-sheet"
          backdropClassName="kanban-move-sheet__backdrop"
          data-testid="card-move-sheet"
        >
          <div className="kanban-move-sheet__grip" aria-hidden="true" />
          <h2 className="kanban-move-sheet__title">Move “{moveSheetCard.title}”</h2>
          <div className="kanban-move-sheet__list">
            {moveTargetsFor(moveSheetCard).map((key) => {
              const current = normalizeStep(moveSheetCard.step) === key
              return (
                <button
                  key={key}
                  type="button"
                  className="kanban-move-sheet__step"
                  disabled={current}
                  data-testid={`card-move-step-${key}`}
                  onClick={() => {
                    setMoveSheetCard(null)
                    void requestMoveCardToStep(moveSheetCard.id, key)
                  }}
                >
                  <span>{STEPS.find((s) => s.key === key)?.label ?? key}</span>
                  {current && <span className="kanban-move-sheet__hint">Current</span>}
                </button>
              )
            })}
          </div>
        </Modal>
      )}
      {selectedCard && (
        <Modal onClose={() => setSelectedCard(null)}>
          <h2>{selectedCard.title}</h2>
          <div className="card-detail-grid">
            <div className="card-detail-row">
              <span className="card-detail-label">Step</span>
              <span>
                {STEPS.find((s) => s.key === selectedCard.step)?.label ?? selectedCard.step}
              </span>
            </div>
            <div className="card-detail-row">
              <span className="card-detail-label">Priority</span>
              {priorityBadge(selectedCard.priority, priorities)}
            </div>
            {selectedCard.workflow && (
              <div className="card-detail-row">
                <span className="card-detail-label">Workflow</span>
                <span>{selectedCard.workflow}</span>
              </div>
            )}
            {selectedCard.model && (
              <div className="card-detail-row">
                <span className="card-detail-label">Model</span>
                <span>{selectedCard.model}</span>
              </div>
            )}
            {selectedCard.effort && (
              <div className="card-detail-row">
                <span className="card-detail-label">Effort</span>
                <span>{selectedCard.effort}</span>
              </div>
            )}
            <div className="card-detail-row">
              <span className="card-detail-label">Blocked</span>
              <span>{selectedCard.blocked ? 'Yes' : 'No'}</span>
            </div>
            {selectedCard.block_reason && (
              <div className="card-detail-row">
                <span className="card-detail-label">
                  {normalizeStep(selectedCard.step) === 'wont_do'
                    ? "Won't-do reason"
                    : 'Block reason'}
                </span>
                <span>{selectedCard.block_reason}</span>
              </div>
            )}
            {(selectedCard.depends_on?.length ?? 0) > 0 && (
              <div className="card-detail-row">
                <span className="card-detail-label">Depends On</span>
                <span>
                  {selectedCard.depends_on!.map((id) => {
                    const dep = cardById.get(id)
                    if (!dep) return null
                    const done = normalizeStep(dep.step) === 'done'
                    return (
                      <span key={id} className={done ? 'dep-done' : 'dep-pending'}>
                        {dep.title}
                        {done ? ' ✓' : ' (pending)'}
                        {'  '}
                      </span>
                    )
                  })}
                </span>
              </div>
            )}
            {selectedCard.description && (
              <div className="card-detail-row card-detail-row-description">
                <span className="card-detail-label">Description</span>
                <SafeMarkdown
                  className="card-detail-description"
                  rehypePlugins={highlightPlugins}
                  components={chatMarkdownComponents}
                >
                  {selectedCard.description}
                </SafeMarkdown>
              </div>
            )}
            {selectedCard.review_verdict && (
              <div
                className="card-detail-row card-detail-row-description"
                data-testid="card-review-summary"
              >
                <span className="card-detail-label">Review</span>
                <span className="card-review-meta">
                  <span
                    className={`card-verdict-chip card-verdict-chip--${selectedCard.review_verdict}`}
                    data-testid="card-review-verdict"
                  >
                    {verdictLabel(selectedCard.review_verdict)}
                  </span>
                  {selectedCard.reviewer_model && (
                    <span className="card-run-model">{selectedCard.reviewer_model}</span>
                  )}
                  {selectedCard.reviewed_at && (
                    <span
                      className="card-review-when"
                      title={new Date(selectedCard.reviewed_at).toLocaleString()}
                    >
                      {formatRelativeTime(selectedCard.reviewed_at)}
                    </span>
                  )}
                </span>
                {selectedCard.review_summary && (
                  <SafeMarkdown
                    className="card-detail-description card-review-body"
                    rehypePlugins={highlightPlugins}
                    components={chatMarkdownComponents}
                  >
                    {selectedCard.review_summary}
                  </SafeMarkdown>
                )}
              </div>
            )}
            {/* A passing review's summary doubles as the handoff context;
                the Review section above already shows it. */}
            {selectedCard.handoff_context &&
              selectedCard.handoff_context !== selectedCard.review_summary && (
                <div className="card-detail-row">
                  <span className="card-detail-label">Handoff Context</span>
                  <span>{selectedCard.handoff_context}</span>
                </div>
              )}
            {cardReports.length > 0 && (
              <div className="card-detail-row" style={{ flexDirection: 'column', gap: 6 }}>
                <span className="card-detail-label">Reports ({cardReports.length})</span>
                <div className="card-reports-list">
                  {cardReports.map((r) => (
                    <button
                      key={`${r.folder}/${r.file}`}
                      className="card-report-link"
                      data-testid="card-report-link"
                      onClick={() => openReport(r.folder, r.file)}
                    >
                      <span className="card-report-title">{r.title}</span>
                      <span className="card-report-date">{r.date?.split('T')[0] ?? r.folder}</span>
                    </button>
                  ))}
                </div>
              </div>
            )}
          </div>
          <div className="card-detail-actions">
            <button
              className="btn-secondary"
              data-testid="card-sessions-btn"
              onClick={() => setSessionsCard(selectedCard)}
            >
              Sessions ({selectedCard.session_count ?? 0})
            </button>
            {(selectedCard.worker_session_id || selectedCard.last_worker_session_id) &&
              normalizeStep(selectedCard.step) !== 'backlog' && (
                <button
                  className="btn-secondary"
                  onClick={() =>
                    handleViewSession(
                      (selectedCard.worker_session_id || selectedCard.last_worker_session_id)!,
                    )
                  }
                >
                  View Session
                </button>
              )}
            <button className="btn-secondary" onClick={() => setSelectedCard(null)}>
              Close
            </button>
          </div>
        </Modal>
      )}

      {sessionsCard && (
        <CardSessionsModal
          projectId={projectId}
          card={sessionsCard}
          onClose={() => setSessionsCard(null)}
          onOpenSession={(sid) => {
            setSessionsCard(null)
            handleViewSession(sid)
          }}
        />
      )}

      {editingCard && (
        <CardFormModal
          mode="edit"
          projectId={projectId}
          card={editingCard}
          onClose={() => {
            setEditingCard(null)
            fetchCards(projectId)
          }}
        />
      )}

      {editingProject && project && (
        <EditProjectModal project={project} onClose={() => setEditingProject(false)} />
      )}
    </div>
  )
}

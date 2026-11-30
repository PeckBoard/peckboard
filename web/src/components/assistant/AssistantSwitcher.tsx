import { useEffect, useState } from 'react'
import { useVoiceStore, type AssistantInfo } from '../../store/voice'
import { oneLine } from '../../voice/text'
import { MenuButton, type MenuItem } from '../Dropdown'
import AssistantDialog from './AssistantDialog'
import { updatesWaiting } from './waitingWords'

/** How often the other assistants' "something waiting" counts refresh. */
const POLL_MS = 10_000

const ROOM_MODE = 'Room mode: every assistant can answer'

/** What a row says after the name: default, working, updates waiting, and
 *  that it has no conversation yet (creating one failed). */
function rowHint(a: AssistantInfo): string | undefined {
  const parts = [
    a.is_default ? 'Default' : '',
    a.working ? 'Working' : '',
    a.waiting > 0 ? updatesWaiting(a.waiting) : '',
    a.session_id === null ? 'Not ready — open it once' : '',
  ].filter(Boolean)
  return parts.length > 0 ? parts.join(' · ') : undefined
}

/** The lines under a row's name: its job, then what is waiting for it
 *  ("From Atlas: check the build", "+2 more"). */
function rowDescription(a: AssistantInfo): string | undefined {
  const lines: string[] = []
  if (a.job) lines.push(a.job.split('\n')[0])
  const items = a.waiting_items ?? []
  for (const it of items) {
    const what = oneLine(it.summary, 48) || 'A scheduled task'
    lines.push(it.from ? `From ${it.from}: ${what}` : what)
  }
  if (items.length > 0 && a.waiting > items.length) lines.push(`+${a.waiting - items.length} more`)
  return lines.length > 0 ? lines.join('\n') : undefined
}

/** "3 updates waiting for Nova" / "… for Nova and Atlas" / "… for your
 *  other assistants": what the bare count on the chip stands for. */
function waitingElsewhereLabel(others: AssistantInfo[], count: number): string {
  const names = others.filter((a) => a.waiting > 0).map((a) => a.name)
  const who =
    names.length === 1
      ? names[0]
      : names.length === 2
        ? `${names[0]} and ${names[1]}`
        : 'your other assistants'
  return `${updatesWaiting(count)} for ${who}`
}

/**
 * The Assistant page's "who am I talking to" chip: shows the active
 * assistant, switches between them, and opens the add / edit dialog. A
 * count on the chip says how many updates the OTHER assistants are holding
 * (a scheduled task that came due, a hand-off), since only the active one
 * speaks; each one's row in the menu says what they are.
 */
export default function AssistantSwitcher() {
  const assistants = useVoiceStore((s) => s.assistants)
  const assistantId = useVoiceStore((s) => s.assistantId)
  const max = useVoiceStore((s) => s.maxAssistants)
  const switchAssistant = useVoiceStore((s) => s.switchAssistant)
  const roomMode = useVoiceStore((s) => s.roomMode)
  const setRoomMode = useVoiceStore((s) => s.setRoomMode)
  // `undefined` = closed, `null` = adding, an assistant = editing it.
  const [dialog, setDialog] = useState<AssistantInfo | null | undefined>(undefined)

  useEffect(() => {
    const load = () => void useVoiceStore.getState().loadAssistants()
    load()
    const timer = setInterval(load, POLL_MS)
    return () => clearInterval(timer)
  }, [])

  const active = assistants.find((a) => a.id === assistantId) ?? null
  const full = assistants.length >= max
  const others = assistants.filter((a) => a.id !== assistantId)
  const waitingElsewhere = others.reduce((n, a) => n + a.waiting, 0)
  const waitingLabel = waitingElsewhere > 0 ? waitingElsewhereLabel(others, waitingElsewhere) : ''
  const roomOn = roomMode && assistants.length > 1

  const items: MenuItem[] = [
    ...assistants.map(
      (a): MenuItem => ({
        label: a.name,
        hint: rowHint(a),
        description: rowDescription(a),
        active: a.id === assistantId,
        onSelect: () => void switchAssistant(a.id),
        testId: `assistant-switch-${a.name}`,
      }),
    ),
    { divider: true, hidden: assistants.length < 2 },
    {
      label: 'Room mode — every assistant can answer',
      description:
        'Whoever has news speaks up when the floor is free. Say "everyone, …" to ask them all in turn.',
      hint: roomMode ? 'On' : 'Off',
      active: roomMode,
      hidden: assistants.length < 2,
      onSelect: () => setRoomMode(!roomMode),
      testId: 'assistant-room-toggle',
    },
    { divider: true },
    {
      label: 'Add assistant…',
      hint: full ? `Limit of ${max} reached` : undefined,
      disabled: full,
      onSelect: () => setDialog(null),
      testId: 'assistant-add',
    },
    {
      label: active ? `Edit ${active.name}…` : 'Edit…',
      hidden: !active,
      onSelect: () => setDialog(active),
      testId: 'assistant-edit',
    },
  ]

  return (
    <>
      <MenuButton
        items={items}
        ariaLabel={
          (active ? `Assistant: ${active.name}. Switch assistant` : 'Switch assistant') +
          (roomOn ? `. ${ROOM_MODE}` : '') +
          (waitingLabel ? `. ${waitingLabel}` : '')
        }
        triggerClassName="assistant-chip assistant-chip-button assistant-switcher"
        testId="assistant-switcher"
        align="right"
        haspopup="menu"
      >
        <span
          className="assistant-switcher-dot"
          style={active?.color ? { background: active.color } : undefined}
          aria-hidden
        />
        <span className="assistant-switcher-name" data-testid="assistant-switcher-name">
          {active?.name ?? 'Assistant'}
        </span>
        {roomOn && (
          <span
            className="assistant-chip-count assistant-room-badge"
            data-testid="assistant-room-badge"
            title={ROOM_MODE}
          >
            Room
          </span>
        )}
        {waitingElsewhere > 0 && (
          <span
            className="assistant-chip-count"
            data-testid="assistant-switcher-waiting"
            title={waitingLabel}
            aria-label={waitingLabel}
          >
            {waitingElsewhere}
          </span>
        )}
        <svg className="assistant-switcher-caret" viewBox="0 0 12 12" aria-hidden>
          <path d="M2.5 4.5 6 8l3.5-3.5" />
        </svg>
      </MenuButton>
      {dialog !== undefined && (
        <AssistantDialog
          key={dialog?.id ?? 'new'}
          assistant={dialog}
          onClose={() => setDialog(undefined)}
        />
      )}
    </>
  )
}

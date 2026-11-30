import type { HeldRelay } from '../../store/assistantActivity'

/** "1 update waiting" / "3 updates waiting": the one phrase for what an
 *  assistant is holding, wherever it is counted. */
export function updatesWaiting(n: number): string {
  return `${n} ${n === 1 ? 'update' : 'updates'} waiting`
}

/** The name the server gives a held scheduled task, which came from nobody
 *  (`service::voice_gate::SCHEDULED_SOURCE_NAME`). */
const NO_SENDER = 'scheduled task'

/** Where a held item came from, as a short label. A hand-off is held as a
 *  scheduled item that names the assistant who sent it; a scheduled task
 *  names nobody. */
export function heldSource(h: HeldRelay): string {
  if (h.kind !== 'scheduled') return h.source_name
  return h.source_name && h.source_name !== NO_SENDER ? `From ${h.source_name}` : 'Scheduled'
}

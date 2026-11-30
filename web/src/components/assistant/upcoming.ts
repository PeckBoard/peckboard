import type { RepeatingTask } from '../../types/api'

/** Whose tasks to show: an assistant's id, and whether it is the default one
 *  (which also owns every task that names no assistant). */
export interface TaskOwner {
  id: string
  isDefault: boolean
}

/** One assistant's own scheduled tasks, soonest first; paused repeating ones
 *  at the end (so they can be resumed). Spent one-offs are gone. Without an
 *  `owner` (the assistants haven't loaded yet), every assistant's tasks. */
export function upcomingAssistantTasks(
  tasks: RepeatingTask[],
  owner?: TaskOwner | null,
): RepeatingTask[] {
  const mine = tasks.filter(
    (t) =>
      t.target === 'assistant' &&
      (t.enabled ? t.next_run_at !== null : t.schedule_kind !== 'once') &&
      (!owner ||
        // A task whose assistant was deleted runs with the default one.
        (t.assistant_id && !t.assistant_missing ? t.assistant_id === owner.id : owner.isDefault)),
  )
  const at = (t: RepeatingTask) =>
    t.enabled && t.next_run_at ? Date.parse(t.next_run_at) : Number.MAX_SAFE_INTEGER
  return mine.sort((a, b) => at(a) - at(b) || a.name.localeCompare(b.name))
}

/** Whose an Assistant task is, for a list row. */
export interface TaskAssistantLabel {
  /** The assistant that performs it; `null` when it should not be named
   *  (a single assistant, or the roster has not loaded). */
  name: string | null
  /** The assistant it belonged to was deleted. */
  missing: boolean
  /** The default assistant's name (who performs it when `missing`). */
  defaultName: string
}

/** Who performs `task`, or `null` for a task that runs in a session. The
 *  name is given only when there is more than one assistant to tell apart. */
export function taskAssistantLabel(
  task: RepeatingTask,
  assistants: { id: string; name: string; is_default: boolean }[],
): TaskAssistantLabel | null {
  if (task.target !== 'assistant') return null
  const def = assistants.find((a) => a.is_default)
  const defaultName = def?.name ?? 'the default assistant'
  const missing = task.assistant_missing === true
  const owner = missing
    ? def?.name
    : task.assistant_id
      ? (task.assistant_name ?? assistants.find((a) => a.id === task.assistant_id)?.name)
      : def?.name
  return { name: assistants.length > 1 ? (owner ?? null) : null, missing, defaultName }
}

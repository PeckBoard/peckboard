/** A usage-limit reset time for the viewer: the time in their locale, with
 *  the date when that is not today. Empty when `until` does not parse. */
export function formatLimitReset(until: string, now: Date = new Date()): string {
  const d = new Date(until)
  if (Number.isNaN(d.getTime())) return ''
  const time = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })
  if (d.toDateString() === now.toDateString()) return time
  const date = d.toLocaleDateString([], { weekday: 'short', month: 'short', day: 'numeric' })
  return `${date}, ${time}`
}

/** The same reset time, short enough to say aloud: "8 AM", "8:30 AM". */
export function spokenLimitReset(until: string): string {
  const d = new Date(until)
  if (Number.isNaN(d.getTime())) return ''
  return d.toLocaleTimeString(
    [],
    d.getMinutes() === 0 ? { hour: 'numeric' } : { hour: 'numeric', minute: '2-digit' },
  )
}

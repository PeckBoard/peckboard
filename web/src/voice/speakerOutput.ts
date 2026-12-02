import { authedFetch } from '../store/auth'

export interface SpeakerResult {
  reply_id: string
  assistant_id: string
  /** Short/legacy replies carry inline clips; large replies reference persisted text. */
  clips?: string[]
  clip_count?: number
  spoken_text?: string
  played: boolean
  played_clips: number
  ambiguous_clips?: number
  error?: string
}

export interface SpeakerFallbackClaim {
  granted: boolean
  remaining: string[]
}
export function speakerClipCount(result: SpeakerResult): number {
  return result.clip_count ?? result.clips?.length ?? 0
}
export function speakerNotice(result: SpeakerResult): string | null {
  if (result.played) return null
  if (
    (result.ambiguous_clips ?? 0) > 0 &&
    result.played_clips + (result.ambiguous_clips ?? 0) >= speakerClipCount(result)
  )
    return 'Speaker delivery uncertain — browser did not repeat audio'
  const reason = result.error || 'Speaker unavailable'
  return /kokoro|tts|prepar|synth|voice|model|clip limit/i.test(reason)
    ? `${reason} — used browser voice`
    : 'Speaker offline — used browser voice'
}

/** Claims only the server's unsent clips. Never initiates network playback.
 * A failed/lost claim response cannot authorize local speech. */
export async function claimSpeakerFallback(
  result: SpeakerResult,
  signal: AbortSignal,
): Promise<SpeakerFallbackClaim> {
  const res = await authedFetch('/api/voice/audio-outputs/fallback', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ assistant_id: result.assistant_id, reply_id: result.reply_id }),
    signal,
  })
  if (!res.ok) throw new Error('Could not claim browser fallback')
  const data = await res.json()
  const granted = data.granted === true
  return {
    granted,
    remaining:
      granted && Array.isArray(data.remaining)
        ? data.remaining.filter((clip: unknown): clip is string => typeof clip === 'string')
        : [],
  }
}

import { useEffect, useRef, useState } from 'react'
import { authedFetch } from '../store/auth'

/** Server-side speaker listening settings (`/api/settings/speaker-listening`). */
interface Listening {
  end_silence_ms: number
  follow_up_secs: number
  end_on_wrap_up: boolean
}

interface Bounds {
  end_silence_min_ms: number
  end_silence_max_ms: number
  follow_up_max_secs: number
}

/**
 * How network speakers listen: the pause that ends what you said, how long
 * a speaker keeps listening after a reply without the wake phrase, and
 * whether a wrap-up ("that's it", "thanks, bye") ends the conversation.
 * Applies to every speaker; speakers pick changes up within seconds.
 */
export default function SpeakerListeningSettings() {
  const [value, setValue] = useState<Listening | null>(null)
  const [bounds, setBounds] = useState<Bounds>({
    end_silence_min_ms: 800,
    end_silence_max_ms: 5000,
    follow_up_max_secs: 30,
  })
  const [error, setError] = useState<string | null>(null)
  const [saved, setSaved] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)

  useEffect(() => {
    let active = true
    authedFetch('/api/settings/speaker-listening')
      .then(async (res) => {
        if (!res.ok) throw new Error(`Couldn't load speaker listening settings (${res.status}).`)
        const body = await res.json()
        if (!active) return
        setValue({
          end_silence_ms: body.end_silence_ms,
          follow_up_secs: body.follow_up_secs,
          end_on_wrap_up: body.end_on_wrap_up,
        })
        setBounds({
          end_silence_min_ms: body.end_silence_min_ms,
          end_silence_max_ms: body.end_silence_max_ms,
          follow_up_max_secs: body.follow_up_max_secs,
        })
      })
      .catch((e) => active && setError(e instanceof Error ? e.message : String(e)))
    return () => {
      active = false
      if (timer.current) clearTimeout(timer.current)
    }
  }, [])

  const update = (patch: Partial<Listening>) => {
    if (!value) return
    const next = { ...value, ...patch }
    setValue(next)
    setSaved(false)
    if (timer.current) clearTimeout(timer.current)
    timer.current = setTimeout(() => {
      authedFetch('/api/settings/speaker-listening', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(next),
      })
        .then((res) => {
          if (!res.ok) throw new Error(`Couldn't save (${res.status}).`)
          setError(null)
          setSaved(true)
        })
        .catch((e) => setError(e instanceof Error ? e.message : String(e)))
    }, 400)
  }

  return (
    <div className="speaker-listening" data-testid="speaker-listening">
      <h4>Listening</h4>
      <p className="form-hint">How every speaker with its microphone on listens to you.</p>
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      {!value ? (
        !error && <p className="form-hint">Loading…</p>
      ) : (
        <div className="settings-info-grid">
          <label className="settings-row voice-settings-row">
            <span className="settings-label">Wait after I stop talking</span>
            <input
              type="range"
              className="voice-settings-slider"
              data-testid="speaker-end-silence"
              min={bounds.end_silence_min_ms}
              max={bounds.end_silence_max_ms}
              step={100}
              value={value.end_silence_ms}
              onChange={(e) => update({ end_silence_ms: Number(e.target.value) })}
              aria-label="Pause that ends what you said to a speaker"
            />
            <span className="voice-settings-value" data-testid="speaker-end-silence-value">
              {(value.end_silence_ms / 1000).toFixed(1)}s
            </span>
          </label>
          <p className="form-hint voice-settings-hint">
            Raise it if the speaker cuts you off mid-sentence. When you stop on a word like
            &ldquo;the&rdquo; or &ldquo;and&rdquo;, it also waits for the rest.
          </p>
          <label className="settings-row voice-settings-row">
            <span className="settings-label">Keep listening after a reply</span>
            <input
              type="range"
              className="voice-settings-slider"
              data-testid="speaker-follow-up"
              min={0}
              max={bounds.follow_up_max_secs}
              step={1}
              value={value.follow_up_secs}
              onChange={(e) => update({ follow_up_secs: Number(e.target.value) })}
              aria-label="How long a speaker listens for a follow-up without the wake phrase"
            />
            <span className="voice-settings-value" data-testid="speaker-follow-up-value">
              {value.follow_up_secs === 0 ? 'Off' : `${value.follow_up_secs}s`}
            </span>
          </label>
          <p className="form-hint voice-settings-hint">
            How long you can answer without the wake phrase. After that quiet, say the wake phrase
            again.
          </p>
          <label className="settings-row settings-row-toggle">
            <input
              type="checkbox"
              data-testid="speaker-end-on-wrap-up"
              checked={value.end_on_wrap_up}
              onChange={(e) => update({ end_on_wrap_up: e.target.checked })}
            />
            <span className="settings-label">
              Stop listening when I wrap up (&ldquo;that&rsquo;s it&rdquo;, &ldquo;thanks,
              bye&rdquo;)
            </span>
          </label>
          {saved && (
            <p className="form-hint" role="status" data-testid="speaker-listening-saved">
              Saved.
            </p>
          )}
        </div>
      )}
    </div>
  )
}

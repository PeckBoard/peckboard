import { useEffect, useRef, useState, type FormEvent } from 'react'
import { authedFetch, useAuthStore } from '../store/auth'
import {
  SPEAKER_SAMPLE_RATES,
  useSpeakersStore,
  type Speaker,
  type SpeakerDraft,
  type SpeakerFormat,
  type EqGains,
} from '../store/speakers'
import { prepareKokoro, useKokoroStatus } from '../voice/kokoro'
import List from './List'
import Modal from './Modal'
import FieldError from './FieldError'
import ConfirmDialog from './ConfirmDialog'
import SpeakerListeningSettings from './SpeakerListeningSettings'
import EmptyState from './EmptyState'
import './SpeakersSection.css'

export default function SpeakersSection() {
  const admin = useAuthStore((s) => s.user?.role === 'admin')
  return admin ? <SpeakerSettings /> : null
}

/** The mic chip: what the speaker's microphone is doing right now. */
function micLabel(mic: Speaker['mic']): string {
  if (!mic) return 'Mic on'
  if (mic.problem) return 'Mic problem'
  if (mic.hub === 'connected') return 'Listening'
  return 'Mic connecting…'
}

function SpeakerSettings() {
  const { speakers, loaded, error, load, remove, test } = useSpeakersStore()
  const kokoro = useKokoroStatus((s) => s.state)
  const kokoroError = useKokoroStatus((s) => s.error)
  const [editing, setEditing] = useState<Speaker | 'new' | null>(null)
  const [deleting, setDeleting] = useState<Speaker | null>(null)
  const [busyDelete, setBusyDelete] = useState(false)
  const [deleteError, setDeleteError] = useState<string | null>(null)
  const [testing, setTesting] = useState<string | null>(null)
  const [testResult, setTestResult] = useState<string | null>(null)

  useEffect(() => {
    let active = true
    const refresh = () => {
      void load()
      void authedFetch('/api/voice/tts/status')
        .then(async (res) => {
          if (res.ok && active) useKokoroStatus.setState(await res.json())
        })
        .catch(() => {})
    }
    refresh()
    const timer = setInterval(refresh, 10000)
    return () => {
      active = false
      clearInterval(timer)
    }
  }, [load])

  const testSpeaker = async (speaker: Speaker) => {
    setTesting(speaker.id)
    setTestResult(null)
    try {
      const result = await test(speaker.id)
      setTestResult(
        result.ok
          ? `Test sent to ${speaker.name}.`
          : (result.error ?? 'Speaker offline — test could not play.'),
      )
    } catch (e) {
      setTestResult(e instanceof Error ? e.message : "Couldn't test speaker.")
      void load()
    } finally {
      setTesting(null)
    }
  }

  return (
    <section
      className="settings-section speakers-section"
      data-settings-anchor="speakers"
      data-testid="speakers-section"
    >
      <div className="speakers-heading">
        <h3>Speakers</h3>
        <button
          className="btn-secondary"
          onClick={() => setEditing('new')}
          data-testid="speaker-add"
        >
          Add speaker
        </button>
      </div>
      <p className="form-hint">
        Talk to an assistant through a network speaker: turn on the speaker&rsquo;s microphone and
        say the assistant&rsquo;s wake phrase near it. The reply plays on that speaker, which lights
        up in the assistant&rsquo;s colour. Replies to typed chat and browser voice stay in the
        browser.
      </p>
      {kokoro !== 'ready' && (
        <div className="speakers-notice" role="status" data-testid="speaker-kokoro-status">
          <p>
            {kokoro === 'downloading'
              ? 'Kokoro is loading. Speakers use browser voice until it is ready.'
              : kokoro === 'unavailable'
                ? `Kokoro unavailable${kokoroError ? ': ' + kokoroError : '.'} Network speakers need Kokoro; replies use browser voice meanwhile.`
                : 'Network speakers need the Kokoro natural voice model on this server. Browser voice is used until it is ready.'}
          </p>
          {(kokoro === 'not_started' || kokoro === 'unavailable') && (
            <button className="btn-secondary btn-sm" onClick={() => void prepareKokoro()}>
              Load natural voice
            </button>
          )}
        </div>
      )}
      {error && (
        <p className="form-error" role="alert">
          {error}{' '}
          <button className="form-link-btn" onClick={() => void load()}>
            Retry
          </button>
        </p>
      )}
      {!loaded && !error ? (
        <p className="form-hint">Loading speakers…</p>
      ) : (
        <List
          items={speakers}
          getKey={(speaker) => speaker.id}
          onActivate={setEditing}
          bodyClassName="speakers-list"
          renderItem={(speaker) => (
            <div className="speaker-details" data-testid={`speaker-row-${speaker.id}`}>
              <span className="speaker-name">{speaker.name}</span>
              <span className="speaker-address">
                {speaker.address} · {speaker.kind === 'http_wav' ? 'HTTP WAV' : 'TCP PCM'}
              </span>
              <span className="speaker-status" title={speaker.last_error ?? undefined}>
                <span
                  className={`speaker-dot ${speaker.reachable === true ? 'reachable' : speaker.reachable === false ? 'offline' : ''}`}
                  aria-hidden="true"
                />
                {speaker.reachable === true
                  ? 'Reachable'
                  : speaker.reachable === false
                    ? 'Offline'
                    : 'Not checked'}
                {speaker.mic_enabled && (
                  <span
                    className={`speaker-mic-chip${speaker.mic?.problem ? ' warn' : ''}`}
                    data-testid={`speaker-mic-on-${speaker.id}`}
                  >
                    {micLabel(speaker.mic)}
                  </span>
                )}
              </span>
              <RowVolume speaker={speaker} />
              {speaker.mic_enabled && speaker.mic?.problem && (
                <span
                  className="speaker-mic-problem"
                  role="status"
                  data-testid={`speaker-mic-problem-${speaker.id}`}
                >
                  {speaker.mic.problem}
                </span>
              )}
            </div>
          )}
          renderActions={(speaker) => (
            <button
              className="btn-secondary btn-sm"
              disabled={testing !== null}
              onClick={() => void testSpeaker(speaker)}
              aria-label={`Test ${speaker.name}`}
            >
              {testing === speaker.id ? 'Testing…' : 'Test'}
            </button>
          )}
          getMenuItems={(speaker) => [
            { label: 'Edit', onSelect: () => setEditing(speaker) },
            {
              label: 'Delete',
              danger: true,
              onSelect: () => {
                setDeleteError(null)
                setDeleting(speaker)
              },
            },
          ]}
          emptyState={
            <EmptyState
              title="No speakers yet"
              body="Add a speaker that accepts audio from Peckboard, then turn on its microphone to talk to assistants through it."
            />
          }
        />
      )}
      {testResult && (
        <p className="form-hint" role="status" data-testid="speaker-test-result">
          {testResult}
        </p>
      )}
      <SpeakerListeningSettings />
      <details className="speaker-help">
        <summary>Speaker firmware requirements</summary>
        <p>
          Use a speaker or bridge with firmware that accepts audio pushed from this server. A
          standard Bluetooth, AirPlay or Cast speaker does not accept this protocol by itself.
        </p>
        <p>
          HTTP WAV: accept a POST to <code>/play</code> with <code>Content-Type: audio/wav</code>,
          queue the WAV body, and return 200. Answer <code>GET /status</code> with JSON{' '}
          <code>{'{"ok":true,"volume":50}'}</code>, using an integer volume from 0 to 100. TCP PCM:
          accept a TCP connection with raw signed 16-bit little-endian mono PCM at the selected
          sample rate; the connection closes after the reply.
        </p>
        <p>
          Volume is applied to the audio before sending. Test plays a short sample. Reachable
          requires the live HTTP status contract or a successful TCP connection; it does not confirm
          the speaker is audible.
        </p>
        <p>
          Microphone (TCP PCM only): Peckboard connects to the speaker&rsquo;s hub, by default{' '}
          <code>ws://&lt;speaker host&gt;:8080/</code>, and listens for wake phrases. Everything
          said near the speaker while its microphone is on is sent to your speech server.
        </p>
      </details>
      {editing && (
        <SpeakerDialog
          speaker={editing === 'new' ? null : editing}
          onClose={() => setEditing(null)}
        />
      )}
      {deleting && (
        <ConfirmDialog
          title={`Delete ${deleting.name}?`}
          message="Peckboard stops sending replies to it and stops listening to its microphone."
          confirmLabel="Delete speaker"
          danger
          busy={busyDelete}
          error={deleteError}
          onCancel={() => setDeleting(null)}
          onConfirm={() => {
            setBusyDelete(true)
            setDeleteError(null)
            void remove(deleting.id)
              .then(() => setDeleting(null))
              .catch((e: unknown) =>
                setDeleteError(e instanceof Error ? e.message : "Couldn't delete speaker."),
              )
              .finally(() => setBusyDelete(false))
          }}
        />
      )}
    </section>
  )
}

function addressParts(raw: string): string | null {
  if (!raw.trim() || /[\s/?#@]/.test(raw.trim())) return null
  const match = /^(\[[^\]]+\]|[^:]+):(\d+)$/.exec(raw.trim())
  if (!match) return null
  const port = Number(match[2])
  if (port < 1 || port > 65535) return null
  return `${match[1]}:${port}`
}

function SpeakerDialog({ speaker, onClose }: { speaker: Speaker | null; onClose: () => void }) {
  const save = useSpeakersStore((s) => s.save)
  const [name, setName] = useState(speaker?.name ?? '')
  const [address, setAddress] = useState(
    speaker ? `${new URL(speaker.address).hostname}:${new URL(speaker.address).port || 80}` : '',
  )
  const [format, setFormat] = useState<SpeakerFormat>(speaker?.kind ?? 'http_wav')
  const [sampleRate, setSampleRate] = useState(speaker?.sample_rate ?? 24000)
  const [volume, setVolume] = useState(speaker?.volume ?? 1)
  const [allowPublic, setAllowPublic] = useState(speaker?.allow_public_address ?? false)
  const [micEnabled, setMicEnabled] = useState(speaker?.mic_enabled ?? false)
  const [eq, setEq] = useState<EqGains>({
    bass_db: speaker?.eq_bass_db ?? 0,
    mid_db: speaker?.eq_mid_db ?? 0,
    treble_db: speaker?.eq_treble_db ?? 0,
  })
  const [hubUrl, setHubUrl] = useState(speaker?.hub_url ?? '')
  const [hubToken, setHubToken] = useState('')
  const [tokenCleared, setTokenCleared] = useState(false)
  const [busy, setBusy] = useState(false)
  const [touched, setTouched] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const nameError = !name.trim()
    ? 'Give the speaker a name'
    : name.trim().length > 80
      ? 'Use 80 characters or fewer'
      : ''
  const destination = addressParts(address)
  const addressError = destination ? '' : 'Enter a host and port, such as 192.168.1.50:8080'
  const hubError =
    format === 'tcp_pcm' && hubUrl.trim() && !/^ws:\/\/[^\s/?#@]+(\/[^\s?#]*)?$/.test(hubUrl.trim())
      ? 'Enter a ws:// address, such as ws://192.168.1.50:8080/'
      : ''
  const reason = nameError || addressError || hubError
  const host = destination?.replace(/:\d+$/, '') ?? '<speaker host>'
  const submit = (e: FormEvent) => {
    e.preventDefault()
    setTouched(true)
    if (reason || !destination || busy) return
    setBusy(true)
    setError(null)
    const draft: SpeakerDraft = {
      name: name.trim(),
      address:
        format === 'tcp_pcm'
          ? `tcp://${destination}`
          : `http://${destination}${speaker?.kind === 'http_wav' ? new URL(speaker.address).pathname : '/play'}`,
      kind: format,
      sample_rate: format === 'tcp_pcm' ? sampleRate : 24000,
      volume,
      allow_public_address: allowPublic,
      mic_enabled: format === 'tcp_pcm' && micEnabled,
      eq_bass_db: eq.bass_db,
      eq_mid_db: eq.mid_db,
      eq_treble_db: eq.treble_db,
      hub_url: format === 'tcp_pcm' ? hubUrl.trim() : '',
      ...(format === 'tcp_pcm' && hubToken
        ? { hub_token: hubToken }
        : format === 'tcp_pcm' && tokenCleared
          ? { hub_token: '' }
          : {}),
    }
    void save(speaker?.id ?? null, draft)
      .then(onClose)
      .catch((e: unknown) => setError(e instanceof Error ? e.message : "Couldn't save speaker."))
      .finally(() => setBusy(false))
  }
  return (
    <Modal onClose={busy ? undefined : onClose} maxWidth={480} data-testid="speaker-dialog">
      <h2>{speaker ? 'Edit speaker' : 'Add speaker'}</h2>
      <form onSubmit={submit}>
        <div className="form-field">
          <label className="form-label" htmlFor="speaker-name">
            Name
          </label>
          <input
            id="speaker-name"
            className="form-input"
            value={name}
            onChange={(e) => setName(e.target.value)}
            onBlur={() => setTouched(true)}
            maxLength={80}
            autoFocus
          />
          <FieldError message={touched && name !== '' ? nameError : ''} />
        </div>
        <div className="form-field">
          <label className="form-label" htmlFor="speaker-address">
            Host:port
          </label>
          <input
            id="speaker-address"
            className="form-input"
            value={address}
            onChange={(e) => setAddress(e.target.value)}
            onBlur={() => setTouched(true)}
            placeholder="192.168.1.50:8080"
            autoCapitalize="none"
            spellCheck={false}
          />
          <FieldError message={touched && address !== '' ? addressError : ''} />
        </div>
        <div className="form-field">
          <label className="form-label" htmlFor="speaker-format">
            Format
          </label>
          <select
            id="speaker-format"
            className="form-input"
            value={format}
            onChange={(e) => setFormat(e.target.value as SpeakerFormat)}
          >
            <option value="http_wav">HTTP WAV (recommended)</option>
            <option value="tcp_pcm">TCP PCM</option>
          </select>
        </div>
        {format === 'tcp_pcm' && (
          <>
            <div className="form-field">
              <label className="form-label" htmlFor="speaker-sample-rate">
                Sample rate
              </label>
              <select
                id="speaker-sample-rate"
                className="form-input"
                value={sampleRate}
                onChange={(e) => setSampleRate(Number(e.target.value))}
              >
                {SPEAKER_SAMPLE_RATES.map((rate) => (
                  <option key={rate} value={rate}>
                    {rate.toLocaleString()} Hz
                  </option>
                ))}
              </select>
            </div>
            <label className="settings-row settings-row-toggle">
              <input
                type="checkbox"
                role="switch"
                checked={micEnabled}
                onChange={(e) => setMicEnabled(e.target.checked)}
                data-testid="speaker-mic-toggle"
              />
              <span>Microphone</span>
            </label>
            <p className="form-hint">
              Off by default. When on, everything said near this speaker goes to your speech server
              so assistants can hear their wake phrase.
            </p>
            <div className="form-field">
              <label className="form-label" htmlFor="speaker-hub-url">
                Hub address (optional)
              </label>
              <input
                id="speaker-hub-url"
                className="form-input"
                value={hubUrl}
                onChange={(e) => setHubUrl(e.target.value)}
                placeholder={`ws://${host}:8080/`}
                autoCapitalize="none"
                spellCheck={false}
                data-testid="speaker-hub-url"
              />
              <FieldError message={hubError} testId="speaker-hub-url-error" />
            </div>
            <div className="form-field">
              <label className="form-label" htmlFor="speaker-hub-token">
                Hub token (optional)
              </label>
              {speaker?.has_hub_token && !tokenCleared && !hubToken && (
                <div className="speaker-token-set" data-testid="speaker-hub-token-set">
                  <span>Token set</span>
                  <button
                    type="button"
                    className="form-link-btn"
                    onClick={() => setTokenCleared(true)}
                    data-testid="speaker-hub-token-clear"
                  >
                    Clear
                  </button>
                </div>
              )}
              {tokenCleared && !hubToken && (
                <div className="speaker-token-set" role="status">
                  <span>The token is removed when you save.</span>
                  <button
                    type="button"
                    className="form-link-btn"
                    onClick={() => setTokenCleared(false)}
                  >
                    Undo
                  </button>
                </div>
              )}
              <input
                id="speaker-hub-token"
                className="form-input"
                type="password"
                autoComplete="new-password"
                value={hubToken}
                onChange={(e) => setHubToken(e.target.value)}
                placeholder={speaker?.has_hub_token ? 'Type a new token to replace it' : ''}
                data-testid="speaker-hub-token"
              />
              <p className="form-hint">Only if the hub asks for one. It is never shown again.</p>
            </div>
          </>
        )}
        <div className="form-field">
          <label className="form-label" htmlFor="speaker-volume">
            Volume — {Math.round(volume * 100)}%
          </label>
          <input
            id="speaker-volume"
            className="speaker-volume"
            type="range"
            min={0}
            max={1}
            step={0.05}
            value={volume}
            onChange={(e) => setVolume(Number(e.target.value))}
          />
        </div>
        <SpeakerEqualizer speakerId={speaker?.id ?? null} value={eq} onChange={setEq} />
        <label className="settings-row settings-row-toggle">
          <input
            type="checkbox"
            checked={allowPublic}
            onChange={(e) => setAllowPublic(e.target.checked)}
          />
          <span>Allow public address</span>
        </label>
        <p className="form-hint">
          Off by default: only local network addresses are allowed. Turn on only for a speaker you
          trust outside your network.
        </p>
        {error && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}
        <div className="form-actions">
          {reason && <span className="form-actions-reason">{reason}</span>}
          <button className="btn-secondary" type="button" disabled={busy} onClick={onClose}>
            Cancel
          </button>
          <button className="btn-primary" type="submit" disabled={busy || !!reason}>
            {busy ? 'Saving…' : 'Save speaker'}
          </button>
        </div>
      </form>
    </Modal>
  )
}

/** Equalizer presets; any other combination shows as Custom. */
const EQ_PRESETS: { id: string; label: string; gains: EqGains }[] = [
  { id: 'flat', label: 'Flat', gains: { bass_db: 0, mid_db: 0, treble_db: 0 } },
  { id: 'bass', label: 'Bass boost', gains: { bass_db: 6, mid_db: 0, treble_db: -1 } },
  { id: 'voice', label: 'Voice', gains: { bass_db: -3, mid_db: 3, treble_db: 2 } },
  { id: 'bright', label: 'Bright', gains: { bass_db: 0, mid_db: 0, treble_db: 5 } },
]

const EQ_BANDS: { key: keyof EqGains; label: string; hint: string }[] = [
  { key: 'bass_db', label: 'Bass', hint: 'around 120 Hz and below' },
  { key: 'mid_db', label: 'Mid', hint: 'around 1 kHz' },
  { key: 'treble_db', label: 'Treble', hint: '4 kHz and above' },
]

function formatDb(db: number): string {
  return db > 0 ? `+${db} dB` : `${db} dB`
}

/** Bass / mid / treble for one speaker, with presets and a sample to hear
 *  unsaved settings on the speaker itself. */
function SpeakerEqualizer({
  speakerId,
  value,
  onChange,
}: {
  speakerId: string | null
  value: EqGains
  onChange: (value: EqGains) => void
}) {
  const testSample = useSpeakersStore((s) => s.testSample)
  const [playing, setPlaying] = useState(false)
  const [result, setResult] = useState<string | null>(null)
  const preset =
    EQ_PRESETS.find(
      (p) =>
        p.gains.bass_db === value.bass_db &&
        p.gains.mid_db === value.mid_db &&
        p.gains.treble_db === value.treble_db,
    )?.id ?? 'custom'
  const play = () => {
    if (!speakerId) return
    setPlaying(true)
    setResult(null)
    void testSample(speakerId, value)
      .then((r) =>
        setResult(r.ok ? 'Sample sent to the speaker.' : (r.error ?? 'Sample could not play.')),
      )
      .catch((e: unknown) => setResult(e instanceof Error ? e.message : 'Sample could not play.'))
      .finally(() => setPlaying(false))
  }
  return (
    <fieldset className="speaker-eq" data-testid="speaker-eq">
      <legend className="form-label">Equalizer</legend>
      <div className="form-field">
        <label className="form-label" htmlFor="speaker-eq-preset">
          Preset
        </label>
        <select
          id="speaker-eq-preset"
          className="form-input"
          value={preset}
          onChange={(e) => {
            const next = EQ_PRESETS.find((p) => p.id === e.target.value)
            if (next) onChange({ ...next.gains })
          }}
          data-testid="speaker-eq-preset"
        >
          {EQ_PRESETS.map((p) => (
            <option key={p.id} value={p.id}>
              {p.label}
            </option>
          ))}
          {preset === 'custom' && <option value="custom">Custom</option>}
        </select>
      </div>
      {EQ_BANDS.map((band) => (
        <div className="form-field speaker-eq-band" key={band.key}>
          <label className="form-label" htmlFor={`speaker-eq-${band.key}`}>
            {band.label} —{' '}
            <span data-testid={`speaker-eq-${band.key}-value`}>{formatDb(value[band.key])}</span>
          </label>
          <input
            id={`speaker-eq-${band.key}`}
            className="speaker-volume"
            type="range"
            min={-12}
            max={12}
            step={1}
            value={value[band.key]}
            onChange={(e) => onChange({ ...value, [band.key]: Number(e.target.value) })}
            aria-describedby={`speaker-eq-${band.key}-hint`}
            data-testid={`speaker-eq-${band.key}`}
          />
          <span className="form-hint" id={`speaker-eq-${band.key}-hint`}>
            {band.hint}
          </span>
        </div>
      ))}
      <p className="form-hint">
        Applies to everything Peckboard plays on this speaker. Big boosts lower the overall level a
        little so the speaker does not crackle; a small speaker cannot add deep bass it does not
        have.
      </p>
      <div className="speaker-eq-actions">
        <button
          type="button"
          className="btn-secondary btn-sm"
          onClick={play}
          disabled={!speakerId || playing}
          data-testid="speaker-eq-play"
        >
          {playing ? 'Playing…' : 'Play sample'}
        </button>
        {!speakerId && <span className="form-hint">Save the speaker first to hear a sample.</span>}
        {result && (
          <span className="form-hint" role="status" data-testid="speaker-eq-result">
            {result}
          </span>
        )}
      </div>
    </fieldset>
  )
}

/** Volume right on the speaker row, so it can be changed while something
 *  plays. Sends at most about ten changes a second; the last one always
 *  goes out. */
function RowVolume({ speaker }: { speaker: Speaker }) {
  const setVolume = useSpeakersStore((s) => s.setVolume)
  const [value, setValue] = useState(speaker.volume)
  const [error, setError] = useState<string | null>(null)
  const pending = useRef<number | null>(null)
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const lastSent = useRef(0)
  useEffect(() => {
    if (timer.current === null) setValue(speaker.volume)
  }, [speaker.volume])
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current)
    },
    [],
  )
  const send = () => {
    timer.current = null
    const v = pending.current
    if (v === null) return
    pending.current = null
    lastSent.current = Date.now()
    void setVolume(speaker.id, v)
      .then(() => setError(null))
      .catch((e: unknown) =>
        setError(e instanceof Error ? e.message : "Couldn't change the volume."),
      )
  }
  const change = (v: number) => {
    setValue(v)
    pending.current = v
    if (timer.current) return
    const wait = Math.max(0, 100 - (Date.now() - lastSent.current))
    timer.current = setTimeout(send, wait)
  }
  const stop = (e: { stopPropagation: () => void }) => e.stopPropagation()
  return (
    <span className="speaker-row-volume" onClick={stop} onPointerDown={stop} onKeyDown={stop}>
      <input
        type="range"
        className="speaker-volume"
        min={0}
        max={1}
        step={0.01}
        value={value}
        onChange={(e) => change(Number(e.target.value))}
        aria-label={`Volume of ${speaker.name}`}
        data-testid={`speaker-row-volume-${speaker.id}`}
      />
      <span
        className="speaker-row-volume-value"
        data-testid={`speaker-row-volume-value-${speaker.id}`}
      >
        {Math.round(value * 100)}%
      </span>
      {error && (
        <span className="form-error" role="alert">
          {error}
        </span>
      )}
    </span>
  )
}

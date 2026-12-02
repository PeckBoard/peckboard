import { useCallback, useEffect, useState, type FormEvent } from 'react'
import {
  describeMoved,
  useVoiceStore,
  type AssistantDraft,
  type AssistantInfo,
  type AssistantTemplate,
} from '../../store/voice'
import { getSpeechEngine, type VoiceOption } from '../../voice/engine'
import { isKokoroVoice, isServerVoice, isStudioVoice } from '../../voice/kokoro'
import { foldAssistantName, isReservedAssistantName } from '../../voice/assistantName'
import AssistantDeleteDialog from './AssistantDeleteDialog'
import AssistantVersionsTab from './AssistantVersionsTab'
import type { DeleteOptions } from '../../store/assistantVersions'
import FieldError from '../FieldError'
import Modal from '../Modal'
import { originLabel, presetTemplateKey } from '../../store/assistantPresets'
import AssistantColorPicker from './AssistantColorPicker'
import AssistantPresetBrowser from './AssistantPresetBrowser'
import AssistantPresetEditor from './AssistantPresetEditor'
import { ASSISTANT_COLORS } from './assistantColors'
import AssistantSkillsTab from './AssistantSkillsTab'
import AssistantMemoryTab from './AssistantMemoryTab'
import { getAssistantSkills, type AssistantSkills } from '../../store/memoryItems'
import { bundleRef, getBundlePlan, type BundlePlan } from '../../store/assistantBundles'
import BundleInstallConfirm from './BundleInstallConfirm'
import PublishAssistantWizard from './PublishAssistantWizard'
import { useAuthStore } from '../../store/auth'
import { useSpeakersStore } from '../../store/speakers'

const MIN_SPEECH_RATE = 0.5
const MAX_SPEECH_RATE = 2
const DEFAULT_SPEECH_RATE = 1
const MAX_NAME = 24
const MAX_JOB = 4000

/** Same rules as the server (`db::crud::assistants::validate_name`): the
 *  name is spoken and matched against speech, so it may not be a word the
 *  matcher listens for (`RESERVED_ASSISTANT_NAMES`, shared with it) nor
 *  sound like another assistant's. */
function nameProblem(raw: string, others: AssistantInfo[]): string {
  const name = raw.trim().replace(/\s+/g, ' ')
  if (!name) return 'Give the assistant a name'
  if (name.length > MAX_NAME) return `Use ${MAX_NAME} characters or fewer`
  if (!/^\p{L}/u.test(name)) return 'Start the name with a letter'
  if (!/^[\p{L}\p{N} '-]+$/u.test(name)) return "Use only letters, digits, spaces, - and '"
  if (isReservedAssistantName(name))
    return `“${name}” is a word the assistants listen for. Pick another name`
  const folded = foldAssistantName(name)
  const twin = others.find((a) => foldAssistantName(a.name) === folded)
  if (twin) {
    return twin.name.toLowerCase() === name.toLowerCase()
      ? `Another assistant is already called ${name}`
      : `${name} sounds the same as ${twin.name}. Pick another name`
  }
  return ''
}

/** A preset to start from: what fills the form, and where it comes from
 *  (to check whether it brings skills or memory). */
export type PresetStart = Pick<AssistantTemplate, 'id' | 'job' | 'color' | 'name' | 'slug'> &
  Partial<Pick<AssistantTemplate, 'origin' | 'source_id' | 'version'>>

/** What the new assistant records so later versions can be offered. */
function draftPreset(t: PresetStart): AssistantDraft['from_preset'] {
  const ref = bundleRef(t)
  return ref ? { source_id: ref.sourceId, name: ref.name, version: ref.version } : undefined
}

interface Props {
  /** The assistant to edit; `null` adds a new one. */
  assistant: AssistantInfo | null
  /** Adding only: a preset to start from, as if its gallery card was picked
   *  (Settings → Marketplace → Browse → Use). */
  startFrom?: PresetStart
  onClose: () => void
}

/** Settings → Marketplace → Browse, showing assistant presets. In-app
 *  navigation, the way other settings deep links do it. */
function openMarketplaceBrowse() {
  const path = '/settings/browse'
  if (window.location.pathname !== path || !window.location.search.includes('type=assistant')) {
    window.history.pushState(null, '', `${path}?type=assistant`)
  }
  window.dispatchEvent(new PopStateEvent('popstate'))
}

/**
 * Add or edit one assistant: its name, job, voice and colour. Adding starts
 * from a gallery of ready-made jobs; every field stays editable. Deleting
 * (never the default assistant) removes its conversation too.
 */
export default function AssistantDialog({ assistant, startFrom, onClose }: Props) {
  const assistants = useVoiceStore((s) => s.assistants)
  const templates = useVoiceStore((s) => s.assistantTemplates)
  const saveAssistant = useVoiceStore((s) => s.saveAssistant)
  const deleteAssistant = useVoiceStore((s) => s.deleteAssistant)
  const prefs = useVoiceStore((s) => s.prefs)
  const loadAssistants = useVoiceStore((s) => s.loadAssistants)
  const admin = useAuthStore((s) => s.user?.role === 'admin')
  const speakers = useSpeakersStore((s) => s.speakers)
  const speakersLoaded = useSpeakersStore((s) => s.loaded)
  const speakersError = useSpeakersStore((s) => s.error)
  const loadSpeakers = useSpeakersStore((s) => s.load)
  const [audioOutput, setAudioOutput] = useState(assistant?.audio_output_id ?? '')
  const [speakersRefreshed, setSpeakersRefreshed] = useState(false)
  // A deleted output becomes browser audio, including while this dialog is open.
  const selectedOutput =
    speakersRefreshed &&
    speakersLoaded &&
    !speakersError &&
    !speakers.some((s) => s.id === audioOutput)
      ? ''
      : audioOutput
  useEffect(() => {
    if (!admin) return
    let active = true
    void loadSpeakers().then(() => {
      if (active) setSpeakersRefreshed(true)
    })
    const timer = setInterval(() => void loadSpeakers(), 10000)
    return () => {
      active = false
      clearInterval(timer)
    }
  }, [admin, loadSpeakers])

  const [name, setName] = useState(
    assistant?.name ??
      (startFrom?.name && !nameProblem(startFrom.name, assistants) ? startFrom.name : ''),
  )
  const [job, setJob] = useState(assistant?.job ?? startFrom?.job ?? '')
  const [voice, setVoice] = useState(assistant?.voice ?? '')
  const [speechRate, setSpeechRate] = useState(assistant?.speech_rate ?? DEFAULT_SPEECH_RATE)
  const [color, setColor] = useState(
    assistant?.color ?? startFrom?.color ?? ASSISTANT_COLORS[0].value,
  )
  const [template, setTemplate] = useState<string | null>(
    assistant?.template ??
      (startFrom ? presetTemplateKey({ id: startFrom.id, slug: startFrom.slug ?? null }) : null),
  )
  // The gallery card picked (its id), shown pressed; `template` is what is sent.
  const [pickedId, setPickedId] = useState<string | null>(startFrom?.id ?? null)
  const [browsing, setBrowsing] = useState(false)
  const [savingPreset, setSavingPreset] = useState(false)
  const [savedPreset, setSavedPreset] = useState<string | null>(null)
  const [makeDefault, setMakeDefault] = useState(false)
  const [touched, setTouched] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  // What the server said about a name it refused, until the name is edited.
  const [refusedName, setRefusedName] = useState<{ name: string; message: string } | null>(null)
  const [limitErr, setLimitErr] = useState('')
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [deleteError, setDeleteError] = useState<string | null>(null)
  const [previewError, setPreviewError] = useState('')
  const [voices, setVoices] = useState<VoiceOption[]>(() => getSpeechEngine().getVoices())
  // Edit mode only: the Skills and Memory tabs, and what they show.
  const [tab, setTab] = useState<'general' | 'skills' | 'memory' | 'versions'>('general')
  // Adding: the preset the form was filled from.
  const [fromPreset, setFromPreset] = useState(() =>
    startFrom ? draftPreset(startFrom) : undefined,
  )
  // Bumped after publishing, so the Versions tab reads its list again.
  const [publishedCount, setPublishedCount] = useState(0)
  const hasUpdate = assistants.some((a) => a.id === assistant?.id && a.update_available)
  const [bundle, setBundle] = useState<AssistantSkills | null>(null)
  const [bundlePlan, setBundlePlan] = useState<BundlePlan | null>(null)
  const [checkingBundle, setCheckingBundle] = useState(false)
  const [publishing, setPublishing] = useState(false)
  const [bundleError, setBundleError] = useState<string | null>(null)
  const assistantId = assistant?.id ?? null
  const loadBundle = useCallback(() => {
    if (!assistantId) return
    getAssistantSkills(assistantId)
      .then((b) => {
        setBundle(b)
        setBundleError(null)
      })
      .catch((e: unknown) =>
        setBundleError(e instanceof Error ? e.message : "Couldn't load the skills."),
      )
  }, [assistantId])
  useEffect(() => {
    loadBundle()
  }, [loadBundle])

  useEffect(() => {
    const engine = getSpeechEngine()
    return engine.onVoicesChanged(() => setVoices(engine.getVoices()))
  }, [])

  const others = assistants.filter((a) => a.id !== assistant?.id)
  const nameErr =
    nameProblem(name, others) || (refusedName?.name === name.trim() ? refusedName.message : '')
  const jobErr = job.length > MAX_JOB ? `Use ${MAX_JOB} characters or fewer` : ''
  // `reason` blocks saving until the field is fixed; the limit does not (an
  // assistant may have been deleted elsewhere since), it is only stated.
  const reason = nameErr || jobErr

  /** Fill the form from a gallery card or a preset picked in the browser.
   *  The assistant records the preset's slug (a built-in has only its id). */
  const applyTemplate = (t: PresetStart) => {
    setPickedId(t.id)
    setTemplate(presetTemplateKey({ id: t.id, slug: t.slug ?? null }))
    setFromPreset(draftPreset(t))
    setJob(t.job)
    setColor(t.color)
    // Keep a name the user already typed; suggest one otherwise, unless taken.
    if (!name.trim() && t.name && !nameProblem(t.name, others)) setName(t.name)
  }
  /** Pick a preset: one that brings skills or memory asks for one
   *  confirmation that installs all of it (`BundleInstallConfirm`); any
   *  other fills the form as before. A failed look-up falls back to that. */
  const pickTemplate = (t: PresetStart) => {
    const ref = bundleRef(t)
    if (!ref) {
      applyTemplate(t)
      return
    }
    setCheckingBundle(true)
    getBundlePlan(ref)
      .then((plan) => (plan.parts.length > 0 ? setBundlePlan(plan) : applyTemplate(t)))
      .catch(() => applyTemplate(t))
      .finally(() => setCheckingBundle(false))
  }

  // Opened from Marketplace → Browse with a preset: the form is already
  // filled; a bundle still gets its confirmation.
  const startRef = startFrom && !assistant ? bundleRef(startFrom) : null
  const startKey = startRef ? `${startRef.sourceId}:${startRef.name}:${startRef.version}` : null
  useEffect(() => {
    if (!startKey || !startRef) return
    let cancelled = false
    getBundlePlan(startRef)
      .then((plan) => !cancelled && plan.parts.length > 0 && setBundlePlan(plan))
      .catch(() => {})
    return () => {
      cancelled = true
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- keyed on startKey
  }, [startKey])

  const preview = () => {
    const engine = getSpeechEngine()
    engine.unlockSynthesis()
    setPreviewError('')
    engine.speak(`Hi, I'm ${name.trim() || 'your assistant'}.`, {
      voiceURI: voice || prefs.voiceURI,
      rate: speechRate,
      serverRate: speechRate,
      pitch: prefs.pitch,
      onError: (code) =>
        setPreviewError(
          code === 'not-allowed'
            ? 'The browser blocked the sound. Press Preview again.'
            : `Couldn't play this voice (${code}). Pick another one, or check the speech settings.`,
        ),
      onEnd: () => {},
    })
  }

  const submit = (e: FormEvent) => {
    e.preventDefault()
    setTouched(true)
    if (reason || busy) return
    setBusy(true)
    setError(null)
    setLimitErr('')
    const draft: AssistantDraft = {
      name: name.trim(),
      job: job.trim(),
      voice: voice || null,
      speech_rate: speechRate,
      ...(admin ? { audio_output_id: selectedOutput || null } : {}),
      color,
      ...(assistant ? {} : { template, ...(fromPreset ? { from_preset: fromPreset } : {}) }),
      ...(makeDefault ? { is_default: true } : {}),
    }
    void saveAssistant(assistant?.id ?? null, draft).then((err) => {
      setBusy(false)
      if (!err) onClose()
      // The server's reason goes where the user can act on it: a refused
      // name under the name field, the limit on the reason line.
      else if (err.code === 'name_taken' || err.code === 'reserved_name' || err.code === 'invalid')
        setRefusedName({ name: draft.name, message: err.message })
      else if (err.code === 'limit_reached') setLimitErr(err.message)
      else setError(err.message)
    })
  }

  const remove = (options: DeleteOptions) => {
    if (!assistant) return
    setBusy(true)
    setDeleteError(null)
    void deleteAssistant(assistant.id, options).then((err) => {
      setBusy(false)
      if (err) setDeleteError(err)
      else onClose()
    })
  }

  /** An update or a restore changed the saved job and skills: show them, so
   *  saving the General tab cannot put the old job back. */
  const afterVersionChange = () => {
    void loadAssistants().then(() => {
      const row = useVoiceStore.getState().assistants.find((a) => a.id === assistantId)
      if (row) setJob(row.job)
    })
    loadBundle()
  }

  if (confirmDelete && assistant) {
    // What the default assistant inherits, from the roster's own counts.
    const row = assistants.find((a) => a.id === assistant.id) ?? assistant
    const tasks = row.scheduled_tasks ?? 0
    const updates = row.waiting ?? 0
    const moved = describeMoved(tasks, updates)
    const defaultName = assistants.find((a) => a.is_default)?.name ?? 'the default assistant'
    const moves = moved
      ? ` Its ${moved} ${tasks + updates === 1 ? 'moves' : 'move'} to ${defaultName}.`
      : ''
    return (
      <AssistantDeleteDialog
        assistantId={assistant.id}
        assistantName={row.name}
        moves={moves}
        busy={busy}
        error={deleteError}
        onDelete={remove}
        onCancel={() => setConfirmDelete(false)}
      />
    )
  }

  // Edit mode: publish what is saved (job, skills, memory) as a preset.
  const publishButton = assistant ? (
    <button
      type="button"
      className="btn-secondary"
      onClick={() => setPublishing(true)}
      disabled={busy}
      title="Share this assistant with its skills and memory"
      data-testid="assistant-publish"
    >
      Publish…
    </button>
  ) : null

  return (
    <Modal
      onClose={busy ? undefined : onClose}
      maxWidth={560}
      className="assistant-dialog"
      data-testid="assistant-dialog"
    >
      <h2>{assistant ? `Edit ${assistant.name}` : 'Add an assistant'}</h2>
      <p className="form-hint">
        Each assistant has its own name, job, voice and conversation. Say its name to talk to it.
      </p>
      {assistant && (
        <div className="registry-tabs assistant-dialog-tabs" role="tablist">
          {(
            [
              ['general', 'General', null],
              ['skills', 'Skills', bundle ? bundle.skills.length : null],
              ['memory', 'Memory', bundle ? bundle.memory.recent + bundle.memory.notes : null],
              ['versions', 'Versions', hasUpdate ? 'New' : null],
            ] as const
          ).map(([key, label, count]) => (
            <button
              key={key}
              type="button"
              role="tab"
              aria-selected={tab === key}
              className={`registry-tab ${tab === key ? 'registry-tab--active' : ''}`}
              data-testid={`assistant-tab-${key}`}
              onClick={() => setTab(key)}
            >
              {label}
              {count !== null && <span className="assistant-tab-count">{count}</span>}
            </button>
          ))}
        </div>
      )}
      {tab === 'general' && (
        <form onSubmit={submit}>
          {!assistant && (
            <div className="form-field">
              <span className="form-label" id="assistant-template-label">
                Start from
              </span>
              <div
                className="assistant-template-grid"
                role="group"
                aria-labelledby="assistant-template-label"
              >
                {templates.map((t) => {
                  const tag = t.origin
                    ? originLabel({ origin: t.origin, source_name: t.source_name ?? null })
                    : null
                  return (
                    <button
                      key={t.id}
                      type="button"
                      className="assistant-template"
                      aria-pressed={pickedId === t.id}
                      data-testid={`assistant-template-${t.id}`}
                      onClick={() => pickTemplate(t)}
                      disabled={checkingBundle}
                    >
                      <span className="assistant-template-dot" style={{ background: t.color }} />
                      <span className="assistant-template-title">{t.title}</span>
                      {tag && (
                        <span
                          className="assistant-template-origin"
                          data-testid={`assistant-template-origin-${t.id}`}
                        >
                          {tag}
                        </span>
                      )}
                      <span className="assistant-template-summary">{t.summary}</span>
                    </button>
                  )
                })}
                <button
                  type="button"
                  className="assistant-template assistant-template--more"
                  onClick={() => setBrowsing(true)}
                  data-testid="assistant-presets-browse"
                >
                  <span className="assistant-template-title">Browse more…</span>
                  <span className="assistant-template-summary">
                    Your presets, your team&rsquo;s, and public ones
                  </span>
                </button>
              </div>
              <button
                type="button"
                className="form-link-btn"
                onClick={() => {
                  onClose()
                  openMarketplaceBrowse()
                }}
                data-testid="assistant-presets-marketplace"
              >
                Browse more in the Marketplace
              </button>
            </div>
          )}

          <div className="form-field">
            <label className="form-label" htmlFor="assistant-name">
              Name
            </label>
            <input
              id="assistant-name"
              className="form-input"
              value={name}
              maxLength={MAX_NAME}
              onChange={(e) => setName(e.target.value)}
              onBlur={() => setTouched(true)}
              placeholder="Nova"
              data-testid="assistant-name"
              autoFocus
            />
            <p className="form-hint">
              Pick a name that is easy to say and doesn&rsquo;t sound like the others.
            </p>
            <FieldError message={touched ? nameErr : ''} testId="assistant-name-error" />
          </div>

          <div className="form-field">
            <label className="form-label" htmlFor="assistant-job">
              Job
            </label>
            <textarea
              id="assistant-job"
              className="form-input"
              rows={5}
              value={job}
              onChange={(e) => setJob(e.target.value)}
              placeholder="What this assistant looks after, in a few sentences."
              data-testid="assistant-job"
            />
            <FieldError message={jobErr} testId="assistant-job-error" />
            <div className="assistant-save-preset-row">
              <button
                type="button"
                className="btn-secondary btn-sm"
                onClick={() => {
                  setSavedPreset(null)
                  setSavingPreset(true)
                }}
                disabled={!job.trim() || busy}
                data-testid="assistant-save-preset"
              >
                Save as preset…
              </button>
              {!job.trim() ? (
                <span className="form-actions-reason" data-testid="assistant-save-preset-reason">
                  Write a job first
                </span>
              ) : (
                savedPreset && (
                  <span
                    className="form-hint"
                    role="status"
                    data-testid="assistant-save-preset-done"
                  >
                    Saved “{savedPreset}” as a preset.
                  </span>
                )
              )}
            </div>
          </div>

          <div className="form-field">
            <label className="form-label" htmlFor="assistant-voice">
              Voice
            </label>
            <div className="assistant-voice-row">
              <select
                id="assistant-voice"
                className="form-input"
                onChange={(e) => {
                  setVoice(e.target.value)
                  setPreviewError('')
                }}
                value={voice}
                data-testid="assistant-voice"
              >
                <option value="">Same as this browser&rsquo;s voice</option>
                {voices.some((v) => isKokoroVoice(v.voiceURI)) && (
                  <optgroup label="Natural (server)">
                    {voices
                      .filter((v) => isKokoroVoice(v.voiceURI))
                      .map((v) => (
                        <option key={v.voiceURI} value={v.voiceURI}>
                          {v.name}
                        </option>
                      ))}
                  </optgroup>
                )}
                {voices.some((v) => isStudioVoice(v.voiceURI)) && (
                  <optgroup label="Speech server">
                    {voices
                      .filter((v) => isStudioVoice(v.voiceURI))
                      .map((v) => (
                        <option key={v.voiceURI} value={v.voiceURI}>
                          {v.name}
                        </option>
                      ))}
                  </optgroup>
                )}
                {voices.some((v) => !isServerVoice(v.voiceURI)) && (
                  <optgroup label="Browser (this device only)">
                    {voices
                      .filter((v) => !isServerVoice(v.voiceURI))
                      .map((v) => (
                        <option key={v.voiceURI} value={v.voiceURI}>
                          {v.name} ({v.lang})
                        </option>
                      ))}
                  </optgroup>
                )}
                {voice && !voices.some((v) => v.voiceURI === voice) && (
                  <option value={voice}>{voice} (not on this device)</option>
                )}
              </select>
              <button
                type="button"
                className="btn-secondary"
                onClick={preview}
                data-testid="assistant-voice-preview"
              >
                Preview
              </button>
            </div>
            <FieldError message={previewError} testId="assistant-voice-error" />
          </div>

          <div className="form-field">
            <label className="form-label" htmlFor="assistant-speech-rate">
              Speech rate
            </label>
            <div className="assistant-voice-row">
              <input
                id="assistant-speech-rate"
                type="range"
                className="voice-settings-slider"
                min={MIN_SPEECH_RATE}
                max={MAX_SPEECH_RATE}
                step={0.1}
                value={speechRate}
                onChange={(e) => setSpeechRate(Number(e.target.value))}
                data-testid="assistant-speech-rate"
              />
              <output htmlFor="assistant-speech-rate" data-testid="assistant-speech-rate-value">
                {speechRate.toFixed(1)}×
              </output>
            </div>
            <p className="form-hint">
              Used by this assistant in the browser and on network speakers.
            </p>
          </div>
          {admin && (
            <div className="form-field">
              <label className="form-label" htmlFor="assistant-audio-output">
                Audio output
              </label>
              <select
                id="assistant-audio-output"
                className="form-input"
                value={selectedOutput}
                onChange={(e) => setAudioOutput(e.target.value)}
                data-testid="assistant-audio-output"
              >
                <option value="">Browser (this device)</option>
                {speakers.map((speaker) => (
                  <option key={speaker.id} value={speaker.id}>
                    {speaker.name}
                    {speaker.reachable === false ? ' — offline' : ''}
                  </option>
                ))}
                {selectedOutput && !speakers.some((s) => s.id === selectedOutput) && (
                  <option value={selectedOutput}>Saved speaker (unavailable)</option>
                )}
              </select>
              <p className="form-hint">
                Network speakers use Kokoro. If playback fails, this browser speaks instead. Manage
                speakers in Settings → Assistant → Speakers.
              </p>
              {audioOutput && !selectedOutput && (
                <p className="form-hint" role="status">
                  Speaker removed — using browser audio.
                </p>
              )}
              {speakersError && <FieldError message={speakersError} />}
            </div>
          )}
          <div className="form-field">
            <span className="form-label" id="assistant-color-label">
              Colour
            </span>
            <AssistantColorPicker
              value={color}
              onChange={setColor}
              labelledBy="assistant-color-label"
              testIdPrefix="assistant-color"
            />
          </div>

          {assistant && !assistant.is_default && (
            <label className="assistant-default-row">
              <input
                type="checkbox"
                checked={makeDefault}
                onChange={(e) => setMakeDefault(e.target.checked)}
                data-testid="assistant-make-default"
              />
              <span>Answer when no name is said (make this the default assistant)</span>
            </label>
          )}

          {error && (
            <p className="form-error" role="alert" data-testid="assistant-dialog-error">
              {error}
            </p>
          )}
          <div className="form-actions">
            {assistant && !assistant.is_default && (
              <button
                type="button"
                className="btn-danger assistant-dialog-delete"
                onClick={() => setConfirmDelete(true)}
                disabled={busy}
                data-testid="assistant-delete"
              >
                Delete
              </button>
            )}
            {((touched && reason) || limitErr) && (
              <span className="form-actions-reason" data-testid="assistant-dialog-reason">
                {(touched && reason) || limitErr}
              </span>
            )}
            {publishButton}
            <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
              Cancel
            </button>
            <button
              type="submit"
              className="btn-primary"
              disabled={busy || (touched && !!reason)}
              data-testid="assistant-save"
            >
              {busy ? 'Saving…' : assistant ? 'Save' : 'Add assistant'}
            </button>
          </div>
        </form>
      )}
      {assistant && tab !== 'general' && (
        <>
          {tab === 'versions' ? (
            <AssistantVersionsTab
              assistantId={assistant.id}
              assistantName={assistant.name}
              onChanged={afterVersionChange}
              onPublish={() => setPublishing(true)}
              reloadKey={publishedCount}
            />
          ) : bundleError ? (
            <p className="form-error" role="alert" data-testid="assistant-bundle-error">
              {bundleError}
            </p>
          ) : !bundle ? (
            <p className="assistant-tab-empty">Loading…</p>
          ) : tab === 'skills' ? (
            <AssistantSkillsTab
              assistantId={assistant.id}
              assistantName={assistant.name}
              bundle={bundle}
              onChange={setBundle}
              onOpenMemory={() => setTab('memory')}
            />
          ) : (
            <AssistantMemoryTab
              assistantId={assistant.id}
              assistantName={assistant.name}
              onChanged={loadBundle}
            />
          )}
          <div className="form-actions">
            {tab === 'versions' ? (
              !assistant.is_default && (
                <button
                  type="button"
                  className="btn-danger assistant-dialog-delete"
                  onClick={() => setConfirmDelete(true)}
                  data-testid="assistant-versions-delete"
                >
                  Delete assistant…
                </button>
              )
            ) : (
              <>
                <span className="form-actions-reason">Changes save as you go.</span>
                {publishButton}
              </>
            )}
            <button
              type="button"
              className="btn-primary"
              onClick={onClose}
              data-testid="assistant-tab-done"
            >
              Done
            </button>
          </div>
        </>
      )}
      {browsing && (
        <AssistantPresetBrowser
          onUse={(p) => {
            setBrowsing(false)
            pickTemplate(p)
          }}
          onClose={() => setBrowsing(false)}
        />
      )}
      {savingPreset && (
        <AssistantPresetEditor
          initial={{ title: '', summary: '', name: name.trim(), color, job: job.trim() }}
          onClose={() => setSavingPreset(false)}
          onSaved={(p) => {
            setSavingPreset(false)
            setSavedPreset(p.title)
            // The gallery shows it now, not only after the WS push.
            void loadAssistants()
          }}
        />
      )}
      {bundlePlan && (
        <BundleInstallConfirm
          plan={bundlePlan}
          onClose={() => setBundlePlan(null)}
          onInstalled={() => {
            setBundlePlan(null)
            void loadAssistants()
            onClose()
          }}
        />
      )}
      {publishing && assistant && (
        <PublishAssistantWizard
          assistantId={assistant.id}
          assistantName={assistant.name}
          onClose={() => setPublishing(false)}
          onPublished={() => setPublishedCount((n) => n + 1)}
        />
      )}
    </Modal>
  )
}

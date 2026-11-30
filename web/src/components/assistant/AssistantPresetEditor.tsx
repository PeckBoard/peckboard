import { useState, type FormEvent } from 'react'
import Modal from '../Modal'
import FieldError from '../FieldError'
import AssistantColorPicker from './AssistantColorPicker'
import { paletteColor } from './assistantColors'
import {
  createPreset,
  updatePreset,
  type AssistantPreset,
  type PresetInput,
} from '../../store/assistantPresets'

// The server's limits (`format::validate_preset`), checked here first so the
// field says what is wrong before anything is sent. The summary is one line on
// a gallery card, so it is held shorter than the server's 1000.
const MAX_TITLE = 60
const MAX_SUMMARY = 200
const MAX_NAME = 24
const MAX_JOB = 4000

interface Props {
  /** The private preset to change; omitted makes a new one from `initial`. */
  preset?: AssistantPreset
  initial?: Partial<PresetInput>
  onClose: () => void
  onSaved: (preset: AssistantPreset) => void
}

function nameProblem(raw: string): string {
  const name = raw.trim()
  if (!name) return ''
  if (name.length > MAX_NAME) return `Use ${MAX_NAME} characters or fewer`
  if (!/^[\p{L}\p{N} '-]+$/u.test(name)) return "Use only letters, digits, spaces, - and '"
  return ''
}

/**
 * Make or change a private preset: a title and one line for the gallery
 * card, the name and colour a new assistant starts with, and its job.
 */
export default function AssistantPresetEditor({ preset, initial, onClose, onSaved }: Props) {
  const start = preset ?? initial ?? {}
  const [title, setTitle] = useState(start.title ?? '')
  const [summary, setSummary] = useState(start.summary ?? '')
  const [name, setName] = useState(start.name ?? '')
  const [color, setColor] = useState(paletteColor(start.color))
  const [job, setJob] = useState(start.job ?? '')
  const [touched, setTouched] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const titleErr = !title.trim()
    ? 'Give the preset a title'
    : title.trim().length > MAX_TITLE
      ? `Use ${MAX_TITLE} characters or fewer`
      : ''
  const summaryErr = summary.length > MAX_SUMMARY ? `Use ${MAX_SUMMARY} characters or fewer` : ''
  const nameErr = nameProblem(name)
  const jobErr = !job.trim()
    ? 'Describe the job'
    : job.trim().length > MAX_JOB
      ? `Use ${MAX_JOB} characters or fewer`
      : ''
  const reason = titleErr || summaryErr || nameErr || jobErr

  const submit = (e: FormEvent) => {
    e.preventDefault()
    setTouched(true)
    if (reason || busy) return
    setBusy(true)
    setError(null)
    const input: PresetInput = {
      title: title.trim(),
      summary: summary.trim(),
      name: name.trim().replace(/\s+/g, ' '),
      color,
      job: job.trim(),
    }
    const save = preset ? updatePreset(preset.id, input) : createPreset(input)
    save
      .then((p) => onSaved(p))
      .catch((err: unknown) => {
        setBusy(false)
        setError(err instanceof Error ? err.message : 'Could not save the preset')
      })
  }

  return (
    <Modal
      onClose={busy ? undefined : onClose}
      maxWidth={520}
      data-testid="assistant-preset-editor"
    >
      <h2>{preset ? `Edit ${preset.title}` : 'Save as a preset'}</h2>
      <p className="form-hint">
        A preset is a ready-made job you can start a new assistant from. It shows up under
        &ldquo;Start from&rdquo; when you add an assistant.
      </p>
      <form onSubmit={submit} noValidate>
        <div className="form-field">
          <label className="form-label" htmlFor="assistant-preset-title">
            Title
          </label>
          <input
            id="assistant-preset-title"
            className="form-input"
            value={title}
            maxLength={MAX_TITLE}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="Release Manager"
            data-testid="assistant-preset-title"
            autoFocus
          />
          <FieldError message={touched ? titleErr : ''} testId="assistant-preset-title-error" />
        </div>
        <div className="form-field">
          <label className="form-label" htmlFor="assistant-preset-summary">
            Summary <span className="optional">(optional)</span>
          </label>
          <input
            id="assistant-preset-summary"
            className="form-input"
            value={summary}
            maxLength={MAX_SUMMARY}
            onChange={(e) => setSummary(e.target.value)}
            placeholder="One line on what it does"
            data-testid="assistant-preset-summary"
          />
          <FieldError message={summaryErr} testId="assistant-preset-summary-error" />
        </div>
        <div className="form-field">
          <label className="form-label" htmlFor="assistant-preset-name">
            Suggested name <span className="optional">(optional)</span>
          </label>
          <input
            id="assistant-preset-name"
            className="form-input"
            value={name}
            maxLength={MAX_NAME}
            onChange={(e) => setName(e.target.value)}
            data-testid="assistant-preset-name"
          />
          <FieldError message={nameErr} testId="assistant-preset-name-error" />
        </div>
        <div className="form-field">
          <span className="form-label" id="assistant-preset-color-label">
            Colour
          </span>
          <AssistantColorPicker
            value={color}
            onChange={setColor}
            labelledBy="assistant-preset-color-label"
            testIdPrefix="assistant-preset-color"
          />
        </div>
        <div className="form-field">
          <label className="form-label" htmlFor="assistant-preset-job">
            Job
          </label>
          <textarea
            id="assistant-preset-job"
            className="form-input"
            rows={6}
            value={job}
            onChange={(e) => setJob(e.target.value)}
            data-testid="assistant-preset-job"
          />
          <FieldError message={touched ? jobErr : ''} testId="assistant-preset-job-error" />
        </div>
        {error && (
          <p className="form-error" role="alert" data-testid="assistant-preset-editor-error">
            {error}
          </p>
        )}
        <div className="form-actions">
          {touched && reason && (
            <span className="form-actions-reason" data-testid="assistant-preset-editor-reason">
              {reason}
            </span>
          )}
          <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
            Cancel
          </button>
          <button
            type="submit"
            className="btn-primary"
            disabled={busy || (touched && !!reason)}
            data-testid="assistant-preset-save"
          >
            {busy ? 'Saving…' : preset ? 'Save' : 'Save preset'}
          </button>
        </div>
      </form>
    </Modal>
  )
}

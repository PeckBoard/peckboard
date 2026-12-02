import { useEffect, useRef, useState, type FormEvent } from 'react'
import Modal from './Modal'
import HelpTip from './HelpTip'
import PathAutocomplete from './PathAutocomplete'
import ProviderSetupPanel from './ProviderSetupPanel'
import FieldError from './FieldError'
import PhonePairingCard from './PhonePairingCard'
import { authedFetch, useAuthStore } from '../store/auth'
import { useFoldersStore } from '../store/folders'
import { isProviderReady, useProviderSetupStore } from '../store/providerSetup'
import { modelGoneFromCatalogue, useResourcesStore } from '../store/resources'
import { useSessionsStore } from '../store/sessions'
import { USE_CASE_OPTIONS, useUseCasesStore, type UseCase } from '../store/useCases'
import { MIN_PASSWORD_LEN } from '../utils/password'
import type { Folder } from '../types/api'
import '../styles/welcome.css'

const STEPS = ['Welcome', 'Connect your AI', 'Where files live', 'Ready'] as const
const FOLDER_STEP = 2
const LAST_STEP = STEPS.length - 1

/** Name given to the ready-made workspace folder. */
const DEFAULT_FOLDER_NAME = 'My work'

/** Where to go once the wizard closes. `try` = the "Try it now" chat was
 *  created (its id is passed alongside); `tour` = the Welcome page. */
export type SetupNext = 'try' | 'chat' | 'project' | 'tour'

/** Name and first message of the "Try it now" chat. */
const TRY_SESSION_NAME = 'First look'
export const TRY_FIRST_MESSAGE =
  "Look around this folder and tell me, in plain words, what's here and what you could help me with. Don't change anything."

/** Stored wizard progress (`GET /api/settings/setup`). */
export interface SetupProgress {
  /** The temporary password was already replaced. */
  passwordChanged: boolean
  /** Furthest step reached (0-based). */
  step: number
}

interface Props {
  /** Called after `POST /api/settings/setup/complete` succeeds, with the
   *  action the user picked on the last step (none for a plain Finish).
   *  For `'try'`, `sessionId` is the chat that was just created. */
  onDone: (next?: SetupNext, sessionId?: string) => void
  /** Where to resume; read once when the wizard opens. */
  progress: SetupProgress
}

/**
 * First-run setup wizard, shown to the bootstrap admin exactly once (the
 * server seeds `setup_state` as incomplete only on a brand-new install).
 * Four steps: say what PeckBoard is and replace the temporary password
 * (mandatory), connect an AI tool and pick the default model, choose where
 * files live, then hand off to a first chat, project, or tour. Every step
 * writes through the same endpoints Settings uses, so each stays re-runnable
 * there — the wizard is convenience, not the only path.
 *
 * The modal is deliberately non-dismissible: steps 2–4 are one click to
 * pass, and only an explicit finish marks setup complete, so closing the
 * browser mid-wizard brings it back on the next login.
 *
 * It resumes rather than starting over: on open it skips every step that is
 * already done (password replaced, an AI tool ready, a folder added) or was
 * passed before (the server stores the furthest step reached), and lands on
 * the first one left.
 */
export default function SetupWizard({ onDone, progress }: Props) {
  const [step, setStep] = useState(0)
  // False until the resume point is known, so step 1 never flashes first.
  const [resumed, setResumed] = useState(false)
  // Read once: the parent refetches after a password change, and the
  // wizard must not jump around underneath the user when it does.
  const initialProgress = useRef(progress)
  const reached = useRef(progress.step)

  /** Move forward, remembering the furthest step on the server. */
  const goTo = (next: number) => {
    setStep(next)
    if (next <= reached.current) return
    reached.current = next
    // Best effort: a lost write just resumes one step earlier.
    void authedFetch('/api/settings/setup/progress', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ step: next }),
    }).catch(() => {})
  }

  // ── Step 1: welcome + password (mandatory) ───────────────────────
  const changePassword = useAuthStore((s) => s.changePassword)
  const [currentPassword, setCurrentPassword] = useState('')
  const [newPassword, setNewPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [pwBusy, setPwBusy] = useState(false)
  const [pwError, setPwError] = useState('')
  const [pwDone, setPwDone] = useState(progress.passwordChanged)

  const pwValid =
    newPassword.length >= MIN_PASSWORD_LEN &&
    newPassword === confirmPassword &&
    currentPassword.length > 0

  const submitPassword = async (e: FormEvent) => {
    e.preventDefault()
    if (!pwValid || pwBusy) return
    setPwError('')
    setPwBusy(true)
    try {
      await changePassword(currentPassword, newPassword)
      setPwDone(true)
      setCurrentPassword('')
      setNewPassword('')
      setConfirmPassword('')
      goTo(1)
    } catch (err) {
      setPwError(err instanceof Error ? err.message : 'Failed to change password')
    } finally {
      setPwBusy(false)
    }
  }

  // Optional "What will you use PeckBoard for?" chips. Saved per user on
  // each toggle (best effort — it only orders onboarding content).
  const useCases = useUseCasesStore((s) => s.useCases)
  useEffect(() => {
    void useUseCasesStore.getState().load()
  }, [])
  const toggleUseCase = (id: UseCase) => {
    const next = useCases.includes(id) ? useCases.filter((u) => u !== id) : [...useCases, id]
    void useUseCasesStore
      .getState()
      .save(next)
      .catch(() => {})
  }
  // ── Step 2: providers ────────────────────────────────────────────
  const providerStatuses = useProviderSetupStore((s) => s.providers)
  const anyProviderReady = providerStatuses?.some(isProviderReady) ?? false

  // ── Step 3: where files live ─────────────────────────────────────
  const folders = useFoldersStore((s) => s.folders)
  const fetchFolders = useFoldersStore((s) => s.fetchFolders)
  const createFolder = useFoldersStore((s) => s.createFolder)
  const [suggestedPath, setSuggestedPath] = useState<string | null>(null)
  const [homeLoaded, setHomeLoaded] = useState(false)
  const [customOpen, setCustomOpen] = useState(false)
  const [folderName, setFolderName] = useState('')
  const [folderPath, setFolderPath] = useState('')
  const [folderCreateDir, setFolderCreateDir] = useState(true)
  const [folderPathExists, setFolderPathExists] = useState<boolean | null>(null)
  const [folderBusy, setFolderBusy] = useState(false)
  const [folderError, setFolderError] = useState('')
  const [createdFolder, setCreatedFolder] = useState<Folder | null>(null)

  useEffect(() => {
    let cancelled = false
    authedFetch('/api/folders/home')
      .then((r) => (r.ok ? r.json() : null))
      .then((data: { suggested?: string | null } | null) => {
        if (cancelled) return
        setSuggestedPath(data?.suggested ?? null)
        setHomeLoaded(true)
      })
      .catch(() => {
        if (!cancelled) setHomeLoaded(true)
      })
    return () => {
      cancelled = true
    }
  }, [])

  // Resume: load what decides "done" for each step, then open on the first
  // step that is neither done nor already passed. The password step is
  // mandatory, so only a recorded password change gets past it.
  const loadProviders = useProviderSetupStore((s) => s.load)
  useEffect(() => {
    let cancelled = false
    void Promise.allSettled([fetchFolders(), loadProviders()]).then(() => {
      if (cancelled) return
      const saved = initialProgress.current
      const done = [
        saved.passwordChanged,
        useProviderSetupStore.getState().providers?.some(isProviderReady) ?? false,
        useFoldersStore.getState().folders.length > 0,
      ]
      let first = 0
      while (first < LAST_STEP && (first === 0 ? done[0] : done[first] || first < saved.step)) {
        first++
      }
      setStep(first)
      setResumed(true)
    })
    return () => {
      cancelled = true
    }
  }, [fetchFolders, loadProviders])

  // A folder made here, or one that already exists on a re-run.
  const doneFolder = createdFolder ?? folders[0] ?? null
  // With nothing to offer (no home dir), the fields are the only way in.
  const showCustom = customOpen || (homeLoaded && !suggestedPath && !doneFolder)
  const customFilled = folderName.trim() !== '' || folderPath.trim() !== ''

  const saveFolder = async (name: string, path: string, create: boolean): Promise<boolean> => {
    setFolderError('')
    setFolderBusy(true)
    try {
      const folder = await createFolder(name, path, create)
      setCreatedFolder(folder)
      setCustomOpen(false)
      setFolderName('')
      setFolderPath('')
      return true
    } catch (err) {
      setFolderError(err instanceof Error ? err.message : 'Could not add the folder.')
      return false
    } finally {
      setFolderBusy(false)
    }
  }

  const takeSuggested = () => {
    if (folderBusy || !suggestedPath) return
    void saveFolder(DEFAULT_FOLDER_NAME, suggestedPath, true)
  }

  /** What blocks the typed folder from saving, in plain words. */
  const customProblem = (): string | null => {
    if (!folderName.trim()) return 'Give the folder a name.'
    if (!folderPath.trim()) return 'Enter where the folder is on this computer.'
    return null
  }

  /** Save the typed folder, or say why it can't be saved. Never drops it. */
  const saveCustom = async (): Promise<boolean> => {
    if (folderBusy) return false
    const problem = customProblem()
    if (problem) {
      setFolderError(problem)
      return false
    }
    return saveFolder(folderName.trim(), folderPath.trim(), folderCreateDir)
  }

  // ── Step 4: ready ────────────────────────────────────────────────
  const [finishBusy, setFinishBusy] = useState(false)
  const [finishError, setFinishError] = useState('')
  const [showPhone, setShowPhone] = useState(false)
  const [trying, setTrying] = useState(false)
  const createSession = useSessionsStore((s) => s.createSession)
  const setDraft = useSessionsStore((s) => s.setDraft)
  const models = useResourcesStore((s) => s.models)
  const defaultModel = useResourcesStore((s) => s.defaultModel)
  const fetchModels = useResourcesStore((s) => s.fetchModels)
  const fetchDefaultModel = useResourcesStore((s) => s.fetchDefaultModel)
  const onLastStep = step === LAST_STEP
  // A resume straight to Ready never mounted the provider panel that loads these.
  useEffect(() => {
    if (!onLastStep) return
    void fetchModels()
    void fetchDefaultModel()
  }, [onLastStep, fetchModels, fetchDefaultModel])
  // "Ready" = a signed-in AI tool, or a default model that still exists.
  const defaultModelUsable =
    defaultModel !== '' && !modelGoneFromCatalogue(defaultModel, models) && models.length > 0
  const aiReady = anyProviderReady || defaultModelUsable
  const tryReason = !aiReady
    ? 'Try it now needs a connected AI (step 2).'
    : !doneFolder
      ? 'Try it now needs a folder to look at (step 3).'
      : ''

  /** Mark setup complete on the server; throws with a readable message. */
  const completeSetup = async () => {
    const res = await authedFetch('/api/settings/setup/complete', { method: 'POST' })
    if (!res.ok) {
      const data = (await res.json().catch(() => null)) as { error?: string } | null
      throw new Error(data?.error || `HTTP ${res.status}`)
    }
  }

  const finish = async (next?: SetupNext) => {
    if (finishBusy) return
    setFinishError('')
    setFinishBusy(true)
    try {
      await completeSetup()
      onDone(next)
    } catch (err) {
      setFinishError(err instanceof Error ? err.message : 'Failed to finish setup')
      setFinishBusy(false)
    }
  }

  /** "Try it now": finish, open a chat in the chosen folder on the default
   *  model, and send it a first look-around request. */
  const tryNow = async () => {
    if (finishBusy || tryReason || !doneFolder) return
    setFinishError('')
    setFinishBusy(true)
    setTrying(true)
    try {
      await completeSetup()
    } catch (err) {
      setFinishError(err instanceof Error ? err.message : 'Failed to finish setup')
      setFinishBusy(false)
      setTrying(false)
      return
    }
    let session: { id: string }
    try {
      session = await createSession(
        TRY_SESSION_NAME,
        doneFolder.id,
        defaultModelUsable ? defaultModel : undefined,
      )
    } catch {
      // Setup is already complete: never strand the user in a closed
      // wizard — fall back to the New Session dialog.
      onDone('chat')
      return
    }
    // Same create-then-message pattern as NewSessionModal's presets: the
    // session exists, so a failed send parks the prompt in the draft.
    try {
      const msg = await authedFetch(`/api/sessions/${session.id}/message`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text: TRY_FIRST_MESSAGE }),
      })
      if (!msg.ok) setDraft(session.id, TRY_FIRST_MESSAGE)
    } catch {
      setDraft(session.id, TRY_FIRST_MESSAGE)
    }
    onDone('try', session.id)
  }

  const onNext = async () => {
    if (step === LAST_STEP) {
      void finish()
      return
    }
    // Typed folder fields are saved, or block with the reason — never lost.
    if (step === FOLDER_STEP && showCustom && customFilled) {
      if (!(await saveCustom())) return
    }
    goTo(step + 1)
  }

  const nextDisabled =
    step === 0 ? pwBusy || (!pwDone && !pwValid) : step === LAST_STEP ? finishBusy : folderBusy

  // Ticked in the progress bar even when ahead of the current step.
  const stepDone = [pwDone, anyProviderReady, doneFolder !== null, false]

  if (!resumed) {
    return (
      <Modal maxWidth={640} className="setup-wizard-modal" data-testid="setup-wizard">
        <h2 className="setup-wizard-title">Welcome to PeckBoard 🐣</h2>
        <p className="form-hint" role="status" data-testid="setup-loading">
          Picking up where you left off…
        </p>
      </Modal>
    )
  }
  return (
    <Modal maxWidth={640} className="setup-wizard-modal" data-testid="setup-wizard">
      <h2 className="setup-wizard-title">Welcome to PeckBoard 🐣</h2>

      <ol className="setup-wizard-steps" data-testid="setup-progress">
        {STEPS.map((label, i) => (
          <li
            key={label}
            className={`setup-wizard-step ${i === step ? 'current' : ''} ${i !== step && (i < step || stepDone[i]) ? 'done' : ''}`}
            aria-current={i === step ? 'step' : undefined}
            data-testid={`setup-progress-step-${i + 1}`}
          >
            <span className="setup-wizard-step-dot" aria-hidden="true">
              {i !== step && (i < step || stepDone[i]) ? '✓' : i + 1}
            </span>
            <span className="setup-wizard-step-label">{label}</span>
          </li>
        ))}
      </ol>

      <div className="setup-wizard-body">
        {step === 0 && (
          <form id="setup-pw-form" onSubmit={(e) => void submitPassword(e)}>
            <p className="setup-wizard-lead" data-testid="setup-what-is">
              PeckBoard gives you AI helpers that do real work on this computer — chat with one, or
              hand a board of tasks to several. Connect them through your own AI accounts.
            </p>
            <p className="form-hint">
              First, swap the temporary password for one of your own. This step is required.
            </p>
            {pwDone ? (
              <p className="setup-wizard-done" role="status" data-testid="setup-pw-done">
                Password updated. You can move on.
              </p>
            ) : (
              <>
                <div className="form-field">
                  <label className="form-label" htmlFor="setup-pw-current">
                    Password you just signed in with
                  </label>
                  <input
                    id="setup-pw-current"
                    data-testid="setup-pw-current"
                    className="form-input"
                    type="password"
                    autoComplete="current-password"
                    value={currentPassword}
                    onChange={(e) => setCurrentPassword(e.target.value)}
                    autoFocus
                    required
                  />
                  <span className="form-hint">
                    The temporary one shown when PeckBoard first started.
                  </span>
                </div>
                <div className="setup-wizard-pw-pair">
                  <div className="form-field">
                    <label className="form-label" htmlFor="setup-pw-new">
                      New password
                    </label>
                    <input
                      id="setup-pw-new"
                      data-testid="setup-pw-new"
                      className="form-input"
                      type="password"
                      autoComplete="new-password"
                      value={newPassword}
                      onChange={(e) => setNewPassword(e.target.value)}
                      minLength={MIN_PASSWORD_LEN}
                      required
                    />
                    <span className="form-hint">At least {MIN_PASSWORD_LEN} characters</span>
                  </div>
                  <div className="form-field">
                    <label className="form-label" htmlFor="setup-pw-confirm">
                      Type it again
                    </label>
                    <input
                      id="setup-pw-confirm"
                      data-testid="setup-pw-confirm"
                      className="form-input"
                      type="password"
                      autoComplete="new-password"
                      value={confirmPassword}
                      onChange={(e) => setConfirmPassword(e.target.value)}
                      required
                    />
                  </div>
                </div>
                <FieldError message={pwError || undefined} testId="setup-pw-error" />
              </>
            )}
            <fieldset className="setup-wizard-usecases" data-testid="setup-usecases">
              <legend>What will you use PeckBoard for? (optional)</legend>
              <div className="setup-wizard-chips">
                {USE_CASE_OPTIONS.map((opt) => {
                  const on = useCases.includes(opt.id)
                  return (
                    <button
                      key={opt.id}
                      type="button"
                      className="setup-wizard-chip"
                      aria-pressed={on}
                      onClick={() => toggleUseCase(opt.id)}
                      data-testid={`setup-usecase-${opt.id}`}
                    >
                      {on ? '✓ ' : ''}
                      {opt.label}
                    </button>
                  )
                })}
              </div>
              <span className="form-hint">Pick any that fit. We&apos;ll show those first.</span>
            </fieldset>
          </form>
        )}

        {step === 1 && (
          <div>
            <h3>Connect your AI</h3>
            <p className="form-hint">
              PeckBoard works through one of these AI tools, signed in with your own account. Set up
              at least one; you can add more later in Settings.
            </p>
            <ProviderSetupPanel showDefaultModel />
          </div>
        )}

        {step === FOLDER_STEP && (
          <div>
            <h3>
              Where files live <HelpTip term="folder" />
            </h3>
            <p className="form-hint">
              The AI can read and change files in this folder. You can add more later.
            </p>

            {doneFolder ? (
              <p className="setup-wizard-done" role="status" data-testid="setup-folder-done">
                ✓ Using <strong>{doneFolder.name}</strong>
                <span className="setup-wizard-path">{doneFolder.path}</span>
              </p>
            ) : (
              suggestedPath &&
              !customOpen && (
                <div className="setup-wizard-choice" data-testid="setup-folder-default">
                  <span className="setup-wizard-path" data-testid="setup-folder-default-path">
                    {suggestedPath}
                  </span>
                  <button
                    type="button"
                    className="btn-primary"
                    onClick={takeSuggested}
                    disabled={folderBusy}
                    data-testid="setup-folder-use-default"
                  >
                    {folderBusy ? 'Setting up…' : 'Use this folder'}
                  </button>
                </div>
              )
            )}

            {!showCustom && (
              <button
                type="button"
                className="btn-link setup-wizard-other"
                onClick={() => {
                  setFolderError('')
                  setCustomOpen(true)
                }}
                data-testid="setup-folder-choose-other"
              >
                {doneFolder ? 'Add another folder…' : 'Choose another folder…'}
              </button>
            )}

            {showCustom && (
              <div className="folder-create-fields">
                <input
                  className="form-input"
                  placeholder="Name (e.g. My work)"
                  aria-label="Folder name"
                  value={folderName}
                  data-testid="setup-folder-name"
                  onChange={(e) => setFolderName(e.target.value)}
                />
                <PathAutocomplete
                  value={folderPath}
                  onChange={setFolderPath}
                  onSubmit={() => void saveCustom()}
                  onExistsChange={setFolderPathExists}
                  placeholder="Where it is (e.g. /home/me/projects)"
                  testId="setup-folder-path"
                />
                {folderPath.trim().startsWith('/') && folderPathExists !== null && (
                  <p className="form-hint" role="status" style={{ margin: 0 }}>
                    {folderPathExists
                      ? 'This folder exists.'
                      : folderCreateDir
                        ? "This folder doesn't exist yet — it will be created."
                        : "This folder doesn't exist — tick the box below or fix the path."}
                  </p>
                )}
                <label className="form-checkbox-label" style={{ fontSize: 'var(--text-sm)' }}>
                  <input
                    type="checkbox"
                    checked={folderCreateDir}
                    onChange={(e) => setFolderCreateDir(e.target.checked)}
                    data-testid="setup-folder-create-dir"
                  />
                  <span>Create it if it doesn&apos;t exist</span>
                </label>
                <div className="setup-wizard-inline-actions">
                  <button
                    type="button"
                    className="btn-secondary"
                    onClick={() => void saveCustom()}
                    disabled={folderBusy}
                    data-testid="setup-folder-add"
                  >
                    {folderBusy ? 'Adding…' : 'Add folder'}
                  </button>
                  {(suggestedPath || doneFolder) && (
                    <button
                      type="button"
                      className="btn-link"
                      onClick={() => {
                        setCustomOpen(false)
                        setFolderName('')
                        setFolderPath('')
                        setFolderError('')
                      }}
                      data-testid="setup-folder-cancel-custom"
                    >
                      Cancel
                    </button>
                  )}
                </div>
              </div>
            )}
            <FieldError message={folderError || undefined} testId="setup-folder-error" />
          </div>
        )}

        {step === LAST_STEP && (
          <div>
            <h3>You&apos;re ready</h3>
            <p className="form-hint">What would you like to do first?</p>
            <div className={`setup-wizard-final${tryReason ? ' has-four' : ''}`}>
              <button
                type="button"
                className="setup-wizard-final-action primary"
                onClick={() => void tryNow()}
                disabled={finishBusy || tryReason !== ''}
                aria-describedby={tryReason ? 'setup-final-try-reason' : undefined}
                data-testid="setup-final-try"
              >
                <span className="setup-wizard-final-title">
                  {finishBusy && trying ? 'Starting…' : 'Try it now'}
                </span>
                <span className="setup-wizard-final-hint">
                  Watch an AI helper look around your folder.
                </span>
              </button>
              {tryReason && (
                <button
                  type="button"
                  className="setup-wizard-final-action"
                  onClick={() => void finish('chat')}
                  disabled={finishBusy}
                  data-testid="setup-final-chat"
                >
                  <span className="setup-wizard-final-title">Start a chat</span>
                  <span className="setup-wizard-final-hint">
                    Ask an AI helper to do something now.
                  </span>
                </button>
              )}
              <button
                type="button"
                className="setup-wizard-final-action"
                onClick={() => void finish('project')}
                disabled={finishBusy}
                data-testid="setup-final-project"
              >
                <span className="setup-wizard-final-title">Create a project</span>
                <span className="setup-wizard-final-hint">
                  A board of tasks the AI works through.
                </span>
              </button>
              <button
                type="button"
                className="setup-wizard-final-action"
                onClick={() => void finish('tour')}
                disabled={finishBusy}
                data-testid="setup-final-tour"
              >
                <span className="setup-wizard-final-title">Show me around</span>
                <span className="setup-wizard-final-hint">
                  A walkthrough of the first steps and what PeckBoard can do.
                </span>
              </button>
            </div>
            {tryReason && (
              <span
                id="setup-final-try-reason"
                className="form-actions-reason setup-wizard-final-reason"
                data-testid="setup-final-try-reason"
              >
                {tryReason}
              </span>
            )}
            <p className="form-hint setup-wizard-outro" data-testid="setup-remote-note">
              Using PeckBoard from your phone or another computer? See Settings → Secure connection
              (HTTPS).{' '}
              <button
                type="button"
                className="btn-link"
                onClick={() => setShowPhone((v) => !v)}
                aria-expanded={showPhone}
                data-testid="setup-phone-toggle"
              >
                {showPhone ? 'Hide the phone code' : 'Show a code for your phone'}
              </button>
            </p>
            {showPhone && <PhonePairingCard />}
            <FieldError message={finishError || undefined} testId="setup-finish-error" />
          </div>
        )}
      </div>

      <div className="form-actions setup-wizard-actions">
        {step > 0 && (
          <button
            type="button"
            className="btn-secondary"
            onClick={() => setStep(step - 1)}
            data-testid="setup-back"
          >
            Back
          </button>
        )}
        {step === 0 && !pwDone ? (
          <button
            type="submit"
            form="setup-pw-form"
            className="btn-primary"
            disabled={nextDisabled}
            data-testid="setup-next"
          >
            {pwBusy ? 'Saving…' : 'Next'}
          </button>
        ) : (
          <button
            type="button"
            className={step === LAST_STEP ? 'btn-secondary' : 'btn-primary'}
            onClick={() => void onNext()}
            disabled={nextDisabled}
            data-testid={step === LAST_STEP ? 'setup-finish' : 'setup-next'}
          >
            {step === LAST_STEP ? (finishBusy ? 'Finishing…' : 'Finish') : 'Next'}
          </button>
        )}
        {step === 0 && !pwDone && !pwValid && (
          <span className="form-actions-reason">Set a new password to continue.</span>
        )}
        {step === 1 && providerStatuses && !anyProviderReady && (
          <span className="form-actions-reason" data-testid="setup-no-provider-hint">
            You can skip this, but the AI can&apos;t work until one tool is connected.
          </span>
        )}
        {step === FOLDER_STEP && !doneFolder && !(showCustom && customFilled) && (
          <span className="form-actions-reason" data-testid="setup-no-folder-hint">
            You can skip this and add a folder later.
          </span>
        )}
        {step === FOLDER_STEP && showCustom && customFilled && (
          <span className="form-actions-reason" data-testid="setup-folder-next-hint">
            Next adds the folder above.
          </span>
        )}
      </div>
    </Modal>
  )
}

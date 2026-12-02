import { useCallback, useEffect, useState } from 'react'
import { authedFetch } from '../store/auth'
import { sessionModelPatch, type ModelInfo, type ProviderInfo } from '../store/resources'
import type { RecoveryPreview, Session } from '../types/api'
import { fmtInt, fmtUsd } from '../util/format'
import ModelPicker from './ModelPicker'
import ConfirmDialog from './ConfirmDialog'

export default function UnavailableModelSwitch({
  sessionId,
  model,
}: {
  sessionId: string
  model: string
}) {
  const [models, setModels] = useState<ModelInfo[]>([])
  const [providers, setProviders] = useState<ProviderInfo[]>([])
  const [session, setSession] = useState<Session | null>(null)
  const [target, setTarget] = useState('')
  const [loading, setLoading] = useState(true)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [confirm, setConfirm] = useState(false)
  const [preview, setPreview] = useState<RecoveryPreview | null>(null)
  const [previewError, setPreviewError] = useState<string | null>(null)
  const [switched, setSwitched] = useState(false)

  const load = useCallback(
    async (signal?: AbortSignal) => {
      try {
        const [catalog, detail] = await Promise.all([
          authedFetch('/api/models', { signal }),
          authedFetch(`/api/sessions/${sessionId}`, { signal }),
        ])
        if (!catalog.ok || !detail.ok) throw new Error('Could not load available replacements.')
        const data = (await catalog.json()) as { models: ModelInfo[]; providers: ProviderInfo[] }
        const current = (await detail.json()) as Session
        if (signal?.aborted) return
        setModels(
          data.models.filter(
            (entry) => entry.id !== model && entry.availability?.available === true,
          ),
        )
        setProviders(data.providers)
        setSession(current)
        setError(null)
      } catch (e) {
        if (!signal?.aborted)
          setError(e instanceof Error ? e.message : 'Could not load replacements.')
      } finally {
        if (!signal?.aborted) setLoading(false)
      }
    },
    [sessionId, model],
  )

  useEffect(() => {
    const controller = new AbortController()
    // State is updated only after the asynchronous catalog/session requests settle.
    // eslint-disable-next-line react-hooks/set-state-in-effect
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  useEffect(() => {
    if (!confirm || !target || session?.is_worker) return
    const controller = new AbortController()
    const query = new URLSearchParams({ model: target })
    authedFetch(`/api/sessions/${sessionId}/recovery-preview?${query}`, {
      signal: controller.signal,
    })
      .then(async (response) => {
        const data = (await response.json()) as RecoveryPreview & { error?: string }
        if (!response.ok) throw new Error(data.error || 'Could not estimate recovery cost.')
        if (!controller.signal.aborted) setPreview(data)
      })
      .catch((e: Error) => {
        if (!controller.signal.aborted) setPreviewError(e.message)
      })
    return () => controller.abort()
  }, [confirm, target, sessionId, session?.is_worker])

  const switchModel = async () => {
    if (!session || session.is_worker || !target || busy || !preview?.fits) return
    setBusy(true)
    setError(null)
    try {
      const response = await authedFetch(`/api/sessions/${sessionId}/recover`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(sessionModelPatch(target, session.effort, providers)),
      })
      if (!response.ok) {
        const body = (await response.json().catch(() => null)) as { error?: string } | null
        throw new Error(body?.error || 'Could not switch models.')
      }
      setSwitched(true)
      setConfirm(false)
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not switch models.')
    } finally {
      setBusy(false)
    }
  }

  if (switched)
    return (
      <span role="status">
        Model switched to {models.find((entry) => entry.id === target)?.display_name ?? target}.
      </span>
    )
  // A historical failure must not offer to switch a session that has already moved on.
  if (session?.model && session.model !== model) return null
  if (session?.is_worker)
    return (
      <div className="availability-switch" data-testid="unavailable-worker-restart">
        <p>
          This worker needs a card restart to change accounts or providers. Open its card, stop the
          worker, review the saved card context and select an available model, then choose Restart
          Worker. The new worker starts a fresh conversation.
        </p>
        {session.project_id && session.card_id && (
          <a
            href={`/projects/${encodeURIComponent(session.project_id)}?card=${encodeURIComponent(session.card_id)}`}
          >
            Review card and restart worker
          </a>
        )}
      </div>
    )
  const eligible = models.some((entry) => entry.id === target)
  const disabledReason = loading
    ? 'Checking available replacements…'
    : !models.length
      ? 'No eligible replacements are available. Refresh after a cooldown or enable another account.'
      : !eligible
        ? 'Choose an available replacement.'
        : null
  return (
    <div data-testid="unavailable-model-switch" className="availability-switch">
      <ModelPicker
        value={target}
        onChange={setTarget}
        models={models}
        ariaLabel="Available replacement model"
        testId="available-replacement"
        disabled={loading || busy}
        emptyHint="No eligible replacements"
        onOpen={() => void load()}
      />
      <button
        type="button"
        className="btn-secondary btn-sm"
        disabled={loading || busy || !eligible || !session}
        onClick={() => {
          setPreview(null)
          setPreviewError(null)
          setConfirm(true)
        }}
      >
        Switch model…
      </button>
      {disabledReason && <span className="form-actions-reason">{disabledReason}</span>}
      {error && (
        <span className="form-error" role="alert">
          {error}
        </span>
      )}
      <button
        type="button"
        className="btn-secondary btn-sm"
        disabled={loading || busy}
        onClick={() => void load()}
      >
        Refresh replacements
      </button>
      <a href="/settings/providers#model-availability">Availability settings</a>
      {confirm && session && (
        <ConfirmDialog
          title="Switch unavailable model?"
          message="Send this conversation to the replacement model without calling the exhausted account. The new account is billed for the transcript."
          confirmLabel="Send transcript & switch"
          confirmDisabled={!eligible || !preview?.fits}
          busy={busy}
          error={error}
          onConfirm={() => void switchModel()}
          onCancel={() => {
            if (!busy) setConfirm(false)
          }}
          testId="unavailable-switch-confirm"
        >
          <p>{models.find((entry) => entry.id === target)?.display_name ?? target}</p>
          {!session.is_worker &&
            (previewError ? (
              <p className="form-error" role="alert">
                {previewError}
              </p>
            ) : preview ? (
              <p>
                About {fmtInt(preview.tokens)} input tokens · {fmtUsd(preview.est_cost_usd)}.
                {!preview.fits && (
                  <span className="form-error">
                    {' '}
                    The transcript exceeds this model’s context window. Choose a model with a larger
                    window.
                  </span>
                )}
              </p>
            ) : (
              <p>Estimating transcript cost…</p>
            ))}
        </ConfirmDialog>
      )}
    </div>
  )
}

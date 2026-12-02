import { useEffect, useState } from 'react'
import { authedFetch } from '../store/auth'
import { useResourcesStore, type ModelInfo } from '../store/resources'
import ModelPicker from './ModelPicker'
import FieldError from './FieldError'
import List from './List'

interface AvailabilitySettings {
  automatic_failover: boolean
  scope: 'same_provider' | 'equivalent_providers'
  hidden_models: string[]
  disabled_providers: string[]
  disabled_accounts: string[]
  equivalence_groups: string[][]
}

interface Failure {
  session_id: string
  model: string
  kind: 'quota' | 'capacity'
  reason: string
  occurred_at: string
  retry_at: string | null
  attempt: number
}

async function readResponse<T>(response: Response): Promise<T> {
  if (!response.ok) {
    const body = (await response.json().catch(() => null)) as { error?: string } | null
    throw new Error(body?.error || `Request failed (${response.status}).`)
  }
  if (response.status === 204) return undefined as T
  return response.json() as Promise<T>
}

function RulePicker({
  label,
  values,
  options,
  onChange,
  disabled,
  testId,
}: {
  label: string
  values: string[]
  options: ModelInfo[]
  onChange: (values: string[]) => void
  disabled: boolean
  testId: string
}) {
  return (
    <div className="form-group">
      <label className="settings-label">{label}</label>
      <ModelPicker
        value=""
        models={options.filter((option) => !values.includes(option.id))}
        onChange={(id) => onChange([...values, id])}
        valueLabel="Add…"
        ariaLabel={label}
        disabled={disabled}
        testId={testId}
        emptyHint="No more options"
      />
      {values.length > 0 && (
        <List
          items={values}
          getKey={(id) => id}
          onActivate={() => {}}
          bodyClassName="availability-rules"
          renderItem={(id) => (
            <span className="list-view-name">
              {options.find((option) => option.id === id)?.display_name ?? id}
            </span>
          )}
          renderActions={(id) => (
            <button
              type="button"
              className="btn-secondary btn-sm"
              disabled={disabled}
              aria-label={`Remove ${id}`}
              onClick={() => onChange(values.filter((value) => value !== id))}
            >
              Remove
            </button>
          )}
        />
      )}
    </div>
  )
}

export default function ModelAvailabilitySection({ isAdmin }: { isAdmin: boolean }) {
  const models = useResourcesStore((s) => s.models)
  const providers = useResourcesStore((s) => s.providers)
  const fetchModels = useResourcesStore((s) => s.fetchModels)
  const [settings, setSettings] = useState<AvailabilitySettings | null>(null)
  const [history, setHistory] = useState<Failure[]>([])
  const [loadError, setLoadError] = useState<string | null>(null)
  const [historyError, setHistoryError] = useState<string | null>(null)
  const [saveError, setSaveError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [saved, setSaved] = useState(false)
  const [refresh, setRefresh] = useState(0)
  const [draftGroup, setDraftGroup] = useState<string[]>([])

  useEffect(() => {
    let cancelled = false
    if (isAdmin) {
      authedFetch('/api/settings/model-availability')
        .then(readResponse<AvailabilitySettings>)
        .then((data) => {
          if (!cancelled) {
            setSettings(data)
            setLoadError(null)
          }
        })
        .catch((e: Error) => {
          if (!cancelled) setLoadError(e.message)
        })
      authedFetch('/api/models/availability-history')
        .then(readResponse<{ history: Failure[] }>)
        .then((data) => {
          if (!cancelled) {
            setHistory(data.history)
            setHistoryError(null)
          }
        })
        .catch((e: Error) => {
          if (!cancelled) setHistoryError(e.message)
        })
    }
    void fetchModels()
    return () => {
      cancelled = true
    }
  }, [isAdmin, refresh, fetchModels])

  const change = (patch: Partial<AvailabilitySettings>) => {
    setSettings((current) => (current ? { ...current, ...patch } : current))
    setSaved(false)
    setSaveError(null)
  }
  const save = async () => {
    if (!settings || saving) return
    setSaving(true)
    setSaveError(null)
    setSaved(false)
    try {
      await authedFetch('/api/settings/model-availability', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(settings),
      }).then(readResponse<unknown>)
      setSaved(true)
      await fetchModels()
    } catch (e) {
      setSaveError(e instanceof Error ? e.message : 'Could not save availability settings.')
    } finally {
      setSaving(false)
    }
  }

  // Rule editors must still offer unavailable entries so they can be re-enabled.
  const modelOptions = models.map(({ id, display_name }) => ({ id, display_name }))
  const baseOptions = [...new Set(models.map((model) => model.id.split('@')[0]))].map((id) => ({
    id,
    display_name: id,
  }))
  const accountOptions = [
    ...new Set(
      models.flatMap((model) => {
        const at = model.id.lastIndexOf('@')
        return at < 0 ? [] : [`${model.id.split(':')[0]}@${model.id.slice(at + 1)}`]
      }),
    ),
  ].map((id) => ({ id, display_name: id }))
  const assigned = new Set(settings?.equivalence_groups.flat() ?? [])
  const groupError =
    draftGroup.length === 1 ? 'Choose at least two models to form an equivalent group.' : undefined

  return (
    <section
      className="settings-section"
      data-settings-anchor="model-availability"
      data-testid="model-availability-section"
    >
      <h3>Model availability &amp; failover</h3>
      <p className="form-hint">
        Keep unavailable models out of new work. Automatic switching is off until you enable it.
      </p>
      {loadError && (
        <p className="form-error" role="alert">
          {loadError}
        </p>
      )}
      {isAdmin && !settings && !loadError && <p>Loading availability settings…</p>}
      {isAdmin && settings && (
        <>
          <div className="settings-row">
            <label htmlFor="automatic-failover" className="settings-label">
              Automatically switch unavailable models
            </label>
            <input
              id="automatic-failover"
              type="checkbox"
              checked={settings.automatic_failover}
              disabled={saving}
              onChange={(e) => change({ automatic_failover: e.target.checked })}
            />
          </div>
          <div className="form-group">
            <label htmlFor="failover-scope" className="settings-label">
              Automatic switch scope
            </label>
            <select
              id="failover-scope"
              className="form-input"
              value={settings.scope}
              disabled={saving}
              onChange={(e) => change({ scope: e.target.value as AvailabilitySettings['scope'] })}
            >
              <option value="same_provider">Other accounts with the same provider</option>
              <option value="equivalent_providers">Equivalent models across providers</option>
            </select>
          </div>
          <p className="form-hint">
            Another account for the same model is tried first. With cross-provider switching
            enabled, your equivalent group is checked in preference order, then compatible models in
            the current model’s highest explicitly assigned tier: Low, Medium, High or Max.
            Configure assignments under Model Tiers for each provider. Default catalog ranks do not
            establish equivalence. Switching accounts can change billing.
          </p>
          <details>
            <summary>Unavailable models and accounts</summary>
            <RulePicker
              label="Hidden models"
              values={settings.hidden_models}
              options={modelOptions}
              disabled={saving}
              onChange={(hidden_models) => change({ hidden_models })}
              testId="hidden-models"
            />
            <RulePicker
              label="Disabled providers"
              values={settings.disabled_providers}
              options={providers.map(({ id, display_name }) => ({ id, display_name }))}
              disabled={saving}
              onChange={(disabled_providers) => change({ disabled_providers })}
              testId="disabled-providers"
            />
            <RulePicker
              label="Disabled accounts"
              values={settings.disabled_accounts}
              options={accountOptions}
              disabled={saving}
              onChange={(disabled_accounts) => change({ disabled_accounts })}
              testId="disabled-accounts"
            />
          </details>
          <details open={settings.scope === 'equivalent_providers'}>
            <summary>Equivalent model groups (optional)</summary>
            <p className="form-hint">
              Groups are checked before replacements from tier assignments. Choose models you
              consider interchangeable, in preference order. Each model belongs to one group.
              Account variants share their base model.
            </p>
            <List
              items={settings.equivalence_groups}
              getKey={(group) => group.join('|')}
              onActivate={() => {}}
              bodyClassName="availability-rules"
              emptyState={
                <p className="form-hint">
                  No equivalent groups configured. Compatible models explicitly assigned to the same
                  named tier can still supply replacements. Use Model Tiers for each provider to
                  configure them; enabling cross-provider switching alone does not create tier
                  assignments.
                </p>
              }
              renderItem={(group) => <span className="list-view-name">{group.join(' → ')}</span>}
              renderActions={(group) => (
                <button
                  type="button"
                  className="btn-secondary btn-sm"
                  disabled={saving}
                  aria-label={`Remove group ${group.join(', ')}`}
                  onClick={() =>
                    change({
                      equivalence_groups: settings.equivalence_groups.filter(
                        (entry) => entry !== group,
                      ),
                    })
                  }
                >
                  Remove
                </button>
              )}
            />
            <RulePicker
              label="Models in new equivalent group"
              values={draftGroup}
              options={baseOptions.filter((option) => !assigned.has(option.id))}
              disabled={saving}
              onChange={setDraftGroup}
              testId="equivalent-models"
            />
            <FieldError message={groupError} />
            <div className="form-actions">
              <button
                type="button"
                className="btn-secondary"
                disabled={saving || draftGroup.length < 2}
                onClick={() => {
                  change({ equivalence_groups: [...settings.equivalence_groups, draftGroup] })
                  setDraftGroup([])
                }}
              >
                Add group
              </button>
              {draftGroup.length < 2 && (
                <span className="form-actions-reason">Choose at least two models.</span>
              )}
            </div>
          </details>
          {saveError && (
            <p className="form-error" role="alert">
              {saveError}
            </p>
          )}
          <div className="form-actions">
            <button
              type="button"
              className="btn-primary"
              onClick={() => void save()}
              disabled={saving || draftGroup.length > 0}
              data-testid="save-model-availability"
            >
              {saving ? 'Saving…' : 'Save availability settings'}
            </button>
            {draftGroup.length > 0 && (
              <span className="form-actions-reason">
                Add or remove the unfinished group before saving.
              </span>
            )}
            {saved && <span role="status">Availability settings saved.</span>}
          </div>
        </>
      )}
      <h4>Cooldowns</h4>
      <List
        items={models.filter((model) => model.availability?.retry_at)}
        getKey={(model) => model.id}
        onActivate={() => {}}
        bodyClassName="availability-rules"
        emptyState={<p className="form-hint">No model cooldowns.</p>}
        renderItem={(model) => (
          <span className="list-view-name">
            {model.display_name} — retry after{' '}
            {new Date(model.availability!.retry_at!).toLocaleString()}
          </span>
        )}
      />
      {isAdmin && (
        <>
          <h4>Recent failures</h4>
          <p className="form-hint">Failures from retained sessions in the last seven days.</p>
          {historyError && (
            <p className="form-error" role="alert">
              {historyError}
            </p>
          )}
          <List
            items={history}
            getKey={(entry) => `${entry.session_id}:${entry.occurred_at}:${entry.attempt}`}
            onActivate={(entry) => {
              window.location.href = `/sessions/${encodeURIComponent(entry.session_id)}`
            }}
            bodyClassName="availability-rules"
            emptyState={!historyError && <p className="form-hint">No recent failures.</p>}
            renderItem={(entry) => (
              <span className="list-view-name">
                {entry.model} —{' '}
                {entry.kind === 'quota' ? 'Usage or credit limit' : 'Provider capacity'} ·{' '}
                {entry.reason} · {new Date(entry.occurred_at).toLocaleString()}
                {entry.retry_at
                  ? ` · Retry after ${new Date(entry.retry_at).toLocaleString()}`
                  : ''}
              </span>
            )}
          />
        </>
      )}
      <button
        type="button"
        className="btn-secondary btn-sm"
        disabled={saving}
        onClick={() => setRefresh((value) => value + 1)}
      >
        Refresh availability
      </button>
    </section>
  )
}

import { useEffect, useState } from 'react'
import Modal from '../Modal'
import List from '../List'
import EmptyState from '../EmptyState'
import ConfirmDialog from '../ConfirmDialog'
import type { MenuItem } from '../Dropdown'
import SkillPublishModal from '../skills/SkillPublishModal'
import AssistantPresetEditor from './AssistantPresetEditor'
import {
  addPreset,
  browsePresets,
  deletePreset,
  listPresets,
  originLabel,
  previewPreset,
  sharePreset,
  type AssistantPreset,
  type PresetCatalog,
} from '../../store/assistantPresets'
import { useSkillsStore } from '../../store/skills'
import { useVoiceStore } from '../../store/voice'

type Tab = 'mine' | 'team' | 'public'
const TABS: { id: Tab; label: string }[] = [
  { id: 'mine', label: 'Mine' },
  { id: 'team', label: 'Team' },
  { id: 'public', label: 'Public' },
]

/** A preset with its job: what the dialog can apply. */
export type UsablePreset = AssistantPreset & { job: string }

// Rows are keyed by id (two sources may publish the same slug); test ids use
// the slug, which a spec knows before the preset is added.
const testKey = (p: AssistantPreset) => p.slug ?? p.id
const matches = (p: AssistantPreset, q: string) =>
  !q || `${p.title} ${p.summary} ${p.name}`.toLowerCase().includes(q)

interface Props {
  /** Apply a preset to the add-assistant form (the browser then closes). */
  onUse: (preset: UsablePreset) => void
  onClose: () => void
}

/**
 * Every preset this install can start an assistant from: Mine (private ones
 * and ones already added), Team (each team repository) and Public (the
 * Peckboard Public catalog). A catalog preset is added to the gallery when
 * it is first used.
 */
export default function AssistantPresetBrowser({ onUse, onClose }: Props) {
  const sources = useSkillsStore((s) => s.sources)
  const sourcesLoaded = useSkillsStore((s) => s.sourcesLoaded)
  const fetchSources = useSkillsStore((s) => s.fetchSources)
  const loadAssistants = useVoiceStore((s) => s.loadAssistants)
  const [tab, setTab] = useState<Tab>('mine')
  const [query, setQuery] = useState('')
  const [mine, setMine] = useState<AssistantPreset[] | null>(null)
  const [mineError, setMineError] = useState<string | null>(null)
  const [catalog, setCatalog] = useState<PresetCatalog | null>(null)
  const [catalogError, setCatalogError] = useState<string | null>(null)
  const [reload, setReload] = useState(0)
  const [openKey, setOpenKey] = useState<string | null>(null)
  const [editing, setEditing] = useState<AssistantPreset | null>(null)
  const [sharing, setSharing] = useState<AssistantPreset | null>(null)
  const [confirmDelete, setConfirmDelete] = useState<AssistantPreset | null>(null)
  const [busy, setBusy] = useState(false)
  const [actionError, setActionError] = useState<string | null>(null)

  useEffect(() => {
    void fetchSources()
  }, [fetchSources])

  useEffect(() => {
    let cancelled = false
    listPresets()
      .then((p) => {
        if (cancelled) return
        setMine(p)
        setMineError(null)
      })
      .catch((e: Error) => !cancelled && setMineError(e.message))
    return () => {
      cancelled = true
    }
  }, [reload])

  // The catalogs are read only once a catalog tab is open, and searched on
  // the server (a catalog can be large); the debounce spares a request per key.
  const onCatalog = tab !== 'mine'
  useEffect(() => {
    if (!onCatalog) return
    let cancelled = false
    const t = setTimeout(() => {
      browsePresets(query.trim())
        .then((c) => {
          if (cancelled) return
          setCatalog(c)
          setCatalogError(null)
        })
        .catch((e: Error) => !cancelled && setCatalogError(e.message))
    }, 200)
    return () => {
      cancelled = true
      clearTimeout(t)
    }
  }, [onCatalog, query, reload])

  /** After any change: this list, the catalog marks and the dialog's
   *  gallery (the WS push does it too, but not before this tab re-renders). */
  const changed = () => {
    setReload((n) => n + 1)
    void loadAssistants()
  }

  const q = query.trim().toLowerCase()
  const kindOf = (sourceId: string) => sources.find((s) => s.id === sourceId)?.kind
  const visible: AssistantPreset[] =
    tab === 'mine'
      ? (mine ?? []).filter((p) => matches(p, q))
      : (catalog?.items ?? []).filter((p) => p.origin === tab)
  const sourceErrors = (catalog?.errors ?? []).filter((e) => kindOf(e.source_id) === tab)
  const noTeamSource = tab === 'team' && sourcesLoaded && !sources.some((s) => s.kind === 'team')
  const loading = tab === 'mine' ? mine === null && !mineError : catalog === null && !catalogError
  const listError = tab === 'mine' ? mineError : catalogError
  const all = tab === 'mine' ? (mine ?? []) : (catalog?.items ?? []).filter((p) => p.origin === tab)
  const open = visible.find((p) => p.id === openKey) ?? null

  /** Use a preset: add a catalog one first, so the assistant can name it. */
  const choose = (p: AssistantPreset) => {
    if (p.installed && p.job !== null) {
      onUse({ ...p, job: p.job })
      return
    }
    if (!p.source_id || !p.slug) return
    setBusy(true)
    setActionError(null)
    addPreset(p.source_id, p.slug)
      .then((added) => {
        void loadAssistants()
        onUse({ ...added, job: added.job ?? '' })
      })
      .catch((e: Error) => {
        setBusy(false)
        setActionError(e.message)
      })
  }

  const remove = (p: AssistantPreset, after?: () => void) => {
    setBusy(true)
    setActionError(null)
    deletePreset(p.id)
      .then(() => {
        setOpenKey(null)
        after?.()
        changed()
      })
      .catch((e: Error) => setActionError(e.message))
      .finally(() => setBusy(false))
  }

  const menu = (p: AssistantPreset): MenuItem[] => {
    const k = testKey(p)
    const items: MenuItem[] = [
      { label: 'Use', onSelect: () => choose(p), testId: `assistant-preset-use-${k}` },
    ]
    if (tab !== 'mine') {
      items.push({
        label: 'Read the job',
        onSelect: () => setOpenKey(p.id),
        testId: `assistant-preset-open-${k}`,
      })
    } else if (p.editable) {
      items.push(
        { label: 'Edit', onSelect: () => setEditing(p), testId: `assistant-preset-edit-${k}` },
        { label: 'Share…', onSelect: () => setSharing(p), testId: `assistant-preset-share-${k}` },
        { divider: true },
        {
          label: 'Delete',
          danger: true,
          onSelect: () => setConfirmDelete(p),
          testId: `assistant-preset-delete-${k}`,
        },
      )
    } else {
      items.push(
        { divider: true },
        {
          label: 'Remove from my presets',
          onSelect: () => remove(p),
          testId: `assistant-preset-remove-${k}`,
        },
      )
    }
    return items
  }

  const empty = loading ? (
    <div className="list-view-empty" data-testid="assistant-preset-loading">
      Loading…
    </div>
  ) : listError || (all.length === 0 && sourceErrors.length > 0) ? null : noTeamSource ? ( // a catalog that could not be read is not an empty one
    <EmptyState
      title="No team presets yet"
      body="Team presets come from a team repository added under Settings → Marketplace → Installed → Sources."
      testId="assistant-preset-no-team"
    />
  ) : all.length === 0 && !q ? (
    <EmptyState
      title={tab === 'mine' ? 'No presets of your own yet' : `No ${tab} presets to browse`}
      body={
        tab === 'mine'
          ? 'Use “Save as preset…” in the assistant dialog to keep a job you want to reuse, or add one from Team or Public.'
          : tab === 'team'
            ? 'Nobody has shared a preset with your team repositories yet.'
            : 'The public catalog has no presets yet.'
      }
      testId="assistant-preset-empty"
    />
  ) : (
    <div className="list-view-empty" data-testid="assistant-preset-nomatch">
      No presets match.
    </div>
  )

  return (
    <>
      <Modal
        onClose={busy ? undefined : onClose}
        maxWidth={640}
        data-testid="assistant-preset-browser"
      >
        <h2>Presets</h2>
        <p className="form-hint">
          Ready-made jobs to start an assistant from: your own, your team&rsquo;s, and public ones.
        </p>
        <div className="registry-tabs assistant-preset-tabs" role="tablist" aria-label="Presets">
          {TABS.map((t) => (
            <button
              key={t.id}
              type="button"
              role="tab"
              aria-selected={tab === t.id}
              className={`registry-tab ${tab === t.id ? 'registry-tab--active' : ''}`}
              data-testid={`assistant-preset-tab-${t.id}`}
              onClick={() => {
                setTab(t.id)
                setOpenKey(null)
              }}
            >
              {t.label}
            </button>
          ))}
        </div>
        <div className="registry-controls">
          <input
            type="search"
            className="registry-search"
            placeholder="Search presets…"
            aria-label="Search presets"
            data-testid="assistant-preset-search"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
        {listError && (
          <div className="form-error" role="alert" data-testid="assistant-preset-error">
            <span>{listError}</span>{' '}
            <button type="button" className="btn-secondary" onClick={() => setReload((n) => n + 1)}>
              Retry
            </button>
          </div>
        )}
        {actionError && !open && (
          <p className="form-error" role="alert" data-testid="assistant-preset-action-error">
            {actionError}
          </p>
        )}
        {sourceErrors.map((e) => (
          <p key={e.source_id} className="form-hint" data-testid="assistant-preset-source-error">
            {/* The server's message already starts with the source's name. */}
            Couldn&rsquo;t read {e.error}
          </p>
        ))}
        <div className="assistant-preset-list">
          <List<AssistantPreset>
            items={visible}
            getKey={(p) => p.id}
            bodyClassName="list-view-rows"
            onActivate={(p) => setOpenKey(p.id)}
            getMenuItems={menu}
            renderItem={(p) => (
              <>
                <span className="list-view-name" data-testid={`assistant-preset-row-${testKey(p)}`}>
                  <span
                    className="assistant-template-dot"
                    style={{ background: p.color }}
                    aria-hidden="true"
                  />{' '}
                  {p.title}
                </span>
                <span className="list-view-meta">
                  {tab === 'mine' && originLabel(p) && (
                    <span className="list-view-tag">{originLabel(p)}</span>
                  )}
                  {tab !== 'mine' && p.installed && (
                    <span
                      className="list-view-tag"
                      data-testid={`assistant-preset-added-${testKey(p)}`}
                    >
                      Added
                    </span>
                  )}
                  {tab === 'team' && p.source_name && <span>{p.source_name}</span>}
                  {tab === 'public' && p.author && <span>by {p.author}</span>}
                  {p.summary && <span className="skill-row-desc">{p.summary}</span>}
                </span>
              </>
            )}
            emptyState={empty}
          />
        </div>
        <div className="form-actions">
          <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
            Close
          </button>
        </div>
      </Modal>
      {open && (
        <PresetDetail
          preset={open}
          busy={busy}
          error={actionError}
          onUse={() => choose(open)}
          onEdit={
            open.editable
              ? () => {
                  // The detail would show the job from before the edit.
                  setOpenKey(null)
                  setEditing(open)
                }
              : undefined
          }
          onShare={open.editable ? () => setSharing(open) : undefined}
          onDelete={open.editable ? () => setConfirmDelete(open) : undefined}
          onRemove={!open.editable && tab === 'mine' ? () => remove(open) : undefined}
          onClose={() => {
            setOpenKey(null)
            setActionError(null)
          }}
        />
      )}
      {editing && (
        <AssistantPresetEditor
          preset={editing}
          onClose={() => setEditing(null)}
          onSaved={() => {
            setEditing(null)
            changed()
          }}
        />
      )}
      {sharing && (
        <SkillPublishModal
          skill={{ id: sharing.id, name: sharing.title, version: sharing.version }}
          noun="preset"
          publish={sharePreset}
          testIdPrefix="assistant-preset-share"
          onClose={() => setSharing(null)}
        />
      )}
      {confirmDelete && (
        <ConfirmDialog
          title={`Delete ${confirmDelete.title}?`}
          message="The preset is deleted from this install. Assistants already made from it keep their job. This can't be undone."
          confirmLabel="Delete"
          danger
          busy={busy}
          busyLabel="Deleting…"
          error={actionError}
          testId="assistant-preset-delete-confirm"
          onConfirm={() => remove(confirmDelete, () => setConfirmDelete(null))}
          onCancel={() => {
            setConfirmDelete(null)
            setActionError(null)
          }}
        />
      )}
    </>
  )
}

/** One preset in full: its job (read from the catalog for one not added
 *  yet) and what can be done with it. Also opened from Settings →
 *  Marketplace → Browse. */
export function PresetDetail({
  preset,
  busy,
  error,
  onUse,
  onEdit,
  onShare,
  onDelete,
  onRemove,
  onClose,
}: {
  preset: AssistantPreset
  busy: boolean
  error: string | null
  onUse: () => void
  onEdit?: () => void
  onShare?: () => void
  onDelete?: () => void
  onRemove?: () => void
  onClose: () => void
}) {
  const [job, setJob] = useState<string | null>(preset.job)
  const [jobError, setJobError] = useState<string | null>(null)

  useEffect(() => {
    if (preset.job !== null || !preset.source_id || !preset.slug) return
    let cancelled = false
    previewPreset(preset.source_id, preset.slug)
      .then((p) => !cancelled && setJob(p.job ?? ''))
      .catch((e: Error) => !cancelled && setJobError(e.message))
    return () => {
      cancelled = true
    }
  }, [preset.job, preset.source_id, preset.slug])

  const tag = originLabel(preset)
  return (
    <Modal
      onClose={busy ? undefined : onClose}
      maxWidth={560}
      data-testid="assistant-preset-detail"
    >
      <h2>{preset.title}</h2>
      <div className="skill-detail-meta">
        {tag && <span className="list-view-tag">{tag}</span>}
        {preset.origin === 'public' && preset.author && (
          <span className="list-view-tag">by {preset.author}</span>
        )}
        {preset.version && <span className="list-view-tag">v{preset.version}</span>}
        {preset.origin !== 'private' && preset.installed && (
          <span className="list-view-tag" data-testid="assistant-preset-detail-added">
            In your presets
          </span>
        )}
      </div>
      {preset.summary && <p className="form-hint">{preset.summary}</p>}
      {preset.name && (
        <p className="form-hint">
          Suggested name: <strong>{preset.name}</strong>
        </p>
      )}
      <span className="form-label">Job</span>
      {jobError ? (
        <p className="form-error" role="alert" data-testid="assistant-preset-detail-job-error">
          Couldn&rsquo;t read the job: {jobError}
        </p>
      ) : job === null ? (
        <p className="form-hint" data-testid="assistant-preset-detail-job-loading">
          Loading…
        </p>
      ) : (
        <pre className="assistant-preset-job" data-testid="assistant-preset-detail-job">
          {job}
        </pre>
      )}
      {error && (
        <p className="form-error" role="alert" data-testid="assistant-preset-detail-error">
          {error}
        </p>
      )}
      <div className="form-actions assistant-preset-detail-actions">
        {onDelete && (
          <button
            type="button"
            className="btn-danger assistant-dialog-delete"
            onClick={onDelete}
            disabled={busy}
            data-testid="assistant-preset-detail-delete"
          >
            Delete
          </button>
        )}
        {onRemove && (
          <button
            type="button"
            className="btn-secondary assistant-dialog-delete"
            onClick={onRemove}
            disabled={busy}
            title="Takes it out of your presets; it stays in the catalog"
            data-testid="assistant-preset-detail-remove"
          >
            Remove from my presets
          </button>
        )}
        <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
          Close
        </button>
        {onEdit && (
          <button
            type="button"
            className="btn-secondary"
            onClick={onEdit}
            disabled={busy}
            data-testid="assistant-preset-detail-edit"
          >
            Edit
          </button>
        )}
        {onShare && (
          <button
            type="button"
            className="btn-secondary"
            onClick={onShare}
            disabled={busy}
            data-testid="assistant-preset-detail-share"
          >
            Share…
          </button>
        )}
        <button
          type="button"
          className="btn-primary"
          onClick={onUse}
          disabled={busy}
          data-testid="assistant-preset-detail-use"
        >
          {busy ? 'Working…' : 'Use'}
        </button>
      </div>
    </Modal>
  )
}

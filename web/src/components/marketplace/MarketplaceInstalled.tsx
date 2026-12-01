import { useCallback, useEffect, useState } from 'react'
import List from '../List'
import Modal from '../Modal'
import EmptyState from '../EmptyState'
import ConfirmDialog from '../ConfirmDialog'
import HelpTip from '../HelpTip'
import FirstVisitHint from '../FirstVisitHint'
import type { MenuItem } from '../Dropdown'
import AssistantDialog, { type PresetStart } from '../assistant/AssistantDialog'
import AssistantPresetEditor from '../assistant/AssistantPresetEditor'
import SkillEditorModal from '../skills/SkillEditorModal'
import SkillDetailModal from '../skills/SkillDetailModal'
import SkillPublishModal from '../skills/SkillPublishModal'
import SkillGroupsTab from '../skills/SkillGroupsTab'
import SkillSourcesTab from '../skills/SkillSourcesTab'
import TeamMemoryTab from '../skills/TeamMemoryTab'
import MergeRequestsTab from '../skills/MergeRequestsTab'
import AskMergeModal from '../skills/AskMergeModal'
import MemoryItemModal from './MemoryItemModal'
import {
  forkParts,
  inUseVersion,
  searchCatalog,
  setSkillEnabled,
  syncFork,
  useMergeRequestBadge,
  useSkillsStore,
  type Skill,
  type SkillGroup,
  type SyncStatus,
} from '../../store/skills'
import {
  deletePreset,
  listPresets,
  sharePreset,
  type AssistantPreset,
} from '../../store/assistantPresets'
import {
  deleteMemoryItem,
  listMemoryItems,
  shareMemoryItem,
  type MemoryItem,
} from '../../store/memoryItems'
import { useVoiceStore } from '../../store/voice'
import {
  initials,
  openSettingsPage,
  skillKey,
  sourceLabel,
  updateFor,
  updateSubscription,
  useSkillsChanged,
} from './shared'
import '../../styles/marketplace-catalog.css'

export type InstalledView =
  | 'skills'
  | 'presets'
  | 'memory'
  | 'merge-requests'
  | 'groups'
  | 'sources'
  | 'team-memory'
type ListView = 'skills' | 'presets' | 'memory'
type SubView = Exclude<InstalledView, ListView>

const isListView = (v: InstalledView | undefined): v is ListView =>
  v === 'skills' || v === 'presets' || v === 'memory'

const SUB_TITLE: Record<SubView, string> = {
  sources: 'Sources',
  groups: 'Groups',
  'merge-requests': 'Merge requests',
  'team-memory': 'Team memory',
}

const SYNC_MESSAGE: Record<SyncStatus, string> = {
  up_to_date: 'Already up to date with the original.',
  fast_forward: "Updated with the original's latest changes.",
  merged: "The original's latest changes were merged into your fork.",
  conflict:
    "The original's changes clash with yours, so nothing changed. Edit your fork to match the original, or ask the author to merge it as it is.",
}

const message = (e: unknown) => (e instanceof Error ? e.message : String(e))
type StartFrom = PresetStart

interface Props {
  initialView?: InstalledView
}

/**
 * Settings → Marketplace → Installed: the skills, assistant presets and
 * memory items on this server, with Sources, Groups, Merge requests and Team
 * memory one click away.
 */
export default function MarketplaceInstalled({ initialView }: Props) {
  const [view, setView] = useState<InstalledView>(initialView ?? 'skills')
  const [listView, setListView] = useState<ListView>(
    isListView(initialView) ? initialView : 'skills',
  )
  const [query, setQuery] = useState('')
  const skills = useSkillsStore((s) => s.skills)
  const fetchAll = useSkillsStore((s) => s.fetchAll)
  const fetchSkills = useSkillsStore((s) => s.fetchSkills)
  const subscribe = useSkillsStore((s) => s.subscribe)
  const badge = useMergeRequestBadge((s) => s.open)
  const setBadge = useMergeRequestBadge((s) => s.setOpen)
  const checkBadge = useMergeRequestBadge((s) => s.check)

  const [editing, setEditing] = useState<Skill | 'new' | null>(null)
  // Every version each subscription's source publishes, keyed by skillKey.
  const [available, setAvailable] = useState<Map<string, string[]>>(new Map())
  const [presets, setPresets] = useState<AssistantPreset[] | null>(null)
  const [presetsError, setPresetsError] = useState<string | null>(null)
  const [memory, setMemory] = useState<MemoryItem[] | null>(null)
  const [memoryError, setMemoryError] = useState<string | null>(null)
  const [updatingAll, setUpdatingAll] = useState(false)
  const [updateAllError, setUpdateAllError] = useState<string | null>(null)

  const loadAvailable = useCallback(() => {
    searchCatalog('')
      .then(({ items }) => {
        const m = new Map<string, string[]>()
        for (const c of items) if (c.source_id) m.set(skillKey(c), c.available_versions)
        setAvailable(m)
      })
      // No catalog (offline, no sources): nothing shows as updatable.
      .catch(() => {})
  }, [])
  const loadPresets = useCallback(() => {
    listPresets()
      .then((p) => {
        setPresets(p)
        setPresetsError(null)
      })
      .catch((e: unknown) => setPresetsError(message(e)))
  }, [])
  const loadMemory = useCallback(() => {
    listMemoryItems()
      .then((m) => {
        setMemory(m)
        setMemoryError(null)
      })
      .catch((e: unknown) => setMemoryError(message(e)))
  }, [])

  useEffect(() => {
    void fetchAll()
    loadAvailable()
    loadPresets()
    loadMemory()
  }, [fetchAll, loadAvailable, loadPresets, loadMemory])

  useSkillsChanged(() => {
    void fetchSkills()
    loadAvailable()
    loadPresets()
    loadMemory()
  })

  // The merge-request badge: checked on open, then kept live by the
  // server's poller.
  useEffect(() => {
    void checkBadge()
    const onEvent = (e: Event) => {
      const open = (e as CustomEvent<{ open?: number }>).detail?.open
      if (typeof open === 'number') setBadge(open)
    }
    window.addEventListener('peckboard:skills-merge-requests', onEvent)
    return () => window.removeEventListener('peckboard:skills-merge-requests', onEvent)
  }, [checkBadge, setBadge])

  const updatable = skills
    .map((s) => ({ skill: s, newest: updateFor(s, available.get(skillKey(s))) }))
    .filter((u): u is { skill: Skill; newest: string } => u.newest !== null)

  const updateAll = async () => {
    setUpdatingAll(true)
    setUpdateAllError(null)
    const failed: string[] = []
    for (const u of updatable) {
      try {
        await updateSubscription(subscribe, u.skill, u.newest)
      } catch (e) {
        failed.push(`${u.skill.name}: ${message(e)}`)
      }
    }
    if (failed.length) setUpdateAllError(`Some updates failed. ${failed.join(' · ')}`)
    setUpdatingAll(false)
  }

  const showList = (v: ListView) => {
    setListView(v)
    setView(v)
  }

  const editorModal = editing && (
    <SkillEditorModal
      skill={editing === 'new' ? undefined : editing}
      onClose={() => setEditing(null)}
    />
  )

  if (!isListView(view)) {
    return (
      <div className="mk-page" data-testid="marketplace-installed">
        <div className="mk-head">
          <div className="mk-head-text">
            <button
              type="button"
              className="form-link-btn mk-back"
              onClick={() => setView(listView)}
              data-testid="installed-back"
            >
              ← Installed
            </button>
            <h2>{SUB_TITLE[view]}</h2>
          </div>
        </div>
        <div data-testid={`installed-view-${view}`}>
          {view === 'sources' && <SkillSourcesTab />}
          {view === 'groups' && <SkillGroupsTab />}
          {view === 'merge-requests' && <MergeRequestsTab />}
          {view === 'team-memory' && <TeamMemoryTab onAddSource={() => setView('sources')} />}
        </div>
        {editorModal}
      </div>
    )
  }

  const segs: { id: ListView; label: string; count: number | null }[] = [
    { id: 'skills', label: 'Skills', count: skills.length },
    { id: 'presets', label: 'Assistant presets', count: presets ? presets.length : null },
    { id: 'memory', label: 'Memory', count: memory ? memory.length : null },
  ]

  return (
    <div className="mk-page" data-testid="marketplace-installed">
      <FirstVisitHint hintKey="skills" docs="/skills.html">
        New here? Pick a ready-made skill under Browse, then give it to a session from that
        session&apos;s menu.
      </FirstVisitHint>
      <div className="mk-head">
        <div className="mk-head-text">
          <h2>
            Installed <HelpTip term="skill" />
          </h2>
          <p>
            What agents on this server can use.
            {skills.some((s) => typeof s.enabled === 'boolean') &&
              ' Switch one off to keep it but stop agents using it.'}
          </p>
        </div>
        <div className="mk-head-actions">
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => setView('sources')}
            data-testid="installed-open-sources"
          >
            Sources
          </button>
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => setView('groups')}
            data-testid="installed-open-groups"
          >
            Groups
          </button>
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => setView('merge-requests')}
            data-testid="installed-open-merge-requests"
          >
            Merge requests
            {badge > 0 && (
              <span
                className="plugin-badge plugin-badge--pending skills-tab-badge"
                data-testid="skills-mr-badge"
              >
                {badge}
              </span>
            )}
          </button>
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() => setView('team-memory')}
            data-testid="installed-open-team-memory"
          >
            Team memory
          </button>
          <button
            type="button"
            className="btn-primary btn-sm"
            onClick={() => setEditing('new')}
            data-testid="skill-new"
          >
            New skill
          </button>
        </div>
      </div>

      <div className="mk-bar">
        <div className="mk-seg" role="group" aria-label="Show">
          {segs.map((s) => (
            <button
              key={s.id}
              type="button"
              aria-pressed={view === s.id}
              className={view === s.id ? 'mk-seg-on' : ''}
              onClick={() => showList(s.id)}
              data-testid={`installed-seg-${s.id}`}
            >
              {s.label}
              {s.count !== null && <span className="mk-seg-count">{s.count}</span>}
            </button>
          ))}
        </div>
        <input
          type="search"
          className="registry-search mk-search"
          placeholder={
            view === 'skills'
              ? 'Search installed skills…'
              : view === 'presets'
                ? 'Search presets…'
                : 'Search memory…'
          }
          aria-label="Search installed"
          data-testid={view === 'skills' ? 'skills-search' : 'installed-search'}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        {view === 'skills' && updatable.length > 0 && (
          <button
            type="button"
            className="btn-secondary btn-sm"
            disabled={updatingAll}
            onClick={() => void updateAll()}
            data-testid="skills-update-all"
          >
            {updatingAll ? 'Updating…' : `Update all (${updatable.length})`}
          </button>
        )}
      </div>
      {updateAllError && view === 'skills' && (
        <p className="form-error" role="alert" data-testid="skills-update-all-error">
          {updateAllError}
        </p>
      )}

      {view === 'skills' && (
        <SkillsList
          query={query}
          available={available}
          onEdit={setEditing}
          onShowGroups={() => setView('groups')}
        />
      )}
      {view === 'presets' && (
        <PresetsList query={query} presets={presets} error={presetsError} reload={loadPresets} />
      )}
      {view === 'memory' && (
        <MemoryList query={query} items={memory} error={memoryError} reload={loadMemory} />
      )}
      {editorModal}
    </div>
  )
}

// ── Skills ────────────────────────────────────────────────────────────

function SkillsList({
  query,
  available,
  onEdit,
  onShowGroups,
}: {
  query: string
  available: Map<string, string[]>
  onEdit: (s: Skill | 'new') => void
  onShowGroups: () => void
}) {
  const skills = useSkillsStore((s) => s.skills)
  const sources = useSkillsStore((s) => s.sources)
  const loaded = useSkillsStore((s) => s.skillsLoaded)
  const error = useSkillsStore((s) => s.error)
  const fetchSkills = useSkillsStore((s) => s.fetchSkills)
  const deleteSkill = useSkillsStore((s) => s.deleteSkill)
  const unsubscribe = useSkillsStore((s) => s.unsubscribe)
  const subscribe = useSkillsStore((s) => s.subscribe)
  const [openId, setOpenId] = useState<string | null>(null)
  const [confirm, setConfirm] = useState<Skill | null>(null)
  const [publishing, setPublishing] = useState<Skill | null>(null)
  const [grouping, setGrouping] = useState<Skill | null>(null)
  const [busy, setBusy] = useState(false)
  const [confirmError, setConfirmError] = useState<string | null>(null)
  const [askMerge, setAskMerge] = useState<string | null>(null)
  const [syncBusy, setSyncBusy] = useState(false)
  const [syncMessage, setSyncMessage] = useState<string | null>(null)
  const [rowBusy, setRowBusy] = useState<string | null>(null)
  const [rowError, setRowError] = useState<string | null>(null)

  const doSync = (s: Skill) => {
    setSyncBusy(true)
    setSyncMessage(null)
    syncFork(s.name)
      .then((r) => {
        setSyncMessage(SYNC_MESSAGE[r.status] ?? `Sync finished (${r.status}).`)
        void fetchSkills()
      })
      .catch((e: Error) => setSyncMessage(e.message))
      .finally(() => setSyncBusy(false))
  }

  const rowWork = (id: string, work: () => Promise<void>) => {
    setRowBusy(id)
    setRowError(null)
    work()
      .catch((e: unknown) => setRowError(message(e)))
      .finally(() => setRowBusy(null))
  }

  const q = query.trim().toLowerCase()
  const visible = skills.filter(
    (s) =>
      !q ||
      `${s.name} ${s.description} ${s.tags.join(' ')} ${s.groups.join(' ')}`
        .toLowerCase()
        .includes(q),
  )
  // Read the live row so a pin change in the open modal shows immediately.
  const open = skills.find((s) => s.id === openId) ?? null

  const menu = (s: Skill): MenuItem[] => {
    const fork = !s.subscribed && forkParts(s.name)
    const items: MenuItem[] = []
    if (!s.subscribed)
      items.push({ label: 'Edit', onSelect: () => onEdit(s), testId: `skill-edit-${s.name}` })
    items.push({
      label: 'Versions',
      onSelect: () => setOpenId(s.id),
      testId: `skill-versions-${s.name}`,
    })
    if (!s.subscribed && s.scope === 'local')
      items.push({
        label: 'Publish…',
        onSelect: () => setPublishing(s),
        testId: `skill-publish-${s.name}`,
      })
    items.push({
      label: 'Add to group',
      onSelect: () => setGrouping(s),
      testId: `skill-add-group-${s.name}`,
    })
    if (fork)
      items.push(
        {
          label: 'Sync from original',
          onSelect: () => doSync(s),
          testId: `skill-sync-${s.name}`,
        },
        {
          label: 'Ask the author to merge…',
          onSelect: () => setAskMerge(s.name),
          testId: `skill-ask-merge-${s.name}`,
        },
      )
    items.push(
      { divider: true },
      {
        label: 'Remove',
        danger: true,
        onSelect: () => setConfirm(s),
        testId: `skill-remove-${s.name}`,
      },
    )
    return items
  }

  return (
    <div className="skills-tab mk-list" data-testid="skills-installed">
      {error && (
        <div className="form-error" role="alert">
          <span>{error}</span>{' '}
          <button type="button" className="btn-secondary" onClick={() => void fetchSkills()}>
            Retry
          </button>
        </div>
      )}
      {rowError && (
        <p className="form-error" role="alert" data-testid="skill-row-error">
          {rowError}
        </p>
      )}
      {syncMessage && !open && (
        <p className="form-hint" role="status" data-testid="skill-sync-result">
          {syncMessage}
        </p>
      )}
      <List<Skill>
        items={visible}
        getKey={(s) => s.id}
        bodyClassName="list-view-rows"
        onActivate={(s) => setOpenId(s.id)}
        getMenuItems={menu}
        renderItem={(s) => {
          const fork = forkParts(s.name)
          const off = s.enabled === false
          return (
            <>
              <span className="mk-tile" aria-hidden="true">
                {initials(s.name)}
              </span>
              <span className={`mk-row-text${off ? ' mk-row-text--off' : ''}`}>
                <span className="mk-row-name" data-testid={`skill-row-${s.name}`}>
                  {s.name}
                </span>
                <span className="mk-row-meta">
                  {sourceLabel(s.source_id, sources)}
                  {fork ? ` · Fork of ${fork.base}` : ''}
                  {` · v${inUseVersion(s)}`}
                  {s.subscribed ? (s.pinned_version ? ' (pinned)' : ' (latest)') : ''}
                  {off ? ' · Off' : ''}
                </span>
                {s.description && <span className="mk-row-desc">{s.description}</span>}
              </span>
            </>
          )
        }}
        renderActions={(s) => {
          const newest = updateFor(s, available.get(skillKey(s)))
          const hasSwitch = typeof s.enabled === 'boolean'
          if (!newest && !hasSwitch) return null
          const busyRow = rowBusy === s.id
          return (
            <div className="mk-row-actions">
              {newest && (
                <>
                  <span className="mk-tag mk-tag--warn">{newest} available</span>
                  <button
                    type="button"
                    className="btn-primary btn-sm"
                    disabled={busyRow}
                    onClick={() => rowWork(s.id, () => updateSubscription(subscribe, s, newest))}
                    data-testid={`skill-update-${s.name}`}
                  >
                    {busyRow ? 'Updating…' : 'Update'}
                  </button>
                </>
              )}
              {hasSwitch && (
                <button
                  type="button"
                  role="switch"
                  aria-checked={s.enabled === true}
                  aria-label={`Agents can use ${s.name}`}
                  title={s.enabled ? 'Agents can use it' : 'Off: agents do not use it'}
                  className="mk-switch"
                  disabled={busyRow}
                  onClick={() =>
                    rowWork(s.id, () => setSkillEnabled(s.id, !s.enabled).then(() => fetchSkills()))
                  }
                  data-testid={`skill-enabled-${s.name}`}
                />
              )}
            </div>
          )
        }}
        emptyState={
          !loaded ? (
            <div className="list-view-empty">Loading…</div>
          ) : skills.length === 0 ? (
            <EmptyState
              title="No skills yet"
              body="Write a skill for something you explain to agents again and again, or browse the shared catalog."
              actionLabel="+ New skill"
              onAction={() => onEdit('new')}
              term="skill"
              testId="skills-installed-empty"
            >
              <button
                type="button"
                className="form-link-btn"
                onClick={() => openSettingsPage('browse', 'type=skill')}
              >
                Browse the catalog
              </button>
            </EmptyState>
          ) : (
            <div className="list-view-empty">No installed skills match.</div>
          )
        }
      />
      {open && (
        <SkillDetailModal
          skill={open}
          onClose={() => setOpenId(null)}
          onEdit={
            open.subscribed
              ? undefined
              : () => {
                  setOpenId(null)
                  onEdit(open)
                }
          }
          onPublish={
            open.scope === 'local' && !open.subscribed
              ? () => {
                  setOpenId(null)
                  setPublishing(open)
                }
              : undefined
          }
          onSync={!open.subscribed && forkParts(open.name) ? () => doSync(open) : undefined}
          onAskMerge={
            !open.subscribed && forkParts(open.name)
              ? () => {
                  setOpenId(null)
                  setAskMerge(open.name)
                }
              : undefined
          }
          syncBusy={syncBusy}
          syncMessage={syncMessage}
        />
      )}
      {publishing && <SkillPublishModal skill={publishing} onClose={() => setPublishing(null)} />}
      {askMerge && <AskMergeModal fork={askMerge} onClose={() => setAskMerge(null)} />}
      {grouping && (
        <AddToGroupModal
          skill={grouping}
          onClose={() => setGrouping(null)}
          onShowGroups={() => {
            setGrouping(null)
            onShowGroups()
          }}
        />
      )}
      {confirm && (
        <ConfirmDialog
          title={confirm.subscribed ? 'Unsubscribe' : 'Delete skill'}
          message={
            confirm.subscribed
              ? `Unsubscribe from "${confirm.name}"? Sessions using it lose it on their next start. You can subscribe again from Browse.`
              : `Delete "${confirm.name}" and every version of it? Sessions using it lose it on their next start. This cannot be undone.`
          }
          confirmLabel={confirm.subscribed ? 'Unsubscribe' : 'Delete'}
          danger
          busy={busy}
          error={confirmError}
          testId="skill-delete-confirm"
          onConfirm={() => {
            setBusy(true)
            setConfirmError(null)
            ;(confirm.subscribed ? unsubscribe(confirm.id) : deleteSkill(confirm.id))
              .then(() => setConfirm(null))
              .catch((e: Error) => setConfirmError(e.message))
              .finally(() => setBusy(false))
          }}
          onCancel={() => {
            if (busy) return
            setConfirm(null)
            setConfirmError(null)
          }}
        />
      )}
    </div>
  )
}

/** Add one skill to a group of this server's (team and public groups come
 *  from their source and are changed there). Membership is by name. */
function AddToGroupModal({
  skill,
  onClose,
  onShowGroups,
}: {
  skill: Skill
  onClose: () => void
  onShowGroups: () => void
}) {
  const groups = useSkillsStore((s) => s.groups)
  const saveGroup = useSkillsStore((s) => s.saveGroup)
  const own = groups.filter((g) => g.scope === 'local')
  const choices = own.filter((g) => !g.skills.includes(skill.name))
  const [groupId, setGroupId] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const chosen: SkillGroup | undefined = choices.find((g) => g.id === (groupId || choices[0]?.id))

  const add = () => {
    if (!chosen) return
    setBusy(true)
    setError(null)
    saveGroup(chosen.id, {
      slug: chosen.slug,
      name: chosen.name,
      description: chosen.description,
      skills: [...chosen.skills, skill.name],
    })
      .then(onClose)
      .catch((e: unknown) => setError(message(e)))
      .finally(() => setBusy(false))
  }

  return (
    <Modal onClose={busy ? undefined : onClose} maxWidth={440} data-testid="skill-add-group-modal">
      <h2>Add {skill.name} to a group</h2>
      <p className="form-hint">A group hands a set of skills to a session in one go.</p>
      {own.length === 0 ? (
        <p className="form-hint" data-testid="skill-add-group-none">
          There are no groups yet.{' '}
          <button type="button" className="form-link-btn" onClick={onShowGroups}>
            Make a group
          </button>
        </p>
      ) : choices.length === 0 ? (
        <p className="form-hint" data-testid="skill-add-group-all">
          It is already in every group.
        </p>
      ) : (
        <div className="form-field">
          <label className="form-label" htmlFor="skill-add-group-select">
            Group
          </label>
          <select
            id="skill-add-group-select"
            className="form-input"
            value={chosen?.id ?? ''}
            onChange={(e) => setGroupId(e.target.value)}
            data-testid="skill-add-group-select"
          >
            {choices.map((g) => (
              <option key={g.id} value={g.id}>
                {g.name || g.slug}
              </option>
            ))}
          </select>
        </div>
      )}
      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      <div className="form-actions">
        <button type="button" className="btn-secondary" onClick={onClose} disabled={busy}>
          Cancel
        </button>
        <button
          type="button"
          className="btn-primary"
          onClick={add}
          disabled={!chosen || busy}
          data-testid="skill-add-group-submit"
        >
          {busy ? 'Adding…' : 'Add'}
        </button>
      </div>
    </Modal>
  )
}

// ── Assistant presets ─────────────────────────────────────────────────

const presetKey = (p: AssistantPreset) => p.slug ?? p.id

function PresetsList({
  query,
  presets,
  error,
  reload,
}: {
  query: string
  presets: AssistantPreset[] | null
  error: string | null
  reload: () => void
}) {
  const sources = useSkillsStore((s) => s.sources)
  const loadAssistants = useVoiceStore((s) => s.loadAssistants)
  const [editing, setEditing] = useState<AssistantPreset | null>(null)
  const [sharing, setSharing] = useState<AssistantPreset | null>(null)
  const [confirm, setConfirm] = useState<AssistantPreset | null>(null)
  const [busy, setBusy] = useState(false)
  const [confirmError, setConfirmError] = useState<string | null>(null)
  const [startFrom, setStartFrom] = useState<StartFrom | null>(null)

  const changed = () => {
    reload()
    void loadAssistants()
  }

  const applyPreset = (p: AssistantPreset) => {
    if (p.job === null) return
    void loadAssistants()
    setStartFrom({
      id: p.id,
      job: p.job,
      color: p.color,
      name: p.name,
      slug: p.slug ?? undefined,
      origin: p.origin,
      source_id: p.source_id,
      version: p.version,
    })
  }

  const q = query.trim().toLowerCase()
  const visible = (presets ?? []).filter(
    (p) => !q || `${p.title} ${p.summary} ${p.name}`.toLowerCase().includes(q),
  )

  const menu = (p: AssistantPreset): MenuItem[] => {
    const k = presetKey(p)
    const items: MenuItem[] = [
      { label: 'Use', onSelect: () => applyPreset(p), testId: `preset-use-${k}` },
    ]
    if (p.editable)
      items.push(
        { label: 'Edit', onSelect: () => setEditing(p), testId: `preset-edit-${k}` },
        { label: 'Publish…', onSelect: () => setSharing(p), testId: `preset-publish-${k}` },
      )
    items.push(
      { divider: true },
      {
        label: p.editable ? 'Delete' : 'Remove',
        danger: true,
        onSelect: () => setConfirm(p),
        testId: `preset-remove-${k}`,
      },
    )
    return items
  }

  return (
    <div className="mk-list" data-testid="installed-presets">
      {error && (
        <div className="form-error" role="alert">
          <span>{error}</span>{' '}
          <button type="button" className="btn-secondary" onClick={reload}>
            Retry
          </button>
        </div>
      )}
      <List<AssistantPreset>
        items={visible}
        getKey={(p) => p.id}
        bodyClassName="list-view-rows"
        onActivate={(p) => (p.editable ? setEditing(p) : applyPreset(p))}
        getMenuItems={menu}
        renderItem={(p) => (
          <>
            <span className="mk-tile" aria-hidden="true">
              {initials(p.title)}
            </span>
            <span className="mk-row-text">
              <span className="mk-row-name" data-testid={`preset-row-${presetKey(p)}`}>
                <span
                  className="assistant-template-dot"
                  style={{ background: p.color }}
                  aria-hidden="true"
                />{' '}
                {p.title}
              </span>
              <span className="mk-row-meta">
                {p.origin === 'private' ? 'Private' : sourceLabel(p.source_id, sources)}
                {p.author ? ` · @${p.author.replace(/^@/, '')}` : ''}
                {p.version ? ` · v${p.version}` : ''}
              </span>
              {p.summary && <span className="mk-row-desc">{p.summary}</span>}
            </span>
          </>
        )}
        emptyState={
          presets === null && !error ? (
            <div className="list-view-empty">Loading…</div>
          ) : (presets ?? []).length === 0 ? (
            error ? null : (
              <EmptyState
                title="No assistant presets yet"
                body="A preset is a ready-made job to start an assistant from. Find one under Browse, or save one from the Add-assistant dialog."
                actionLabel="Browse presets"
                onAction={() => openSettingsPage('browse', 'type=assistant')}
                testId="installed-presets-empty"
              />
            )
          ) : (
            <div className="list-view-empty">No presets match.</div>
          )
        }
      />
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
      {confirm && (
        <ConfirmDialog
          title={confirm.editable ? `Delete ${confirm.title}?` : `Remove ${confirm.title}?`}
          message={
            confirm.editable
              ? "The preset is deleted from this server. Assistants already made from it keep their job. This can't be undone."
              : 'It leaves the Start-from gallery; it stays in its catalog and you can add it again from Browse. Assistants made from it keep their job.'
          }
          confirmLabel={confirm.editable ? 'Delete' : 'Remove'}
          danger
          busy={busy}
          error={confirmError}
          testId="preset-delete-confirm"
          onConfirm={() => {
            setBusy(true)
            setConfirmError(null)
            deletePreset(confirm.id)
              .then(() => {
                setConfirm(null)
                changed()
              })
              .catch((e: unknown) => setConfirmError(message(e)))
              .finally(() => setBusy(false))
          }}
          onCancel={() => {
            if (busy) return
            setConfirm(null)
            setConfirmError(null)
          }}
        />
      )}
      {startFrom && (
        <AssistantDialog
          assistant={null}
          startFrom={startFrom}
          onClose={() => setStartFrom(null)}
        />
      )}
    </div>
  )
}

// ── Memory items ──────────────────────────────────────────────────────

function MemoryList({
  query,
  items,
  error,
  reload,
}: {
  query: string
  items: MemoryItem[] | null
  error: string | null
  reload: () => void
}) {
  const sources = useSkillsStore((s) => s.sources)
  const [openId, setOpenId] = useState<string | null>(null)
  const [sharing, setSharing] = useState<MemoryItem | null>(null)
  const [confirm, setConfirm] = useState<MemoryItem | null>(null)
  const [busy, setBusy] = useState(false)
  const [confirmError, setConfirmError] = useState<string | null>(null)

  const where = (m: MemoryItem) =>
    m.origin === 'private' ? 'Private' : sourceLabel(m.source_id, sources)
  const q = query.trim().toLowerCase()
  const installed = (items ?? []).filter((m) => m.installed || m.origin === 'private')
  const visible = installed.filter(
    (m) => !q || `${m.name} ${m.title} ${m.description}`.toLowerCase().includes(q),
  )
  const open = installed.find((m) => m.id === openId) ?? null

  const menu = (m: MemoryItem): MenuItem[] => [
    ...(m.editable
      ? [{ label: 'Share…', onSelect: () => setSharing(m), testId: `memory-share-${m.name}` }]
      : []),
    { divider: true },
    {
      label: m.editable ? 'Delete' : 'Remove',
      danger: true,
      onSelect: () => setConfirm(m),
      testId: `memory-remove-${m.name}`,
    },
  ]

  return (
    <div className="mk-list" data-testid="installed-memory">
      {error && (
        <div className="form-error" role="alert">
          <span>{error}</span>{' '}
          <button type="button" className="btn-secondary" onClick={reload}>
            Retry
          </button>
        </div>
      )}
      <List<MemoryItem>
        items={visible}
        getKey={(m) => m.id}
        bodyClassName="list-view-rows"
        onActivate={(m) => setOpenId(m.id)}
        getMenuItems={menu}
        renderItem={(m) => (
          <>
            <span className="mk-tile" aria-hidden="true">
              {initials(m.title || m.name)}
            </span>
            <span className="mk-row-text">
              <span className="mk-row-name" data-testid={`memory-row-${m.name}`}>
                {m.title || m.name}
              </span>
              <span className="mk-row-meta">
                {where(m)}
                {m.version ? ` · v${m.version}` : ''}
                {m.notes ? ` · ${m.notes.length} ${m.notes.length === 1 ? 'note' : 'notes'}` : ''}
              </span>
              {m.description && <span className="mk-row-desc">{m.description}</span>}
            </span>
          </>
        )}
        emptyState={
          items === null && !error ? (
            <div className="list-view-empty">Loading…</div>
          ) : installed.length === 0 ? (
            error ? null : (
              <EmptyState
                title="No memory items yet"
                body="A memory item is a set of notes an assistant can start with. Find shared ones under Browse, or export an assistant's memory from its Memory tab."
                actionLabel="Browse memory"
                onAction={() => openSettingsPage('browse', 'type=memory')}
                testId="installed-memory-empty"
              />
            )
          ) : (
            <div className="list-view-empty">No memory items match.</div>
          )
        }
      />
      {open && <MemoryItemModal item={open} source={where(open)} onClose={() => setOpenId(null)} />}
      {sharing && (
        <SkillPublishModal
          skill={{ id: sharing.id, name: sharing.title || sharing.name, version: sharing.version }}
          noun="memory"
          publish={shareMemoryItem}
          testIdPrefix="memory-share"
          onClose={() => setSharing(null)}
        />
      )}
      {confirm && (
        <ConfirmDialog
          title={
            confirm.editable
              ? `Delete ${confirm.title || confirm.name}?`
              : `Remove ${confirm.title || confirm.name}?`
          }
          message={
            confirm.editable
              ? "The memory item is deleted from this server. Notes already given to an assistant stay with it. This can't be undone."
              : 'It leaves this server; it stays in its catalog and you can add it again from Browse. Notes already given to an assistant stay with it.'
          }
          confirmLabel={confirm.editable ? 'Delete' : 'Remove'}
          danger
          busy={busy}
          error={confirmError}
          testId="memory-delete-confirm"
          onConfirm={() => {
            setBusy(true)
            setConfirmError(null)
            deleteMemoryItem(confirm.id)
              .then(() => {
                setConfirm(null)
                reload()
              })
              .catch((e: unknown) => setConfirmError(message(e)))
              .finally(() => setBusy(false))
          }}
          onCancel={() => {
            if (busy) return
            setConfirm(null)
            setConfirmError(null)
          }}
        />
      )}
    </div>
  )
}

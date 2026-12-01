import { useEffect, useMemo, useRef, useState } from 'react'
import EmptyState from '../EmptyState'
import HelpTip from '../HelpTip'
import AssistantDialog, { type PresetStart } from '../assistant/AssistantDialog'
import { PresetDetail } from '../assistant/AssistantPresetBrowser'
import SkillDetailModal from '../skills/SkillDetailModal'
import { CatalogDetailModal } from '../skills/SkillsBrowseTab'
import MemoryItemModal from './MemoryItemModal'
import { searchCatalog, useSkillsStore, type CatalogSkill, type Skill } from '../../store/skills'
import {
  addPreset,
  browsePresets,
  listPresets,
  type AssistantPreset,
} from '../../store/assistantPresets'
import {
  addMemoryItem,
  browseMemoryItems,
  listMemoryItems,
  type MemoryItem,
} from '../../store/memoryItems'
import { useVoiceStore } from '../../store/voice'
import {
  initials,
  newestOf,
  skillKey,
  sourceLabel,
  updateFor,
  updateSubscription,
  useSkillsChanged,
} from './shared'
import '../../styles/marketplace-catalog.css'

export type BrowseType = 'all' | 'skill' | 'assistant' | 'memory'
type Kind = Exclude<BrowseType, 'all'>
type Sort = 'newest' | 'name'

const TYPES: { id: BrowseType; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'skill', label: 'Skills' },
  { id: 'assistant', label: 'Assistants' },
  { id: 'memory', label: 'Memory' },
]
const KIND_LABEL: Record<Kind, string> = {
  skill: 'Skill',
  assistant: 'Assistant',
  memory: 'Memory',
}
const HUB_URL = 'https://skills.peckboard.com'

/** One card in the grid, whatever its kind. */
interface Entry {
  key: string
  kind: Kind
  /** Name / slug: the stable part of the test id. */
  name: string
  title: string
  description: string
  sourceId: string | null
  author: string | null
  state: 'installed' | 'update' | 'available'
  /** The version an Update moves to. */
  newest: string | null
  updatedAt: string | null
  skill?: CatalogSkill
  installedSkill?: Skill
  preset?: AssistantPreset
  memory?: MemoryItem
}

/** A source that could not be read this time: shown, not fatal. */
interface SourceHint {
  kind: Kind
  sourceId: string
  error: string
}

interface Loaded {
  skills: CatalogSkill[]
  presets: AssistantPreset[]
  memory: MemoryItem[]
  hints: SourceHint[]
  /** A whole kind that could not be loaded. */
  failures: string[]
}

const message = (e: unknown) => (e instanceof Error ? e.message : String(e))
const matchesQuery = (q: string, ...parts: (string | null | undefined)[]) =>
  !q || parts.join(' ').toLowerCase().includes(q)

interface Props {
  initialType?: BrowseType
  /** Skill name from a `?subscribe=<name>` deep link: prefilled as the
   *  search and opened once it shows up. */
  initialName?: string | null
}

/**
 * Settings → Marketplace → Browse: skills, assistant presets and memory
 * items from the public hub, each team repository and this server, as a
 * card grid. Installing a skill subscribes to its latest version; using a
 * preset opens the Add-assistant dialog started from it.
 */
export default function MarketplaceBrowse({ initialType, initialName }: Props) {
  const sources = useSkillsStore((s) => s.sources)
  const installedSkills = useSkillsStore((s) => s.skills)
  const fetchAll = useSkillsStore((s) => s.fetchAll)
  const fetchSkills = useSkillsStore((s) => s.fetchSkills)
  const subscribe = useSkillsStore((s) => s.subscribe)
  const loadAssistants = useVoiceStore((s) => s.loadAssistants)

  const [type, setType] = useState<BrowseType>(initialType ?? 'all')
  const [query, setQuery] = useState(initialName ?? '')
  const [sourceFilter, setSourceFilter] = useState('')
  const [sort, setSort] = useState<Sort>('newest')
  const [data, setData] = useState<Loaded | null>(null)
  const [reloadTick, setReloadTick] = useState(0)
  const [busyKey, setBusyKey] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [openCatalog, setOpenCatalog] = useState<CatalogSkill | null>(null)
  const [openSkillId, setOpenSkillId] = useState<string | null>(null)
  const [openPreset, setOpenPreset] = useState<AssistantPreset | null>(null)
  const [openMemory, setOpenMemory] = useState<MemoryItem | null>(null)
  const [startFrom, setStartFrom] = useState<PresetStart | null>(null)
  const pendingDeepLink = useRef(initialName ?? null)

  useEffect(() => {
    void fetchAll()
  }, [fetchAll])

  useSkillsChanged(() => {
    void fetchSkills()
    setReloadTick((n) => n + 1)
  })

  // Search is server-side (a catalog can be large); the debounce spares a
  // request per key. Every kind loads at once so switching type is instant.
  useEffect(() => {
    let cancelled = false
    const q = query.trim()
    const ql = q.toLowerCase()
    const t = setTimeout(() => {
      void Promise.allSettled([
        searchCatalog(q),
        browsePresets(q),
        listPresets(),
        browseMemoryItems(q),
        listMemoryItems(),
      ]).then(([sk, pc, pm, mc, mm]) => {
        if (cancelled) return
        const hints: SourceHint[] = []
        const failures: string[] = []
        let skills: CatalogSkill[] = []
        if (sk.status === 'fulfilled') {
          skills = sk.value.items
          for (const e of sk.value.errors)
            hints.push({ kind: 'skill', sourceId: e.source_id, error: e.error })
        } else failures.push(`Couldn’t load skills: ${message(sk.reason)}`)

        const presets: AssistantPreset[] = []
        if (pc.status === 'fulfilled') {
          presets.push(...pc.value.items)
          for (const e of pc.value.errors)
            hints.push({ kind: 'assistant', sourceId: e.source_id, error: e.error })
        } else failures.push(`Couldn’t load assistant presets: ${message(pc.reason)}`)
        // Private presets are not in any catalog: they live on this server.
        if (pm.status === 'fulfilled') {
          for (const p of pm.value)
            if (p.origin === 'private' && matchesQuery(ql, p.title, p.summary, p.name))
              presets.push(p)
        }

        const memory: MemoryItem[] = []
        if (mc.status === 'fulfilled') {
          memory.push(...mc.value.items)
          for (const e of mc.value.errors)
            hints.push({ kind: 'memory', sourceId: e.source_id, error: e.error })
        } else failures.push(`Couldn’t load memory: ${message(mc.reason)}`)
        if (mm.status === 'fulfilled') {
          for (const m of mm.value)
            if (m.origin === 'private' && matchesQuery(ql, m.name, m.title, m.description))
              memory.push(m)
        }
        setData({ skills, presets, memory, hints, failures })
      })
    }, 200)
    return () => {
      cancelled = true
      clearTimeout(t)
    }
  }, [query, reloadTick])

  const entries = useMemo<Entry[]>(() => {
    if (!data) return []
    const out: Entry[] = []
    for (const c of data.skills) {
      const inst = installedSkills.find((s) => skillKey(s) === skillKey(c))
      const available = c.available_versions.length > 0 ? c.available_versions : [c.version]
      const update = inst ? updateFor(inst, available) : null
      const installed = !!inst || c.subscribed || !!c.installed || c.source_id === null
      out.push({
        key: `skill:${skillKey(c)}`,
        kind: 'skill',
        name: c.name,
        title: c.name,
        description: c.description,
        sourceId: c.source_id,
        author: null,
        state: update ? 'update' : installed ? 'installed' : 'available',
        newest: update ?? newestOf(available),
        updatedAt: c.updated_at ?? null,
        skill: c,
        installedSkill: inst,
      })
    }
    const seenPresets = new Set<string>()
    for (const p of data.presets) {
      if (seenPresets.has(p.id)) continue
      seenPresets.add(p.id)
      out.push({
        key: `assistant:${p.id}`,
        kind: 'assistant',
        name: p.slug ?? p.id,
        title: p.title,
        description: p.summary,
        sourceId: p.origin === 'private' ? null : p.source_id,
        author: p.author,
        state: p.installed || p.origin === 'private' ? 'installed' : 'available',
        newest: p.version,
        updatedAt: null,
        preset: p,
      })
    }
    const seenMemory = new Set<string>()
    for (const m of data.memory) {
      if (seenMemory.has(m.id)) continue
      seenMemory.add(m.id)
      out.push({
        key: `memory:${m.id}`,
        kind: 'memory',
        name: m.name,
        title: m.title || m.name,
        description: m.description,
        sourceId: m.origin === 'private' ? null : m.source_id,
        author: null,
        state: m.installed || m.origin === 'private' ? 'installed' : 'available',
        newest: m.version,
        updatedAt: null,
        memory: m,
      })
    }
    return out
  }, [data, installedSkills])

  const kindOfSource = (id: string | null) => sources.find((s) => s.id === id)?.kind
  const inSource = (id: string | null) =>
    !sourceFilter ||
    (sourceFilter === 'local' && id === null) ||
    (sourceFilter === 'public' && kindOfSource(id) === 'public') ||
    id === sourceFilter
  const visible = entries
    .filter((e) => (type === 'all' || e.kind === type) && inSource(e.sourceId))
    .sort((a, b) =>
      sort === 'name'
        ? a.title.localeCompare(b.title)
        : (b.updatedAt ?? '').localeCompare(a.updatedAt ?? ''),
    )
  const hints = (data?.hints ?? []).filter(
    (h) => (type === 'all' || h.kind === type) && inSource(h.sourceId),
  )
  const hintText = (h: SourceHint) => {
    const what = h.kind === 'skill' ? 'skills' : h.kind === 'assistant' ? 'presets' : 'memory'
    const name = sources.find((s) => s.id === h.sourceId)?.name ?? 'a source'
    return `Couldn’t read ${what} from ${name}: ${h.error}`
  }
  const hasPublic = sources.some((s) => s.kind === 'public')
  const teamSources = sources.filter((s) => s.kind === 'team')
  const openSkill = installedSkills.find((s) => s.id === openSkillId) ?? null

  // Deep link: open the named skill the first time it is in the results.
  useEffect(() => {
    if (!pendingDeepLink.current || !data) return
    const hit = entries.find((e) => e.kind === 'skill' && e.name === pendingDeepLink.current)
    if (!hit) return
    pendingDeepLink.current = null
    if (hit.skill) setOpenCatalog(hit.skill)
    else if (hit.installedSkill) setOpenSkillId(hit.installedSkill.id)
  }, [data, entries])

  const run = (key: string, work: () => Promise<void>, done?: string) => {
    setBusyKey(key)
    setActionError(null)
    setNotice(null)
    work()
      .then(() => {
        if (done) setNotice(done)
        setReloadTick((n) => n + 1)
      })
      .catch((e: unknown) => setActionError(message(e)))
      .finally(() => setBusyKey(null))
  }

  const startFromPreset = (e: Entry) => {
    const p = e.preset
    if (!p) return
    run(e.key, async () => {
      let usable = p
      if (!(p.installed && p.job !== null)) {
        if (!p.source_id || !p.slug) return
        usable = await addPreset(p.source_id, p.slug)
      }
      await loadAssistants()
      setOpenPreset(null)
      setStartFrom({
        id: usable.id,
        job: usable.job ?? '',
        color: usable.color,
        name: usable.name,
        slug: usable.slug ?? undefined,
        origin: usable.origin,
        source_id: usable.source_id,
        version: usable.version,
      })
    })
  }

  const open = (e: Entry) => {
    setActionError(null)
    if (e.kind === 'skill') {
      // The catalog modal (versions, subscribe, Fork and edit) whenever a
      // source lists it, as the old Browse tab did; this server's own
      // skills, which no source lists, open their detail modal.
      if (e.skill) setOpenCatalog(e.skill)
      else if (e.installedSkill) setOpenSkillId(e.installedSkill.id)
    } else if (e.kind === 'assistant' && e.preset) setOpenPreset(e.preset)
    else if (e.kind === 'memory' && e.memory) setOpenMemory(e.memory)
  }

  const primary = (e: Entry) => {
    const busy = busyKey === e.key
    const tid = `browse-action-${e.kind}-${e.name}`
    if (e.state === 'update' && e.installedSkill && e.newest) {
      const inst = e.installedSkill
      const newest = e.newest
      return (
        <button
          type="button"
          className="btn-primary btn-sm"
          disabled={busy}
          data-testid={tid}
          onClick={() => run(e.key, () => updateSubscription(subscribe, inst, newest))}
        >
          {busy ? 'Updating…' : 'Update'}
        </button>
      )
    }
    if (e.kind === 'assistant') {
      return (
        <button
          type="button"
          className={e.state === 'installed' ? 'btn-secondary btn-sm' : 'btn-primary btn-sm'}
          disabled={busy}
          data-testid={tid}
          onClick={() => startFromPreset(e)}
        >
          {busy ? 'Working…' : 'Use'}
        </button>
      )
    }
    if (e.state === 'installed') {
      return (
        <button
          type="button"
          className="btn-secondary btn-sm"
          data-testid={tid}
          onClick={() => open(e)}
        >
          Open
        </button>
      )
    }
    const c = e.skill
    const m = e.memory
    return (
      <button
        type="button"
        className="btn-primary btn-sm"
        disabled={busy || !e.sourceId}
        data-testid={tid}
        onClick={() => {
          if (!e.sourceId) return
          const sourceId = e.sourceId
          if (c) run(e.key, () => subscribe(sourceId, c.name, null))
          else if (m)
            run(
              e.key,
              () => addMemoryItem(sourceId, m.name).then(() => undefined),
              `Added “${e.title}”. Give it to an assistant from that assistant’s Memory tab.`,
            )
        }}
      >
        {busy ? 'Installing…' : 'Install'}
      </button>
    )
  }

  const loading = data === null
  const nothingAtAll = !loading && entries.length === 0 && !query.trim()

  return (
    <div className="mk-page" data-testid="marketplace-browse">
      <div className="mk-head">
        <div className="mk-head-text">
          <h2>
            Browse <HelpTip term="skill" />
          </h2>
          <p>
            Skills, assistant presets and memory from the public hub, your teams and this server.
          </p>
        </div>
        <div className="mk-head-actions">
          <a
            className="btn-secondary btn-sm mk-link-btn"
            href={HUB_URL}
            target="_blank"
            rel="noopener noreferrer"
            data-testid="browse-open-hub"
          >
            Open skills.peckboard.com ↗
          </a>
        </div>
      </div>

      <div className="mk-bar">
        <input
          type="search"
          className="registry-search mk-search"
          placeholder="Search skills, assistants and memory…"
          aria-label="Search the marketplace"
          data-testid="browse-search"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        <div className="mk-seg" role="group" aria-label="Type">
          {TYPES.map((t) => (
            <button
              key={t.id}
              type="button"
              aria-pressed={type === t.id}
              className={type === t.id ? 'mk-seg-on' : ''}
              data-testid={`browse-type-${t.id}`}
              onClick={() => setType(t.id)}
            >
              {t.label}
            </button>
          ))}
        </div>
        <select
          className="plugin-setting-select"
          aria-label="Source"
          data-testid="browse-source"
          value={sourceFilter}
          onChange={(e) => setSourceFilter(e.target.value)}
        >
          <option value="">All sources</option>
          {hasPublic && <option value="public">Public hub</option>}
          {teamSources.map((s) => (
            <option key={s.id} value={s.id}>
              {s.name} (team)
            </option>
          ))}
          <option value="local">This server</option>
        </select>
        <select
          className="plugin-setting-select"
          aria-label="Sort"
          data-testid="browse-sort"
          value={sort}
          onChange={(e) => setSort(e.target.value as Sort)}
        >
          <option value="newest">Newest</option>
          <option value="name">Name</option>
        </select>
      </div>

      {data?.failures.map((f) => (
        <div key={f} className="form-error" role="alert" data-testid="browse-error">
          <span>{f}</span>{' '}
          <button
            type="button"
            className="btn-secondary"
            onClick={() => setReloadTick((n) => n + 1)}
          >
            Retry
          </button>
        </div>
      ))}
      {[...new Set(hints.map(hintText))].map((h) => (
        <p key={h} className="form-hint" data-testid="browse-source-error">
          {h}
        </p>
      ))}
      {actionError && (
        <p className="form-error" role="alert" data-testid="browse-action-error">
          {actionError}
        </p>
      )}
      {notice && (
        <p className="form-hint" role="status" data-testid="browse-notice">
          {notice}
        </p>
      )}

      {loading ? (
        <div className="list-view-empty">Loading…</div>
      ) : nothingAtAll ? (
        <EmptyState
          title="Nothing to browse yet"
          body="Skills, assistant presets and memory from the public hub and your team repositories show up here. Add a team repository under Installed → Sources."
          term="skill"
          testId="browse-empty"
        />
      ) : visible.length === 0 ? (
        <div className="list-view-empty" data-testid="browse-nomatch">
          Nothing matches.
        </div>
      ) : (
        <div className="mk-grid" role="list">
          {visible.map((e) => (
            <div
              key={e.key}
              className="mk-card"
              role="listitem"
              data-testid={`browse-card-${e.kind}-${e.name}`}
            >
              <div className="mk-card-top">
                <span className="mk-tile" aria-hidden="true">
                  {initials(e.title)}
                </span>
                <div className="mk-card-heading">
                  <button
                    type="button"
                    className="mk-card-title"
                    onClick={() => open(e)}
                    data-testid={`browse-open-${e.kind}-${e.name}`}
                  >
                    {e.title}
                  </button>
                  <div className="mk-card-source">
                    {sourceLabel(e.sourceId, sources)}
                    {e.author ? ` · @${e.author.replace(/^@/, '')}` : ''}
                  </div>
                </div>
              </div>
              <p className="mk-card-desc">{e.description}</p>
              <div className="mk-card-foot">
                <span className="mk-tag">{KIND_LABEL[e.kind]}</span>
                {e.state === 'installed' && <span className="mk-tag mk-tag--ok">Installed</span>}
                {e.state === 'update' && <span className="mk-tag mk-tag--warn">Update</span>}
                <span className="mk-card-action">{primary(e)}</span>
              </div>
            </div>
          ))}
        </div>
      )}

      {openCatalog && (
        <CatalogDetailModal
          skill={openCatalog}
          sourceLabel={sourceLabel(openCatalog.source_id, sources)}
          onClose={() => setOpenCatalog(null)}
          onSubscribed={() => setReloadTick((n) => n + 1)}
        />
      )}
      {openSkill && <SkillDetailModal skill={openSkill} onClose={() => setOpenSkillId(null)} />}
      {openPreset && (
        <PresetDetail
          preset={openPreset}
          busy={busyKey === `assistant:${openPreset.id}`}
          error={actionError}
          onUse={() => {
            const e = entries.find((x) => x.key === `assistant:${openPreset.id}`)
            if (e) startFromPreset(e)
          }}
          onClose={() => {
            setOpenPreset(null)
            setActionError(null)
          }}
        />
      )}
      {openMemory && (
        <MemoryItemModal
          item={openMemory}
          source={sourceLabel(
            openMemory.origin === 'private' ? null : openMemory.source_id,
            sources,
          )}
          onClose={() => setOpenMemory(null)}
        />
      )}
      {startFrom && (
        <AssistantDialog
          assistant={null}
          startFrom={startFrom}
          onClose={() => {
            setStartFrom(null)
            setReloadTick((n) => n + 1)
          }}
        />
      )}
    </div>
  )
}

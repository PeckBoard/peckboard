import { useEffect, useState } from 'react'
import { MenuButton } from '../Dropdown'
import { useSkillsStore, type SkillScope } from '../../store/skills'
import { putAssistantSkills, type AssistantSkills } from '../../store/memoryItems'

/** The tag a skill wears: who can get it. */
const SKILL_SCOPE_TAG: Record<SkillScope, string> = {
  public: 'Public',
  team: 'Team',
  local: 'Private',
}

interface Props {
  assistantId: string
  assistantName: string
  bundle: AssistantSkills
  onChange: (next: AssistantSkills) => void
  onOpenMemory: () => void
}

/**
 * The skills an assistant always uses (those of its conversation), picked
 * from the installed skills, and a summary of what it remembers. Changes
 * save as they are made and apply from the assistant's next turn.
 */
export default function AssistantSkillsTab({
  assistantId,
  assistantName,
  bundle,
  onChange,
  onOpenMemory,
}: Props) {
  const skills = useSkillsStore((s) => s.skills)
  const skillsLoaded = useSkillsStore((s) => s.skillsLoaded)
  const fetchSkills = useSkillsStore((s) => s.fetchSkills)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    void fetchSkills()
  }, [fetchSkills])

  const attached = new Set(bundle.skills)
  // Direct ones can be removed here; a skill brought in by a skill group
  // stays until the group is taken off the conversation.
  const direct = bundle.resolved.filter((r) => !r.via_group && attached.has(r.id))
  const viaGroup = bundle.resolved.filter((r) => !!r.via_group)
  const choices = skills.filter((s) => !attached.has(s.id))

  const save = (next: string[]) => {
    setBusy(true)
    setError(null)
    putAssistantSkills(assistantId, next)
      .then(onChange)
      .catch((e: unknown) => setError(e instanceof Error ? e.message : "Couldn't save the skills."))
      .finally(() => setBusy(false))
  }

  const memoryCount = bundle.memory.recent + bundle.memory.notes

  return (
    <div className="assistant-tab" data-testid="assistant-skills-tab">
      <p className="form-hint">
        Skills {assistantName} always uses. A change applies from {assistantName}&rsquo;s next turn.
      </p>
      <MenuButton
        ariaLabel="Add a skill"
        triggerClassName="form-input skill-picker-trigger"
        testId="assistant-skill-add"
        haspopup="listbox"
        align="left"
        matchTriggerWidth
        searchable
        searchPlaceholder="Search your installed skills…"
        searchTestId="assistant-skill-add-search"
        emptyLabel={skillsLoaded ? 'Every installed skill is added already' : 'Loading skills…'}
        disabled={busy}
        items={choices.map((s) => ({
          label: s.name,
          description: s.description || undefined,
          hint: `${SKILL_SCOPE_TAG[s.scope]} · v${s.version}`,
          searchText: s.tags.join(' '),
          onSelect: () => save([...bundle.skills, s.id]),
          testId: `assistant-skill-add-option-${s.name}`,
        }))}
      >
        <span className="skill-picker-label">Add a skill…</span>
        <span aria-hidden="true">▾</span>
      </MenuButton>
      <p className="form-hint">
        Only installed skills can be added. Find more under Settings → Marketplace → Browse.
      </p>
      {error && (
        <p className="form-error" role="alert" data-testid="assistant-skills-error">
          {error}
        </p>
      )}

      {direct.length === 0 && viaGroup.length === 0 ? (
        <p className="assistant-tab-empty" data-testid="assistant-skills-empty">
          No skills yet.
        </p>
      ) : (
        <ul className="assistant-row-list" data-testid="assistant-skills-list">
          {direct.map((s) => (
            <li key={s.id} className="assistant-row" data-testid={`assistant-skill-${s.name}`}>
              <span className="assistant-row-mono" aria-hidden="true">
                {initials(s.name)}
              </span>
              <span className="assistant-row-main">
                <span className="assistant-row-title">{s.name}</span>
                <span className="assistant-row-sub">
                  {s.description ? `${s.description} · ` : ''}v{s.active_version ?? s.version}
                </span>
              </span>
              <span className={`list-view-tag assistant-scope-tag--${s.scope}`}>
                {SKILL_SCOPE_TAG[s.scope]}
              </span>
              <button
                type="button"
                className="btn-secondary btn-sm assistant-row-remove"
                disabled={busy}
                onClick={() => save(bundle.skills.filter((id) => id !== s.id))}
                data-testid={`assistant-skill-remove-${s.name}`}
              >
                Remove
              </button>
            </li>
          ))}
          {viaGroup.map((s) => (
            <li key={`g-${s.id}`} className="assistant-row assistant-row--muted">
              <span className="assistant-row-mono" aria-hidden="true">
                {initials(s.name)}
              </span>
              <span className="assistant-row-main">
                <span className="assistant-row-title">{s.name}</span>
                <span className="assistant-row-sub">From the skill group {s.via_group}</span>
              </span>
              <span className={`list-view-tag assistant-scope-tag--${s.scope}`}>
                {SKILL_SCOPE_TAG[s.scope]}
              </span>
            </li>
          ))}
        </ul>
      )}

      <div className="assistant-section-heading">Memory</div>
      <div className="assistant-row" data-testid="assistant-memory-summary">
        <span className="assistant-row-mono" aria-hidden="true">
          {memoryCount}
        </span>
        <span className="assistant-row-main">
          <span className="assistant-row-title">
            {memoryCount === 1
              ? `1 thing ${assistantName} remembers`
              : `${memoryCount} things ${assistantName} remembers`}
          </span>
          <span className="assistant-row-sub">
            Export it as a memory item to keep or share it, or add notes from one.
          </span>
        </span>
        <button
          type="button"
          className="btn-secondary btn-sm"
          onClick={onOpenMemory}
          data-testid="assistant-memory-open"
        >
          Open memory
        </button>
      </div>
    </div>
  )
}

/** "plain-words" → "PW". */
function initials(name: string): string {
  const parts = name.split(/[\s_-]+/).filter(Boolean)
  return (
    parts
      .slice(0, 2)
      .map((p) => p[0])
      .join('')
      .toUpperCase() || '?'
  )
}
